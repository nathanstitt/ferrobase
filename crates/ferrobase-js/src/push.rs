//! `push` of server code (plan 1e-7, Task 9; ruling 14): the side request `push.send`, which hands one message and its
//! devices to the push service of the pool.
//!
//! The JS half sends only primitive values in an object with no prototype (`web/push.js`); `users`, `devices` and `data`
//! go as JSON text of a copy with no prototype. This half reads each field again and trusts none. The finer rules of the
//! message (ruling 10) are the rules of the service. No id, title, body or data value goes into a log line, an error
//! message or a `Debug` text.
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::future::Future;
use std::pin::Pin;

use ferrobase_data::is_ulid;
use serde_json::{Value, json};

use crate::side::{SideContext, Taken, error_message, unavailable_here};

/// The most users of a send.
const MAX_USERS: usize = 100;
/// The most devices of a send.
const MAX_DEVICES: usize = 500;
/// The most bytes of a title (ruling 10). The service checks the finer rules; these bounds keep a huge text from leaving
/// the call.
const MAX_TITLE_BYTES: usize = 256;
/// The most bytes of a body.
const MAX_BODY_BYTES: usize = 2048;
/// The most bytes of a sound name.
const MAX_SOUND_BYTES: usize = 64;
/// The most bytes of a collapse key.
const MAX_COLLAPSE_KEY_BYTES: usize = 64;
/// The most bytes of a tag.
const MAX_TAG_BYTES: usize = 64;
/// The most pairs of `data`.
const MAX_DATA_PAIRS: usize = 64;
/// The most bytes of text (keys and values) of `data`.
const MAX_DATA_BYTES: usize = 16 * 1024;
/// The longest JSON text of a list of ids: 500 ids of 26 characters, with quotes and commas, fit in it. No longer text is parsed.
const MAX_LIST_TEXT_BYTES: usize = 32 * 1024;
/// The longest JSON text of `data`: 16 KiB of text with each byte escaped as `\u00XX`, and the quotes. No longer text is parsed.
const MAX_DATA_TEXT_BYTES: usize = 6 * MAX_DATA_BYTES + 64 * 8;

/// The devices of a send.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppPushTarget {
    /// 1 to 100 ids of users: each device of each user.
    Users(Vec<String>),
    /// 1 to 500 ids of devices.
    Devices(Vec<String>),
}

/// One send of server code (ruling 14). `Debug` prints the kind of the target and counts only.
#[derive(Clone, PartialEq)]
pub struct AppPushRequest {
    /// The devices.
    pub target: AppPushTarget,
    /// The title of the notification.
    pub title: Option<String>,
    /// The text of the notification.
    pub body: Option<String>,
    /// The data pairs: at most 64 pairs, at most 16 KiB of text.
    pub data: BTreeMap<String, String>,
    /// The badge number of the app icon.
    pub badge: Option<u32>,
    /// The name of the sound.
    pub sound: Option<String>,
    /// The key that makes a later message replace an earlier one.
    pub collapse_key: Option<String>,
    /// The tag that makes a later shown notification replace an earlier one.
    pub tag: Option<String>,
    /// The seconds that the service keeps the message for a device that is off.
    pub ttl_seconds: Option<u32>,
}

impl fmt::Debug for AppPushRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (kind, count) = match &self.target {
            AppPushTarget::Users(ids) => ("users", ids.len()),
            AppPushTarget::Devices(ids) => ("devices", ids.len()),
        };
        f.debug_struct("AppPushRequest")
            .field("target", &kind)
            .field("count", &count)
            .field("data_pairs", &self.data.len())
            .finish_non_exhaustive()
    }
}

/// The end of the send to one device.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PushResult {
    /// The service took the message.
    Sent,
    /// The message did not reach the service, or the service did not take it.
    Failed,
    /// The service calls the token invalid.
    Gone,
}

/// One device of a send. It holds no token. `Debug` prints no id.
#[derive(Clone, PartialEq, Eq)]
pub struct AppPushDevice {
    /// The id of the device row.
    pub id: String,
    /// The id of its user.
    pub user: String,
    /// `ios`, `android` or `unknown`.
    pub platform: &'static str,
    /// What became of the message.
    pub result: PushResult,
    /// The fixed word of the failure, or `unregistered` or `bad_token`; `None` for `Sent`.
    pub reason: Option<&'static str>,
    /// True when this call disabled the row.
    pub disabled: bool,
}

impl fmt::Debug for AppPushDevice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AppPushDevice")
            .field("platform", &self.platform)
            .field("result", &self.result)
            .field("reason", &self.reason)
            .field("disabled", &self.disabled)
            .finish_non_exhaustive()
    }
}

/// The answer of a send.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppPushCounts {
    /// The devices that the service took the message for.
    pub sent: u32,
    /// The devices that failed.
    pub failed: u32,
    /// The devices that the service disabled in this call.
    pub disabled: u32,
    /// Each device that the send tried, in the order in which the devices were read.
    pub devices: Vec<AppPushDevice>,
}

/// A refusal: a code that server code sees and a message with no value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppPushRefusal {
    /// The error code that server code sees.
    pub code: &'static str,
    /// The message that server code sees. It holds no id, title, body or data value.
    pub message: String,
}

/// The work of one send.
pub type AppPushFuture = Pin<Box<dyn Future<Output = Result<AppPushCounts, AppPushRefusal>> + Send + 'static>>;

/// The push service of server code; the binary gives it (`PushService`). The future is `'static`: an implementation keeps
/// its fields in an `Arc` that `send` clones into the future.
pub trait AppPush: Send + Sync {
    /// Sends one message.
    fn send(&self, request: AppPushRequest) -> AppPushFuture;

    /// Removes the devices that `target` names.
    fn remove(&self, target: AppPushTarget) -> AppPushRemoveFuture;
}

/// The work of one remove: how many devices went.
pub type AppPushRemoveFuture = Pin<Box<dyn Future<Output = Result<u64, AppPushRefusal>> + Send + 'static>>;

/// A request that passed the checks that need no service: the work that answers it.
pub(crate) type Work = Pin<Box<dyn Future<Output = String> + Send>>;

fn invalid(message: &str) -> String {
    error_message("invalid_request", message)
}

/// The text field `field` of at most `max` bytes: `None` when it is absent or null, a refusal for any other value or a
/// longer text. A refusal names the field. The text is not copied before its length is checked.
fn optional_text(json: &Value, field: &str, max: usize) -> Result<Option<String>, String> {
    match json.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) if text.len() > max => Err(invalid(&format!("{field} is at most {max} bytes"))),
        Some(Value::String(text)) => Ok(Some(text.clone())),
        Some(_) => Err(invalid(&format!("{field} is a text"))),
    }
}

/// The JSON value that the text field `field` holds, or `None` when the field is absent or null. The text is at most
/// `max_text` bytes: no larger text is parsed.
fn parsed_text(json: &Value, field: &str, max_text: usize) -> Result<Option<Value>, String> {
    let Some(text) = optional_text(json, field, max_text)? else { return Ok(None) };
    ferrobase_json::from_str::<Value>(&text).map(Some).map_err(|_| invalid(&format!("{field} is JSON text")))
}

/// The ids that the list `field` holds: 1 to `max` of them; each id is a ULID, and no id repeats. `None` when the field is
/// absent.
fn ids(json: &Value, field: &str, max: usize) -> Result<Option<Vec<String>>, String> {
    let Some(value) = parsed_text(json, field, MAX_LIST_TEXT_BYTES)? else { return Ok(None) };
    let Some(items) = value.as_array() else { return Err(invalid(&format!("{field} is an array"))) };
    if items.is_empty() || items.len() > max {
        return Err(invalid(&format!("{field} holds 1 to {max} ids")));
    }
    let mut seen = BTreeSet::new();
    let mut ids = Vec::with_capacity(items.len());
    for item in items {
        let Some(id) = item.as_str().filter(|id| is_ulid(id)) else { return Err(invalid(&format!("{field} holds ULIDs"))) };
        if !seen.insert(id) {
            return Err(invalid(&format!("{field} holds an id more than one time")));
        }
        ids.push(id.to_string());
    }
    Ok(Some(ids))
}

/// The target: exactly one of `users` and `devices`.
fn target(json: &Value) -> Result<AppPushTarget, String> {
    match (ids(json, "users", MAX_USERS)?, ids(json, "devices", MAX_DEVICES)?) {
        (Some(users), None) => Ok(AppPushTarget::Users(users)),
        (None, Some(devices)) => Ok(AppPushTarget::Devices(devices)),
        _ => Err(invalid("give users or devices, and not both")),
    }
}

/// The data: an object of at most 64 pairs of texts, at most 16 KiB of text in all (keys and values). Empty when absent.
fn data(json: &Value) -> Result<BTreeMap<String, String>, String> {
    let Some(value) = parsed_text(json, "data", MAX_DATA_TEXT_BYTES)? else { return Ok(BTreeMap::new()) };
    let Some(object) = value.as_object() else { return Err(invalid("data is a JSON object")) };
    if object.len() > MAX_DATA_PAIRS {
        return Err(invalid(&format!("data holds at most {MAX_DATA_PAIRS} pairs")));
    }
    let mut bytes = 0usize;
    let mut pairs = BTreeMap::new();
    for (key, item) in object {
        let Some(item) = item.as_str() else { return Err(invalid("data holds texts only")) };
        bytes = bytes.saturating_add(key.len()).saturating_add(item.len());
        pairs.insert(key.clone(), item.to_string());
    }
    if bytes > MAX_DATA_BYTES {
        return Err(invalid(&format!("data holds at most {MAX_DATA_BYTES} bytes of text")));
    }
    Ok(pairs)
}

/// The integer field `field` (0 to `u32::MAX`), or `None` when it is absent or null.
fn count(json: &Value, field: &str) -> Result<Option<u32>, String> {
    match json.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value
            .as_u64()
            .and_then(|number| u32::try_from(number).ok())
            .map(Some)
            .ok_or_else(|| invalid(&format!("{field} is an integer of 0 or more that fits 32 bits"))),
    }
}

/// Reads the request `text` of `push.send` again, and trusts none of it.
fn read(text: &str) -> Result<AppPushRequest, String> {
    let Some(json) = ferrobase_json::from_str::<Value>(text).ok().filter(Value::is_object) else {
        return Err(invalid("a push request is a JSON object"));
    };
    Ok(AppPushRequest {
        target: target(&json)?,
        title: optional_text(&json, "title", MAX_TITLE_BYTES)?,
        body: optional_text(&json, "body", MAX_BODY_BYTES)?,
        data: data(&json)?,
        badge: count(&json, "badge")?,
        sound: optional_text(&json, "sound", MAX_SOUND_BYTES)?,
        collapse_key: optional_text(&json, "collapseKey", MAX_COLLAPSE_KEY_BYTES)?,
        tag: optional_text(&json, "tag", MAX_TAG_BYTES)?,
        ttl_seconds: count(&json, "ttlSeconds")?,
    })
}

/// The answer of a send.
fn counts_answer(counts: &AppPushCounts) -> String {
    let devices: Vec<Value> = counts.devices.iter().map(device_answer).collect();
    json!({ "sent": counts.sent, "failed": counts.failed, "disabled": counts.disabled, "devices": devices }).to_string()
}

/// One entry of `devices`.
fn device_answer(device: &AppPushDevice) -> Value {
    let result = match device.result {
        PushResult::Sent => "sent",
        PushResult::Failed => "failed",
        PushResult::Gone => "gone",
    };
    json!({
        "id": device.id,
        "user": device.user,
        "platform": device.platform,
        "result": result,
        "reason": device.reason,
        "disabled": device.disabled,
    })
}

/// Checks the request `text` of `push.send` and gives the work that answers it, or the answer of a refusal.
pub(crate) fn prepare(text: &str, context: &SideContext, taken: Taken) -> Result<Work, String> {
    let Some(push) = context.push.clone() else { return Err(unavailable_here("push needs a server".to_string())) };
    let request = read(text)?;
    // A call has as many sends in flight as it has fetches and mails (the same permits, taken when the JS made the request);
    // a send waits on the network, so one past the cap is refused at once, and the parsed request is not parked in Rust
    // outside the memory limit of the call.
    let permit = taken.ok_or_else(|| {
        error_message("limit_exceeded", "a call has too many sends, mails or fetches in flight: wait for one to end before the next send")
    })?;
    Ok(Box::pin(async move {
        let _held = permit;
        match push.send(request).await {
            Ok(counts) => counts_answer(&counts),
            Err(refusal) => error_message(refusal.code, &refusal.message),
        }
    }))
}

/// Checks the request `text` of `push.removeDevices` and gives the work that answers it, or the answer of a refusal. It
/// takes one of the in-flight permits of the call, as `push.send`.
pub(crate) fn prepare_remove(text: &str, context: &SideContext, taken: Taken) -> Result<Work, String> {
    let Some(push) = context.push.clone() else { return Err(unavailable_here("push needs a server".to_string())) };
    let Some(json) = ferrobase_json::from_str::<Value>(text).ok().filter(Value::is_object) else {
        return Err(invalid("a remove request is a JSON object"));
    };
    let target = target(&json)?;
    let permit = taken.ok_or_else(|| {
        error_message("limit_exceeded", "a call has too many sends, mails or fetches in flight: wait for one to end before the next remove")
    })?;
    Ok(Box::pin(async move {
        let _held = permit;
        match push.remove(target).await {
            Ok(removed) => json!({ "removed": removed }).to_string(),
            Err(refusal) => error_message(refusal.code, &refusal.message),
        }
    }))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    const U1: &str = "01ARZ3NDEKTSV4RRFFQ69G5FAV";

    /// The refusal of the request `request`: its `error.message`; the request must be refused with `invalid_request`.
    fn refusal(request: &Value) -> String {
        let Err(answer) = read(&request.to_string()) else { panic!("the request was accepted: {request}") };
        let answer: Value = serde_json::from_str(&answer).unwrap();
        assert_eq!(answer["error"]["code"], "invalid_request", "{answer}");
        answer["error"]["message"].as_str().unwrap().to_string()
    }

    fn id(n: usize) -> String {
        format!("01ARZ3NDEKTSV4RRFFQ6{:06}", n)
    }

    fn list(n: usize) -> String {
        serde_json::to_string(&(0..n).map(id).collect::<Vec<_>>()).unwrap()
    }

    #[test]
    fn a_good_request_is_read_and_each_bad_one_is_refused_with_the_name_of_the_field() {
        let users = json!([U1]).to_string();
        let good =
            json!({ "users": users, "title": "t", "data": "{\"a\":\"b\"}", "badge": 3, "ttlSeconds": 9, "sound": "s", "collapseKey": "c" });
        let request = read(&good.to_string()).unwrap();
        assert_eq!(request.target, AppPushTarget::Users(vec![U1.to_string()]));
        assert_eq!((request.title.as_deref(), request.body.as_deref()), (Some("t"), None));
        assert_eq!(request.data, BTreeMap::from([("a".to_string(), "b".to_string())]));
        assert_eq!((request.badge, request.ttl_seconds), (Some(3), Some(9)));
        assert_eq!((request.sound.as_deref(), request.collapse_key.as_deref()), (Some("s"), Some("c")));
        let with = |field: &str, value: Value| {
            let mut request = json!({ "users": users });
            request[field] = value;
            request
        };
        // `users` as an array and not as text.
        assert!(refusal(&json!({ "users": [U1] })).contains("users"));
        // 501 devices; 101 users; a repeated id; one of each.
        assert!(refusal(&json!({ "devices": list(501) })).contains("devices"));
        assert!(refusal(&json!({ "users": list(101) })).contains("users"));
        assert!(refusal(&json!({ "users": json!([U1, U1]).to_string() })).contains("users"));
        assert!(refusal(&json!({ "users": json!([]).to_string() })).contains("users"));
        assert!(refusal(&json!({ "users": users, "devices": users })).contains("users or devices"));
        assert!(refusal(&json!({})).contains("users or devices"));
        assert!(refusal(&json!({ "users": json!(["x"]).to_string() })).contains("users"));
        assert!(refusal(&json!({ "users": json!([U1.to_lowercase()]).to_string() })).contains("users"));
        assert!(refusal(&json!({ "users": json!([5]).to_string() })).contains("users"));
        assert!(refusal(&with("title", json!(5))).contains("title"));
        assert!(refusal(&with("body", json!([]))).contains("body"));
        assert!(refusal(&with("sound", json!(true))).contains("sound"));
        assert!(refusal(&with("collapseKey", json!(1))).contains("collapseKey"));
        assert!(refusal(&with("data", json!({ "a": "b" }))).contains("data"));
        assert!(refusal(&with("data", json!("{\"a\":1}"))).contains("data"));
        assert!(refusal(&with("data", json!("[]"))).contains("data"));
        assert!(refusal(&with("data", json!("{"))).contains("data"));
        let pairs: BTreeMap<String, String> = (0..65).map(|n| (format!("k{n}"), "v".to_string())).collect();
        assert!(refusal(&with("data", json!(serde_json::to_string(&pairs).unwrap()))).contains("data"));
        let big = BTreeMap::from([("k".to_string(), "x".repeat(16 * 1024))]);
        assert!(refusal(&with("data", json!(serde_json::to_string(&big).unwrap()))).contains("data"));
        assert!(refusal(&with("badge", json!(-1))).contains("badge"));
        assert!(refusal(&with("badge", json!(1.5))).contains("badge"));
        assert!(refusal(&with("badge", json!(u64::from(u32::MAX) + 1))).contains("badge"));
        assert!(refusal(&with("ttlSeconds", json!("1"))).contains("ttlSeconds"));
        // The twins: the largest sizes are accepted.
        assert!(read(&json!({ "users": list(100) }).to_string()).is_ok());
        assert!(read(&json!({ "devices": list(500) }).to_string()).is_ok());
        let pairs: BTreeMap<String, String> = (0..64).map(|n| (format!("k{n}"), "v".to_string())).collect();
        assert!(read(&with("data", json!(serde_json::to_string(&pairs).unwrap())).to_string()).is_ok());
        let edge = BTreeMap::from([("k".to_string(), "x".repeat(16 * 1024 - 1))]);
        assert!(read(&with("data", json!(serde_json::to_string(&edge).unwrap())).to_string()).is_ok());
        assert!(read(&with("badge", json!(u32::MAX)).to_string()).is_ok());
        assert!(read(&with("badge", Value::Null).to_string()).is_ok());
    }

    #[test]
    fn debug_prints_no_id_and_no_content() {
        let request =
            read(&json!({ "users": json!([U1]).to_string(), "title": "secret-title", "data": "{\"k\":\"secret-value\"}" }).to_string())
                .unwrap();
        let text = format!("{request:?}");
        assert!(!text.contains(U1) && !text.contains("secret"), "{text}");
        assert!(text.contains("users"), "{text}");
    }
}
