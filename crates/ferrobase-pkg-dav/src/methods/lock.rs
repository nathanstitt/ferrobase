//! `LOCK` and `UNLOCK` of a file, a folder, the root folder of a file entry, a calendar, a calendar object or an
//! address book (spec 3, 13.2, 13.4; RFC 4918 sections 9.10 and 9.11; R-C10), and the lock check that each write method
//! calls before its hook ([`check`]). The LOCK of a card comes in dav-4 Task 3.
//!
//! A LOCK of a missing calendar object is 409 `dav_lock_no_object` and makes nothing: an empty object is not a valid
//! calendar text, so the lock-null resource of a file has no calendar twin.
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
use crate::if_header::{IfHeader, Test, parse_if};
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
///
/// The root folder of an entry has no row: its lock key is `<entry>:@<owner>` ([`root_key`], fix round 2, N2), the
/// owner of the root rows below it. A chain ends at a root row, whose owner gives the root key above it.
#[derive(Debug, Clone)]
pub(crate) struct Written {
    /// The lock target with no ancestors and no rows below yet.
    pub(crate) target: LockTarget,
    entry: Option<FileEntry>,
    from: Option<String>,
    skip: usize,
    /// The owner of the root folder above the resource when no folder row is above it: the owner of a root row, or the
    /// user of the path of a new name in the root folder. `None` for the root folder itself.
    root_owner: Option<String>,
    /// True when the check reads the chain also with no lock of depth infinity ([`Written::chained`]).
    always: bool,
}

/// The lock key of the root folder of `entry` of the user `owner`: `<entry>:@<owner>` (a row id never holds `@`).
fn root_key(entry: &FileEntry, owner: &str) -> String {
    format!("{}:@{owner}", entry.name)
}

/// The user of a file path; empty for another path.
fn path_user(path: &DavPath) -> &str {
    match path {
        DavPath::Files { user, .. } => user,
        _ => "",
    }
}

impl Written {
    /// The same resource with each resource below it (a DELETE or a MOVE of a folder, a folder that `Overwrite`
    /// removes, a LOCK of depth infinity).
    pub(crate) fn deep(self) -> Written {
        Written { target: self.target.deep(), ..self }
    }

    /// The same resource whose chain is always read: the target of a new lock (the lock keeps the chain).
    pub(crate) fn chained(self) -> Written {
        Written { always: true, ..self }
    }

    /// The resource at `path` in `entry` with the row id `row` (none for a new name), whose first folder above it is
    /// `above` (none for a root row), and `root_owner`, the owner of the root folder when no folder is above it.
    pub(crate) fn at(path: &DavPath, entry: &FileEntry, row: Option<&str>, above: Option<String>, root_owner: Option<String>) -> Written {
        let target = LockTarget::at(&lock_path(path));
        let target = match row {
            Some(id) => target.with_row(&props_key(entry, id)),
            None => target,
        };
        Written { target, entry: Some(entry.clone()), from: above, skip: 0, root_owner, always: false }
    }

    /// The folder `folder` (none: the root folder of the entry of the user of `path`) at `path` in `entry`: a write
    /// that binds or unbinds a member in it.
    pub(crate) fn folder(path: &DavPath, entry: &FileEntry, folder: Option<&str>) -> Written {
        let target = LockTarget::at(&lock_path(path));
        match folder {
            Some(id) => Written {
                target: target.with_row(&props_key(entry, id)),
                entry: Some(entry.clone()),
                from: Some(id.to_string()),
                skip: 1,
                root_owner: None,
                always: false,
            },
            None => Written {
                target: target.with_row(&root_key(entry, path_user(path))),
                entry: Some(entry.clone()),
                from: None,
                skip: 0,
                root_owner: None,
                always: false,
            },
        }
    }
}

/// The resource `resource` at `path`: its lock path and the row key of a folder or a file row (the root key for the
/// root folder of an entry).
pub(crate) fn written(path: &DavPath, resource: &Resource) -> Written {
    let none = || Written { target: LockTarget::at(&lock_path(path)), entry: None, from: None, skip: 0, root_owner: None, always: false };
    match resource {
        Resource::Folder(entry, row) | Resource::File(entry, row, _) => Written::at(
            path,
            entry,
            text_of(row, "id"),
            text_of(row, &entry.parent).map(str::to_string),
            text_of(row, &entry.owner).map(str::to_string),
        ),
        Resource::Missing { parent: Some(parent) } => match parent.as_ref() {
            Resource::Folder(entry, row) => Written::at(path, entry, None, text_of(row, "id").map(str::to_string), None),
            Resource::FileEntryRoot(entry) => Written::at(path, entry, None, None, Some(path_user(path).to_string())),
            Resource::Calendar(calendar) => Written { target: none().target.with_ancestors(vec![calendar.props_key()]), ..none() },
            Resource::Book(book) => Written { target: none().target.with_ancestors(vec![book.props_key()]), ..none() },
            _ => none(),
        },
        Resource::FileEntryRoot(entry) => Written::folder(path, entry, None),
        // A calendar and a calendar object have their row key, so that a lock of the row at any path covers it. An
        // object and a new name in a calendar have the calendar key as their ancestor: a lock of depth infinity on the
        // calendar at the path of another user covers them too.
        Resource::Calendar(calendar) => Written { target: none().target.with_row(&calendar.props_key()), ..none() },
        Resource::CalObject(calendar, row) => {
            let target = none().target.with_ancestors(vec![calendar.props_key()]);
            match text_of(row, "id") {
                Some(id) => Written { target: target.with_row(&format!("{}:{id}", calendar.entry.name)), ..none() },
                None => Written { target, ..none() },
            }
        }
        // An address book and a card have the keys of a calendar and a calendar object (R-C10).
        Resource::Book(book) => Written { target: none().target.with_row(&book.props_key()), ..none() },
        Resource::Card(book, row) => {
            let target = none().target.with_ancestors(vec![book.props_key()]);
            match text_of(row, "id") {
                Some(id) => Written { target: target.with_row(&format!("{}:{id}", book.entry.name)), ..none() },
                None => Written { target, ..none() },
            }
        }
        _ => none(),
    }
}

/// The calendar of a calendar object, or the address book of a card, at `path` (an object or a new name in it): a write
/// that binds or unbinds a member in it. `None` for another resource.
fn calendar_parent(path: &DavPath, resource: &Resource) -> Option<Written> {
    let key = match resource {
        Resource::CalObject(calendar, _) => calendar.props_key(),
        Resource::Card(book, _) => book.props_key(),
        Resource::Missing { parent: Some(parent) } => match parent.as_ref() {
            Resource::Calendar(calendar) => calendar.props_key(),
            Resource::Book(book) => book.props_key(),
            _ => return None,
        },
        _ => return None,
    };
    let path = match path {
        DavPath::CalObject { user, entry, parent, .. } => {
            DavPath::Calendar { user: user.clone(), entry: entry.clone(), parent: parent.clone() }
        }
        DavPath::Card { user, entry, parent, .. } => DavPath::Book { user: user.clone(), entry: entry.clone(), parent: parent.clone() },
        _ => return None,
    };
    let target = LockTarget::at(&lock_path(&path)).with_row(&key);
    Some(Written { target, entry: None, from: None, skip: 0, root_owner: None, always: false })
}

/// The folder of `resource` at `path` (a bind or an unbind changes it, RFC 4918 section 7.4): the path with no last
/// name, and the row of the folder. For a row, the folder is its `parent` (a row of another user for a shared root);
/// for a missing name, the folder that the resolve found. `None` for a path with no names.
pub(crate) fn written_parent(path: &DavPath, resource: &Resource) -> Option<Written> {
    if let Some(calendar) = calendar_parent(path, resource) {
        return Some(calendar);
    }
    let parent_path = parent_path(path)?;
    match resource {
        Resource::Folder(entry, row) | Resource::File(entry, row, _) => match text_of(row, &entry.parent) {
            Some(parent) => Some(Written::folder(&parent_path, entry, Some(parent))),
            // A root row: its folder is the root folder of its owner (the user of the path for a row of the user).
            None => {
                let owner = text_of(row, &entry.owner).unwrap_or(path_user(path));
                let target = LockTarget::at(&lock_path(&parent_path)).with_row(&root_key(entry, owner));
                Some(Written { target, entry: Some(entry.clone()), from: None, skip: 0, root_owner: None, always: false })
            }
        },
        Resource::Missing { parent: Some(parent) } => match parent.as_ref() {
            Resource::Folder(entry, row) => Some(Written::folder(&parent_path, entry, text_of(row, "id"))),
            Resource::FileEntryRoot(entry) => Some(Written::folder(&parent_path, entry, None)),
            _ => None,
        },
        _ => None,
    }
}

/// What one read of a folder row gives the chain: its `parent` and `owner` values.
#[derive(Debug, Clone, Default)]
struct Node {
    parent: Option<String>,
    owner: Option<String>,
}

/// The folder rows that one request reads for its lock checks (fix round 2, N1): one memo of id → (parent, owner) for
/// all the chains of the request, so each row is read at most one time, and at most `maxTreeItems` reads in all.
#[derive(Debug, Default)]
pub struct Walker {
    nodes: std::collections::HashMap<String, Node>,
    reads: usize,
}

/// 503 `dav_lock_walk_too_large`: the lock check of one request would read more than `maxTreeItems` folder rows.
fn walk_too_large() -> DavError {
    DavError::Status { status: 503, precondition: None, code: "dav_lock_walk_too_large" }
}

impl Walker {
    /// The count of the rows that this walker read.
    #[must_use]
    pub fn reads(&self) -> usize {
        self.reads
    }

    /// The ids of `start` and of each folder above it, the nearest first, and the owner of the top row (a row with no
    /// parent). A row comes from the memo, else from `read`; a missing row ends the chain, and so does a loop. The reads
    /// of all the chains of the walker count against `bound`: a longer walk is refused, not cut (a cut chain would miss a
    /// lock above it).
    ///
    /// # Errors
    /// 503 `dav_lock_walk_too_large` past `bound` reads; the error of `read`.
    fn chain_with(
        &mut self,
        scope: &str,
        start: &str,
        bound: usize,
        read: &mut dyn FnMut(&str) -> Result<Option<Node>, DavError>,
    ) -> Result<(Vec<String>, Option<String>), DavError> {
        let mut ids = vec![start.to_string()];
        loop {
            let current = ids.last().cloned().unwrap_or_default();
            let key = format!("{scope}\u{0}{current}");
            let node = match self.nodes.get(&key) {
                Some(node) => node.clone(),
                None => {
                    if self.reads >= bound {
                        return Err(walk_too_large());
                    }
                    self.reads += 1;
                    let node = read(&current)?.unwrap_or_default();
                    self.nodes.insert(key, node.clone());
                    node
                }
            };
            match node.parent {
                Some(next) if !ids.contains(&next) => ids.push(next),
                _ => return Ok((ids, node.owner)),
            }
        }
    }

    /// [`Walker::chain_with`] on the rows of `entry`, read by id with full authority (spec 8.2). Each row is read
    /// whole, and only its `parent` and `owner` values are kept, so a user learns nothing of the folders of another
    /// user above a share root. `start` `None` gives no ids.
    async fn chain(
        &mut self,
        state: &DavState,
        entry: &FileEntry,
        start: Option<String>,
    ) -> Result<(Vec<String>, Option<String>), DavError> {
        let Some(start) = start else { return Ok((Vec::new(), None)) };
        let Some(system) = state.cx.system() else { return Err(crate::auth::server_error()) };
        let (items, parent, owner, bound) = (entry.items.clone(), entry.parent.clone(), entry.owner.clone(), state.settings.max_tree_items);
        let mut walker = std::mem::take(self);
        let (result, walker) = blocking(move || {
            let mut read = |id: &str| -> Result<Option<Node>, DavError> {
                let row = system.get(&items, id).map_err(|error| read_error(&error))?;
                let value = |row: &ferrobase_data::Row, column: &str| text_of(row, column).map(str::to_string);
                Ok(row.map(|row| Node { parent: value(&row, &parent), owner: value(&row, &owner) }))
            };
            let result = walker.chain_with(&items, &start, bound, &mut read);
            Ok((result, walker))
        })
        .await?;
        *self = walker;
        result
    }

    /// The line of the test seams with the reads of one request (`info` in a binary with the test seams, else `debug`).
    pub(crate) fn report(&self, method: &'static str, target: &str) {
        #[cfg(feature = "test-support")]
        tracing::info!(event = "dav_lock_walk", method, target, reads = self.reads, "dav_lock_walk: the folder rows of the lock checks");
        #[cfg(not(feature = "test-support"))]
        tracing::debug!(event = "dav_lock_walk", method, target, reads = self.reads, "dav_lock_walk: the folder rows of the lock checks");
    }
}

/// The lock target of `written` with its ancestry read now through `walker` (fix round 1, I1; fix round 2, N1, N2):
/// the row keys of the folders above it and the root key of the owner of the top row, when a live lock of depth
/// infinity holds a row, or always for a [`Written::chained`] target. Only the target's own chain is read: a deep target
/// finds the locks below it in their stored chains (fix round 3, N4), so the locks of other users cost it no read.
///
/// # Errors
/// 503 `dav_lock_walk_too_large` past `maxTreeItems` reads of the request; 503 and 500 for the reads.
pub(crate) async fn filled(state: &DavState, written: Written, walker: &mut Walker) -> Result<LockTarget, DavError> {
    let Written { mut target, entry, from, skip, root_owner, always } = written;
    let Some(entry) = entry else { return Ok(target) };
    if always || state.locks.row_locks(state.clock.now_ms()).iter().any(|lock| lock.depth == LockDepth::Infinity) {
        let (ids, top_owner) = walker.chain(state, &entry, from).await?;
        let owner = if ids.is_empty() { root_owner } else { top_owner };
        let mut ancestors: Vec<String> = ids.iter().skip(skip).map(|id| props_key(&entry, id)).collect();
        ancestors.extend(owner.map(|owner| root_key(&entry, &owner)));
        target.ancestors = ancestors;
    }
    Ok(target)
}

/// The path of the folder of a file path: the path with no last name. `None` for a path with no names.
pub(crate) fn parent_path(path: &DavPath) -> Option<DavPath> {
    let DavPath::Files { user, entry, names } = path else { return None };
    let (_, above) = names.split_last()?;
    Some(DavPath::Files { user: user.clone(), entry: entry.clone(), names: above.to_vec() })
}

/// The ETag of `resource` at `path`, for the entity tags of the `If` header: a file with a stored file and a calendar
/// object have one. The ETag of an object is the ETag of its GET (spec 16.4): of the text that it builds or merges when
/// the web app made or changed the row, read as the user of `target`.
///
/// The text of an object is made only when the `If` header of `headers` names an entity tag (fix round 1, I2): a write
/// with no such condition does not depend on the `read` hook.
///
/// # Errors
/// The errors of [`crate::object::get::object_text`] for a calendar object.
pub(crate) async fn etag_pair(
    target: &Target<'_>,
    headers: &HeaderMap,
    path: &DavPath,
    resource: &Resource,
) -> Result<Option<(String, String)>, DavError> {
    Ok(match resource {
        Resource::File(_, _, Some(record)) => Some((lock_path(path), etag_of(record))),
        Resource::CalObject(calendar, row) if if_names_tag(headers) => {
            Some((lock_path(path), crate::object::get::calendar_text(target, calendar, row).await?.etag))
        }
        Resource::Card(book, row) if if_names_tag(headers) => {
            Some((lock_path(path), crate::object::get::book_text(target, book, row).await?.etag))
        }
        _ => None,
    })
}

/// True when the `If` header of `headers` holds an entity-tag condition (RFC 4918 section 10.4), as the parsed header
/// gives it: a `[` in a resource tag (an IPv6 host) is no condition. A header that does not parse gives true: the lock
/// check refuses it later with 400, and until then the safe answer is to make the ETag.
pub(crate) fn if_names_tag(headers: &HeaderMap) -> bool {
    match if_header(headers) {
        Ok(Some(parsed)) => {
            parsed.lists.iter().flat_map(|(_, conditions)| conditions).any(|condition| matches!(condition.test, Test::Etag(_)))
        }
        Ok(None) => false,
        Err(_) => true,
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
    // One memo for all the chains of the check: a row is read at most one time.
    let mut walker = Walker::default();
    let request = filled(target.state, written(target.path, target.resource), &mut walker).await?;
    let mut targets = Vec::with_capacity(writes.len());
    for write in writes {
        targets.push(filled(target.state, write, &mut walker).await?);
    }
    walker.report("write", &request.path);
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
/// 405 for a path that is not a file path, a calendar, an address book, a calendar object or a card; 400 for a bad
/// `Depth`, a bad body, an owner over 4 KiB or a refresh with no token; 409 for a missing parent and a missing calendar
/// object or card; 403 `need-privileges` for a user with no write privilege on the resource (an object: the update or
/// delete rule of its own row, as PUT and DELETE judge it); 412 for a refresh of no lock of the user;
/// 423 `no-conflicting-lock`; 503 `dav_user_locks_full` and `dav_locks_full`; the refusals of the PUT of a new name.
pub async fn lock(target: &Target<'_>, headers: &HeaderMap, body: Body) -> Result<Response, DavError> {
    let Target { state, user, mapping, path, resource, .. } = *target;
    match (path, resource) {
        (DavPath::Files { .. } | DavPath::Calendar { .. } | DavPath::Book { .. }, _) => {}
        // An empty object is not a valid calendar text: a LOCK of a new name makes no row and no lock (fix round 2).
        // A card the same (R-C10).
        (DavPath::CalObject { .. } | DavPath::Card { .. }, Resource::Missing { .. }) => return Err(refusal(409, "dav_lock_no_object")),
        (DavPath::CalObject { .. } | DavPath::Card { .. }, _) => {}
        _ => return Err(refusal(405, "dav_not_lockable")),
    }
    let depth = depth_of(headers)?;
    let timeout = timeout_of(headers);
    // A file has no resource below it.
    let depth = if resource.is_collection() { depth } else { LockDepth::Zero };
    // The folder chains are read after the body and the checks that need no read (fix round 2, N1).
    let mut walker = Walker::default();
    let (exclusive, owner) = match xml_body(state, body).await? {
        None => {
            let here = filled(state, written(path, resource), &mut walker).await?;
            walker.report("LOCK", &here.path);
            return refresh(target, headers, &here, timeout);
        }
        Some(RequestBody::LockInfo { exclusive, owner }) => (exclusive, owner),
        Some(_) => return Err(refusal(400, "dav_xml_invalid")),
    };
    if owner.as_ref().is_some_and(|owner| owner.len() > MAX_OWNER_BYTES) {
        return Err(refusal(400, "dav_lock_owner_too_large"));
    }
    match resource {
        Resource::Missing { parent: None } => return Err(refusal(409, "dav_parent_missing")),
        Resource::Missing { .. } => {}
        _ => {
            let privileges = privileges_of(state, user, resource).await?;
            if !(privileges.write_content || privileges.bind || privileges.unbind || privileges.write_properties) {
                return Err(need_privileges());
            }
        }
    }
    // The lock keeps the chain of its root (fix round 3, N4): past `maxTreeItems` reads this LOCK alone is 503.
    let named = written(path, resource).chained();
    let here = filled(state, if depth == LockDepth::Infinity { named.deep() } else { named }, &mut walker).await?;
    let request = LockRequest {
        target: here,
        user: user.id.as_str().to_string(),
        scope: if exclusive { LockScope::Exclusive } else { LockScope::Shared },
        depth,
        owner,
        timeout,
    };
    match resource {
        Resource::Missing { .. } => {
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
            let made = filled(state, written(path, &made).chained(), &mut walker).await?;
            walker.report("LOCK", &made.path);
            let lock = state.locks.lock(state.clock.now_ms(), LockRequest { target: made, depth: LockDepth::Zero, ..request })?;
            Ok(answer(target, &lock, StatusCode::CREATED, true))
        }
        _ => {
            walker.report("LOCK", &request.target.path);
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
    let mut walker = Walker::default();
    let here = filled(state, written(target.path, target.resource), &mut walker).await?;
    walker.report("UNLOCK", &here.path);
    state.locks.unlock(state.clock.now_ms(), &here, target.user.id.as_str(), token)?;
    let mut response = Response::new(Body::empty());
    *response.status_mut() = StatusCode::NO_CONTENT;
    Ok(response)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A tree of folders `f0` (a root row of `ann`) ← `f1` ← … ← `f{depth-1}`, read through a counter of reads by id.
    fn tree(depth: usize) -> impl FnMut(&str) -> Result<Option<Node>, DavError> {
        move |id: &str| {
            let index: usize = id.strip_prefix('f').and_then(|rest| rest.parse().ok()).unwrap_or(usize::MAX);
            if index >= depth {
                return Ok(None);
            }
            let parent = index.checked_sub(1).map(|above| format!("f{above}"));
            Ok(Some(Node { parent, owner: Some("ann".to_string()) }))
        }
    }

    /// Fix round 2, N1: the chains of one request share one memo. With 50 locks on the 50 deepest folders of a chain of
    /// 100, the walk of each lock's chain (as for a deep target) reads each row at most one time: 100 reads in all, not
    /// about 3,800.
    #[test]
    fn the_chains_of_a_request_read_each_row_once() {
        let mut walker = Walker::default();
        let mut reads: std::collections::BTreeMap<String, usize> = std::collections::BTreeMap::new();
        let mut inner = tree(100);
        let mut read = |id: &str| {
            *reads.entry(id.to_string()).or_default() += 1;
            inner(id)
        };
        for lock in 50..100 {
            let (ids, owner) = walker.chain_with("drive/items", &format!("f{lock}"), 10_000, &mut read).unwrap();
            assert_eq!(ids.len(), lock + 1, "the chain of f{lock}");
            assert_eq!(owner.as_deref(), Some("ann"), "the owner of the top row");
        }
        assert_eq!(walker.reads(), 100);
        assert!(reads.values().all(|count| *count == 1), "each id is read one time: {reads:?}");
    }

    /// Fix round 2, N1: past `maxTreeItems` reads in one request the answer is 503 `dav_lock_walk_too_large`.
    #[test]
    fn a_walk_has_a_bound() {
        let mut walker = Walker::default();
        let mut read = tree(100);
        let refused = walker.chain_with("drive/items", "f99", 40, &mut read).unwrap_err();
        assert_eq!(refused, DavError::Status { status: 503, precondition: None, code: "dav_lock_walk_too_large" });
        let mut small = Walker::default();
        assert_eq!(small.chain_with("drive/items", "f9", 40, &mut read).map(|(ids, _)| ids.len()), Ok(10));
    }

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

    fn if_of(value: &'static str) -> HeaderMap {
        HeaderMap::from_iter([(axum::http::HeaderName::from_static("if"), HeaderValue::from_static(value))])
    }

    /// Final review B, minor 8: only an entity-tag condition names a tag. A tagged list with an IPv6 host and a state
    /// token names none; the twins with an entity tag (tagged or not, with `Not` too) name one; no header names none.
    #[test]
    fn only_an_entity_tag_condition_names_a_tag() {
        assert!(!if_names_tag(&if_of("<http://[::1]/dav/cal/u/calendar/c/a.ics> (<urn:uuid:token>)")));
        assert!(if_names_tag(&if_of("<http://[::1]/dav/cal/u/calendar/c/a.ics> ([\"etag\"])")));
        assert!(if_names_tag(&if_of("(<urn:uuid:token> Not [\"etag\"])")));
        assert!(!if_names_tag(&if_of("(<urn:uuid:token>)")));
        assert!(!if_names_tag(&HeaderMap::new()));
    }
}
