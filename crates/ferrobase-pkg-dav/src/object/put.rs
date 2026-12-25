//! `PUT` of a calendar object or a card (spec 14.4, 15, 16.1, 16.4; rulings 9, 13, P4, P8, P9; dav-4 ruling 11). The
//! preconditions are in the namespace of the entry: CalDAV for a calendar, CardDAV for an address book. The order of
//! the steps of spec 16.1:
//!
//! 1. The type (415 `supported-calendar-data` or `supported-address-data`) and the body, read with a limit of
//!    `maxObjectBytes` + 1 and never whole (413 `max-resource-size`, S14).
//! 2. The check of the codec: the structure check, the parse, the preconditions of spec 14.4 or 15 and the index.
//! 3. The place: the parent of the path (404 when it is missing or not readable) and the live row at the name.
//! 4. `If-Match` and `If-None-Match` against the ETag of the row (412).
//! 5. The UID in the parent, read as the user (409 `no-uid-conflict` with the href of the other row; ruling 9).
//! 6. The mark of the index values (ruling 6).
//!
//! Then the lock check (`If`: 412 or 423), the rule of the write as the user (403 `need-privileges`; a refused write
//! runs no hook), for a group card the member check (each member names a live card of the same book that the user reads:
//! 403 `need-privileges` `dav_group_member_invalid`; dav-4 ruling 11), and the `beforeWrite` hook (step 7). Step 8
//! writes the raw text, the mark, the href, each mapped index column and the `set` of the hook as the user, with the row version that the place read: a new row, or the update of
//! the row. A soft-deleted row that the user reads and that holds the name loses its href in the same batch (P4). Under
//! the gate `objects` of the state, the UID check runs again just before the write, so two writes of one UID at two
//! hrefs cannot both pass (S22). A stale row is 412 with `If-Match`; else the steps from 3 run one more time (the place,
//! the conditions, the UID check, the locks, the rule and the hook again), then 409 (S21). A unique conflict with a row
//! that the user cannot read is 409 with no href and no other detail (S5).
//!
//! A COPY of an object to a calendar ([`super::copymove`]) uses the same steps from 3 on, with the text of the source
//! and the `Overwrite` header in place of the conditions.

use axum::body::Body;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::Response;
use bytes::Bytes;
use ferrobase_data::{Row, Value};
use ferrobase_packages::package_data::{DataError, DataOp, PackageData};
use serde_json::{Map, Value as Json, json};

use super::delete::{ObjectRemoval, removal};
use super::etag::etag_of;
use super::mark::mark_of;
use super::{CodecCtx, IndexValues, ObjectEntry, Parsed, PutOutcome, deleted_holders, rows_of_uid};
use crate::caldav::home::CalendarRef;
use crate::carddav::home::{BookRef, group_member_invalid, members_readable};
use crate::carddav::index::checked_members;
use crate::dead_props::DeadProps;
use crate::error::{DavError, Precondition};
use crate::files::{allowed, id_of, need_privileges, new_row_id, refusal, user_data, version_of, write_refusal};
use crate::hooks::{HookEvent, call_hook};
use crate::methods::Target;
use crate::methods::lock::{self, Written};
use crate::path::{DavPath, Href};
use crate::resolve::{Resource, blocking, not_found, resolve, text_of};

/// The answer of a `PUT` of a calendar object or a card at the path of `target` with the request `headers` and `body`:
/// 201 or 204 with the `ETag` of the stored bytes (spec 16.1 step 9: `dav` stores the bytes that the client sent).
///
/// # Errors
/// 404 for a missing calendar or address book; 415, 413 and the refusals of [`put_object`].
pub async fn put(target: &Target<'_>, headers: &HeaderMap, body: Body) -> Result<Response, DavError> {
    let place = Place::of(target.path, target.resource)?;
    let entry = place.entry();
    if !has_type(headers, entry.codec.content_type()) {
        return Err(entry.unsupported_type());
    }
    let bytes = read_limited(body, target.state.settings.max_object_bytes, || entry.too_large()).await?;
    let (status, etag) = match put_object(target, &entry, headers, bytes).await? {
        PutOutcome::Created { etag } => (StatusCode::CREATED, etag),
        PutOutcome::Replaced { etag } => (StatusCode::NO_CONTENT, etag),
    };
    let mut response = Response::new(Body::empty());
    *response.status_mut() = status;
    if let Ok(value) = HeaderValue::from_str(&etag) {
        response.headers_mut().insert(header::ETAG, value);
    }
    Ok(response)
}

/// True when the media type of `Content-Type` is `want` (parameters such as `charset` are not read).
fn has_type(headers: &HeaderMap, want: &str) -> bool {
    let value = headers.get(header::CONTENT_TYPE).and_then(|value| value.to_str().ok()).unwrap_or_default();
    value.split(';').next().is_some_and(|media| media.trim().eq_ignore_ascii_case(want))
}

/// The body, read with a limit of `limit` bytes (S14): the read stops at the first chunk past the limit (413
/// `max-resource-size`: `too_large`), so a longer body is not read to its end. A body whose read fails (a broken
/// connection) is 400 `dav_body_broken` (final review B, minor 3).
async fn read_limited(body: Body, limit: u64, too_large: impl Fn() -> DavError) -> Result<Bytes, DavError> {
    use futures_util::StreamExt;
    let limit = usize::try_from(limit).unwrap_or(usize::MAX);
    let mut stream = body.into_data_stream();
    let mut bytes = bytes::BytesMut::new();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|_| DavError::Status { status: 400, precondition: None, code: "dav_body_broken" })?;
        if bytes.len().saturating_add(chunk.len()) > limit {
            return Err(too_large());
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes.freeze())
}

/// The mark `mark` of `values` and each mapped index column of `entry` with its value of `values` (spec 16.1 step 8).
pub(crate) fn index_columns(entry: &ObjectEntry, values: &IndexValues, mark: &str) -> Row {
    let mut row = Row::from([(entry.map.mark.clone(), Value::Text(mark.to_string()))]);
    for (key, column) in &entry.map.index {
        row.insert(column.clone(), Value::from_json(values.0.get(key).cloned().unwrap_or(Json::Null)));
    }
    row
}

/// The index values that the mapped columns of `row` hold now.
pub(crate) fn values_of(entry: &ObjectEntry, row: &Row) -> IndexValues {
    IndexValues(
        entry
            .map
            .index
            .iter()
            .map(|(key, column)| (*key, row.get(column).map_or(Json::Null, |value| serde_json::to_value(value).unwrap_or(Json::Null))))
            .collect(),
    )
}

/// The checked text of a write: the text, its index values, its UID, and the zone of the calendar that the index used.
#[derive(Debug, Clone)]
pub(crate) struct Checked {
    pub(crate) text: String,
    pub(crate) values: IndexValues,
    pub(crate) uid: String,
    /// The zone of the calendar that the index used.
    pub(crate) zone: Option<chrono_tz::Tz>,
    /// The mark of `values` (ruling 6).
    pub(crate) mark: String,
    /// The UIDs that the members of a group card name (ruling 11); empty for each other text.
    pub(crate) members: Vec<String>,
}

/// The check of the codec of `entry` on `text` for a parent with the zone `zone` (spec 16.1 step 2), in
/// `resolve::blocking`. The log lines of the check name `entry` and the row `row` (ruling 13). A card with more than
/// [`crate::carddav::home::MAX_MEMBERS`] members is refused here with the answer of a member that names no card (R-C5).
/// `column_group` is true when a COPY copies a row whose stored `kind` column is `group`: then the card is a group with
/// no kind line in the text too (fix round 2 of Task 3). A PUT gives false: its new text alone says what the card is.
///
/// # Errors
/// The precondition refusal of the text; 500 for a panic of the parse (S35: `resolve::blocking` maps it).
pub(crate) async fn check_text(
    target: &Target<'_>,
    entry: &ObjectEntry,
    zone: Option<chrono_tz::Tz>,
    text: String,
    row: &str,
    column_group: bool,
) -> Result<Checked, DavError> {
    let ctx = CodecCtx {
        calendar_tz: zone,
        max_series_instances: target.state.settings.max_series_instances,
        modified: None,
        components: entry.components.clone(),
        subject: (entry.name.clone(), row.to_string()),
    };
    let (codec, keys) = (entry.codec.clone(), entry.mapped_keys());
    blocking(move || {
        let (parsed, values, uid) = codec.check(&text, &ctx)?;
        // The mark reads the RRULE with `calcard` too (`normalize_rrule`), so it is made here (S35).
        let mark = mark_of(&values, &keys);
        let members = match &parsed {
            Parsed::VCard(card) => checked_members(card, column_group)?,
            Parsed::ICal(_) => Vec::new(),
        };
        Ok(Checked { text, values, uid, zone, mark, members })
    })
    .await
}

/// The parent of a place: a calendar or an address book.
#[derive(Debug, Clone)]
pub(crate) enum Holder {
    /// A calendar of calendar objects.
    Calendar(Box<CalendarRef>),
    /// An address book of cards.
    Book(Box<BookRef>),
}

/// The place of a write: the path of the object and its resource (the live row at the name, or a missing name in a
/// calendar or an address book).
#[derive(Debug, Clone)]
pub(crate) struct Place {
    pub(crate) path: DavPath,
    pub(crate) resource: Resource,
    holder: Holder,
}

impl Place {
    /// The place of `resource` at `path`: an object path with an object or a missing name in its parent.
    ///
    /// # Errors
    /// 404 when the path has no calendar or address book that the user reads.
    pub(crate) fn of(path: &DavPath, resource: &Resource) -> Result<Place, DavError> {
        let holder = match (path, resource) {
            (DavPath::CalObject { .. }, Resource::CalObject(calendar, _)) => Holder::Calendar(calendar.clone()),
            (DavPath::Card { .. }, Resource::Card(book, _)) => Holder::Book(book.clone()),
            (DavPath::CalObject { .. } | DavPath::Card { .. }, Resource::Missing { parent: Some(parent) }) => {
                match (path, parent.as_ref()) {
                    (DavPath::CalObject { .. }, Resource::Calendar(calendar)) => Holder::Calendar(calendar.clone()),
                    (DavPath::Card { .. }, Resource::Book(book)) => Holder::Book(book.clone()),
                    _ => return Err(not_found()),
                }
            }
            _ => return Err(not_found()),
        };
        Ok(Place { path: path.clone(), resource: resource.clone(), holder })
    }

    /// The object entry of the parent: the calendar entry or the address-book entry.
    pub(crate) fn entry(&self) -> ObjectEntry {
        match &self.holder {
            Holder::Calendar(calendar) => ObjectEntry::of_calendar(&calendar.entry),
            Holder::Book(book) => ObjectEntry::of_book(&book.entry),
        }
    }

    /// The id of the parent row.
    pub(crate) fn parent_id(&self) -> &str {
        match &self.holder {
            Holder::Calendar(calendar) => &calendar.parent_id,
            Holder::Book(book) => &book.parent_id,
        }
    }

    /// The zone of a calendar (the zone of a floating time); `None` for UTC and for an address book.
    pub(crate) fn zone(&self) -> Option<chrono_tz::Tz> {
        match &self.holder {
            Holder::Calendar(calendar) => calendar.zone(),
            Holder::Book(_) => None,
        }
    }

    /// The text of GET of the row `row` of the parent (spec 16.2, 16.3), as the user of `target` reads it.
    ///
    /// # Errors
    /// As [`super::get::object_text`].
    pub(crate) async fn text(&self, target: &Target<'_>, row: &Row) -> Result<super::get::ObjectText, DavError> {
        match &self.holder {
            Holder::Calendar(calendar) => super::get::calendar_text(target, calendar, row).await,
            Holder::Book(book) => super::get::book_text(target, book, row).await,
        }
    }

    /// The live row at the name; `None` for a new name.
    pub(crate) fn row(&self) -> Option<&Row> {
        match &self.resource {
            Resource::CalObject(_, row) | Resource::Card(_, row) => Some(row),
            _ => None,
        }
    }

    /// The name of the place and the segment of its parent in the path.
    pub(crate) fn name_and_segment(&self) -> (&str, &str) {
        match &self.path {
            DavPath::CalObject { parent, href, .. } | DavPath::Card { parent, href, .. } => (href, parent),
            _ => ("", ""),
        }
    }

    /// The path of the object `href` in the parent of the place, in the home of `user`.
    fn object_path(&self, user: &str, entry: &str, href: String) -> DavPath {
        let (user, entry, parent) = (user.to_string(), entry.to_string(), self.name_and_segment().1.to_string());
        match &self.holder {
            Holder::Calendar(_) => DavPath::CalObject { user, entry, parent, href },
            Holder::Book(_) => DavPath::Card { user, entry, parent, href },
        }
    }
}

/// 409 `no-uid-conflict` with the href of `row`, a row that the user reads in the parent of `place` (ruling 9), in the
/// namespace of the entry.
pub(crate) fn uid_conflict(target: &Target<'_>, entry: &ObjectEntry, place: &Place, row: &Row) -> DavError {
    let path = place.object_path(target.user.id.as_str(), &entry.name, entry.name_of(row));
    let base = if entry.is_card() { Precondition::carddav("no-uid-conflict") } else { Precondition::caldav("no-uid-conflict") };
    let precondition = Precondition { hrefs: vec![Href::of(target.root, &path)], ..base };
    DavError::Status { status: 409, precondition: Some(precondition), code: "dav_uid_conflict" }
}

/// The first live row of `uid` in the calendar `parent` that `data` reads and whose id is not in `own`.
pub(crate) fn other_of_uid(
    data: &PackageData,
    entry: &ObjectEntry,
    parent: &str,
    uid: &str,
    own: &[String],
) -> Result<Option<Row>, DavError> {
    Ok(rows_of_uid(data, entry, parent, uid)?.into_iter().find(|row| !text_of(row, "id").is_some_and(|id| own.iter().any(|own| own == id))))
}

/// The ETags of a header value: `*`, or a list of entity tags (RFC 9110 section 13.1.1). A weak tag never matches.
fn tags(value: &str) -> Vec<&str> {
    value.split(',').map(str::trim).filter(|tag| !tag.is_empty()).collect()
}

/// True when `If-Match` or `If-None-Match` of `headers` lists an entity tag (not only `*`): the check needs the ETag of
/// the row, not only whether it is there.
pub(crate) fn conditions_name_tag(headers: &HeaderMap) -> bool {
    [header::IF_MATCH, header::IF_NONE_MATCH]
        .iter()
        .any(|name| headers.get(name).and_then(|value| value.to_str().ok()).is_some_and(|value| tags(value) != ["*"]))
}

/// 412 when `If-Match` or `If-None-Match` of `headers` fails against `current`, the ETag of the row at the name (`None`:
/// no row).
///
/// # Errors
/// 412 as above.
pub(crate) fn check_conditions(headers: &HeaderMap, current: Option<&str>) -> Result<(), DavError> {
    let text = |name| headers.get(name).map(|value: &HeaderValue| value.to_str().unwrap_or_default());
    let failed = DavError::Status { status: 412, precondition: None, code: "precondition_failed" };
    if let Some(value) = text(header::IF_MATCH) {
        let list = tags(value);
        let passes = if list == ["*"] { current.is_some() } else { current.is_some_and(|current| list.contains(&current)) };
        if !passes {
            return Err(failed);
        }
    }
    if let Some(value) = text(header::IF_NONE_MATCH) {
        let list = tags(value);
        let fails = if list == ["*"] { current.is_some() } else { current.is_some_and(|current| list.contains(&current)) };
        if fails {
            return Err(failed);
        }
    }
    Ok(())
}

/// What a write does with a live row at the name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mode {
    /// A PUT: the conditions are judged, and the row is updated.
    Put,
    /// A COPY: with `overwrite` the row is removed first (the checks of a DELETE), else the write is 412.
    Copy {
        /// The `Overwrite` header.
        overwrite: bool,
    },
}

/// The write of one checked text at one place, as the user of the request (the steps from 3 of spec 16.1).
pub(crate) struct Store<'a> {
    pub(crate) target: &'a Target<'a>,
    pub(crate) entry: &'a ObjectEntry,
    pub(crate) headers: &'a HeaderMap,
    pub(crate) mode: Mode,
    /// The id of a new row (one id for the two tries).
    pub(crate) new_id: String,
}

/// Why the write of a try did not commit.
enum Refused {
    /// The UID check under the gate found another row (S22).
    Uid(Box<Row>),
}

impl Store<'_> {
    /// The columns that `dav` writes for `checked` at `place` (spec 16.1 step 8): the scope, the raw text, the mark, the
    /// href and each mapped index column.
    fn columns(&self, place: &Place, checked: &Checked) -> Row {
        let map = &self.entry.map;
        let (name, _) = place.name_and_segment();
        let mut row = Row::from([
            (map.parent.clone(), Value::Text(place.parent_id().to_string())),
            (map.raw.clone(), Value::Text(checked.text.clone())),
            (map.href.clone(), Value::Text(name.to_string())),
        ]);
        row.extend(index_columns(self.entry, &checked.values, &checked.mark));
        row
    }

    /// 403 `need-privileges` when a rule refuses the write as the user: the new row, or the update of the row.
    async fn check_rule(&self, update: Option<&str>, columns: &Row) -> Result<(), DavError> {
        let Target { state, user, .. } = *self.target;
        let (data, collection, columns) = (user_data(state, user)?, self.entry.map.collection.clone(), columns.clone());
        let checked = match update {
            Some(id) => {
                let id = id.to_string();
                blocking(move || allowed(data.can_update(&collection, &id, &columns))).await?
            }
            None => {
                let mut row = columns;
                row.insert("id".to_string(), Value::Text(self.new_id.clone()));
                blocking(move || allowed(data.can_create(&collection, &row))).await?
            }
        };
        if checked { Ok(()) } else { Err(need_privileges()) }
    }

    /// The `beforeWrite` hook of the entry's package (spec 9.5): its `set`, or its refusal. The input has the index
    /// values and the columns that `dav` writes, with no raw text.
    async fn hook(&self, update: Option<&str>, checked: &Checked, columns: &Row) -> Result<Row, DavError> {
        let Target { state, user, mapping, .. } = *self.target;
        let set: Map<String, Json> = columns
            .iter()
            .filter(|(column, _)| **column != self.entry.map.raw)
            .map(|(column, value)| (column.clone(), serde_json::to_value(value).unwrap_or(Json::Null)))
            .collect();
        let index: Map<String, Json> = checked.values.0.iter().map(|(key, value)| ((*key).to_string(), value.clone())).collect();
        let input = json!({
            "kind": self.entry.hook_kind(),
            "entry": self.entry.name,
            "user": user.id.as_str(),
            "resource": update,
            "create": update.is_none(),
            "index": index,
            "set": set,
        });
        let answer = call_hook(state, mapping, &self.entry.package, HookEvent::BeforeWrite, input, &user.user()).await?;
        Ok(answer.set.into_iter().map(|(key, value)| (key, Value::from_json(value))).collect())
    }

    /// The updates that take the name from each soft-deleted row that the user reads and that still holds it (P4).
    async fn release_name(&self, place: &Place) -> Result<Vec<DataOp>, DavError> {
        let Target { state, user, .. } = *self.target;
        let (data, entry) = (user_data(state, user)?, self.entry.clone());
        let (name, parent) = (place.name_and_segment().0.to_string(), place.parent_id().to_string());
        let holders = blocking(move || deleted_holders(&data, &entry, &parent, &name)).await?;
        holders
            .iter()
            .map(|row| {
                Ok(DataOp::Update {
                    collection: self.entry.map.collection.clone(),
                    id: id_of(row)?,
                    set: Row::from([(self.entry.map.href.clone(), Value::Null)]),
                    version: version_of(row),
                })
            })
            .collect()
    }

    /// One try of the write at `place` with `checked`: the outcome, or `None` for a stale row (step 8). `extra` are more
    /// resources that the write changes, for the lock check.
    pub(crate) async fn attempt(&self, place: &Place, checked: &Checked, extra: Vec<Written>) -> Result<Option<PutOutcome>, DavError> {
        let Target { state, user, .. } = *self.target;
        let existing = place.row();
        let existing_id = existing.map(id_of).transpose()?;
        // The ETag of GET (spec 16.4; Review Focus 2): of the merged or built text when the web app changed or made the
        // row, so that a client that holds the ETag of the old text gets 412.
        // The text is made only for a condition that compares a tag (fix round 1, I2): an unconditional write does not
        // depend on the `read` hook.
        let compares = lock::if_names_tag(self.headers) || (self.mode == Mode::Put && conditions_name_tag(self.headers));
        let current = match existing {
            Some(row) if compares => Some(place.text(self.target, row).await?.etag),
            _ => None,
        };
        match self.mode {
            // `*` asks only whether a row is there: any text stands for the row.
            Mode::Put => check_conditions(self.headers, existing.map(|_| current.as_deref().unwrap_or_default()))?,
            Mode::Copy { overwrite: false } if existing.is_some() => {
                return Err(DavError::Status { status: 412, precondition: None, code: "precondition_failed" });
            }
            Mode::Copy { .. } => {}
        }
        let own: Vec<String> = existing_id.iter().cloned().collect();
        let parent = place.parent_id().to_string();
        let (data, entry, uid, read_parent, read_own) =
            (user_data(state, user)?, self.entry.clone(), checked.uid.clone(), parent.clone(), own.clone());
        if let Some(other) = blocking(move || other_of_uid(&data, &entry, &read_parent, &uid, &read_own)).await? {
            return Err(uid_conflict(self.target, self.entry, place, &other));
        }
        let at_target = lock::written(&place.path, &place.resource);
        let replaced_target = at_target.target.clone();
        let mut writes = vec![at_target];
        writes.extend(lock::written_parent(&place.path, &place.resource));
        writes.extend(extra);
        let tagged = current.filter(|_| lock::if_names_tag(self.headers));
        let etags: Vec<(String, String)> = tagged.map(|etag| (crate::locks::lock_path(&place.path), etag)).into_iter().collect();
        lock::check(self.target, self.headers, writes, &etags).await?;
        let mut columns = self.columns(place, checked);
        let update = match self.mode {
            Mode::Put => existing_id.clone(),
            Mode::Copy { .. } => None,
        };
        self.check_rule(update.as_deref(), &columns).await?;
        // Ruling 11 (S1): each member of a group names a live card of this book that the user reads, read as the user.
        // After the rule: a user with no write right learns nothing of the members.
        if !checked.members.is_empty() {
            let (data, entry, read_parent, members) =
                (user_data(state, user)?, self.entry.clone(), parent.clone(), checked.members.clone());
            if !blocking(move || members_readable(&data, &entry, &read_parent, &members)).await? {
                return Err(group_member_invalid());
            }
        }
        let replaced: Option<ObjectRemoval> = match (self.mode, existing) {
            (Mode::Copy { .. }, Some(row)) => Some(removal(self.target, self.entry, row).await?),
            _ => None,
        };
        columns.extend(self.hook(update.as_deref(), checked, &columns).await?);
        let mut ops = if update.is_none() && replaced.is_none() { self.release_name(place).await? } else { Vec::new() };
        ops.extend(replaced.as_ref().map(|replaced| replaced.op.clone()));
        let created = update.is_none();
        ops.push(match &update {
            Some(id) => DataOp::Update {
                collection: self.entry.map.collection.clone(),
                id: id.clone(),
                set: columns,
                version: existing.and_then(version_of),
            },
            None => {
                let mut row = columns;
                row.insert("id".to_string(), Value::Text(self.new_id.clone()));
                DataOp::Insert { collection: self.entry.map.collection.clone(), row }
            }
        });
        let keys: Vec<String> = replaced.iter().map(|replaced| replaced.key.clone()).collect();
        let written = write_checked(self.target, self.entry, &parent, &checked.uid, own, ops, keys).await?;
        let etag = etag_of(checked.text.as_bytes());
        match written {
            Ok(Ok(())) if created && existing.is_none() => Ok(Some(PutOutcome::Created { etag })),
            Ok(Ok(())) => {
                // A COPY that replaced a row drops its locks, as a DELETE does. A PUT updates the row in place: its
                // locks stay (RFC 4918 section 7: a lock is on the resource, which the PUT keeps).
                if replaced.is_some() {
                    state.locks.moved(&replaced_target, None);
                }
                Ok(Some(PutOutcome::Replaced { etag }))
            }
            Ok(Err(Refused::Uid(other))) => Err(uid_conflict(self.target, self.entry, place, &other)),
            Err(DataError::Stale) if self.mode == Mode::Put && self.headers.contains_key(header::IF_MATCH) => {
                Err(DavError::Status { status: 412, precondition: None, code: "precondition_failed" })
            }
            Err(DataError::Stale) => Ok(None),
            Err(error) => Err(write_refusal(&error)),
        }
    }
}

/// The write of `ops` as the user, in one transaction with the delete of the dead properties of each key of `keys`
/// (a replaced row), after the UID check of `uid` in the calendar `parent` (the rows `own` left out) runs again (S22).
/// Both run under the gate `objects` of the state: no other object write of this instance runs between them. No
/// `beforeWrite` or `beforeDelete` hook runs under the gate. The write itself can run up to 3 guard attempts, and each
/// can run JS guards, so the gate is held across them.
async fn write_checked(
    target: &Target<'_>,
    entry: &ObjectEntry,
    parent: &str,
    uid: &str,
    own: Vec<String>,
    ops: Vec<DataOp>,
    keys: Vec<String>,
) -> Result<Result<Result<(), Refused>, DataError>, DavError> {
    let Target { state, user, .. } = *target;
    let (data, entry, parent, uid) = (user_data(state, user)?, entry.clone(), parent.to_string(), uid.to_string());
    let gate = state.objects.enter().await;
    gate.run(move || {
        if let Some(other) = other_of_uid(&data, &entry, &parent, &uid, &own)? {
            return Ok(Ok(Err(Refused::Uid(Box::new(other)))));
        }
        let written = data.batch_also(ops, move |tx| {
            for key in &keys {
                DeadProps::delete_resource_in(tx, key)?;
            }
            Ok(Ok::<(), ()>(()))
        });
        Ok(match written {
            Ok(_) => Ok(Ok(())),
            Err(error) => Err(error),
        })
    })
    .await
}

/// PUT of the body `body` at the place of `target` with the request `headers` (spec 16.1 steps 2 to 8).
///
/// # Errors
/// 400 `valid-calendar-data` for a body that is not UTF-8 and the refusals of the check of the codec; 404 for a missing
/// calendar; 412 for a failed condition or a stale row with `If-Match`; 409 `no-uid-conflict`, 409 for a unique conflict
/// with a row that the user cannot read, and 409 after a second stale row; 403 `need-privileges`; the refusals of the
/// hook (403, 409, 507; 500 for a failed hook); 423 for a lock; 503 in read-only mode; 503 and 500 for the reads.
pub async fn put_object(target: &Target<'_>, entry: &ObjectEntry, headers: &HeaderMap, body: Bytes) -> Result<PutOutcome, DavError> {
    let text = String::from_utf8(body.to_vec()).map_err(|_| entry.invalid_data())?;
    let mut place = Place::of(target.path, target.resource)?;
    let new_id = new_row_id(target.state)?;
    let subject = place.row().and_then(|row| text_of(row, "id")).unwrap_or(&new_id).to_string();
    // A PUT writes each index column from the new text, so the text alone says if the card is a group: the stored
    // `kind` column does not count.
    let mut checked = check_text(target, entry, place.zone(), text, &subject, false).await?;
    let store = Store { target, entry, headers, mode: Mode::Put, new_id };
    for attempt in 0..2 {
        if attempt > 0 {
            let resource = resolve(target.state, target.user, target.mapping, target.path).await?;
            place = Place::of(target.path, &resource)?;
            // The index read the zone of the calendar: a zone that changed since gives another index.
            if place.zone() != checked.zone {
                checked = check_text(target, entry, place.zone(), checked.text.clone(), &subject, false).await?;
            }
        }
        if let Some(outcome) = store.attempt(&place, &checked, Vec::new()).await? {
            return Ok(outcome);
        }
    }
    Err(refusal(409, "conflict"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn status_of(result: Result<Bytes, DavError>) -> Option<u16> {
        match result {
            Err(DavError::Status { status, .. }) => Some(status),
            _ => None,
        }
    }

    fn chunks(parts: Vec<Result<&'static [u8], std::io::Error>>) -> Body {
        Body::from_stream(futures_util::stream::iter(parts.into_iter().map(|part| part.map(Bytes::from_static))))
    }

    /// Final review B, minor 3: a body that ends with a fault of the connection is 400, not 413; a body over the limit is
    /// 413 `max-resource-size`. The twin: a body of the limit is read whole.
    #[tokio::test]
    async fn a_broken_body_is_400() {
        let broken = chunks(vec![Ok(b"BEGIN:"), Err(std::io::Error::new(std::io::ErrorKind::ConnectionReset, "reset"))]);
        let too_large = || DavError::Status { status: 413, precondition: None, code: "dav_too_large" };
        assert_eq!(status_of(read_limited(broken, 100, too_large).await), Some(400));
        assert_eq!(status_of(read_limited(chunks(vec![Ok(b"0123"), Ok(b"45")]), 5, too_large).await), Some(413));
        let whole = read_limited(chunks(vec![Ok(b"0123"), Ok(b"4")]), 5, too_large).await;
        assert_eq!(whole.ok().as_deref(), Some(&b"01234"[..]));
    }
}
