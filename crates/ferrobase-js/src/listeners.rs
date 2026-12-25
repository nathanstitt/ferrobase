//! `listeners.define` at load (part 3c-2, spec 7 and 8.2): the checks of a definition, and the check that the package
//! has the `listen` grant for each listener that it defines (plan 3c-2, rulings 2, 8, 9 and 10).
use std::collections::BTreeMap;
use std::time::Duration;

use ferrobase_data::{PackageGrants, PackageName, is_listener_name};
use serde_json::Value;

use crate::LoadError;
use crate::table::{MAX_ADDRESS_BYTES, RawRegistration, refuse_with, shown};

/// The most listeners that one package defines (plan 3c-2, ruling 9).
pub const MAX_LISTENERS_PER_PACKAGE: usize = 16;

/// The longest line without its end, in bytes, when the definition gives no `maxLine`.
pub const DEFAULT_MAX_LINE: usize = 8 * 1024;

/// The largest `maxLine`, in bytes.
pub const MAX_MAX_LINE: usize = 64 * 1024;

/// The longest frame of the forms `bytes` and `until`, in bytes, when the definition gives no `maxFrame`.
pub const DEFAULT_MAX_FRAME: usize = 1024 * 1024;

/// The largest `maxFrame`, in bytes.
pub const MAX_MAX_FRAME: usize = 8 * 1024 * 1024;

/// The longest time with no complete frame when the definition gives no `idleMs`.
pub const DEFAULT_IDLE: Duration = Duration::from_secs(5 * 60);

/// The shortest `idleMs`.
pub const MIN_IDLE: Duration = Duration::from_secs(1);

/// The longest `idleMs`.
pub const MAX_IDLE: Duration = Duration::from_secs(60 * 60);

/// The longest `closeReply`, in bytes of UTF-8.
pub const MAX_CLOSE_REPLY: usize = 512;

/// The checked options of one listener.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListenerOptions {
    /// The port that the listener asks for. The operator can bind it on another one.
    pub port: u16,
    /// The longest line without its end, in bytes.
    pub max_line: usize,
    /// The longest frame of the forms `bytes` and `until`, in bytes.
    pub max_frame: usize,
    /// The longest time with no complete frame.
    pub idle: Duration,
    /// The bytes that the server sends before each close that it starts; empty for none.
    pub close_reply: Vec<u8>,
    /// True when the definition has an `onConnect`.
    pub has_connect: bool,
}

/// One listener of `listeners.define`, checked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListenerEntry {
    /// The package that defines the listener: the package of the module that called `listeners.define`.
    pub package: PackageName,
    /// The full name `<package>.<name>`.
    pub name: String,
    /// The checked options.
    pub options: ListenerOptions,
    /// The index of the registration in the table (`Registrations::all`): the handlers of the listener in the runtime.
    pub index: usize,
}

impl ListenerEntry {
    /// The part of the name after `<package>.`: the name that a `listen` grant gives.
    #[must_use]
    pub fn short_name(&self) -> &str {
        self.name.split_once('.').map_or(self.name.as_str(), |(_, short)| short)
    }
}

/// The checks of one `listeners.define` call: the name, the handlers and each option. `taken` holds the listeners of
/// the calls before this one.
///
/// # Errors
/// `LoadError::Registration` with the code `listener_definition`; the message names the listener and the option.
pub(crate) fn check_definition(
    raw: &RawRegistration,
    index: usize,
    taken: &BTreeMap<String, ListenerEntry>,
) -> Result<ListenerEntry, LoadError> {
    let position = raw.position.as_str();
    let refused = |message: String| refuse_with(DEFINITION, format!("{FUNCTION}: {message}"), position);
    if raw.too_long == Some("name") {
        return Err(refused(format!("the name is longer than {MAX_ADDRESS_BYTES} bytes")));
    }
    let Some(name) = raw.name.as_deref() else {
        return Err(refused("the name is not a text".to_string()));
    };
    let Some((package, short)) = name.split_once('.') else {
        return Err(refused(format!("the name `{}` is not `<package>.<name>`", shown(name))));
    };
    // The package part is the package of the module that called, whatever the text says (ruling 2).
    if package != raw.package.as_str() {
        return Err(refused(format!(
            "the name `{}` must start with `{}.`, the package of the module that defines it",
            shown(name),
            raw.package
        )));
    }
    if !is_listener_name(short) {
        return Err(refused(format!(
            "the name `{}` is not valid: the part after the dot must match ^[a-z][a-z0-9-]{{0,31}}$",
            shown(name)
        )));
    }
    // From here the name is valid, so a message shows it with no escape.
    let option = |message: &str| refused(format!("the listener `{name}`: {message}"));
    if taken.contains_key(name) {
        return Err(refused(format!("the listener `{name}` is defined twice")));
    }
    if taken.values().filter(|entry| entry.package == raw.package).count() >= MAX_LISTENERS_PER_PACKAGE {
        return Err(refused(format!(
            "the listener `{name}` is one too many: the package {} defines at most {MAX_LISTENERS_PER_PACKAGE} listeners",
            raw.package
        )));
    }
    if !raw.function {
        return Err(option("onFrame must be a function"));
    }
    // Only a long `closeReply` can make the options longer than their limit: each other value is a number or a boolean.
    if raw.too_long == Some("payload") {
        return Err(option(&format!("closeReply must be at most {MAX_CLOSE_REPLY} bytes of UTF-8")));
    }
    // Rust trusts no text of the JS half: the options are parsed again and each value is checked.
    let Some(Value::Object(given)) = raw.payload.as_deref().and_then(|text| ferrobase_json::from_str::<Value>(text).ok()) else {
        return Err(option("the options are not JSON"));
    };
    let port = whole(&given, "port", 1, u64::from(u16::MAX), None)
        .and_then(|port| u16::try_from(port).ok())
        .ok_or_else(|| option("port must be a whole number from 1 to 65535"))?;
    let max_line = whole(&given, "maxLine", 1, as_u64(MAX_MAX_LINE), Some(as_u64(DEFAULT_MAX_LINE)))
        .and_then(|bytes| usize::try_from(bytes).ok())
        .ok_or_else(|| option(&format!("maxLine must be a whole number of bytes from 1 to {MAX_MAX_LINE}")))?;
    let max_frame = whole(&given, "maxFrame", 1, as_u64(MAX_MAX_FRAME), Some(as_u64(DEFAULT_MAX_FRAME)))
        .and_then(|bytes| usize::try_from(bytes).ok())
        .ok_or_else(|| option(&format!("maxFrame must be a whole number of bytes from 1 to {MAX_MAX_FRAME}")))?;
    let (min_idle, max_idle, default_idle) = (millis(MIN_IDLE), millis(MAX_IDLE), millis(DEFAULT_IDLE));
    let idle = whole(&given, "idleMs", min_idle, max_idle, Some(default_idle))
        .map(Duration::from_millis)
        .ok_or_else(|| option(&format!("idleMs must be a whole number of milliseconds from {min_idle} to {max_idle}")))?;
    let close_reply = match given.get("closeReply") {
        None => Vec::new(),
        Some(Value::String(text)) if text.len() <= MAX_CLOSE_REPLY => text.as_bytes().to_vec(),
        Some(Value::String(_)) => return Err(option(&format!("closeReply must be at most {MAX_CLOSE_REPLY} bytes of UTF-8"))),
        Some(_) => return Err(option("closeReply must be a text")),
    };
    let has_connect = match given.get("hasConnect") {
        Some(Value::Bool(flag)) => *flag,
        _ => return Err(option("onConnect must be a function or absent")),
    };
    Ok(ListenerEntry {
        package: raw.package.clone(),
        name: name.to_string(),
        options: ListenerOptions { port, max_line, max_frame, idle, close_reply, has_connect },
        index,
    })
}

/// The check that each package has the `listen` grant for each listener that it defines (plan 3c-2, ruling 8).
/// `listeners` is in the order of the calls; `position` gives the position of the registration at an index.
///
/// # Errors
/// `LoadError::Registration` with the code `capability_missing` for the first listener with no grant.
pub(crate) fn check_grants<'a>(
    listeners: impl Iterator<Item = &'a ListenerEntry>,
    grants: &PackageGrants,
    position: impl Fn(usize) -> String,
) -> Result<(), LoadError> {
    for entry in listeners {
        // One name at a time, in the order of the calls, so that the first listener with no grant is the one named.
        if grants.check_listeners(&entry.package, &[entry.short_name().to_string()]).is_err() {
            return Err(refuse_with(
                "capability_missing",
                format!("{FUNCTION}: the package {} has no `listen` grant for the listener `{}`", entry.package, entry.name),
                &position(entry.index),
            ));
        }
    }
    Ok(())
}

/// The name of the function in a message.
const FUNCTION: &str = "listeners.define";

/// The code of a refused definition (plan 3c-2, ruling 9).
const DEFINITION: &str = "listener_definition";

/// The value of `key` as a whole number from `low` to `high`; `default` when the key is absent. `None` for a value
/// that is not such a number (a text, null, a fraction, a number out of the range), and for an absent key with no
/// default.
fn whole(given: &serde_json::Map<String, Value>, key: &str, low: u64, high: u64, default: Option<u64>) -> Option<u64> {
    match given.get(key) {
        None => default,
        Some(value) => value.as_u64().filter(|number| (low..=high).contains(number)),
    }
}

fn as_u64(bytes: usize) -> u64 {
    u64::try_from(bytes).unwrap_or(u64::MAX)
}

fn millis(time: Duration) -> u64 {
    u64::try_from(time.as_millis()).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use ferrobase_data::PackageName;

    use super::check_definition;
    use crate::LoadError;
    use crate::table::{RawRegistration, RegistrationKind};

    fn raw(payload: Option<&str>) -> RawRegistration {
        RawRegistration {
            package: PackageName::parse("notes").unwrap(),
            kind: RegistrationKind::Listener,
            collection: None,
            operation: None,
            job: None,
            name: Some("notes.hello".to_string()),
            spec: None,
            payload: payload.map(ToString::to_string),
            attempts: None,
            concurrency: None,
            method: None,
            path: None,
            public: None,
            stream: None,
            scope: None,
            function: true,
            position: "server/notes.js:1:1".to_string(),
            too_long: None,
        }
    }

    /// LD1: a payload that is no JSON object is refused: `server_module.js` never sends one, and Rust does not trust it.
    /// The twin: the same registration with an object loads.
    #[test]
    fn options_that_are_no_json_object_are_refused() {
        for payload in [None, Some("{"), Some("[1]"), Some("7")] {
            match check_definition(&raw(payload), 0, &BTreeMap::new()) {
                Err(LoadError::Registration { code, message, .. }) => {
                    assert_eq!(code, "listener_definition", "{payload:?}");
                    assert_eq!(message, "listeners.define: the listener `notes.hello`: the options are not JSON", "{payload:?}");
                }
                other => panic!("{payload:?}: {other:?}"),
            }
        }
        let entry = check_definition(&raw(Some(r#"{"port":7000,"hasConnect":false}"#)), 0, &BTreeMap::new()).unwrap();
        assert_eq!(entry.options.port, 7000);
    }
}
