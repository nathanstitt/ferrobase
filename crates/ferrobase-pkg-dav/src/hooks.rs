//! The call of the `dav.hooks` entry of one package (spec 9.5; plan ruling 17). A hook that throws, times out or gives a
//! wrong result is a failure: a new error id, one `error` line `dav_hook_failed` with that id, and a 500 whose body has
//! the id. Nothing is written after a failure (owner decision 8).

use std::collections::BTreeSet;

use ferrobase_data::names::new_ulid;
use ferrobase_data::{PackageName, User};
use ferrobase_js::EntryOutcome;
use serde_json::{Map, Value};

use crate::error::DavError;
use crate::mapping::Mapping;
use crate::registries::HOOKS;
use crate::state::DavState;

/// The event of a hook call (spec 9.5).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HookEvent {
    /// Before a PUT, MKCALENDAR, MKCOL, PROPPATCH of a mapped property, MOVE or COPY.
    BeforeWrite,
    /// Before a DELETE.
    BeforeDelete,
    /// Before `dav` answers a text that it built from the index.
    Read,
    /// After a scheduling delivery to a user of the server.
    Delivered,
}

impl HookEvent {
    /// The name of the event in the input of the hook.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            HookEvent::BeforeWrite => "beforeWrite",
            HookEvent::BeforeDelete => "beforeDelete",
            HookEvent::Read => "read",
            HookEvent::Delivered => "delivered",
        }
    }

    /// True when a result of this event may have `set`: only `beforeWrite` adds columns.
    fn takes_set(self) -> bool {
        self == HookEvent::BeforeWrite
    }

    /// True when a result of this event may have `index`: only `read` changes the values of a built text.
    fn takes_index(self) -> bool {
        self == HookEvent::Read
    }
}

/// What a hook added: the columns to write (`beforeWrite`) and the index values (`read`). Both are empty when the package
/// gives no hook.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct HookAnswer {
    /// The columns that the hook adds to the write.
    pub set: Map<String, Value>,
    /// The index values that a built text uses.
    pub index: Map<String, Value>,
}

/// The time now in milliseconds, for the error id.
fn now_ms(state: &DavState) -> u64 {
    u64::try_from(state.clock.now_ms()).unwrap_or(0)
}

/// A failed hook: a new error id, one `dav_hook_failed` line with it, and the error of the 500.
fn failed(state: &DavState, package: &PackageName, event: HookEvent, cause: &str) -> DavError {
    let mut random = [0_u8; 10];
    if getrandom::fill(&mut random).is_err() {
        // The id stays unique enough for the log with the time part alone; the log line says that the random part failed.
        tracing::warn!(event = "dav_error_id_random", "the system gave no random bytes for an error id");
    }
    let error_id = new_ulid(now_ms(state), random);
    tracing::error!(
        event = "dav_hook_failed",
        error_id = %error_id,
        package = %package,
        hook_event = event.as_str(),
        cause,
        "dav_hook_failed: the dav.hooks entry of {package} failed for {}: {cause}",
        event.as_str()
    );
    DavError::HookFailed { error_id }
}

/// The `kind` of the input of a hook for an entry of `dav.calendars`: the suffix of the registry name.
pub const KIND_CALENDARS: &str = "calendars";
/// The `kind` of the input of a hook for an entry of `dav.addressbooks`.
pub const KIND_ADDRESSBOOKS: &str = "addressbooks";
/// The `kind` of the input of a hook for an entry of `dav.files`.
pub const KIND_FILES: &str = "files";
/// Each `kind` that `dav` sends to a hook, and that the check of a hook's `set` matches. `DavHookInput` of
/// `dav-registries.d.ts` gives the same union (`tests/decl.rs` compares them).
pub const HOOK_KINDS: [&str; 3] = [KIND_CALENDARS, KIND_ADDRESSBOOKS, KIND_FILES];

/// The columns that the entry of `input` (its `kind` and `entry`) maps, which a hook cannot set, and the address of its
/// object collection, in `mapping` (the mapping of the request: one request sees one generation). `None` when the mapping
/// has no such entry.
fn mapped_columns(mapping: &Mapping, input: &Value, target: HookTarget) -> Option<(BTreeSet<String>, String)> {
    let name = input.get("entry").and_then(Value::as_str).unwrap_or_default();
    let strings_of = |raw: &Value| -> BTreeSet<String> {
        let objects = raw.get("objects");
        let mut out = BTreeSet::new();
        let mut stack: Vec<&Value> = objects.into_iter().collect();
        while let Some(value) = stack.pop() {
            match value {
                Value::String(text) => {
                    out.insert(text.clone());
                }
                Value::Object(members) => stack.extend(members.iter().filter(|(key, _)| *key != "collection").map(|(_, value)| value)),
                Value::Array(items) => stack.extend(items),
                _ => {}
            }
        }
        out.insert("id".to_string());
        out
    };
    let raw_of = |raw: &Value| {
        let collection = raw.get("objects").and_then(|objects| objects.get("collection")).and_then(Value::as_str);
        collection.map(|collection| (strings_of(raw), collection.to_string()))
    };
    match input.get("kind").and_then(Value::as_str) {
        Some(KIND_FILES) => mapping.file(name).map(|entry| (entry.mapped_columns(), entry.items.clone())),
        Some(KIND_CALENDARS) => mapping.calendar(name).and_then(|entry| match target {
            HookTarget::Objects => raw_of(&entry.raw.raw),
            HookTarget::Parent => Some((entry.parent_columns(), entry.parent.collection.clone())),
        }),
        Some(KIND_ADDRESSBOOKS) => mapping.book(name).and_then(|entry| match target {
            HookTarget::Objects => raw_of(&entry.raw.raw),
            HookTarget::Parent => Some((entry.parent_columns(), entry.parent.collection.clone())),
        }),
        _ => None,
    }
}

/// The fields of the collection `address`, read as the system (a schema read; no row is read).
async fn columns_of(state: &DavState, address: &str) -> Option<BTreeSet<String>> {
    let data = state.cx.system()?;
    let address = address.to_string();
    let def = ferrobase_spawn::spawn_blocking(move || data.collection_def(&address)).await.ok()?.ok()??;
    Some(def.fields.into_keys().collect())
}

/// Calls the `dav.hooks` entry of `package` for `event`, as `caller`. No entry: an empty answer. `{ ok: true, … }`: the
/// answer. `{ refuse }`: `HookRefused` with the hook's status. Each other outcome, a `set` for an event other than
/// `beforeWrite` or with a column that the entry maps, and an `index` for an event other than `read`: `HookFailed`. The
/// mapped columns come from `mapping`, the mapping that the request parsed its path with.
///
/// # Errors
/// As above.
pub async fn call_hook(
    state: &DavState,
    mapping: &Mapping,
    package: &PackageName,
    event: HookEvent,
    input: Value,
    caller: &User,
) -> Result<HookAnswer, DavError> {
    call_hook_on(state, mapping, package, event, input, caller, HookTarget::Objects).await
}

/// The collection that a `beforeWrite` writes, which the check of a `set` reads (spec 9.5).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HookTarget {
    /// The object collection of the entry (the rows of a file entry, the events of a calendar entry).
    Objects,
    /// The parent collection of a calendar entry: MKCALENDAR, and a PROPPATCH of a mapped property of a calendar. A `set`
    /// key must then be a column of the parent collection that the entry does not map.
    Parent,
}

/// [`call_hook`] for a write to `target`.
///
/// # Errors
/// As [`call_hook`].
pub async fn call_hook_on(
    state: &DavState,
    mapping: &Mapping,
    package: &PackageName,
    event: HookEvent,
    input: Value,
    caller: &User,
    target: HookTarget,
) -> Result<HookAnswer, DavError> {
    let mut input = input;
    if let Value::Object(members) = &mut input {
        members.insert("event".to_string(), Value::from(event.as_str()));
    }
    let Some(pool) = state.cx.pool() else { return Err(failed(state, package, event, "no pool runs")) };
    let answers = match pool.call_registry_of(HOOKS.name, package, &input, Some(caller)).await {
        Ok(answers) => answers,
        Err(error) => return Err(failed(state, package, event, error.code())),
    };
    let Some(answer) = answers.into_iter().next() else { return Ok(HookAnswer::default()) };
    let value = match answer.outcome {
        EntryOutcome::Answered(value) => value,
        other => return Err(failed(state, package, event, other.code().unwrap_or("registry_entry_failed"))),
    };
    let answer = match read_answer(event, &value) {
        Ok(answer) => answer,
        Err(Unusable::Refused(error)) => return Err(error),
        Err(Unusable::Failed(cause)) => return Err(failed(state, package, event, &cause)),
    };
    if let Some(cause) = index_fault(input.get("kind").and_then(Value::as_str), &answer.index) {
        return Err(failed(state, package, event, &cause));
    }
    if !answer.set.is_empty() {
        let Some((mapped, collection)) = mapped_columns(mapping, &input, target) else {
            return Err(failed(state, package, event, "the input names no entry of the mapping"));
        };
        let Some(columns) = columns_of(state, &collection).await else {
            return Err(failed(state, package, event, "the fields of the object collection cannot be read"));
        };
        if let Some(cause) = set_fault(&answer.set, &mapped, &columns) {
            return Err(failed(state, package, event, &cause));
        }
    }
    Ok(answer)
}

/// Why a result of a hook gives no answer.
#[derive(Debug, PartialEq)]
enum Unusable {
    /// The hook refused: `HookRefused`.
    Refused(DavError),
    /// The result is a failure, with its cause for the log.
    Failed(String),
}

/// The answer of the checked result `value` of `event`: a refusal, or `set` and `index` when the event takes them.
fn read_answer(event: HookEvent, value: &Value) -> Result<HookAnswer, Unusable> {
    if let Some(refuse) = value.get("refuse") {
        let status = refuse.get("status").and_then(Value::as_u64).and_then(|status| u16::try_from(status).ok()).unwrap_or(500);
        let reason = refuse.get("reason").and_then(Value::as_str).unwrap_or_default().to_string();
        return Err(Unusable::Refused(DavError::HookRefused { status, reason }));
    }
    let part = |key: &str| value.get(key).and_then(Value::as_object).cloned().unwrap_or_default();
    let (set, index) = (part("set"), part("index"));
    if !set.is_empty() && !event.takes_set() {
        return Err(Unusable::Failed(format!("the result has set, which the event {} does not take", event.as_str())));
    }
    if !index.is_empty() && !event.takes_index() {
        return Err(Unusable::Failed(format!("the result has index, which the event {} does not take", event.as_str())));
    }
    Ok(HookAnswer { set, index })
}

/// The cause of a failure when the `index` of a `read` result (S8) has a key that is not an index key of the entry kind
/// `kind`, or a value of another type than its index column: a text (or null), a date in ms (`start` and `end` never
/// null), a bool, a component name, or a card kind (`individual` or `group`). An empty `index` has no fault. A file entry
/// has no index keys.
fn index_fault(kind: Option<&str>, index: &Map<String, Value>) -> Option<String> {
    let fits = |key: &str, value: &Value| match (kind, key) {
        (Some(KIND_ADDRESSBOOKS), "uid") => value.is_string(),
        (Some(KIND_ADDRESSBOOKS), "kind") => matches!(value.as_str(), Some("individual" | "group")),
        (Some(KIND_ADDRESSBOOKS), "fullName" | "givenName" | "familyName" | "email" | "phone" | "org" | "title" | "note") => {
            value.is_string() || value.is_null()
        }
        (Some(KIND_CALENDARS), "uid") => value.is_string(),
        (Some(KIND_CALENDARS), "component") => matches!(value.as_str(), Some("VEVENT" | "VTODO")),
        (Some(KIND_CALENDARS), "summary" | "description" | "location" | "tz" | "rrule" | "status" | "transp" | "organizer") => {
            value.is_string() || value.is_null()
        }
        (Some(KIND_CALENDARS), "start" | "end") => value.is_i64(),
        (Some(KIND_CALENDARS), "due" | "recurrenceEnd") => value.is_i64() || value.is_null(),
        (Some(KIND_CALENDARS), "allDay") => value.is_boolean(),
        _ => false,
    };
    index
        .iter()
        .find(|(key, value)| !fits(key, value))
        .map(|(key, _)| format!("the result has the index value {key} of a wrong key or type"))
}

/// The cause of a failure when `set` names a key that is not a column of the object collection (`columns`), or a column
/// that the entry maps (spec 9.5).
fn set_fault(set: &Map<String, Value>, mapped: &BTreeSet<String>, columns: &BTreeSet<String>) -> Option<String> {
    if let Some(key) = set.keys().find(|key| !columns.contains(key.as_str())) {
        return Some(format!("the result sets {key}, which is not a column of the object collection"));
    }
    set.keys().find(|key| mapped.contains(key.as_str())).map(|column| format!("the result sets the mapped column {column}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// `set` is for `beforeWrite` only and `index` for `read` only; each twin passes.
    #[test]
    fn each_event_takes_only_its_keys() {
        let set = json!({ "ok": true, "set": { "tag": "x" } });
        let index = json!({ "ok": true, "index": { "summary": "x" } });
        assert_eq!(read_answer(HookEvent::BeforeWrite, &set).map(|answer| answer.set.len()), Ok(1));
        assert_eq!(read_answer(HookEvent::Read, &index).map(|answer| answer.index.len()), Ok(1));
        for event in [HookEvent::BeforeDelete, HookEvent::Read, HookEvent::Delivered] {
            assert!(matches!(read_answer(event, &set), Err(Unusable::Failed(_))), "{event:?} with set");
        }
        for event in [HookEvent::BeforeWrite, HookEvent::BeforeDelete, HookEvent::Delivered] {
            assert!(matches!(read_answer(event, &index), Err(Unusable::Failed(_))), "{event:?} with index");
        }
        assert_eq!(read_answer(HookEvent::BeforeDelete, &json!({ "ok": true })), Ok(HookAnswer::default()));
    }

    #[test]
    fn a_refusal_gives_its_status_and_reason() {
        let refused = read_answer(HookEvent::BeforeWrite, &json!({ "refuse": { "status": 409, "reason": "taken" } }));
        assert_eq!(refused, Err(Unusable::Refused(DavError::HookRefused { status: 409, reason: "taken".to_string() })));
    }

    /// A `set` key that the entry maps is a failure; another column passes.
    #[test]
    fn a_mapped_column_cannot_be_set() {
        let mapped: BTreeSet<String> = ["id", "parent", "name"].into_iter().map(String::from).collect();
        let columns: BTreeSet<String> = ["id", "parent", "name", "tag"].into_iter().map(String::from).collect();
        let of = |value: Value| value.as_object().cloned().unwrap();
        assert!(set_fault(&of(json!({ "name": "x" })), &mapped, &columns).is_some_and(|cause| cause.contains("name")));
        assert!(set_fault(&of(json!({ "id": "x" })), &mapped, &columns).is_some());
        assert_eq!(set_fault(&of(json!({ "tag": "x" })), &mapped, &columns), None);
    }

    /// S8 (Task 6): each `index` value of a `read` result has the type of its index key; an unknown key, a key of no
    /// calendar entry, and a value of another type are a failure. The twin, values of each type, passes.
    #[test]
    fn index_values_are_checked_by_type() {
        let of = |value: Value| value.as_object().cloned().unwrap();
        let good = of(json!({
            "uid": "u", "component": "VTODO", "summary": "Busy", "tz": null, "start": 1, "end": 2, "due": null,
            "recurrenceEnd": 3, "allDay": true,
        }));
        assert_eq!(index_fault(Some(KIND_CALENDARS), &good), None);
        assert_eq!(index_fault(Some(KIND_CALENDARS), &Map::new()), None);
        for bad in [
            json!({ "start": "soon" }),
            json!({ "start": null }),
            json!({ "summary": 1 }),
            json!({ "allDay": "yes" }),
            json!({ "component": "VJOURNAL" }),
            json!({ "raw": "BEGIN:VCALENDAR" }),
        ] {
            assert!(index_fault(Some(KIND_CALENDARS), &of(bad.clone())).is_some(), "{bad}");
        }
        assert!(index_fault(Some(KIND_FILES), &of(json!({ "summary": "x" }))).is_some(), "a file entry has no index");
    }

    /// dav-4 Task 3: the index keys of a card have the types of their columns; a calendar key, a kind that is not
    /// `individual` or `group`, and a value of another type are a failure. The twin, a value of each key, passes.
    #[test]
    fn card_index_values_are_checked_by_type() {
        let of = |value: Value| value.as_object().cloned().unwrap();
        let good = of(json!({
            "uid": "u", "kind": "group", "fullName": "Busy", "givenName": null, "familyName": "F", "email": "e@x.test",
            "phone": null, "org": "O", "title": null, "note": "n",
        }));
        assert_eq!(index_fault(Some(KIND_ADDRESSBOOKS), &good), None);
        for bad in [json!({ "kind": "robot" }), json!({ "summary": "x" }), json!({ "fullName": 1 }), json!({ "uid": null })] {
            assert!(index_fault(Some(KIND_ADDRESSBOOKS), &of(bad.clone())).is_some(), "{bad}");
        }
        assert!(index_fault(Some(KIND_CALENDARS), &of(json!({ "fullName": "x" }))).is_some(), "a calendar has no fullName");
    }

    /// Spec 9.5 (fix round 1, M4): a `set` key must be a column of the object collection; the twin is a column.
    #[test]
    fn a_set_key_must_be_a_column() {
        let mapped: BTreeSet<String> = ["id", "name"].into_iter().map(String::from).collect();
        let columns: BTreeSet<String> = ["id", "name", "tag"].into_iter().map(String::from).collect();
        let of = |value: Value| value.as_object().cloned().unwrap();
        let fault = set_fault(&of(json!({ "tag": "x", "nope": 1 })), &mapped, &columns);
        assert!(fault.is_some_and(|cause| cause.contains("nope") && cause.contains("not a column")));
        assert_eq!(set_fault(&of(json!({ "tag": "x" })), &mapped, &columns), None);
    }
}
