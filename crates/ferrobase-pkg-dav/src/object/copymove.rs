//! `COPY` and `MOVE` of a calendar object or a card (spec 14.4, 16.1; RFC 4918 sections 9.8 and 9.9; ruling 9). The
//! words "calendar" and "object" below apply to an address book and a card too.
//!
//! The target is an object path of the same user and the same entry: a path of another entry or outside the parents of
//! the entry is 502 `dav_cross_entry`, a path of another user 403 `dav_bad_destination`, the path of the source 403
//! `dav_same_target`, and a path whose calendar the user cannot read or that is missing 409 `dav_parent_missing`.
//!
//! - A COPY is a PUT of the stored text of the source into the target calendar ([`super::put`]): the check of the codec,
//!   the UID check, the locks, the rule, the `beforeWrite` hook and the write. A COPY into the calendar of the source is
//!   409 `no-uid-conflict` with the href of the source: the copy would have the UID of the source.
//! - A MOVE updates `parent` and `href` of the row with the row version. The rule of the update as the user and
//!   `can_create` of the row in the target calendar hold (403 `need-privileges`), the UID is free in the target calendar
//!   (409 `no-uid-conflict`), the locks of the source, the target and the two calendars pass, each member of a group card
//!   names a card of the target book that the user reads (403 `dav_group_member_invalid`; dav-4 ruling 11; after the
//!   rule), the `beforeWrite` hook of the target and the `beforeDelete` hook of a replaced row pass. The UID check runs
//!   again under the gate of the write (S22). A stale row is read and checked again one time, then 409.
//!
//! With `Overwrite: F` a row at the target is 412; with `Overwrite: T` the row is removed in the same transaction, with
//! the checks of a DELETE. The answer is 201, or 204 when a row was replaced.

use axum::body::Body;
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use ferrobase_data::{Row, Value};
use ferrobase_packages::package_data::{DataError, DataOp};
use serde_json::{Map, Value as Json, json};

use super::delete::{ObjectRemoval, removal};
use super::mark::{mark_is_current, mark_of};
use super::put::{Mode, Place, Store, check_text, index_columns, other_of_uid, uid_conflict, values_of};
use super::{CodecCtx, IndexValues, ObjectEntry, PutOutcome, deleted_holders};
use crate::carddav::home::row_is_group;
use crate::dead_props::DeadProps;
use crate::error::DavError;
use crate::files::{allowed, id_of, need_privileges, new_row_id, refusal, user_data, version_of, write_refusal};
use crate::hooks::{HookEvent, call_hook};
use crate::locks::{LockTarget, lock_path};
use crate::methods::{Target, lock};
use crate::path::DavPath;
use crate::resolve::{blocking, resolve, text_of};

/// 502 `dav_cross_entry`.
fn cross_entry() -> DavError {
    refusal(502, "dav_cross_entry")
}

/// 409 `dav_parent_missing`.
fn parent_missing() -> DavError {
    refusal(409, "dav_parent_missing")
}

/// The answer of a COPY (`moved` false) or a MOVE of the calendar object or the card of `target` to `destination`.
///
/// # Errors
/// As the module says; 503 and 500 for the reads and the writes.
pub async fn copy_or_move(
    target: &Target<'_>,
    headers: &HeaderMap,
    destination: DavPath,
    overwrite: bool,
    moved: bool,
) -> Result<Response, DavError> {
    let source = Place::of(target.path, target.resource)?;
    let entry = source.entry();
    let ((
        DavPath::CalObject { user: own, entry: name, parent: segment, href },
        DavPath::CalObject { parent: source_segment, href: source_href, .. },
    )
    | (
        DavPath::Card { user: own, entry: name, parent: segment, href },
        DavPath::Card { parent: source_segment, href: source_href, .. },
    )) = (&destination, target.path)
    else {
        return Err(cross_entry());
    };
    if *name != entry.name {
        return Err(cross_entry());
    }
    if own != target.user.id.as_str() {
        return Err(refusal(403, "dav_bad_destination"));
    }
    if segment == source_segment && href == source_href {
        return Err(refusal(403, "dav_same_target"));
    }
    let outcome = if moved {
        move_object(target, headers, &entry, &destination, overwrite).await?
    } else {
        copy_object(target, headers, &entry, &source, &destination, overwrite).await?
    };
    let mut response = Response::new(Body::empty());
    *response.status_mut() = match outcome {
        PutOutcome::Created { .. } => StatusCode::CREATED,
        PutOutcome::Replaced { .. } => StatusCode::NO_CONTENT,
    };
    Ok(response)
}

/// The place of `destination`, read as the user: 409 `dav_parent_missing` with no calendar that the user reads.
async fn place_of(target: &Target<'_>, destination: &DavPath) -> Result<Place, DavError> {
    let resource = resolve(target.state, target.user, target.mapping, destination).await?;
    Place::of(destination, &resource).map_err(|_| parent_missing())
}

/// The COPY of the object of `source` to `destination` (a PUT of its stored text).
async fn copy_object(
    target: &Target<'_>,
    headers: &HeaderMap,
    entry: &ObjectEntry,
    source: &Place,
    destination: &DavPath,
    overwrite: bool,
) -> Result<PutOutcome, DavError> {
    let row = source.row().ok_or_else(crate::resolve::not_found)?;
    let mut place = place_of(target, destination).await?;
    if place.parent_id() == source.parent_id() {
        return Err(uid_conflict(target, entry, source, row));
    }
    // The text of GET (spec 16.2, 16.3): the stored text, or the text built or merged from the values of the web app.
    let text = source.text(target, row).await?.bytes;
    let raw = String::from_utf8(text).map_err(|_| entry.invalid_data())?;
    let new_id = new_row_id(target.state)?;
    // The copy is a group when the source row is one by its `kind` column (fix round 2 of Task 3).
    let group = row_is_group(entry, row);
    let mut checked = check_text(target, entry, place.zone(), raw, &new_id, group).await?;
    let store = Store { target, entry, headers, mode: Mode::Copy { overwrite }, new_id: new_id.clone() };
    for attempt in 0..2 {
        if attempt > 0 {
            place = place_of(target, destination).await?;
            // As in `put_object`: the index read the zone of the calendar, and a zone that changed since gives another
            // index (final review B, minor 2).
            if place.zone() != checked.zone {
                checked = check_text(target, entry, place.zone(), checked.text.clone(), &new_id, group).await?;
            }
        }
        if let Some(outcome) = store.attempt(&place, &checked, Vec::new()).await? {
            return Ok(outcome);
        }
    }
    Err(refusal(409, "conflict"))
}

/// The MOVE of the object of `target` to `destination`: one try after the first stale row.
async fn move_object(
    target: &Target<'_>,
    headers: &HeaderMap,
    entry: &ObjectEntry,
    destination: &DavPath,
    overwrite: bool,
) -> Result<PutOutcome, DavError> {
    let mut source_resource = target.resource.clone();
    for attempt in 0..2 {
        if attempt > 0 {
            source_resource = resolve(target.state, target.user, target.mapping, target.path).await?;
        }
        let source = Place::of(target.path, &source_resource)?;
        let place = place_of(target, destination).await?;
        let mover = Mover { target, headers, entry, overwrite };
        if let Some(outcome) = mover.attempt(&source, &place).await? {
            return Ok(outcome);
        }
    }
    Err(refusal(409, "conflict"))
}

/// The parts of one MOVE.
struct Mover<'a> {
    target: &'a Target<'a>,
    headers: &'a HeaderMap,
    entry: &'a ObjectEntry,
    overwrite: bool,
}

impl Mover<'_> {
    /// One try of the MOVE of the row of `source` to `place`: the outcome, or `None` for a stale row.
    async fn attempt(&self, source: &Place, place: &Place) -> Result<Option<PutOutcome>, DavError> {
        let Target { state, user, mapping, .. } = *self.target;
        let entry = self.entry;
        let row = source.row().ok_or_else(crate::resolve::not_found)?;
        let id = id_of(row)?;
        let existing = place.row();
        if existing.is_some() && !self.overwrite {
            return Err(DavError::Status { status: 412, precondition: None, code: "precondition_failed" });
        }
        let uid_column = entry.map.index.get("uid").ok_or_else(crate::auth::server_error)?;
        let uid = text_of(row, uid_column).unwrap_or_default().to_string();
        let mut own = vec![id.clone()];
        own.extend(existing.map(id_of).transpose()?);
        let parent = place.parent_id().to_string();
        if !uid.is_empty() {
            let (data, read_entry, read_parent, read_uid, read_own) =
                (user_data(state, user)?, entry.clone(), parent.clone(), uid.clone(), own.clone());
            if let Some(other) = blocking(move || other_of_uid(&data, &read_entry, &read_parent, &read_uid, &read_own)).await? {
                return Err(uid_conflict(self.target, entry, place, &other));
            }
        }
        // The lock check (spec 13.4): the source and its calendar (an unbind), the target and its calendar (a bind).
        let mut writes = vec![lock::written(self.target.path, &source.resource)];
        writes.extend(lock::written_parent(self.target.path, &source.resource));
        let at_target = lock::written(&place.path, &place.resource);
        let replaced_target = at_target.target.clone();
        writes.push(at_target);
        writes.extend(lock::written_parent(&place.path, &place.resource));
        let mut etags: Vec<(String, String)> =
            lock::etag_pair(self.target, self.headers, self.target.path, &source.resource).await?.into_iter().collect();
        etags.extend(lock::etag_pair(self.target, self.headers, &place.path, &place.resource).await?);
        let checked = lock::check(self.target, self.headers, writes, &etags).await?;
        let removed = checked.into_iter().next().ok_or_else(crate::auth::server_error)?;
        let (name, _) = place.name_and_segment();
        let mut set =
            Row::from([(entry.map.parent.clone(), Value::Text(parent.clone())), (entry.map.href.clone(), Value::Text(name.to_string()))]);
        let values = self.index_in(source, place, row, &id).await?;
        if let Some((values, mark)) = &values {
            set.extend(index_columns(entry, values, mark));
        }
        self.check_rule(&id, row, &set).await?;
        // After the rule: a user with no write right learns nothing of the members.
        self.check_members(row, &parent).await?;
        let replaced: Option<ObjectRemoval> = match existing {
            Some(existing) => Some(removal(self.target, entry, existing).await?),
            None => None,
        };
        let values = values.map_or_else(|| values_of(entry, row), |(values, _)| values);
        let index: Map<String, Json> = values.0.iter().map(|(key, value)| ((*key).to_string(), value.clone())).collect();
        let shown: Map<String, Json> =
            set.iter().map(|(column, value)| (column.clone(), serde_json::to_value(value).unwrap_or(Json::Null))).collect();
        let input = json!({
            "kind": entry.hook_kind(),
            "entry": entry.name,
            "user": user.id.as_str(),
            "resource": id,
            "create": false,
            "index": index,
            "set": shown,
        });
        let answer = call_hook(state, mapping, &entry.package, HookEvent::BeforeWrite, input, &user.user()).await?;
        set.extend(answer.set.into_iter().map(|(key, value)| (key, Value::from_json(value))));
        let mut ops = Vec::new();
        match &replaced {
            Some(replaced) => ops.push(replaced.op.clone()),
            None => {
                let (data, holders_entry, holders_parent, holders_name) =
                    (user_data(state, user)?, entry.clone(), parent.clone(), name.to_string());
                let holders = blocking(move || deleted_holders(&data, &holders_entry, &holders_parent, &holders_name)).await?;
                for holder in &holders {
                    ops.push(DataOp::Update {
                        collection: entry.map.collection.clone(),
                        id: id_of(holder)?,
                        set: Row::from([(entry.map.href.clone(), Value::Null)]),
                        version: version_of(holder),
                    });
                }
            }
        }
        ops.push(DataOp::Update { collection: entry.map.collection.clone(), id: id.clone(), set, version: version_of(row) });
        let key = replaced.as_ref().map(|replaced| replaced.key.clone());
        let (data, write_entry) = (user_data(state, user)?, entry.clone());
        let gate = state.objects.enter().await;
        let write = move || {
            if !uid.is_empty()
                && let Some(other) = other_of_uid(&data, &write_entry, &parent, &uid, &own)?
            {
                return Ok(Err(other));
            }
            Ok(Ok(data.batch_also(ops, move |tx| {
                if let Some(key) = &key {
                    DeadProps::delete_resource_in(tx, key)?;
                }
                Ok(Ok::<(), ()>(()))
            })))
        };
        let written = gate.run(write).await?;
        match written {
            Err(other) => Err(uid_conflict(self.target, entry, place, &other)),
            Ok(Ok(_)) => {
                // A replaced row loses its locks, as a DELETE drops them; then the source loses its own (RFC 4918 9.9).
                if replaced.is_some() {
                    state.locks.moved(&replaced_target, None);
                }
                let to = LockTarget::at(&lock_path(&place.path)).with_row(&entry.props_key(&id));
                state.locks.moved(&removed, Some(&to));
                Ok(Some(match replaced {
                    Some(_) => PutOutcome::Replaced { etag: String::new() },
                    None => PutOutcome::Created { etag: String::new() },
                }))
            }
            Ok(Err(DataError::Stale)) => Ok(None),
            Ok(Err(error)) => Err(write_refusal(&error)),
        }
    }

    /// The index of the stored text of `row` (`id`) in the zone of the target calendar of `place`, when that zone is not
    /// the zone of the calendar of `source` (spec 14.5: a floating time is in the zone of its calendar). `None` when the
    /// zones are equal, the row has no stored text, or its mark is not current (the web app changed a value that the
    /// text does not hold yet: the index columns stay, and the merge of GET brings them to the text).
    ///
    /// The stored text gets the index only ([`crate::object::ObjectCodec::index`]), not the preconditions and limits of
    /// a new text (fix round 2): a MOVE does not refuse a text that a PUT accepted. A text that gives no index keeps the
    /// old columns.
    async fn index_in(&self, source: &Place, place: &Place, row: &Row, id: &str) -> Result<Option<(IndexValues, String)>, DavError> {
        let entry = self.entry;
        let raw = entry.raw_of(row);
        // A card has no zone, so a MOVE of a card keeps its index columns.
        let zone = place.zone();
        if zone == source.zone() || raw.is_empty() {
            return Ok(None);
        }
        // The mark reads the RRULE with `calcard` (`normalize_rrule`): it runs in `resolve::blocking` (S35).
        let (values, keys) = (values_of(entry, row), entry.mapped_keys());
        let current = blocking(move || Ok(mark_of(&values, &keys))).await?;
        if !mark_is_current(text_of(row, &entry.map.mark).unwrap_or_default(), &current) {
            return Ok(None);
        }
        let ctx = CodecCtx {
            calendar_tz: zone,
            max_series_instances: self.target.state.settings.max_series_instances,
            modified: None,
            components: entry.components.clone(),
            subject: (entry.name.clone(), id.to_string()),
        };
        let (codec, text, keys) = (entry.codec.clone(), raw.to_string(), entry.mapped_keys());
        let index = blocking(move || Ok(codec.index(&text, &ctx).map(|values| (mark_of(&values, &keys), values)))).await?;
        match index {
            Ok((mark, values)) => Ok(Some((values, mark))),
            Err(_) => {
                tracing::warn!(event = "dav_move_index_kept", entry = %entry.name, row = %id, "a stored text gave no index: the MOVE keeps its columns");
                Ok(None)
            }
        }
    }

    /// 403 `dav_group_member_invalid` unless each member of a group card `row` names a live card of the target book
    /// `parent` that the user reads (ruling 11, as for a PUT and a COPY). The members come from the stored text: the web
    /// app has no index key for them. The card is a group by a kind line of its text or by its `kind` column (fix round
    /// 2 of Task 3). A row with no stored text has no members, and a stored text that does not parse is not refused (a
    /// MOVE does not refuse a text that a PUT accepted; fix round 2 of dav-3).
    async fn check_members(&self, row: &Row, parent: &str) -> Result<(), DavError> {
        let Target { state, user, .. } = *self.target;
        let entry = self.entry;
        let raw = entry.raw_of(row);
        if !entry.is_card() || raw.is_empty() {
            return Ok(());
        }
        let (text, group) = (raw.to_string(), row_is_group(entry, row));
        let members = blocking(move || match crate::carddav::index::parse_card(&text) {
            Ok(card) => crate::carddav::index::checked_members(&card, group),
            Err(_) => Ok(Vec::new()),
        })
        .await?;
        if members.is_empty() {
            return Ok(());
        }
        let (data, read_entry, book) = (user_data(state, user)?, entry.clone(), parent.to_string());
        if blocking(move || crate::carddav::home::members_readable(&data, &read_entry, &book, &members)).await? {
            Ok(())
        } else {
            Err(crate::carddav::home::group_member_invalid())
        }
    }

    /// 403 `need-privileges` unless the user may update the row `row` (`id`) with `set` and may create it in the target
    /// calendar (the row with the columns of `set`).
    async fn check_rule(&self, id: &str, row: &Row, set: &Row) -> Result<(), DavError> {
        let Target { state, user, .. } = *self.target;
        let (data, collection, id, set) = (user_data(state, user)?, self.entry.map.collection.clone(), id.to_string(), set.clone());
        let mut created = row.clone();
        created.extend(set.clone());
        let permitted =
            blocking(move || Ok(allowed(data.can_update(&collection, &id, &set))? && allowed(data.can_create(&collection, &created))?))
                .await?;
        if permitted { Ok(()) } else { Err(need_privileges()) }
    }
}
