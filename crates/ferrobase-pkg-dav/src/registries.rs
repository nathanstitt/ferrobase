//! The four registries of the package (spec 9.1 to 9.5) and the check of the JSON shape of each value. Each check is a
//! pure function of the value, and each fault gives the path of the key at fault.

use std::time::Duration;

use ferrobase_data::CollectionName;
use ferrobase_js::{Cardinality, RegistryDecl, RegistryForm, ValueFault};
use serde_json::Value;

/// The most bytes of a field name, a column name or a collection address.
const MAX_FIELD_BYTES: usize = 64;

/// The most aliases of an entry.
const MAX_ALIASES: usize = 4;

/// The data registry `dav.calendars` (spec 9.2): each entry is one object.
pub const CALENDARS: RegistryDecl = RegistryDecl {
    name: "dav.calendars",
    form: RegistryForm::Data,
    cardinality: Cardinality::Many,
    check: check_calendar,
    limit: Duration::ZERO,
    max_entries: 16,
    failure: "a data entry is never called",
};

/// The data registry `dav.addressbooks` (spec 9.3): each entry is one object.
pub const ADDRESSBOOKS: RegistryDecl = RegistryDecl {
    name: "dav.addressbooks",
    form: RegistryForm::Data,
    cardinality: Cardinality::Many,
    check: check_addressbook,
    limit: Duration::ZERO,
    max_entries: 16,
    failure: "a data entry is never called",
};

/// The data registry `dav.files` (spec 9.4): each entry is one object.
pub const FILES: RegistryDecl = RegistryDecl {
    name: "dav.files",
    form: RegistryForm::Data,
    cardinality: Cardinality::Many,
    check: check_files,
    limit: Duration::ZERO,
    max_entries: 16,
    failure: "a data entry is never called",
};

/// The function registry `dav.hooks` (spec 9.5): one function for each package. A call that fails gives a 500 with an
/// error id and writes nothing.
pub const HOOKS: RegistryDecl = RegistryDecl {
    name: "dav.hooks",
    form: RegistryForm::Function,
    cardinality: Cardinality::One,
    check: check_hook,
    limit: Duration::from_secs(5),
    max_entries: 64,
    failure: "the request answers 500 with an error id and nothing is written",
};

/// The check of one part of a value, with the path of that part.
type Part = fn(&Value, &str) -> Result<(), ValueFault>;

/// One key of an object: its name, whether it must be there, and the check of its value.
struct Key {
    name: &'static str,
    required: bool,
    part: Part,
}

const fn required(name: &'static str, part: Part) -> Key {
    Key { name, required: true, part }
}

const fn optional(name: &'static str, part: Part) -> Key {
    Key { name, required: false, part }
}

const CALENDAR: &[Key] = &[
    required("name", entry_name),
    required("parent", calendar_parent),
    required("objects", calendar_objects),
    required("components", components),
    optional("aliases", aliases),
    optional("schedulingDefault", flag),
];

const CALENDAR_PARENT: &[Key] = &[
    required("collection", collection),
    required("owner", field),
    optional("members", calendar_members),
    optional("name", field),
    optional("description", field),
    optional("color", field),
    optional("timezone", field),
    optional("order", field),
    optional("deletedAt", field),
];

const CALENDAR_MEMBERS: &[Key] =
    &[required("collection", collection), required("parent", field), required("user", field), optional("color", field)];

const CALENDAR_OBJECTS: &[Key] = &[
    required("collection", collection),
    required("parent", field),
    required("raw", field),
    required("mark", field),
    required("href", field),
    optional("deletedAt", field),
    optional("modified", field),
    required("index", calendar_index),
];

const CALENDAR_INDEX: &[Key] = &[
    required("uid", field),
    required("component", field),
    required("start", field),
    required("end", field),
    required("allDay", field),
    required("recurrenceEnd", field),
    optional("summary", field),
    optional("description", field),
    optional("location", field),
    optional("tz", field),
    optional("rrule", field),
    optional("status", field),
    optional("due", field),
    optional("transp", field),
    optional("organizer", field),
];

const ADDRESSBOOK: &[Key] = &[
    required("name", entry_name),
    required("parent", addressbook_parent),
    required("objects", addressbook_objects),
    optional("versions", versions),
    optional("aliases", aliases),
];

const ADDRESSBOOK_PARENT: &[Key] = &[
    required("collection", collection),
    required("owner", field),
    optional("members", addressbook_members),
    optional("name", field),
    optional("description", field),
    optional("deletedAt", field),
];

const ADDRESSBOOK_MEMBERS: &[Key] = &[required("collection", collection), required("parent", field), required("user", field)];

const ADDRESSBOOK_OBJECTS: &[Key] = &[
    required("collection", collection),
    required("parent", field),
    required("raw", field),
    required("mark", field),
    required("href", field),
    optional("deletedAt", field),
    optional("modified", field),
    required("index", addressbook_index),
];

const ADDRESSBOOK_INDEX: &[Key] = &[
    required("uid", field),
    optional("fullName", field),
    optional("givenName", field),
    optional("familyName", field),
    optional("email", field),
    optional("phone", field),
    optional("org", field),
    optional("title", field),
    optional("note", field),
    optional("kind", field),
];

const FILES_ENTRY: &[Key] = &[required("name", entry_name), required("items", files_items), optional("aliases", aliases)];

const FILES_ITEMS: &[Key] = &[
    required("collection", collection),
    required("parent", field),
    required("name", field),
    required("folder", field),
    required("file", field),
    required("owner", field),
    optional("members", files_members),
    optional("deletedAt", field),
    optional("modified", field),
];

const FILES_MEMBERS: &[Key] = &[required("collection", collection), required("item", field), required("user", field)];

const HOOK_OK: &[Key] = &[required("ok", ok_true), optional("set", object), optional("index", object)];

const HOOK_REFUSE: &[Key] = &[required("status", refuse_status), required("reason", refuse_reason)];

fn check_calendar(value: &Value) -> Result<(), ValueFault> {
    shape(value, "$", CALENDAR)
}

fn check_addressbook(value: &Value) -> Result<(), ValueFault> {
    shape(value, "$", ADDRESSBOOK)
}

fn check_files(value: &Value) -> Result<(), ValueFault> {
    shape(value, "$", FILES_ENTRY)
}

/// A result is `{ ok: true, set?, index? }` or `{ refuse: { status, reason } }`, and nothing else.
fn check_hook(value: &Value) -> Result<(), ValueFault> {
    match value.as_object() {
        Some(object) if object.contains_key("refuse") => {
            if let Some(other) = object.keys().find(|key| *key != "refuse") {
                return Err(ValueFault::new(join("$", other), "cannot come with refuse"));
            }
            shape(&object["refuse"], "$.refuse", HOOK_REFUSE)
        }
        _ => shape(value, "$", HOOK_OK),
    }
}

fn join(path: &str, key: &str) -> String {
    format!("{path}.{key}")
}

/// Checks that `value` is an object with the keys of `keys` and no other, and checks each value.
fn shape(value: &Value, path: &str, keys: &[Key]) -> Result<(), ValueFault> {
    let Some(object) = value.as_object() else {
        return Err(ValueFault::new(path, "is not an object"));
    };
    if let Some(unknown) = object.keys().find(|name| !keys.iter().any(|key| key.name == name.as_str())) {
        return Err(ValueFault::new(join(path, unknown), "is not a key of this object"));
    }
    for key in keys {
        let at = join(path, key.name);
        match object.get(key.name) {
            Some(part) => (key.part)(part, &at)?,
            None if key.required => return Err(ValueFault::new(at, "is missing")),
            None => {}
        }
    }
    Ok(())
}

fn calendar_parent(value: &Value, path: &str) -> Result<(), ValueFault> {
    shape(value, path, CALENDAR_PARENT)
}

fn calendar_members(value: &Value, path: &str) -> Result<(), ValueFault> {
    shape(value, path, CALENDAR_MEMBERS)
}

fn calendar_objects(value: &Value, path: &str) -> Result<(), ValueFault> {
    shape(value, path, CALENDAR_OBJECTS)
}

fn calendar_index(value: &Value, path: &str) -> Result<(), ValueFault> {
    shape(value, path, CALENDAR_INDEX)
}

fn addressbook_parent(value: &Value, path: &str) -> Result<(), ValueFault> {
    shape(value, path, ADDRESSBOOK_PARENT)
}

fn addressbook_members(value: &Value, path: &str) -> Result<(), ValueFault> {
    shape(value, path, ADDRESSBOOK_MEMBERS)
}

fn addressbook_objects(value: &Value, path: &str) -> Result<(), ValueFault> {
    shape(value, path, ADDRESSBOOK_OBJECTS)
}

fn addressbook_index(value: &Value, path: &str) -> Result<(), ValueFault> {
    shape(value, path, ADDRESSBOOK_INDEX)
}

fn files_items(value: &Value, path: &str) -> Result<(), ValueFault> {
    shape(value, path, FILES_ITEMS)
}

fn files_members(value: &Value, path: &str) -> Result<(), ValueFault> {
    shape(value, path, FILES_MEMBERS)
}

/// A name of a field, a column or a collection: a text of 1 to 64 bytes.
fn field(value: &Value, path: &str) -> Result<(), ValueFault> {
    match value.as_str() {
        Some(text) if (1..=MAX_FIELD_BYTES).contains(&text.len()) => Ok(()),
        _ => Err(ValueFault::new(path, "is not a text of 1 to 64 bytes")),
    }
}

/// The address of a collection of a package: `<package>/<name>`.
fn collection(value: &Value, path: &str) -> Result<(), ValueFault> {
    field(value, path)?;
    let address = value.as_str().unwrap_or_default();
    if address.contains('/') && CollectionName::parse(address).is_ok() {
        return Ok(());
    }
    Err(ValueFault::new(path, "is not the address of a collection: <package>/<name>"))
}

/// The name of an entry: `^[a-z][a-z0-9-]{0,31}$`, not `inbox` or `outbox` (the two folders of scheduling).
fn entry_name(value: &Value, path: &str) -> Result<(), ValueFault> {
    let Some(name) = value.as_str() else {
        return Err(ValueFault::new(path, "is not a text"));
    };
    let mut bytes = name.bytes();
    let shape_ok = name.len() <= 32
        && bytes.next().is_some_and(|first| first.is_ascii_lowercase())
        && bytes.all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-');
    if !shape_ok {
        return Err(ValueFault::new(path, "must match ^[a-z][a-z0-9-]{0,31}$"));
    }
    if name == "inbox" || name == "outbox" {
        return Err(ValueFault::new(path, "cannot be inbox or outbox: the scheduling folders have these names"));
    }
    Ok(())
}

/// A non-empty list of texts, each one of `allowed`.
fn subset(value: &Value, path: &str, allowed: &[&str]) -> Result<(), ValueFault> {
    let words = || allowed.join(", ");
    let Some(items) = value.as_array().filter(|items| !items.is_empty()) else {
        return Err(ValueFault::new(path, format!("is not a list that has at least one of: {}", words())));
    };
    if items.iter().all(|item| item.as_str().is_some_and(|text| allowed.contains(&text))) {
        return Ok(());
    }
    Err(ValueFault::new(path, format!("has a value that is not one of: {}", words())))
}

/// The components that `dav` serves. VJOURNAL is not served.
fn components(value: &Value, path: &str) -> Result<(), ValueFault> {
    subset(value, path, &["VEVENT", "VTODO"])
}

/// The versions of vCard that `dav` writes.
fn versions(value: &Value, path: &str) -> Result<(), ValueFault> {
    subset(value, path, &["3.0", "4.0"])
}

/// At most 4 aliases; each one is `/` and one segment of 2 to 32 bytes of `[a-z0-9-]` (spec 10.3), and not `/dav`.
fn aliases(value: &Value, path: &str) -> Result<(), ValueFault> {
    let Some(items) = value.as_array() else {
        return Err(ValueFault::new(path, "is not a list"));
    };
    if items.len() > MAX_ALIASES {
        return Err(ValueFault::new(path, "has more than 4 aliases"));
    }
    for (index, item) in items.iter().enumerate() {
        let at = format!("{path}[{index}]");
        let segment = item.as_str().and_then(|text| text.strip_prefix('/'));
        let fits = segment.is_some_and(|segment| {
            (2..=32).contains(&segment.len())
                && segment.bytes().all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
        });
        if !fits {
            return Err(ValueFault::new(at, "is not / and one segment of 2 to 32 bytes of a-z, 0-9 and -"));
        }
        if segment == Some("dav") {
            return Err(ValueFault::new(at, "cannot be /dav"));
        }
    }
    Ok(())
}

fn flag(value: &Value, path: &str) -> Result<(), ValueFault> {
    match value {
        Value::Bool(_) => Ok(()),
        _ => Err(ValueFault::new(path, "is not a bool")),
    }
}

fn object(value: &Value, path: &str) -> Result<(), ValueFault> {
    match value {
        Value::Object(_) => Ok(()),
        _ => Err(ValueFault::new(path, "is not an object")),
    }
}

fn ok_true(value: &Value, path: &str) -> Result<(), ValueFault> {
    match value {
        Value::Bool(true) => Ok(()),
        _ => Err(ValueFault::new(path, "is not true")),
    }
}

/// A refusal of a hook has the status 403, 409 or 507.
fn refuse_status(value: &Value, path: &str) -> Result<(), ValueFault> {
    match value.as_u64() {
        Some(403 | 409 | 507) => Ok(()),
        _ => Err(ValueFault::new(path, "is not 403, 409 or 507")),
    }
}

fn refuse_reason(value: &Value, path: &str) -> Result<(), ValueFault> {
    match value.as_str() {
        Some(text) if (1..=200).contains(&text.chars().count()) => Ok(()),
        _ => Err(ValueFault::new(path, "is not a text of 1 to 200 characters")),
    }
}
