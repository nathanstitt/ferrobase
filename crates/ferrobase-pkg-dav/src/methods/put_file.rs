//! `PUT` of a file (spec 9.5, 13.2, 13.3, 16.4, 20.1; plan ruling 15). The order of the checks: the name, the shown name
//! (409), `If-Match` and `If-None-Match` against the current ETag (412), the lock check of the file and of the folder of
//! a new name (`If`: 412 or 423, spec 13.4), the rule of the write as the user (403), the
//! `beforeWrite` hook, then the body streamed to the files service with the limit of the file field, then the row write
//! as the user with the row version read at the start. A stale row is 412 with `If-Match`; else it is read and checked
//! again one time, with the hook, then 409.
//!
//! The body is never held whole in memory (B4): it goes in chunks through a channel of one place to
//! `PackageFiles::put`, which writes each chunk to a temp file before it takes the next.

use std::collections::VecDeque;

use axum::body::Body;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::Response;
use bytes::Bytes;
use ferrobase_data::files::{FileRecord, PutError};
use ferrobase_data::{Row, Value};
use ferrobase_packages::package_data::DataError;
use futures_util::StreamExt as _;
use serde_json::json;

use crate::auth::server_error;
use crate::error::{DavError, Precondition};
use crate::files::{allowed, etag_of, id_of, name_shown, need_privileges, new_row_id, refusal, user_data, version_of, write_refusal};
use crate::hooks::{HookEvent, KIND_FILES, call_hook};
use crate::mapping::FileEntry;
use crate::methods::Target;
use crate::methods::lock::{self, etag_pair, written, written_parent};
use crate::path::{DavPath, is_valid_name};
use crate::resolve::{Resource, blocking, read_error, text_of};

/// The places of the channel between the body and the files service: one chunk waits while the service writes the one
/// before it.
const CHANNEL_PLACES: usize = 1;

/// The row that a PUT writes: a new row in a folder, or the file row that exists.
enum Place {
    /// A new row in the folder `parent` (`None`: the root folder of the entry).
    New { parent: Option<String> },
    /// The row that exists, as the resolve read it.
    Existing { row: Row },
}

/// The answer of a `PUT` of a file at the path of `target` with the request `headers` and `body`.
///
/// # Errors
/// 400 for a bad name; 405 for a collection; 409 for a missing parent, a shown name or a second stale row; 412 for a
/// failed condition; 403 `need-privileges` for a refusal of a rule; the status of a refusing hook; 500 for a failed hook;
/// 413 over the limit of the file field or of the files service; 507 for a full store.
pub async fn put_file(target: &Target<'_>, headers: &HeaderMap, body: Body) -> Result<Response, DavError> {
    let Target { path, resource, .. } = *target;
    let DavPath::Files { names, .. } = path else { return Err(refusal(405, "dav_put_not_a_file")) };
    let Some(name) = names.last().cloned() else { return Err(refusal(405, "dav_put_collection")) };
    let (entry, place, record) = match resource {
        Resource::File(entry, row, record) => (entry, Place::Existing { row: row.clone() }, record.as_deref().cloned()),
        Resource::Missing { parent: Some(parent) } => match parent.as_ref() {
            Resource::FileEntryRoot(entry) => (entry, Place::New { parent: None }, None),
            Resource::Folder(entry, row) => (entry, Place::New { parent: Some(id_of(row)?) }, None),
            _ => return Err(refusal(409, "dav_parent_missing")),
        },
        Resource::Missing { parent: None } => return Err(refusal(409, "dav_parent_missing")),
        _ => return Err(refusal(405, "dav_put_collection")),
    };
    if !is_valid_name(&name) {
        return Err(refusal(400, "dav_bad_name"));
    }
    if let Place::Existing { row } = &place
        && text_of(row, &entry.name_field) != Some(name.as_str())
    {
        return Err(name_shown());
    }
    let exists = matches!(place, Place::Existing { .. });
    check_conditions(headers, exists, record.as_ref())?;
    // The lock check (spec 13.4): the file, and for a new name the folder that gets a member.
    let mut writes = vec![written(path, resource)];
    if !exists {
        writes.extend(written_parent(path, resource));
    }
    lock::check(target, headers, writes, &etag_pair(target, headers, path, resource).await?.into_iter().collect::<Vec<_>>()).await?;
    let put = Put { target, entry, name, headers };
    put.check_rule(&place).await?;
    let hooked = put.hook(&place).await?;
    let stored = put.store(headers, body).await?;
    let etag = etag_of(&stored);
    put.write(place, hooked, &stored).await?;
    let mut response = Response::new(Body::empty());
    *response.status_mut() = if exists { StatusCode::NO_CONTENT } else { StatusCode::CREATED };
    if let Ok(value) = HeaderValue::from_str(&etag) {
        response.headers_mut().insert(header::ETAG, value);
    }
    Ok(response)
}

/// The ETags of a header value: `*`, or a list of entity tags (RFC 9110 section 13.1.1). A weak tag never matches: the
/// comparison of `If-Match` is strong.
fn tags(value: &str) -> Vec<&str> {
    value.split(',').map(str::trim).filter(|tag| !tag.is_empty()).collect()
}

/// 412 when `If-Match` or `If-None-Match` fails against the current state: `exists` and the ETag of the stored file.
fn check_conditions(headers: &HeaderMap, exists: bool, record: Option<&FileRecord>) -> Result<(), DavError> {
    let current = record.map(etag_of);
    let text = |name| headers.get(name).map(|value: &HeaderValue| value.to_str().unwrap_or_default());
    let failed = DavError::Status { status: 412, precondition: None, code: "precondition_failed" };
    if let Some(value) = text(header::IF_MATCH) {
        let list = tags(value);
        let passes = if list == ["*"] { exists } else { current.as_deref().is_some_and(|current| list.contains(&current)) };
        if !passes {
            return Err(failed);
        }
    }
    if let Some(value) = text(header::IF_NONE_MATCH) {
        let list = tags(value);
        let fails = if list == ["*"] { exists } else { current.as_deref().is_some_and(|current| list.contains(&current)) };
        if fails {
            return Err(failed);
        }
    }
    Ok(())
}

/// The parts of one PUT.
struct Put<'a> {
    target: &'a Target<'a>,
    entry: &'a FileEntry,
    name: String,
    /// The headers of the request: the conditions are judged again on a stale row.
    headers: &'a HeaderMap,
}

impl Put<'_> {
    /// The row of a new file, with no file yet.
    fn new_row(&self, id: &str, parent: Option<&str>) -> Row {
        let entry = self.entry;
        let parent = parent.map_or(Value::Null, |parent| Value::Text(parent.to_string()));
        Row::from([
            ("id".to_string(), Value::Text(id.to_string())),
            (entry.name_field.clone(), Value::Text(self.name.clone())),
            (entry.parent.clone(), parent),
            (entry.folder.clone(), Value::Bool(false)),
            (entry.owner.clone(), Value::Text(self.target.user.id.as_str().to_string())),
        ])
    }

    /// 403 `need-privileges` when a rule refuses the write as the user, before the body is read: a refused PUT stores no
    /// blob.
    async fn check_rule(&self, place: &Place) -> Result<(), DavError> {
        let Target { state, user, .. } = *self.target;
        let data = user_data(state, user)?;
        let items = self.entry.items.clone();
        let checked = match place {
            Place::New { parent } => {
                let row = self.new_row(&new_row_id(state)?, parent.as_deref());
                blocking(move || allowed(data.can_create(&items, &row))).await?
            }
            Place::Existing { row } => {
                let (id, set) = (id_of(row)?, Row::from([(self.entry.name_field.clone(), Value::Text(self.name.clone()))]));
                blocking(move || allowed(data.can_update(&items, &id, &set))).await?
            }
        };
        if checked { Ok(()) } else { Err(need_privileges()) }
    }

    /// The `beforeWrite` hook of the entry's package (spec 9.5): its `set`, or its refusal.
    async fn hook(&self, place: &Place) -> Result<Row, DavError> {
        let Target { state, user, mapping, .. } = *self.target;
        let entry = self.entry;
        let (resource, create, parent) = match place {
            Place::New { parent } => (parent.clone(), true, parent.clone()),
            Place::Existing { row } => (Some(id_of(row)?), false, text_of(row, &entry.parent).map(str::to_string)),
        };
        let input = json!({
            "kind": KIND_FILES,
            "entry": entry.name,
            "user": user.id.as_str(),
            "resource": resource,
            "create": create,
            "index": {},
            "set": { entry.name_field.clone(): self.name, entry.parent.clone(): parent, entry.folder.clone(): false },
        });
        let answer = call_hook(state, mapping, &entry.package, HookEvent::BeforeWrite, input, &user.user()).await?;
        Ok(answer.set.into_iter().map(|(key, value)| (key, Value::from_json(value))).collect())
    }

    /// Streams `body` to the files service with the limit of the file field (fact M14) and the claimed type of
    /// `Content-Type`. With no `Content-Type` the files service sniffs the bytes, else stores `application/octet-stream`.
    async fn store(&self, headers: &HeaderMap, body: Body) -> Result<FileRecord, DavError> {
        let Target { state, user, .. } = *self.target;
        let Some(files) = state.cx.files() else {
            tracing::error!(event = "dav_no_data", "the binary gave the package no files service");
            return Err(server_error());
        };
        let claimed = headers.get(header::CONTENT_TYPE).and_then(|value| value.to_str().ok()).map(str::to_string);
        let (sender, chunks) = tokio::sync::mpsc::channel(CHANNEL_PLACES);
        let owner = user.id.clone();
        let (stored, streamed) =
            tokio::join!(files.put(Some(&owner), &self.name, claimed.as_deref(), chunks, self.entry.file_max_bytes), pump(body, sender));
        // The test of B4 reads this line: a binary with the test seams has it at `info`, a product binary at `debug`.
        #[cfg(feature = "test-support")]
        tracing::info!(
            event = "dav_put_streamed",
            bytes = streamed.bytes,
            peak_bytes = streamed.peak,
            "dav_put_streamed: a PUT body went in chunks"
        );
        #[cfg(not(feature = "test-support"))]
        tracing::debug!(
            event = "dav_put_streamed",
            bytes = streamed.bytes,
            peak_bytes = streamed.peak,
            "dav_put_streamed: a PUT body went in chunks"
        );
        stored.map_err(|error| match error {
            PutError::TooLarge { .. } => refusal(413, "too_large"),
            PutError::NoSpace => {
                DavError::Status { status: 507, precondition: Some(Precondition::dav("insufficient-storage")), code: "no_space" }
            }
            PutError::Cut => refusal(400, "body_cut"),
            PutError::Invalid(_) => refusal(400, "dav_bad_name"),
            PutError::ReadOnly => DavError::ReadOnly,
            PutError::Storage(_) => {
                tracing::error!(event = "dav_put_failed", "the files service could not store the body of a PUT");
                server_error()
            }
        })
    }

    /// The row write as the user: a new row, or the update of the file of the row with the version that the resolve read.
    /// A stale row with `If-Match` is 412; with none, the row is read and checked again one time, with the hook.
    async fn write(&self, place: Place, hooked: Row, stored: &FileRecord) -> Result<(), DavError> {
        let Target { state, user, .. } = *self.target;
        let entry = self.entry;
        let file = Value::Text(stored.id.clone());
        match place {
            Place::New { parent } => {
                let mut row = self.new_row(&new_row_id(state)?, parent.as_deref());
                row.insert(entry.file.clone(), file);
                row.extend(hooked);
                let data = user_data(state, user)?;
                let items = entry.items.clone();
                blocking(move || data.insert(&items, row).map(drop).map_err(|error| write_refusal(&error))).await
            }
            Place::Existing { row } => {
                let mut current = row;
                let mut hooked = hooked;
                for attempt in 0..2 {
                    if attempt > 0 {
                        let Some(again) = self.reread(&current).await? else { return Err(refusal(409, "conflict")) };
                        current = again;
                        // The conditions are judged again on the row as it is now (Task 8 fix round 1, M6).
                        check_conditions(self.headers, true, self.record_of(&current).await?.as_ref())?;
                        let place = Place::Existing { row: current.clone() };
                        self.check_rule(&place).await?;
                        hooked = self.hook(&place).await?;
                    }
                    let mut set = Row::from([(entry.file.clone(), file.clone())]);
                    set.extend(hooked.clone());
                    let (data, items, id, version) = (user_data(state, user)?, entry.items.clone(), id_of(&current)?, version_of(&current));
                    match blocking(move || Ok(data.update(&items, &id, set, version))).await? {
                        Ok(_) => return Ok(()),
                        Err(DataError::Stale) if self.headers.contains_key(header::IF_MATCH) => {
                            return Err(DavError::Status { status: 412, precondition: None, code: "precondition_failed" });
                        }
                        Err(DataError::Stale) => {}
                        Err(error) => return Err(write_refusal(&error)),
                    }
                }
                Err(refusal(409, "conflict"))
            }
        }
    }

    /// The stored file of `row`; `None` for a row with no file.
    async fn record_of(&self, row: &Row) -> Result<Option<FileRecord>, DavError> {
        let Some(id) = text_of(row, &self.entry.file).map(str::to_string) else { return Ok(None) };
        let Some(files) = self.target.state.cx.files() else {
            tracing::error!(event = "dav_no_data", "the binary gave the package no files service");
            return Err(server_error());
        };
        blocking(move || {
            files.get(&id).map_err(|_| {
                tracing::error!(event = "dav_read_failed", "the file record of a row cannot be read");
                server_error()
            })
        })
        .await
    }

    /// The row of `row` read again as the user; `None` for a row that is gone, hidden, soft-deleted or renamed.
    async fn reread(&self, row: &Row) -> Result<Option<Row>, DavError> {
        let Target { state, user, .. } = *self.target;
        let data = user_data(state, user)?;
        let (items, id, entry, name) = (self.entry.items.clone(), id_of(row)?, self.entry.clone(), self.name.clone());
        blocking(move || {
            let row = data.get(&items, &id).map_err(|error| read_error(&error))?;
            let live = |row: &Row| entry.deleted_at.as_ref().is_none_or(|column| matches!(row.get(column), None | Some(Value::Null)));
            Ok(row.filter(|row| live(row) && text_of(row, &entry.name_field) == Some(name.as_str())))
        })
        .await
    }
}

/// What [`pump`] counted: the bytes of the body, and the most bytes that the PUT held at one time.
struct Streamed {
    bytes: u64,
    peak: usize,
}

/// Sends the chunks of `body` to `sender`, one at a time. The next frame of the body is read only when the channel has a
/// free place, that is when the service took the chunk before: so the PUT holds at most the chunk that the service
/// writes and the chunk in the channel. A body that fails sends the error and stops; a receiver that is gone (the service
/// refused the body) stops the read.
async fn pump(body: Body, sender: tokio::sync::mpsc::Sender<Result<Bytes, std::io::Error>>) -> Streamed {
    let mut stream = body.into_data_stream();
    let mut streamed = Streamed { bytes: 0, peak: 0 };
    // The lengths of the chunks that can be alive: the one that the service writes and the one in the channel.
    let mut alive: VecDeque<usize> = VecDeque::with_capacity(CHANNEL_PLACES + 1);
    loop {
        let Ok(place) = sender.reserve().await else { break };
        // The place is free: the chunk before is with the service (or done), and no chunk waits in the channel.
        while alive.len() > 1 {
            alive.pop_front();
        }
        let Some(frame) = stream.next().await else { break };
        match frame {
            Ok(chunk) => {
                let len = chunk.len();
                streamed.bytes = streamed.bytes.saturating_add(u64::try_from(len).unwrap_or(u64::MAX));
                alive.push_back(len);
                streamed.peak = streamed.peak.max(alive.iter().sum());
                place.send(Ok(chunk));
            }
            Err(error) => {
                place.send(Err(std::io::Error::other(error)));
                break;
            }
        }
    }
    streamed
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(hash: &str) -> FileRecord {
        FileRecord {
            id: "01JABCDEFGHJKMNPQRSTVWXYZ9".to_string(),
            hash: hash.to_string(),
            size: 1,
            file_type: "text/plain".to_string(),
            name: "a.txt".to_string(),
            owner: None,
            public: false,
            created_at: 0,
            attached_at: None,
            place: None,
        }
    }

    fn with(name: header::HeaderName, value: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(name, value.parse().unwrap());
        headers
    }

    /// RFC 9110 section 13.1: `If-Match` passes on the current tag or `*` with a resource; `If-None-Match: *` fails on a
    /// resource; each twin passes.
    #[test]
    fn the_conditions_follow_the_current_tag() {
        let current = record("abc");
        let fails = |headers: &HeaderMap, exists: bool, record: Option<&FileRecord>| check_conditions(headers, exists, record).is_err();
        assert!(!fails(&HeaderMap::new(), true, Some(&current)));
        assert!(!fails(&with(header::IF_MATCH, "\"abc\""), true, Some(&current)));
        assert!(!fails(&with(header::IF_MATCH, "\"x\", \"abc\""), true, Some(&current)));
        assert!(fails(&with(header::IF_MATCH, "\"x\""), true, Some(&current)));
        assert!(fails(&with(header::IF_MATCH, "W/\"abc\""), true, Some(&current)), "a weak tag never matches");
        assert!(!fails(&with(header::IF_MATCH, "*"), true, Some(&current)));
        assert!(fails(&with(header::IF_MATCH, "*"), false, None));
        assert!(fails(&with(header::IF_NONE_MATCH, "*"), true, Some(&current)));
        assert!(!fails(&with(header::IF_NONE_MATCH, "*"), false, None));
        assert!(fails(&with(header::IF_NONE_MATCH, "\"abc\""), true, Some(&current)));
        assert!(!fails(&with(header::IF_NONE_MATCH, "\"x\""), true, Some(&current)));
    }
}
