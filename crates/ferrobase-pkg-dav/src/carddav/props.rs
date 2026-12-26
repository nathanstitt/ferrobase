//! The properties of an address book (spec 15) and its PROPPATCH (spec 13.2), as the calendar side of
//! `caldav::props`: the live properties and their values, and the write of a mapped property (`displayname`,
//! `addressbook-description`) to the parent row through the act-as-user handle. A book has no member color.

use ferrobase_data::{Row, Value};
use ferrobase_packages::package_data::{DataOp, PackageData};
use serde_json::json;

use crate::carddav::entry::version_text;
use crate::carddav::home::BookRef;
use crate::dead_props::DeadProps;
use crate::error::DavError;
use crate::files::allowed;
use crate::hooks::{HookEvent, HookTarget, KIND_ADDRESSBOOKS, call_hook_on};
use crate::methods::proppatch::{Outcome, all_good, answer, dead_outcome, display_text, name_of, need_privileges, protected, refusal_of};
use crate::methods::{Target, lock};
use crate::parent::data_of;
use crate::privileges::Privileges;
use crate::resolve::{blocking, text_of};
use crate::xml::names::{NS_CALSERVER, NS_CARDDAV, NS_DAV, PropName};
use crate::xml::read::PatchOp;
use crate::xml::write::PropValue;

/// The live properties of an address book (spec 15), with `DAV:sync-token` ([`is_book_name`]). The values of `getctag`
/// and `sync-token` are read by `crate::sync::book_values` (spec 17.3).
pub const BOOK_NAMES: [(&str, &str); 10] = [
    (NS_DAV, "resourcetype"),
    (NS_DAV, "displayname"),
    (NS_DAV, "current-user-principal"),
    (NS_DAV, "current-user-privilege-set"),
    (NS_DAV, "supported-report-set"),
    (NS_DAV, "owner"),
    (NS_CARDDAV, "addressbook-description"),
    (NS_CARDDAV, "supported-address-data"),
    (NS_CARDDAV, "max-resource-size"),
    (NS_CALSERVER, "getctag"),
];

/// The reports of an address book (spec 15).
const BOOK_REPORTS: &str = "<D:supported-report><D:report><CARD:addressbook-query/></D:report></D:supported-report>\
<D:supported-report><D:report><CARD:addressbook-multiget/></D:report></D:supported-report>\
<D:supported-report><D:report><D:sync-collection/></D:report></D:supported-report>";

/// True for a live property of an address book.
#[must_use]
pub fn is_book_name(name: &PropName) -> bool {
    BOOK_NAMES.iter().any(|(ns, local)| name.ns == *ns && name.local == *local) || *name == PropName::dav("sync-token")
}

/// The names of the properties that an address book serves: [`BOOK_NAMES`] and `DAV:sync-token`.
#[must_use]
pub fn book_names() -> Vec<PropName> {
    let mut names: Vec<PropName> = BOOK_NAMES.iter().map(|(ns, local)| PropName::new(ns, local)).collect();
    names.push(PropName::dav("sync-token"));
    names
}

/// The value of a text column of the parent row; `None` for no column, no value and an empty text.
fn column_text(book: &BookRef, column: Option<&String>) -> Option<String> {
    text_of(&book.row, column?).map(str::to_string)
}

/// The value of the book property `name` of `book`, which [`book_names`] holds; `None` when the book has no value.
/// `max_object_bytes` is `maxObjectBytes`.
#[must_use]
pub(crate) fn book_value(book: &BookRef, name: &PropName, max_object_bytes: u64) -> Option<PropValue> {
    let parent = &book.entry.parent;
    match (name.ns.as_str(), name.local.as_str()) {
        (NS_DAV, "resourcetype") => {
            Some(PropValue::ResourceType(vec![PropName::dav("collection"), PropName::new(NS_CARDDAV, "addressbook")]))
        }
        (NS_DAV, "displayname") => column_text(book, parent.name.as_ref()).map(PropValue::Text),
        (NS_DAV, "supported-report-set") => Some(PropValue::Xml(BOOK_REPORTS.to_string())),
        (NS_CARDDAV, "addressbook-description") => column_text(book, parent.description.as_ref()).map(PropValue::Text),
        (NS_CARDDAV, "supported-address-data") => {
            let types = book
                .entry
                .versions
                .iter()
                .map(|version| format!("<CARD:address-data-type content-type=\"text/vcard\" version=\"{}\"/>", version_text(*version)))
                .collect();
            Some(PropValue::Xml(types))
        }
        (NS_CARDDAV, "max-resource-size") => Some(PropValue::Text(max_object_bytes.to_string())),
        _ => None,
    }
}

/// The privileges of the user of `data` on `book` (spec 12; dav-3 ruling 10): `read` from the read rule of the parent
/// row; `write-content`, `bind` and `unbind` from the probe of the card collection; `write-properties` from the update
/// rule of the parent row.
///
/// # Errors
/// 503 for a stopped read; 500 for a fault of the storage (S31: never a privilege).
pub(crate) fn privileges_of_book(data: &PackageData, book: &BookRef) -> Result<Privileges, DavError> {
    let parent = &book.entry.parent;
    let read = allowed(data.can_read(&parent.collection, &book.parent_id))?;
    let name = parent.name.as_ref().unwrap_or(&parent.owner);
    let same = Row::from([(name.clone(), book.row.get(name).cloned().unwrap_or(Value::Null))]);
    let write_properties = allowed(data.can_update(&parent.collection, &book.parent_id, &same))?;
    let write = !book.read_only;
    Ok(Privileges { read, write_content: write, bind: write, unbind: write, write_properties })
}

/// The column of the parent row that the mapped property `name` writes; `None` for a property that the entry does not
/// map.
fn column_of(book: &BookRef, name: &PropName) -> Option<String> {
    let parent = &book.entry.parent;
    match (name.ns.as_str(), name.local.as_str()) {
        (NS_DAV, "displayname") => parent.name.clone(),
        (NS_CARDDAV, "addressbook-description") => parent.description.clone(),
        _ => None,
    }
}

/// The answer of a `PROPPATCH` of an address book (spec 13.2, 15). A mapped property writes its column of the parent
/// row through the act-as-user handle (403 `need-privileges` when the update rule refuses), after the `beforeWrite` hook
/// of the parent (`HookTarget::Parent`); another live property is protected; each other property is a dead property of
/// the user. All the ops apply in one transaction or none.
///
/// # Errors
/// A hook that failed (500); the refusals of the reads.
pub(crate) async fn proppatch_book(
    target: &Target<'_>,
    headers: &axum::http::HeaderMap,
    ops: Vec<PatchOp>,
    book: &BookRef,
) -> Result<axum::response::Response, DavError> {
    let Target { state, user, mapping, root, path, resource } = *target;
    let own = user.id.as_str().to_string();
    let data = data_of(state, user)?;
    let mut outcomes: Vec<Option<Outcome>> = vec![None; ops.len()];
    let (mut dead_ops, mut dead_index) = (Vec::new(), Vec::new());
    let (mut parent, mut parent_ops) = (Row::new(), Vec::new());
    for (index, op) in ops.iter().enumerate() {
        let name = name_of(op);
        match column_of(book, name) {
            Some(column) => {
                let value = match op {
                    PatchOp::Set(_, value) => display_text(&value.xml).map(Value::Text),
                    PatchOp::Remove(_) => Some(Value::Null),
                };
                match value {
                    Some(value) => {
                        parent.insert(column, value);
                        parent_ops.push(index);
                    }
                    None => outcomes[index] = Some((400, None)),
                }
            }
            None if is_book_name(name) || crate::props::is_live_name(name) => outcomes[index] = Some(protected()),
            None => {
                dead_ops.push(op.clone());
                dead_index.push(index);
            }
        }
    }
    let etags: Vec<_> = lock::etag_pair(target, headers, path, resource).await?.into_iter().collect();
    lock::check(target, headers, vec![lock::written(path, resource)], &etags).await?;
    let collection = book.entry.parent.collection.clone();
    if !parent.is_empty() {
        let (data, collection, id, set) = (data.clone(), collection.clone(), book.parent_id.clone(), parent.clone());
        if !blocking(move || allowed(data.can_update(&collection, &id, &set))).await? {
            for index in &parent_ops {
                outcomes[*index] = Some(need_privileges());
            }
        }
    }
    let key = book.props_key();
    if !dead_ops.is_empty() {
        let (db, own, key, checked_ops) = (state.cx.db().clone(), own.clone(), key.clone(), dead_ops.clone());
        let statuses = blocking(move || DeadProps::check(&db, &own, &key, &checked_ops)).await?;
        for ((_, status), index) in statuses.into_iter().zip(&dead_index) {
            outcomes[*index] = Some(dead_outcome(status));
        }
    }
    if !all_good(&outcomes) {
        return Ok(answer(root, path, resource, &ops, outcomes));
    }
    if !parent.is_empty() {
        let set_json: serde_json::Map<String, serde_json::Value> =
            parent.iter().map(|(key, value)| (key.clone(), serde_json::to_value(value).unwrap_or(serde_json::Value::Null))).collect();
        let input = json!({
            "kind": KIND_ADDRESSBOOKS,
            "entry": book.entry.name,
            "user": own,
            "resource": book.parent_id,
            "create": false,
            "index": {},
            "set": set_json,
        });
        let hook = call_hook_on(state, mapping, &book.entry.package, HookEvent::BeforeWrite, input, &user.user(), HookTarget::Parent).await;
        match hook {
            Ok(answer) => parent.extend(answer.set.into_iter().map(|(key, value)| (key, Value::from_json(value)))),
            Err(DavError::HookRefused { status, .. }) => {
                let refused = match status {
                    403 => need_privileges(),
                    507 => dead_outcome(507),
                    status => (status, None),
                };
                for index in &parent_ops {
                    outcomes[*index] = Some(refused.clone());
                }
                return Ok(answer(root, path, resource, &ops, outcomes));
            }
            Err(error) => return Err(error),
        }
    }
    let mut writes = Vec::new();
    if !parent.is_empty() {
        writes.push(DataOp::Update { collection, id: book.parent_id.clone(), set: parent, version: None });
    }
    let now = state.clock.now_ms();
    let written = blocking(move || {
        Ok(data.batch_also(writes, move |tx| match dead_ops.is_empty() {
            true => Ok(Ok(Vec::new())),
            false => DeadProps::write_in(tx, &own, &key, &dead_ops, now),
        }))
    })
    .await?;
    match written {
        Ok(Ok(_)) => {}
        Ok(Err(statuses)) => {
            for ((_, status), index) in statuses.into_iter().zip(&dead_index) {
                outcomes[*index] = Some(dead_outcome(status));
            }
        }
        Err(error) => {
            let refused = refusal_of(error)?;
            for index in &parent_ops {
                outcomes[*index] = Some(refused.clone());
            }
        }
    }
    Ok(answer(root, path, resource, &ops, outcomes))
}
