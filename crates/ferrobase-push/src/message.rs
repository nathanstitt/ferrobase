//! The message, its checks and the payloads of APNs and FCM (ruling 10).
use std::collections::BTreeMap;
use std::fmt;

/// The most bytes of an APNs payload.
pub const APNS_MAX_BYTES: usize = 4096;
/// The most bytes of an FCM message.
pub const FCM_MAX_BYTES: usize = 4096;
/// The most bytes of a title.
pub const MAX_TITLE_BYTES: usize = 256;
/// The most bytes of a body.
pub const MAX_BODY_BYTES: usize = 2048;
/// The most pairs of data.
pub const MAX_DATA_PAIRS: usize = 64;
/// The largest badge.
pub const MAX_BADGE: u32 = 99_999;
/// The longest time to live, in seconds.
pub const MAX_TTL_SECONDS: u32 = 2_419_200;

/// The fields of a message as server code gives them.
#[derive(Clone, Default, PartialEq)]
pub struct MessageParts {
    /// The title of the alert.
    pub title: Option<String>,
    /// The body of the alert.
    pub body: Option<String>,
    /// The data, text to text.
    pub data: BTreeMap<String, String>,
    /// The badge number.
    pub badge: Option<u32>,
    /// The name of the sound.
    pub sound: Option<String>,
    /// The key that makes a newer message replace an older one.
    pub collapse_key: Option<String>,
    /// The tag that makes a newer shown notification replace an older one (FCM `android.notification.tag`, APNs
    /// `apns-collapse-id`).
    pub tag: Option<String>,
    /// The time to live, in seconds.
    pub ttl_seconds: Option<u32>,
}

impl fmt::Debug for MessageParts {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MessageParts")
            .field("title", &self.title.is_some())
            .field("body", &self.body.is_some())
            .field("data_pairs", &self.data.len())
            .field("badge", &self.badge.is_some())
            .field("sound", &self.sound.is_some())
            .field("collapse_key", &self.collapse_key.is_some())
            .field("tag", &self.tag.is_some())
            .field("ttl_seconds", &self.ttl_seconds.is_some())
            .finish()
    }
}

/// Why a message was refused. `Display` names the field or the service and a size, never a value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum MessageError {
    /// The message has nothing to show or carry.
    #[error("the message has no title, body, data or badge")]
    Empty,
    /// The title is refused.
    #[error("title is at most 256 bytes with no control or bidirectional control character")]
    Title,
    /// The body is refused.
    #[error("body is at most 2048 bytes with no bidirectional control character")]
    Body,
    /// There are too many data pairs.
    #[error("data has at most 64 pairs of texts")]
    TooManyPairs,
    /// A data key is refused.
    #[error("a data key is 1 to 64 characters [A-Za-z0-9_.-] that start with a letter or _, and is not a reserved name")]
    DataKey,
    /// The badge is refused.
    #[error("badge is 0 to 99999")]
    Badge,
    /// The sound is refused.
    #[error("sound is 1 to 64 characters [A-Za-z0-9._-]")]
    Sound,
    /// The collapse key is refused.
    #[error("collapseKey is 1 to 64 bytes of printable ASCII")]
    CollapseKey,
    /// The tag is refused.
    #[error("tag is 1 to 64 bytes of printable ASCII")]
    Tag,
    /// A tag with no notification to replace: FCM would drop it with no error.
    #[error("tag needs a title or a body")]
    TagNeedsAlert,
    /// The time to live is refused.
    #[error("ttlSeconds is 0 to 2419200")]
    Ttl,
    /// A payload cannot be written as JSON (it cannot happen for a `serde_json::Value`).
    #[error("the payload cannot be written as JSON")]
    Json,
    /// The APNs payload is too large.
    #[error("the APNs payload is {0} bytes; the limit is 4096")]
    ApnsTooLarge(usize),
    /// The FCM message is too large.
    #[error("the FCM message is {0} bytes; the limit is 4096")]
    FcmTooLarge(usize),
}

/// The headers of an APNs request but `authorization` and `apns-topic`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApnsHeaders {
    /// `alert` or `background`.
    pub push_type: &'static str,
    /// `10` or `5`.
    pub priority: &'static str,
    /// The `apns-expiration` value.
    pub expiration: Option<String>,
    /// The `apns-collapse-id` value.
    pub collapse_id: Option<String>,
}

/// A checked message (ruling 10). `Debug`: no value.
#[derive(Clone, PartialEq)]
pub struct PushMessage {
    parts: MessageParts,
    apns_body: Vec<u8>,
}

impl fmt::Debug for PushMessage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PushMessage").finish_non_exhaustive()
    }
}

impl PushMessage {
    /// Checks `parts` and both payload sizes.
    ///
    /// # Errors
    /// The first rule that `parts` breaks.
    pub fn new(parts: MessageParts) -> Result<PushMessage, MessageError> {
        check_fields(&parts)?;
        if parts.title.is_none() && parts.body.is_none() && parts.data.is_empty() && parts.badge.is_none() {
            return Err(MessageError::Empty);
        }
        // Both limits are checked for each call, whatever the platforms of its devices (ruling 10). The size counts
        // the JSON text, so an escaped quote or new line counts for two bytes.
        let apns_body = serde_json::to_vec(&apns_json(&parts)).map_err(|_| MessageError::Json)?;
        if apns_body.len() > APNS_MAX_BYTES {
            return Err(MessageError::ApnsTooLarge(apns_body.len()));
        }
        let fcm_size = serde_json::to_vec(&fcm_message(&parts, Some(""))).map_err(|_| MessageError::Json)?.len();
        if fcm_size > FCM_MAX_BYTES {
            return Err(MessageError::FcmTooLarge(fcm_size));
        }
        Ok(PushMessage { parts, apns_body })
    }

    /// No title, body, badge or sound.
    #[must_use]
    pub fn is_background(&self) -> bool {
        is_background(&self.parts)
    }

    /// The APNs body (JSON bytes).
    #[must_use]
    pub fn apns_body(&self) -> &[u8] {
        &self.apns_body
    }

    /// The APNs headers at `now_ms` (the clock of the database).
    #[must_use]
    pub fn apns_headers(&self, now_ms: i64) -> ApnsHeaders {
        let background = self.is_background();
        let expiration = self
            .parts
            .ttl_seconds
            .map(|ttl| if ttl == 0 { "0".to_string() } else { now_ms.div_euclid(1000).saturating_add(i64::from(ttl)).to_string() });
        ApnsHeaders {
            push_type: if background { "background" } else { "alert" },
            priority: if background { "5" } else { "10" },
            expiration,
            // The tag wins: APNs replaces the shown notification by this header, which is what the tag asks for.
            collapse_id: self.parts.tag.clone().or_else(|| self.parts.collapse_key.clone()),
        }
    }

    /// The FCM request body `{"message": {...}}` for `token`.
    #[must_use]
    pub fn fcm_body(&self, token: &str) -> serde_json::Value {
        fcm_message(&self.parts, Some(token))
    }

    /// The FCM `message` object with no `token` (the capture line).
    #[must_use]
    pub fn fcm_message_without_token(&self) -> serde_json::Value {
        match fcm_message(&self.parts, None) {
            serde_json::Value::Object(mut root) => root.remove("message").unwrap_or(serde_json::Value::Null),
            other => other,
        }
    }
}

fn is_background(parts: &MessageParts) -> bool {
    parts.title.is_none() && parts.body.is_none() && parts.badge.is_none() && parts.sound.is_none()
}

fn check_fields(parts: &MessageParts) -> Result<(), MessageError> {
    if let Some(title) = &parts.title
        && (title.len() > MAX_TITLE_BYTES || title.chars().any(|c| c.is_control() || reorders_text(c)))
    {
        return Err(MessageError::Title);
    }
    if parts.body.as_ref().is_some_and(|body| body.len() > MAX_BODY_BYTES || body.chars().any(reorders_text)) {
        return Err(MessageError::Body);
    }
    if parts.data.len() > MAX_DATA_PAIRS {
        return Err(MessageError::TooManyPairs);
    }
    if !parts.data.keys().all(|key| data_key_is_allowed(key)) {
        return Err(MessageError::DataKey);
    }
    if parts.badge.is_some_and(|badge| badge > MAX_BADGE) {
        return Err(MessageError::Badge);
    }
    if parts.sound.as_ref().is_some_and(|sound| !sound_is_allowed(sound)) {
        return Err(MessageError::Sound);
    }
    if parts.collapse_key.as_ref().is_some_and(|key| !is_short_printable_ascii(key)) {
        return Err(MessageError::CollapseKey);
    }
    // The tag is a header value of APNs: the printable ASCII rule keeps a new line out of it.
    if parts.tag.as_ref().is_some_and(|tag| !is_short_printable_ascii(tag)) {
        return Err(MessageError::Tag);
    }
    // FCM has an `android.notification` block only with a title or a body: with neither, it would drop the tag silently.
    if parts.tag.is_some() && parts.title.is_none() && parts.body.is_none() {
        return Err(MessageError::TagNeedsAlert);
    }
    if parts.ttl_seconds.is_some_and(|ttl| ttl > MAX_TTL_SECONDS) {
        return Err(MessageError::Ttl);
    }
    Ok(())
}

/// The embedding, override and isolate controls of the bidirectional algorithm, and the line and paragraph separators:
/// a text with one can show other text than it holds (a spoofed title on a lock screen). Other text, also of right to
/// left scripts, is allowed.
fn reorders_text(c: char) -> bool {
    matches!(c, '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{2028}' | '\u{2029}')
}

/// Names that the services or the payload own.
const RESERVED_KEYS: [&str; 5] = ["aps", "from", "notification", "message_type", "collapse_key"];

fn data_key_is_allowed(key: &str) -> bool {
    let mut chars = key.chars();
    let starts = chars.next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_');
    let rest = chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'));
    let lower = key.to_ascii_lowercase();
    starts && rest && key.len() <= 64 && !RESERVED_KEYS.contains(&key) && !lower.starts_with("google") && !lower.starts_with("gcm")
}

fn sound_is_allowed(sound: &str) -> bool {
    (1..=64).contains(&sound.len()) && sound.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

/// The rule of `collapseKey` and `tag`: 1 to 64 bytes of printable ASCII.
fn is_short_printable_ascii(key: &str) -> bool {
    (1..=64).contains(&key.len()) && key.bytes().all(|b| (0x20..=0x7e).contains(&b))
}

fn apns_json(parts: &MessageParts) -> serde_json::Value {
    let mut aps = serde_json::Map::new();
    let mut alert = serde_json::Map::new();
    if let Some(title) = &parts.title {
        alert.insert("title".into(), title.clone().into());
    }
    if let Some(body) = &parts.body {
        alert.insert("body".into(), body.clone().into());
    }
    if !alert.is_empty() {
        aps.insert("alert".into(), alert.into());
    }
    if let Some(badge) = parts.badge {
        aps.insert("badge".into(), badge.into());
    }
    if let Some(sound) = &parts.sound {
        aps.insert("sound".into(), sound.clone().into());
    }
    if is_background(parts) {
        aps.insert("content-available".into(), 1.into());
    }
    let mut root = serde_json::Map::new();
    root.insert("aps".into(), aps.into());
    for (key, value) in &parts.data {
        root.insert(key.clone(), value.clone().into());
    }
    root.into()
}

fn fcm_message(parts: &MessageParts, token: Option<&str>) -> serde_json::Value {
    let mut message = serde_json::Map::new();
    if let Some(token) = token {
        message.insert("token".into(), token.into());
    }
    let mut notification = serde_json::Map::new();
    if let Some(title) = &parts.title {
        notification.insert("title".into(), title.clone().into());
    }
    if let Some(body) = &parts.body {
        notification.insert("body".into(), body.clone().into());
    }
    let has_notification = !notification.is_empty();
    if has_notification {
        message.insert("notification".into(), notification.into());
    }
    if !parts.data.is_empty() {
        let data: serde_json::Map<_, _> = parts.data.iter().map(|(k, v)| (k.clone(), v.clone().into())).collect();
        message.insert("data".into(), data.into());
    }
    let mut android = serde_json::Map::new();
    android.insert("priority".into(), if is_background(parts) { "NORMAL" } else { "HIGH" }.into());
    if let Some(ttl) = parts.ttl_seconds {
        android.insert("ttl".into(), format!("{ttl}s").into());
    }
    if let Some(key) = &parts.collapse_key {
        android.insert("collapse_key".into(), key.clone().into());
    }
    let mut shown = serde_json::Map::new();
    if let Some(sound) = &parts.sound {
        shown.insert("sound".into(), sound.clone().into());
    }
    if let Some(badge) = parts.badge {
        shown.insert("notification_count".into(), badge.into());
    }
    if let Some(tag) = &parts.tag {
        shown.insert("tag".into(), tag.clone().into());
    }
    if has_notification && !shown.is_empty() {
        android.insert("notification".into(), shown.into());
    }
    message.insert("android".into(), android.into());
    serde_json::json!({ "message": message })
}
