//! `LOCK` and `UNLOCK` of a file, a folder or the root folder of a file entry (spec 13.4; RFC 4918 sections 9.10 and
//! 9.11), and the lock check that each write method calls before its hook ([`check`]).
//!
//! - A LOCK with a `lockinfo` body makes a lock: 200 on a resource that exists, with a write privilege of the user on it
//!   (else 403: a reader cannot block the writers); 201 on a name that does not exist, which first gets an empty file row
//!   through the path of a `PUT` of 0 bytes (its rule, its hook and its lock check; a lock-null resource of RFC 4918
//!   section 7.3). The answer has the `Lock-Token` and `Timeout` headers and the `lockdiscovery` of the new lock.
//! - A LOCK with no body and a token in `If` refreshes that lock of the user (412 when none of the tokens names one).
//! - An UNLOCK names its token in `Lock-Token` (400 with none): 204.
//!
//! A lock binds only DAV clients: the web app and server code do not see it.

use axum::body::Body;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::Response;
use std::time::Duration;

use crate::error::DavError;
use crate::files::{etag_of, need_privileges, props_key, refusal};
use crate::if_header::{IfHeader, parse_if};
use crate::locks::{Lock, LockDepth, LockRequest, LockScope, LockTarget, WriteCheck, check_write, lock_path};
use crate::mapping::FileEntry;
use crate::methods::put_file::put_file;
use crate::methods::{Target, xml_body};
use crate::path::{DavPath, parse};
use crate::privileges::privileges_of;
use crate::props::active_lock;
use crate::resolve::{Resource, blocking, read_error, resolve, text_of};
use crate::state::DavState;
use crate::xml::read::RequestBody;
use crate::xml::write::{PROLOG, XML_CONTENT_TYPE};

/// The most bytes of the `DAV:owner` XML of one lock: the limit of a dead property value (spec 13.5). The table holds at
/// most `maxLocks` of them.
const MAX_OWNER_BYTES: usize = 4096;

/// A resource that a write changes or a LOCK names, before the check reads its folder chain: its lock target, its
/// entry, and where the chain of the folders above it starts (the first folder above it, read from the row or from
/// the resolve), with the count of chain items that are not above it (1 for a folder whose own id starts the chain).
#[derive(Debug, Clone)]
pub(crate) struct Written {
    /// The lock target with no ancestors and no rows below yet.
    pub(crate) target: LockTarget,
    entry: Option<FileEntry>,
    from: Option<String>,
    skip: usize,
}

impl Written {
    /// The same resource with each resource below it (a DELETE or a MOVE of a folder, a folder that `Overwrite`
    /// removes, a LOCK of depth infinity).
    pub(crate) fn deep(self) -> Written {
        Written { target: self.target.deep(), ..self }
    }

    /// The resource at `path` in `entry` with the row id `row` (none for a new name), whose first folder above it is
    /// `above` (none for a root row of the user).
    pub(crate) fn at(path: &DavPath, entry: &FileEntry, row: Option<&str>, above: Option<String>) -> Written {
        let target = LockTarget::at(&lock_path(path));
        let target = match row {
            Some(id) => target.with_row(&props_key(entry, id)),
            None => target,
        };
        Written { target, entry: Some(entry.clone()), from: above, skip: 0 }
    }

    /// The folder `folder` (none: the root folder of the entry) at `path` in `entry`: a write that binds or unbinds a
    /// member in it.
    pub(crate) fn folder(path: &DavPath, entry: &FileEntry, folder: Option<&str>) -> Written {
        let target = LockTarget::at(&lock_path(path));
        match folder {
            Some(id) => {
                Written { target: target.with_row(&props_key(entry, id)), entry: Some(entry.clone()), from: Some(id.to_string()), skip: 1 }
            }
            None => Written { target, entry: Some(entry.clone()), from: None, skip: 0 },
        }
    }
}

/// The resource `resource` at `path`: its lock path and the row key of a folder or a file row.
pub(crate) fn written(path: &DavPath, resource: &Resource) -> Written {
    match resource {
        Resource::Folder(entry, row) | Resource::File(entry, row, _) => {
            Written::at(path, entry, text_of(row, "id"), text_of(row, &entry.parent).map(str::to_string))
        }
        Resource::Missing { parent: Some(parent) } => match parent.as_ref() {
            Resource::Folder(entry, row) => Written::at(path, entry, None, text_of(row, "id").map(str::to_string)),
            Resource::FileEntryRoot(entry) => Written::at(path, entry, None, None),
            _ => Written { target: LockTarget::at(&lock_path(path)), entry: None, from: None, skip: 0 },
        },
        Resource::FileEntryRoot(entry) => Written::at(path, entry, None, None),
        _ => Written { target: LockTarget::at(&lock_path(path)), entry: None, from: None, skip: 0 },
    }
}

/// The folder of `resource` at `path` (a bind or an unbind changes it, RFC 4918 section 7.4): the path with no last
/// name, and the row of the folder. For a row, the folder is its `parent` (a row of another user for a shared root);
/// for a missing name, the folder that the resolve found. `None` for a path with no names.
pub(crate) fn written_parent(path: &DavPath, resource: &Resource) -> Option<Written> {
    let parent_path = parent_path(path)?;
    match resource {
        Resource::Folder(entry, row) | Resource::File(entry, row, _) => {
            Some(Written::folder(&parent_path, entry, text_of(row, &entry.parent)))
        }
        Resource::Missing { parent: Some(parent) } => match parent.as_ref() {
            Resource::Folder(entry, row) => Some(Written::folder(&parent_path, entry, text_of(row, "id"))),
            Resource::FileEntryRoot(entry) => Some(Written::folder(&parent_path, entry, None)),
            _ => None,
        },
        _ => None,
    }
}

/// The ids of the folder `start` and of each folder above it, the nearest first, read by id with full authority (spec
/// 8.2: only the `parent` column is read, so a user learns nothing of the folders of another user above a share root).
/// At most `maxTreeItems` ids; a loop ends the chain.
async fn chain(state: &DavState, entry: &FileEntry, start: Option<String>) -> Result<Vec<String>, DavError> {
    let Some(start) = start else { return Ok(Vec::new()) };
    let Some(system) = state.cx.system() else { return Err(crate::auth::server_error()) };
    let (items, parent, bound) = (entry.items.clone(), entry.parent.clone(), state.settings.max_tree_items);
    blocking(move || {
        let mut ids = vec![start];
        while ids.len() < bound {
            let Some(last) = ids.last() else { break };
            let row = system.get(&items, last).map_err(|error| read_error(&error))?;
            let Some(next) = row.as_ref().and_then(|row| text_of(row, &parent)).map(str::to_string) else { break };
            if ids.contains(&next) {
                break;
            }
            ids.push(next);
        }
        Ok(ids)
    })
    .await
}

/// The lock target of `written` with its ancestry read now (fix round 1, I1): the row keys of the folders above it,
/// when a live lock of depth infinity holds a row; and, for a deep target with a row, the row keys of the locked rows
/// below it (each live lock of a row of the entry whose chain passes through the target row). A lock at another user's
/// path then binds the same resource. With no lock of a row the check reads nothing.
pub(crate) async fn filled(state: &DavState, written: Written) -> Result<LockTarget, DavError> {
    let Written { mut target, entry, from, skip } = written;
    let Some(entry) = entry else { return Ok(target) };
    let row_locks = state.locks.row_locks(state.clock.now_ms());
    if row_locks.iter().any(|lock| lock.depth == LockDepth::Infinity) {
        target.ancestors = chain(state, &entry, from).await?.iter().skip(skip).map(|id| props_key(&entry, id)).collect();
    }
    let prefix = format!("{}:", entry.name);
    if target.deep
        && let Some(row) = target.row.clone()
    {
        let own_id = row.strip_prefix(&prefix).unwrap_or_default().to_string();
        for lock in &row_locks {
            let Some(lock_row) = lock.row.as_ref().filter(|lock_row| **lock_row != row) else { continue };
            let Some(lock_id) = lock_row.strip_prefix(&prefix) else { continue };
            if target.below.contains(lock_row) {
                continue;
            }
            if chain(state, &entry, Some(lock_id.to_string())).await?.contains(&own_id) {
                target.below.push(lock_row.clone());
            }
        }
    }
    Ok(target)
}

/// The path of the folder of a file path: the path with no last name. `None` for a path with no names.
pub(crate) fn parent_path(path: &DavPath) -> Option<DavPath> {
    let DavPath::Files { user, entry, names } = path else { return None };
    let (_, above) = names.split_last()?;
    Some(DavPath::Files { user: user.clone(), entry: entry.clone(), names: above.to_vec() })
}

/// The ETag of `resource` at `path`, for the entity tags of the `If` header: a file with a stored file has one.
pub(crate) fn etag_pair(path: &DavPath, resource: &Resource) -> Option<(String, String)> {
    match resource {
        Resource::File(_, _, Some(record)) => Some((lock_path(path), etag_of(record))),
        _ => None,
    }
}

/// The parsed `If` header of `headers`; `None` with no header.
///
/// # Errors
/// 400 `dav_if_invalid` for a header that is not text or does not parse.
fn if_header(headers: &HeaderMap) -> Result<Option<IfHeader>, DavError> {
    let Some(value) = headers.get("if") else { return Ok(None) };
    let text = value.to_str().map_err(|_| DavError::Status { status: 400, precondition: None, code: "dav_if_invalid" })?;
    parse_if(text).map(Some)
}

/// The lock path of a resource tag of the `If` header: an absolute path, or a URL of the host of the request, of a path
/// below one of `roots`. `None` for a tag of another host or outside the tree.
fn tag_path(tag: &str, headers: &HeaderMap, roots: &[String]) -> Option<String> {
    let path = if tag.starts_with('/') {
        tag
    } else {
        let (scheme, rest) = tag.split_once("://")?;
        if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
            return None;
        }
        let (authority, path) = rest.find('/').map_or((rest, "/"), |slash| (&rest[..slash], &rest[slash..]));
        let host = headers.get(header::HOST).and_then(|value| value.to_str().ok())?;
        if !host.eq_ignore_ascii_case(authority) {
            return None;
        }
        path
    };
    let path = path.split(['?', '#']).next()?;
    let (_, parsed) = parse(path, roots)?;
    Some(lock_path(&parsed))
}

/// The lock check of a write of `target` with the request `headers` (spec 13.4): `writes` are the resources that the
/// write changes, and `etags` the known ETags by lock path. Each write method calls it before its hook. The lock
/// targets come back with their ancestry, for the drop of the locks after a DELETE or a MOVE.
///
/// # Errors
/// 400 for a bad `If` header; 412 for a false one; 423 `lock-token-submitted` for a lock whose token the request does
/// not submit ([`check_write`]); 503 and 500 for the reads of the folder chains.
pub(crate) async fn check(
    target: &Target<'_>,
    headers: &HeaderMap,
    writes: Vec<Written>,
    etags: &[(String, String)],
) -> Result<Vec<LockTarget>, DavError> {
    let header = if_header(headers)?;
    let roots = target.mapping.roots();
    let request = filled(target.state, written(target.path, target.resource)).await?;
    let mut targets = Vec::with_capacity(writes.len());
    for write in writes {
        targets.push(filled(target.state, write).await?);
    }
    let tag = |tag: &str| tag_path(tag, headers, &roots);
    let etag = |path: &str| etags.iter().find(|(known, _)| known == path).map(|(_, etag)| etag.clone());
    let check = WriteCheck {
        user: target.user.id.as_str(),
        root: &target.root.0,
        request: &request,
        targets: &targets,
        header: header.as_ref(),
        tag_path: &tag,
        etag_of: &etag,
    };
    check_write(&target.state.locks, target.state.clock.now_ms(), &check)?;
    Ok(targets)
}

/// The `Depth` of a LOCK: `0` or `infinity` (also with no header); another value is 400.
fn depth_of(headers: &HeaderMap) -> Result<LockDepth, DavError> {
    match headers.get("depth").map(|value| value.to_str().unwrap_or_default().trim().to_ascii_lowercase()).as_deref() {
        None | Some("infinity") => Ok(LockDepth::Infinity),
        Some("0") => Ok(LockDepth::Zero),
        _ => Err(refusal(400, "dav_bad_depth")),
    }
}

/// The time that a `Timeout` header asks for (RFC 4918 section 10.7): the first value that the server knows, `Second-n`
/// or `Infinite`. `None` for `Infinite`, for no value that the server knows and for no header: each gets the maximum.
fn timeout_of(headers: &HeaderMap) -> Option<Duration> {
    let value = headers.get("timeout")?.to_str().ok()?;
    for item in value.split(',').map(str::trim) {
        if item.eq_ignore_ascii_case("infinite") {
            return None;
        }
        let seconds = item.get(..7).filter(|prefix| prefix.eq_ignore_ascii_case("second-")).and_then(|_| item[7..].parse::<u64>().ok());
        if let Some(seconds) = seconds {
            return Some(Duration::from_secs(seconds));
        }
    }
    None
}

/// The answer of a LOCK: `status`, the `Timeout` of the lock, the `Lock-Token` of a new lock, and the `lockdiscovery` of
/// the lock in a `DAV:prop` body.
fn answer(target: &Target<'_>, lock: &Lock, status: StatusCode, new: bool) -> Response {
    let now = target.state.clock.now_ms();
    let activelock = active_lock(lock, now, target.root, target.user.id.as_str(), "");
    let body = format!("{PROLOG}<D:prop xmlns:D=\"DAV:\"><D:lockdiscovery>{activelock}</D:lockdiscovery></D:prop>");
    let mut response = Response::new(Body::from(body));
    *response.status_mut() = status;
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(XML_CONTENT_TYPE));
    if let Ok(value) = HeaderValue::from_str(&format!("Second-{}", crate::props::seconds_left(lock, now))) {
        headers.insert("timeout", value);
    }
    if new && let Ok(value) = HeaderValue::from_str(&format!("<{}>", lock.token)) {
        headers.insert("lock-token", value);
    }
    response
}

/// The answer of a `LOCK` of the resource of `target` with the request `headers` and `body`.
///
/// # Errors
/// 405 outside the file tree; 400 for a bad `Depth`, a bad body, an owner over 4 KiB or a refresh with no token; 409 for
/// a missing parent; 403 `need-privileges` for a user with no write privilege; 412 for a refresh of no lock of the user;
/// 423 `no-conflicting-lock`; 503 `dav_user_locks_full` and `dav_locks_full`; the refusals of the PUT of a new name.
pub async fn lock(target: &Target<'_>, headers: &HeaderMap, body: Body) -> Result<Response, DavError> {
    let Target { state, user, mapping, path, resource, .. } = *target;
    if !matches!(path, DavPath::Files { .. }) {
        return Err(refusal(405, "dav_not_lockable"));
    }
    let depth = depth_of(headers)?;
    let timeout = timeout_of(headers);
    // A file has no resource below it.
    let depth = if resource.is_collection() { depth } else { LockDepth::Zero };
    let named = written(path, resource);
    let here = filled(state, if depth == LockDepth::Infinity { named.deep() } else { named }).await?;
    let (exclusive, owner) = match xml_body(state, body).await? {
        None => return refresh(target, headers, &LockTarget { deep: false, below: Vec::new(), ..here }, timeout),
        Some(RequestBody::LockInfo { exclusive, owner }) => (exclusive, owner),
        Some(_) => return Err(refusal(400, "dav_xml_invalid")),
    };
    if owner.as_ref().is_some_and(|owner| owner.len() > MAX_OWNER_BYTES) {
        return Err(refusal(400, "dav_lock_owner_too_large"));
    }
    let request = LockRequest {
        target: here,
        user: user.id.as_str().to_string(),
        scope: if exclusive { LockScope::Exclusive } else { LockScope::Shared },
        depth,
        owner,
        timeout,
    };
    match resource {
        Resource::Missing { parent: Some(_) } => {
            // The check of a conflict comes before the new row, so a refused LOCK makes no row.
            state.locks.can_lock(state.clock.now_ms(), &request)?;
            // The PUT gets only the headers of its lock check: the `Content-Type` of the LOCK body is not the type of the
            // empty file.
            let mut put_headers = HeaderMap::new();
            for name in [header::HeaderName::from_static("if"), header::HOST] {
                if let Some(value) = headers.get(&name) {
                    put_headers.insert(name, value.clone());
                }
            }
            put_file(target, &put_headers, Body::empty()).await?;
            let made = resolve(state, user, mapping, path).await?;
            let request = LockRequest { target: filled(state, written(path, &made)).await?, depth: LockDepth::Zero, ..request };
            let lock = state.locks.lock(state.clock.now_ms(), request)?;
            Ok(answer(target, &lock, StatusCode::CREATED, true))
        }
        Resource::Missing { parent: None } => Err(refusal(409, "dav_parent_missing")),
        _ => {
            let privileges = privileges_of(state, user, resource).await?;
            if !(privileges.write_content || privileges.bind || privileges.unbind || privileges.write_properties) {
                return Err(need_privileges());
            }
            let lock = state.locks.lock(state.clock.now_ms(), request)?;
            Ok(answer(target, &lock, StatusCode::OK, true))
        }
    }
}

/// The refresh of a LOCK with no body: the first token of the `If` header that names a lock of the user on the resource.
fn refresh(target: &Target<'_>, headers: &HeaderMap, here: &LockTarget, timeout: Option<Duration>) -> Result<Response, DavError> {
    let header = if_header(headers)?.ok_or_else(|| refusal(400, "dav_lock_no_token"))?;
    let tokens = header.tokens();
    if tokens.is_empty() {
        return Err(refusal(400, "dav_lock_no_token"));
    }
    let (state, user) = (target.state, target.user.id.as_str());
    let refreshed = tokens.iter().find_map(|token| state.locks.refresh(state.clock.now_ms(), here, user, token, timeout).ok());
    let lock = refreshed.ok_or(DavError::Status { status: 412, precondition: None, code: "precondition_failed" })?;
    Ok(answer(target, &lock, StatusCode::OK, false))
}

/// The answer of an `UNLOCK` of the resource of `target`: 204.
///
/// # Errors
/// 400 `dav_lock_token_missing` for no `Lock-Token` or one that is not a coded URL; 409 `lock-token-matches-request-uri`;
/// 403 for a lock of another user; 503 and 500 for the reads of the folder chain.
pub async fn unlock(target: &Target<'_>, headers: &HeaderMap) -> Result<Response, DavError> {
    let token = headers
        .get("lock-token")
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .and_then(|value| value.strip_prefix('<'))
        .and_then(|value| value.strip_suffix('>'))
        .filter(|token| !token.is_empty())
        .ok_or_else(|| refusal(400, "dav_lock_token_missing"))?;
    let state = target.state;
    let here = filled(state, written(target.path, target.resource)).await?;
    state.locks.unlock(state.clock.now_ms(), &here, target.user.id.as_str(), token)?;
    let mut response = Response::new(Body::empty());
    *response.status_mut() = StatusCode::NO_CONTENT;
    Ok(response)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with(pairs: &[(&'static str, &str)]) -> HeaderMap {
        let mut headers = HeaderMap::new();
        for (name, value) in pairs {
            headers.insert(*name, HeaderValue::from_str(value).unwrap());
        }
        headers
    }

    /// RFC 4918 section 10.7: the first known value; `Infinite`, no value and no header get the maximum.
    #[test]
    fn the_timeout_header() {
        assert_eq!(timeout_of(&with(&[("timeout", "Second-30")])), Some(Duration::from_secs(30)));
        assert_eq!(timeout_of(&with(&[("timeout", "Extra-1, second-45")])), Some(Duration::from_secs(45)));
        assert_eq!(timeout_of(&with(&[("timeout", "Infinite, Second-30")])), None);
        assert_eq!(timeout_of(&with(&[("timeout", "Second-x")])), None);
        assert_eq!(timeout_of(&HeaderMap::new()), None);
    }

    #[test]
    fn the_depth_of_a_lock() {
        assert_eq!(depth_of(&HeaderMap::new()), Ok(LockDepth::Infinity));
        assert_eq!(depth_of(&with(&[("depth", "0")])), Ok(LockDepth::Zero));
        assert_eq!(depth_of(&with(&[("depth", "Infinity")])), Ok(LockDepth::Infinity));
        assert!(depth_of(&with(&[("depth", "1")])).is_err());
    }

    /// A tag is a path or a URL of the host of the request, below a root; another host or a path outside the tree is
    /// `None`.
    #[test]
    fn a_tag_is_a_path_of_the_tree() {
        let roots = vec!["/dav".to_string(), "/drive".to_string()];
        let host = with(&[("host", "h.test:8080")]);
        let want = Some("/files/u1/drive/a%20b".to_string());
        assert_eq!(tag_path("/dav/files/u1/drive/a%20b", &host, &roots), want);
        assert_eq!(tag_path("/drive/files/u1/drive/a b/", &host, &roots), want, "an alias, a slash at the end");
        assert_eq!(tag_path("http://H.test:8080/dav/files/u1/drive/a%20b?x", &host, &roots), want);
        assert_eq!(tag_path("http://other.test/dav/files/u1/drive/a", &host, &roots), None);
        assert_eq!(tag_path("/api/x", &host, &roots), None);
        assert_eq!(tag_path("urn:uuid:x", &host, &roots), None);
    }
}
