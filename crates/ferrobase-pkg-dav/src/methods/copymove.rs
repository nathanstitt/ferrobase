//! `COPY` and `MOVE` of a file or a folder row (RFC 4918 sections 9.8 and 9.9; spec 9.5, 13.2, 13.3 and ruling 18; the
//! coordinator correction of Task 9).
//!
//! The order of the checks: the source (a file or a folder row; else 403), `Depth` and `Overwrite` (400 for a bad value),
//! the `Destination` ([`destination`]), a target that is the source or lies below it (403), the place at the target (a
//! missing parent is 409, a shown name is 409, a row there with `Overwrite: F` is 412), the lock check of the write
//! (spec 13.4: 412 or 423; a MOVE drops the locks of its source), the rule of the write as the user (403
//! `need-privileges`), the `beforeWrite` hook of the target, and with `Overwrite: T` the checks of a DELETE of the row that is there ([`crate::methods::delete::removal`]). The removal
//! goes into the transaction of the write; a removed folder gets the durable walk of a DELETE.
//!
//! - COPY of a file: a new row with a `duplicate` of the stored file (one blob, two `_files` rows). COPY of a folder
//!   with `Depth: 0`: the folder row only. COPY of a folder: its tree, in steps ([`crate::copy`]); never refused for its
//!   size. Each new row is the copying user's, and the user's dead properties of each copied row go with it.
//! - MOVE: an update of `parent` and `name` with the row version. The row id, and so its dead properties, stay.
//!
//! A COPY reads the source as the user: a row that the user cannot read is not copied. A stale row is read and checked
//! again one time, then 409.

use axum::body::Body;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::Response;
use ferrobase_data::{Row, Value};
use ferrobase_packages::package_data::{DataError, DataOp};
use serde_json::json;

use crate::copy::{self, CopyRow, Ended, TreeCopy, create_hook, duplicate_of};
use crate::dead_props::DeadProps;
use crate::error::DavError;
use crate::files::{allowed, id_of, name_shown, need_privileges, new_row_id, props_key, refusal, user_data, version_of, write_refusal};
use crate::hooks::{HookEvent, KIND_FILES, call_hook};
use crate::locks::{LockTarget, lock_path};
use crate::mapping::FileEntry;
use crate::methods::delete::{Removal, record_walk, removal};
use crate::methods::lock::Written;
use crate::methods::{Target, lock};
use crate::path::{DavPath, has_root, is_valid_name, parse};
use crate::resolve::{Resource, blocking, resolve, text_of};
use crate::tree;

/// The two methods of this module.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Method {
    Copy,
    Move,
}

/// The answer of a `COPY` of the resource of `target` with the request `headers`.
///
/// # Errors
/// As the module says; 503 and 500 for the reads and the writes, 503 when the server stops in the middle of a tree COPY.
pub async fn copy(target: &Target<'_>, headers: &HeaderMap) -> Result<Response, DavError> {
    run(target, headers, Method::Copy).await
}

/// The answer of a `MOVE` of the resource of `target` with the request `headers`.
///
/// # Errors
/// As the module says; 503 and 500 for the reads and the writes.
pub async fn move_(target: &Target<'_>, headers: &HeaderMap) -> Result<Response, DavError> {
    run(target, headers, Method::Move).await
}

/// The place at the target: the folder of the new name (`None`: the root folder of the entry), the name, the row that
/// is there, and its ETag (a file with a stored file), for the entity tags of the `If` header.
struct Place {
    parent: Option<String>,
    name: String,
    existing: Option<(Row, bool)>,
    etag: Option<String>,
}

/// The parts of one COPY or MOVE after its parse.
struct Request<'a> {
    target: &'a Target<'a>,
    headers: &'a HeaderMap,
    method: Method,
    /// The path of the target.
    path: DavPath,
    overwrite: bool,
    /// False for a COPY of a folder with `Depth: 0`.
    deep: bool,
}

async fn run(target: &Target<'_>, headers: &HeaderMap, method: Method) -> Result<Response, DavError> {
    if let Resource::CalObject(..) | Resource::Card(..) = target.resource {
        let overwrite = overwrite(headers)?;
        let path = destination_path(headers, &target.mapping.roots())?;
        let moved = method == Method::Move;
        return crate::object::copymove::copy_or_move(target, headers, path, overwrite, moved).await;
    }
    let (entry, _, folder) = source_of(target.resource, method)?;
    let DavPath::Files { names: source_names, .. } = target.path else { return Err(not_this(method)) };
    let deep = depth(headers, method, folder)?;
    let overwrite = overwrite(headers)?;
    let path = destination(headers, &target.mapping.roots(), &entry, target.user.id.as_str())?;
    let DavPath::Files { names, .. } = &path else { return Err(cross_entry()) };
    if names == source_names {
        return Err(refusal(403, "dav_same_target"));
    }
    if folder && names.starts_with(source_names) {
        return Err(refusal(403, "dav_into_itself"));
    }
    let request = Request { target, headers, method, path, overwrite, deep };
    let mut source = target.resource.clone();
    for attempt in 0..2 {
        if attempt > 0 {
            source = resolve(target.state, target.user, target.mapping, target.path).await?;
        }
        if let Some(response) = request.attempt(&source).await? {
            return Ok(response);
        }
    }
    Err(refusal(409, "conflict"))
}

/// The entry, the row and the kind (`true`: a folder) of the source of `method`.
fn source_of(resource: &Resource, method: Method) -> Result<(FileEntry, Row, bool), DavError> {
    match resource {
        Resource::File(entry, row, _) => Ok((entry.clone(), row.clone(), false)),
        Resource::Folder(entry, row) => Ok((entry.clone(), row.clone(), true)),
        Resource::Missing { .. } => Err(crate::resolve::not_found()),
        _ => Err(not_this(method)),
    }
}

/// 403 for a source that is no row of a file entry (a home, the root folder of an entry).
fn not_this(method: Method) -> DavError {
    refusal(403, if method == Method::Copy { "dav_not_copyable" } else { "dav_not_movable" })
}

/// 502 `dav_cross_entry`: a target in another entry or outside the file tree (RFC 4918 section 9.8.5).
fn cross_entry() -> DavError {
    refusal(502, "dav_cross_entry")
}

/// 400 `dav_bad_destination`.
fn bad_destination() -> DavError {
    refusal(400, "dav_bad_destination")
}

/// True for the tree below a folder: `Depth: infinity` or no `Depth` (RFC 4918 sections 9.8.3 and 9.9.2). A COPY of a
/// folder may have `Depth: 0`; each other value is 400. The `Depth` of a file is not read.
fn depth(headers: &HeaderMap, method: Method, folder: bool) -> Result<bool, DavError> {
    if !folder {
        return Ok(true);
    }
    match headers.get("depth").map(|value| value.to_str().unwrap_or_default().trim().to_ascii_lowercase()).as_deref() {
        None | Some("infinity") => Ok(true),
        Some("0") if method == Method::Copy => Ok(false),
        _ => Err(refusal(400, "dav_bad_depth")),
    }
}

/// The `Overwrite` header: `T` (also with no header) or `F` (RFC 4918 section 10.6); each other value is 400.
fn overwrite(headers: &HeaderMap) -> Result<bool, DavError> {
    match headers.get("overwrite").map(|value| value.to_str().unwrap_or_default().trim()) {
        None | Some("T" | "t") => Ok(true),
        Some("F" | "f") => Ok(false),
        Some(_) => Err(refusal(400, "dav_bad_overwrite")),
    }
}

/// The parsed path of the `Destination` header (RFC 4918 section 10.3): an absolute URL of the host of the request, or
/// an absolute path. The path goes through the parser of the request paths ([`parse`]: split on `/`, then each segment
/// decoded; an empty segment, `.`, `..` or NUL is refused).
///
/// # Errors
/// 400 `dav_bad_destination` for no header, a value that is no URL or path, or a bad segment; 502 `dav_cross_host` for
/// another host; 502 `dav_cross_entry` for a path outside the file tree or in another entry; 403 `dav_bad_destination`
/// for a path in the tree of another user or the root folder of the entry.
pub(crate) fn destination(headers: &HeaderMap, roots: &[String], entry: &FileEntry, own: &str) -> Result<DavPath, DavError> {
    let parsed = destination_path(headers, roots)?;
    match &parsed {
        DavPath::Files { entry: name, .. } if *name != entry.name => Err(cross_entry()),
        DavPath::Files { user, names, .. } if user != own || names.is_empty() => Err(refusal(403, "dav_bad_destination")),
        DavPath::Files { .. } => Ok(parsed),
        _ => Err(cross_entry()),
    }
}

/// The parsed path of the `Destination` header, of any kind (the checks of [`destination`] before its file checks).
///
/// # Errors
/// 400 `dav_bad_destination` for no header, a value that is no URL or path, or a bad segment; 502 `dav_cross_host` for
/// another host; 502 `dav_cross_entry` for a path outside each root of `dav`.
pub(crate) fn destination_path(headers: &HeaderMap, roots: &[String]) -> Result<DavPath, DavError> {
    let Some(value) = headers.get("destination").and_then(|value| value.to_str().ok()).map(str::trim) else {
        return Err(bad_destination());
    };
    url_path(value, headers, roots)
}

/// The parsed path of an href of the request (the `Destination` header, a `DAV:href` of a body): an absolute URL of the
/// host of the request, or an absolute path, below a root of `dav`.
///
/// # Errors
/// 400 `dav_bad_destination` for a value that is no URL or path, or a bad segment; 502 `dav_cross_host` for another host;
/// 502 `dav_cross_entry` for a path outside each root of `dav`.
pub(crate) fn url_path(value: &str, headers: &HeaderMap, roots: &[String]) -> Result<DavPath, DavError> {
    let path = match value.strip_prefix('/') {
        Some(_) => value,
        None => {
            let (scheme, rest) = value.split_once("://").ok_or_else(bad_destination)?;
            if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
                return Err(bad_destination());
            }
            let (authority, path) = rest.find('/').map_or((rest, "/"), |slash| (&rest[..slash], &rest[slash..]));
            if authority.contains('@') {
                return Err(bad_destination());
            }
            let host = headers.get(header::HOST).and_then(|value| value.to_str().ok());
            if !host.is_some_and(|host| host.eq_ignore_ascii_case(authority)) {
                return Err(refusal(502, "dav_cross_host"));
            }
            path
        }
    };
    let path = path.split(['?', '#']).next().unwrap_or_default();
    if !has_root(path, roots) {
        return Err(cross_entry());
    }
    let Some((_, parsed)) = parse(path, roots) else { return Err(bad_destination()) };
    Ok(parsed)
}

impl Request<'_> {
    /// One try of the request with the source `source`: the answer, or `None` for a stale row.
    async fn attempt(&self, source: &Resource) -> Result<Option<Response>, DavError> {
        let (entry, row, folder) = source_of(source, self.method)?;
        let place = self.place().await?;
        let id = id_of(&row)?;
        if place.existing.as_ref().is_some_and(|(existing, _)| text_of(existing, "id") == Some(id.as_str())) {
            return Err(refusal(403, "dav_same_target"));
        }
        if place.existing.is_some() && !self.overwrite {
            return Err(DavError::Status { status: 412, precondition: None, code: "precondition_failed" });
        }
        if !is_valid_name(&place.name) {
            return Err(refusal(400, "dav_bad_name"));
        }
        let source_lock = self.check_locks(&entry, source, folder, &place).await?;
        self.check_rule(&entry, &row, folder, &place).await?;
        let hooked = self.hook(&entry, &row, folder, &place).await?;
        let replaced = place.existing.is_some();
        let removal = match &place.existing {
            Some((existing, existing_folder)) => Some(self.remove_first(&entry, existing, *existing_folder).await?),
            None => None,
        };
        let written = match self.method {
            Method::Move => self.write_move(&entry, &row, &place, hooked, removal.as_ref()).await?,
            Method::Copy if folder && self.deep => self.copy_tree(&entry, &row, &place, hooked, removal).await?,
            Method::Copy => self.copy_row(&entry, &row, folder, &place, hooked, removal.as_ref()).await?,
        };
        if !written {
            return Ok(None);
        }
        if let Some(source_lock) = source_lock {
            // A MOVE does not move a write lock with its resource, and drops each lock in the moved tree; a lock at the
            // target binds the moved row (RFC 4918 section 7.5; fix round 4, I6).
            let moved = LockTarget::at(&lock_path(&self.path)).with_row(&props_key(&entry, &id));
            self.target.state.locks.moved(&source_lock, Some(&moved));
        }
        let mut response = Response::new(Body::empty());
        *response.status_mut() = if replaced { StatusCode::NO_CONTENT } else { StatusCode::CREATED };
        Ok(Some(response))
    }

    /// The place of the target path, read as the user.
    async fn place(&self) -> Result<Place, DavError> {
        let Target { state, user, mapping, .. } = *self.target;
        let DavPath::Files { names, .. } = &self.path else { return Err(cross_entry()) };
        let name = names.last().cloned().ok_or_else(|| refusal(403, "dav_bad_destination"))?;
        let parent_of = |resource: &Resource| match resource {
            Resource::FileEntryRoot(_) => Ok(None),
            Resource::Folder(_, row) => id_of(row).map(Some),
            _ => Err(refusal(409, "dav_parent_missing")),
        };
        let resource = resolve(state, user, mapping, &self.path).await?;
        let etag = lock::etag_pair(self.target, self.headers, &self.path, &resource).await?.map(|(_, etag)| etag);
        match resource {
            Resource::Missing { parent: Some(parent) } => Ok(Place { parent: parent_of(&parent)?, name, existing: None, etag }),
            Resource::Missing { parent: None } => Err(refusal(409, "dav_parent_missing")),
            Resource::File(entry, row, _) | Resource::Folder(entry, row) => {
                if text_of(&row, &entry.name_field) != Some(name.as_str()) {
                    return Err(name_shown());
                }
                let folder = matches!(row.get(&entry.folder), Some(Value::Bool(true)));
                let parent = text_of(&row, &entry.parent).map(str::to_string);
                Ok(Place { parent, name, existing: Some((row, folder)), etag })
            }
            _ => Err(refusal(403, "dav_bad_destination")),
        }
    }

    /// The lock check of the write (spec 13.4): for a MOVE the source (with each resource below a folder) and the folder
    /// that loses it (an unbind); the target (with each resource below a folder that `Overwrite` removes) and the folder
    /// that gets it (a bind). A COPY does not write its source. The lock target of the source comes back for the drop of
    /// its locks after a MOVE ([`crate::locks::LockTable::moved`]).
    async fn check_locks(&self, entry: &FileEntry, source: &Resource, folder: bool, place: &Place) -> Result<Option<LockTarget>, DavError> {
        let mut writes = Vec::new();
        if self.method == Method::Move {
            let source_lock = lock::written(self.target.path, source);
            writes.push(if folder { source_lock.deep() } else { source_lock });
            writes.extend(lock::written_parent(self.target.path, source));
        }
        let existing = place.existing.as_ref().map(|(row, _)| id_of(row)).transpose()?;
        // The target is in the user's own tree (`destination`): a name in the root folder is below the user's root.
        let root_owner = Some(self.target.user.id.as_str().to_string());
        let at_target = Written::at(&self.path, entry, existing.as_deref(), place.parent.clone(), root_owner);
        let overwrites_folder = place.existing.as_ref().is_some_and(|(_, folder)| *folder);
        writes.push(if overwrites_folder { at_target.deep() } else { at_target });
        if let Some(parent) = lock::parent_path(&self.path) {
            writes.push(Written::folder(&parent, entry, place.parent.as_deref()));
        }
        let mut etags: Vec<(String, String)> =
            lock::etag_pair(self.target, self.headers, self.target.path, source).await?.into_iter().collect();
        // Fix round 1, M3: a tagged entity tag of the target is judged on the file that is there.
        etags.extend(place.etag.clone().map(|etag| (lock_path(&self.path), etag)));
        let checked = lock::check(self.target, self.headers, writes, &etags).await?;
        Ok(if self.method == Method::Move { checked.into_iter().next() } else { None })
    }

    /// The row of a COPY at `place` (no file yet, no staging mark): the user's own.
    fn new_row(&self, entry: &FileEntry, id: &str, folder: bool, place: &Place) -> Row {
        Row::from([
            ("id".to_string(), Value::Text(id.to_string())),
            (entry.name_field.clone(), Value::Text(place.name.clone())),
            (entry.parent.clone(), place.parent.clone().map_or(Value::Null, Value::Text)),
            (entry.folder.clone(), Value::Bool(folder)),
            (entry.owner.clone(), Value::Text(self.target.user.id.as_str().to_string())),
        ])
    }

    /// The set of a MOVE: the new name and the new folder.
    fn move_set(entry: &FileEntry, place: &Place) -> Row {
        Row::from([
            (entry.name_field.clone(), Value::Text(place.name.clone())),
            (entry.parent.clone(), place.parent.clone().map_or(Value::Null, Value::Text)),
        ])
    }

    /// 403 `need-privileges` when a rule refuses the write as the user: the new row of a COPY, or the update of a MOVE.
    /// For a reader of a share, a MOVE out of it is an update that the update rule refuses.
    async fn check_rule(&self, entry: &FileEntry, row: &Row, folder: bool, place: &Place) -> Result<(), DavError> {
        let Target { state, user, .. } = *self.target;
        let (data, items) = (user_data(state, user)?, entry.items.clone());
        let checked = match self.method {
            Method::Copy => {
                let new = self.new_row(entry, &new_row_id(state)?, folder, place);
                blocking(move || allowed(data.can_create(&items, &new))).await?
            }
            Method::Move => {
                let (id, set) = (id_of(row)?, Request::move_set(entry, place));
                blocking(move || allowed(data.can_update(&items, &id, &set))).await?
            }
        };
        if checked { Ok(()) } else { Err(need_privileges()) }
    }

    /// The `beforeWrite` hook of the target (spec 9.5): its `set`, or its refusal.
    async fn hook(&self, entry: &FileEntry, row: &Row, folder: bool, place: &Place) -> Result<Row, DavError> {
        let Target { state, user, mapping, .. } = *self.target;
        match self.method {
            Method::Copy => create_hook(state, mapping, entry, &user.user(), place.parent.as_deref(), &place.name, folder).await,
            Method::Move => {
                let input = json!({
                    "kind": KIND_FILES,
                    "entry": entry.name,
                    "user": user.id.as_str(),
                    "resource": id_of(row)?,
                    "create": false,
                    "index": {},
                    "set": { entry.name_field.clone(): place.name, entry.parent.clone(): place.parent, entry.folder.clone(): folder },
                });
                let answer = call_hook(state, mapping, &entry.package, HookEvent::BeforeWrite, input, &user.user()).await?;
                Ok(answer.set.into_iter().map(|(key, value)| (key, Value::from_json(value))).collect())
            }
        }
    }

    /// The removal of the row at the target (`Overwrite: T`), with the checks of a DELETE.
    async fn remove_first(&self, entry: &FileEntry, row: &Row, folder: bool) -> Result<Removal, DavError> {
        removal(self.target, entry, row, folder).await
    }

    /// The removal of a folder of a hard delete with no cascade: its walk deletes the tree now, before another row takes
    /// its name. Each write runs it as its last step before its transaction, after every check (fix round 1, M3). A folder
    /// that still holds a row then (one that the user may not delete) is 403 `need-privileges`. Each other removal is
    /// given back as it is.
    async fn walk_first(&self, entry: &FileEntry, removal: Option<&Removal>) -> Result<Option<Removal>, DavError> {
        let Some(removal) = removal.cloned() else { return Ok(None) };
        if !removal.walks_first() {
            return Ok(Some(removal));
        }
        record_walk(self.target, &removal).await?;
        if let Some(walk) = removal.walk.clone() {
            tree::run(self.target.state.cx.clone(), entry.clone(), walk).await;
        }
        if self.place().await?.existing.is_some() {
            return Err(need_privileges());
        }
        Ok(Some(Removal { ops: Vec::new(), walk: None, ..removal }))
    }

    /// 403 `dav_into_itself` when the folder `id` is the target folder or one of its folders above it: a MOVE there would
    /// cut a loop from the tree. The folders above are read by id with full authority (only their `parent` is read: a
    /// shared root has a parent that the user cannot read), at most `maxTreeItems` of them.
    async fn check_cycle(&self, entry: &FileEntry, id: &str, place: &Place) -> Result<(), DavError> {
        let Some(system) = self.target.state.cx.system() else { return Err(crate::auth::server_error()) };
        let (items, parent, start, id) = (entry.items.clone(), entry.parent.clone(), place.parent.clone(), id.to_string());
        let bound = self.target.state.settings.max_tree_items;
        let looped = blocking(move || {
            reaches(start, &id, bound, |folder| {
                let row = system.get(&items, folder).map_err(|error| crate::resolve::read_error(&error))?;
                Ok(row.as_ref().and_then(|row| text_of(row, &parent)).map(str::to_string))
            })
        })
        .await?;
        if looped { Err(refusal(403, "dav_into_itself")) } else { Ok(()) }
    }

    /// The write of a MOVE in one transaction as the user: the removal, then the update with the row version. `false`
    /// for a stale row.
    async fn write_move(
        &self,
        entry: &FileEntry,
        row: &Row,
        place: &Place,
        hooked: Row,
        removal: Option<&Removal>,
    ) -> Result<bool, DavError> {
        let Target { state, user, .. } = *self.target;
        let removal = self.walk_first(entry, removal).await?;
        let removal = removal.as_ref();
        // One folder MOVE at a time in this instance: the check of the folders above the target and the write go under one
        // gate, so two MOVEs cannot each pass the check and then make a loop together (fix round 1, M1).
        let gate = state.moves.enter().await;
        let id = id_of(row)?;
        if matches!(row.get(&entry.folder), Some(Value::Bool(true))) {
            self.check_cycle(entry, &id, place).await?;
        }
        let mut ops = removal.map_or_default(|removal| removal.ops.clone());
        let mut set = Request::move_set(entry, place);
        set.extend(hooked);
        ops.push(DataOp::Update { collection: entry.items.clone(), id, set, version: version_of(row) });
        let (data, also) = (user_data(state, user)?, removal.cloned());
        let written = gate
            .run(move || {
                Ok(data.batch_also(ops, move |tx| {
                    if let Some(removal) = &also {
                        removal.also_in(tx)?;
                    }
                    Ok(Ok::<(), ()>(()))
                }))
            })
            .await?;
        self.after_write(entry, written.map(drop), removal)
    }

    /// The write of a COPY of a file, or of a folder with `Depth: 0`, in one transaction as the user: the removal, the
    /// new row (with a duplicate of the stored file) and the user's dead properties of the source. `false` for a stale
    /// row.
    async fn copy_row(
        &self,
        entry: &FileEntry,
        row: &Row,
        folder: bool,
        place: &Place,
        hooked: Row,
        removal: Option<&Removal>,
    ) -> Result<bool, DavError> {
        let Target { state, user, .. } = *self.target;
        let id = new_row_id(state)?;
        let mut new = self.new_row(entry, &id, folder, place);
        if !folder && let Some(record) = duplicate_of(state, entry, row, &user.user()).await? {
            new.insert(entry.file.clone(), Value::Text(record.id));
        }
        new.extend(hooked);
        let removal = self.walk_first(entry, removal).await?;
        let removal = removal.as_ref();
        let mut ops = removal.map_or_default(|removal| removal.ops.clone());
        ops.push(DataOp::Insert { collection: entry.items.clone(), row: new });
        let (data, also, now) = (user_data(state, user)?, removal.cloned(), state.clock.now_ms());
        let (user_id, from, to) = (user.id.as_str().to_string(), props_key(entry, &id_of(row)?), props_key(entry, &id));
        let written = blocking(move || {
            Ok(data.batch_also(ops, move |tx| {
                if let Some(removal) = &also {
                    removal.also_in(tx)?;
                }
                DeadProps::copy_resource_in(tx, &user_id, &from, &to, now)?;
                Ok(Ok::<(), ()>(()))
            }))
        })
        .await?;
        self.after_write(entry, written.map(drop), removal)
    }

    /// The end of a write: the walk below a removed folder starts; a stale row gives `false`.
    fn after_write(&self, entry: &FileEntry, written: Result<(), DataError>, removal: Option<&Removal>) -> Result<bool, DavError> {
        match written {
            Ok(()) => {
                if let Some(walk) = removal.and_then(|removal| removal.walk.clone()) {
                    tree::spawn(self.target.state, entry.clone(), walk);
                }
                Ok(true)
            }
            Err(DataError::Stale) => Ok(false),
            Err(error) => Err(write_refusal(&error)),
        }
    }

    /// A COPY of a folder tree ([`crate::copy`]): the new folder (with the staging mark when the entry has `deletedAt`)
    /// and the removal in the first step, then the rows below in steps. The answer comes when all steps are done.
    async fn copy_tree(
        &self,
        entry: &FileEntry,
        row: &Row,
        place: &Place,
        hooked: Row,
        removal: Option<Removal>,
    ) -> Result<bool, DavError> {
        let Target { state, user, mapping, .. } = *self.target;
        let root = new_row_id(state)?;
        let mark = entry.deleted_at.as_ref().map(|_| copy::STAGING_MARK);
        if mark.is_none() {
            tracing::info!(event = "dav_copy_unstaged", entry = %entry.name, "the entry has no deletedAt: the rows of a COPY show as they land");
        }
        let mut root_row = self.new_row(entry, &root, true, place);
        if let (Some(column), Some(mark)) = (&entry.deleted_at, mark) {
            root_row.insert(column.clone(), Value::Int(mark));
        }
        root_row.extend(hooked);
        let record = CopyRow { id: new_row_id(state)?, user: user.id.as_str().to_string(), entry: entry.name.clone(), root, mark };
        let removal = self.walk_first(entry, removal.as_ref()).await?;
        let tree_copy = TreeCopy {
            state: state.clone(),
            mapping: mapping.clone(),
            user: user.user(),
            entry: entry.clone(),
            record,
            source: id_of(row)?,
            root_row,
            removal,
        };
        match copy::start(tree_copy)?.await {
            Ok(Ok(())) => Ok(true),
            Ok(Err(Ended::Stale)) => Ok(false),
            Ok(Err(Ended::Refused(error))) => Err(error),
            // The task ended with no answer: the server stops, and the next start ends the COPY.
            Err(_) => Err(DavError::Busy { retry_after: 1 }),
        }
    }
}

/// True when the folder `target` is `start` or a folder above it, by the parents that `parent_of` gives; also true when
/// the chain of folders above `start` is longer than `bound` (it holds a loop already). `start` is `None` for the root
/// folder of the entry.
///
/// # Errors
/// The error of `parent_of`.
fn reaches(
    start: Option<String>,
    target: &str,
    bound: usize,
    mut parent_of: impl FnMut(&str) -> Result<Option<String>, DavError>,
) -> Result<bool, DavError> {
    let mut folder = start;
    for _ in 0..=bound {
        let Some(current) = folder else { return Ok(false) };
        if current == target {
            return Ok(true);
        }
        folder = parent_of(&current)?;
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    /// Fix round 1, M1: the check of the folders above the target of a MOVE. A target below the moved folder (also one that
    /// another MOVE put there since the request read the paths) is a loop; a long chain past the bound is one too. The
    /// twins: a target beside it, and the root folder of the entry.
    #[test]
    fn a_move_into_its_own_tree_is_a_loop() {
        // a <- b <- c (c's parent is b, b's parent is a); x is a root.
        let parents = |id: &str| -> Result<Option<String>, DavError> {
            Ok(match id {
                "c" => Some("b".to_string()),
                "b" => Some("a".to_string()),
                _ => None,
            })
        };
        assert_eq!(reaches(Some("c".to_string()), "a", 100, parents), Ok(true), "a into c, which is below a");
        assert_eq!(reaches(Some("a".to_string()), "a", 100, parents), Ok(true), "a into itself");
        assert_eq!(reaches(Some("x".to_string()), "a", 100, parents), Ok(false));
        assert_eq!(reaches(Some("c".to_string()), "z", 100, parents), Ok(false));
        assert_eq!(reaches(None, "a", 100, parents), Ok(false));
        assert_eq!(reaches(Some("c".to_string()), "z", 1, parents), Ok(true), "a chain past the bound");
        let looped = |id: &str| -> Result<Option<String>, DavError> { Ok(Some(if id == "p" { "q" } else { "p" }.to_string())) };
        assert_eq!(reaches(Some("p".to_string()), "z", 100, looped), Ok(true), "a loop that does not hold the folder ends");
    }

    fn entry() -> FileEntry {
        FileEntry {
            name: "drive".to_string(),
            package: ferrobase_data::PackageName::parse("drive").unwrap(),
            items: "drive/items".to_string(),
            parent: "parent".to_string(),
            name_field: "name".to_string(),
            folder: "is_folder".to_string(),
            file: "file".to_string(),
            owner: "owner".to_string(),
            members: None,
            deleted_at: None,
            modified: None,
            file_max_bytes: None,
            parent_cascades: true,
        }
    }

    fn with(pairs: &[(&'static str, &str)]) -> HeaderMap {
        let mut headers = HeaderMap::new();
        for (name, value) in pairs {
            headers.insert(*name, HeaderValue::from_str(value).unwrap());
        }
        headers
    }

    fn code_of(error: &DavError) -> (u16, &'static str) {
        match error {
            DavError::Status { status, code, .. } => (*status, code),
            other => panic!("not a plain refusal: {other:?}"),
        }
    }

    /// RFC 4918 section 10.3: a path or a URL of the same host; the twins: another host, another entry, another user, a
    /// bad segment, a path outside the tree.
    #[test]
    fn a_destination_is_a_path_of_the_same_host_and_entry() {
        let roots = vec!["/dav".to_string(), "/drive".to_string()];
        let parse_of = |value: &str| destination(&with(&[("destination", value), ("host", "h.test:8080")]), &roots, &entry(), "u1");
        let ok = DavPath::Files { user: "u1".to_string(), entry: "drive".to_string(), names: vec!["a b".to_string()] };
        assert_eq!(parse_of("/dav/files/u1/drive/a%20b"), Ok(ok.clone()));
        assert_eq!(parse_of("http://H.test:8080/dav/files/u1/drive/a%20b?x=1"), Ok(ok.clone()));
        assert_eq!(parse_of("/dav/files/u1/drive/a%20b/"), Ok(ok));
        for (value, status, code) in [
            ("http://other.test/dav/files/u1/drive/a", 502, "dav_cross_host"),
            ("http://h.test/dav/files/u1/drive/a", 502, "dav_cross_host"),
            ("http://x@h.test:8080/dav/files/u1/drive/a", 400, "dav_bad_destination"),
            ("ftp://h.test:8080/dav/files/u1/drive/a", 400, "dav_bad_destination"),
            ("/dav/cal/u1/c/p/x.ics", 502, "dav_cross_entry"),
            ("/dav/files/u1/other/a", 502, "dav_cross_entry"),
            ("/api/a", 502, "dav_cross_entry"),
            ("/dav/files/u2/drive/a", 403, "dav_bad_destination"),
            ("/dav/files/u1/drive/", 403, "dav_bad_destination"),
            ("/dav/files/u1/drive/../a", 400, "dav_bad_destination"),
            ("/dav/files/u1/drive/%2E%2E/a", 400, "dav_bad_destination"),
            ("/dav/files/u1/drive//a", 400, "dav_bad_destination"),
            ("/dav/files/u1/drive/a%00", 400, "dav_bad_destination"),
            ("/dav/files/u1/drive/a%2Fb", 400, "dav_bad_destination"),
            ("files/u1/drive/a", 400, "dav_bad_destination"),
        ] {
            let error = parse_of(value).expect_err(value);
            assert_eq!(code_of(&error), (status, code), "{value}");
        }
        let error = destination(&HeaderMap::new(), &roots, &entry(), "u1").expect_err("no header");
        assert_eq!(code_of(&error), (400, "dav_bad_destination"));
        let no_host = destination(&with(&[("destination", "http://h.test:8080/dav/files/u1/drive/a")]), &roots, &entry(), "u1");
        assert_eq!(code_of(&no_host.expect_err("no host")), (502, "dav_cross_host"));
    }

    /// RFC 4918 sections 10.2 and 10.6: the `Depth` of a folder and `Overwrite`.
    #[test]
    fn depth_and_overwrite() {
        assert_eq!(overwrite(&HeaderMap::new()), Ok(true));
        assert_eq!(overwrite(&with(&[("overwrite", "F")])), Ok(false));
        assert_eq!(overwrite(&with(&[("overwrite", "T")])), Ok(true));
        assert!(overwrite(&with(&[("overwrite", "maybe")])).is_err());
        assert_eq!(depth(&HeaderMap::new(), Method::Copy, true), Ok(true));
        assert_eq!(depth(&with(&[("depth", "0")]), Method::Copy, true), Ok(false));
        assert_eq!(depth(&with(&[("depth", "Infinity")]), Method::Move, true), Ok(true));
        assert!(depth(&with(&[("depth", "0")]), Method::Move, true).is_err());
        assert!(depth(&with(&[("depth", "1")]), Method::Copy, true).is_err());
        assert_eq!(depth(&with(&[("depth", "1")]), Method::Copy, false), Ok(true), "the Depth of a file is not read");
    }
}
