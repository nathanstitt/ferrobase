//! The settings of push (plan ruling 7): the keys `push.*`. `push.apns.key` and `push.fcm.serviceAccount` are secret
//! keys: they are never read here, never in the configuration file and never in a message. A refusal names the key, its
//! source and the rule; it never holds a value.
use anyhow::anyhow;
use ferrobase_config::{KeySpec, Layers, Level, Place, Registry, Source};
use ferrobase_push::apns::ApnsConfig;

use crate::serve_settings::{scalar, whole};

/// The key of the APNs secret (the text of the `.p8` file).
pub const APNS_KEY: &str = "push.apns.key";
/// The key of the FCM secret (the JSON text of the service account).
pub const FCM_ACCOUNT: &str = "push.fcm.serviceAccount";

const TRANSPORT: &str = "push.transport";
const TEAM_ID: &str = "push.apns.teamId";
const KEY_ID: &str = "push.apns.keyId";
const TOPIC: &str = "push.apns.topic";
const SENDS_PER_MINUTE: &str = "push.sendsPerMinute";
const MAX_SENDS_PER_MINUTE: u64 = 100_000;
const MAX_TOPIC_BYTES: usize = 155;

/// A key of push: of the org, as each org sends its own push with its own keys.
const fn push_key(key: &'static str, place: Place) -> KeySpec {
    KeySpec { key, place, repeat: false, level: Level::Org }
}

/// How the pushes leave the process.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PushTransport {
    /// Each push goes to the capture file.
    Capture,
    /// Each push goes to APNs or FCM.
    Send,
}

/// The settings of push (ruling 7). `Debug`: no value but the transport and the rate.
#[derive(Clone, PartialEq, Eq)]
pub struct PushSettings {
    /// `push.transport`: `capture` (the default) or `send`.
    pub transport: PushTransport,
    /// `push.apns.teamId`, `push.apns.keyId` and `push.apns.topic`, all three or none.
    pub apns: Option<ApnsConfig>,
    /// `push.sendsPerMinute`: the budget of device notifications of server code and of Rust packages in one minute.
    pub sends_per_minute: u32,
}

impl std::fmt::Debug for PushSettings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PushSettings")
            .field("transport", &self.transport)
            .field("sends_per_minute", &self.sends_per_minute)
            .finish_non_exhaustive()
    }
}

impl Default for PushSettings {
    fn default() -> Self {
        PushSettings { transport: PushTransport::Capture, apns: None, sends_per_minute: 600 }
    }
}

/// A refusal with the key, the source and the rule, and no value.
fn refusal(key: &str, source: &Source, rule: &str) -> anyhow::Error {
    anyhow!("the setting {key} ({}): {rule}", source.describe(key))
}

/// Ten upper-case letters or digits: the form of a team id and a key id of Apple.
fn is_apple_id(text: &str) -> bool {
    text.len() == 10 && text.bytes().all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit())
}

/// `^[A-Za-z0-9][A-Za-z0-9._-]{0,154}$`: a bundle id.
fn is_topic(text: &str) -> bool {
    let mut bytes = text.bytes();
    bytes.next().is_some_and(|first| first.is_ascii_alphanumeric())
        && text.len() <= MAX_TOPIC_BYTES
        && bytes.all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
}

impl PushSettings {
    /// The keys `push.*`: five deployment values and the two secrets.
    pub const KEYS: &'static [KeySpec] = &[
        push_key(TRANSPORT, Place::Deployment),
        push_key(TEAM_ID, Place::Deployment),
        push_key(KEY_ID, Place::Deployment),
        push_key(APNS_KEY, Place::Secret),
        push_key(TOPIC, Place::Deployment),
        push_key(FCM_ACCOUNT, Place::Secret),
        push_key(SENDS_PER_MINUTE, Place::Deployment),
    ];

    /// The settings from the layers: a key that no layer gives has its default.
    ///
    /// # Errors
    /// A value that the rules refuse; the message names the key, the source and the rule, and holds no value.
    pub fn resolve(layers: &Layers, registry: &Registry) -> anyhow::Result<PushSettings> {
        let defaults = PushSettings::default();
        let transport = match scalar(layers, registry, TRANSPORT)? {
            None => defaults.transport,
            Some((text, _)) if text == "capture" => PushTransport::Capture,
            Some((text, _)) if text == "send" => PushTransport::Send,
            Some((_, source)) => return Err(refusal(TRANSPORT, &source, "must be capture or send")),
        };
        let team_id = scalar(layers, registry, TEAM_ID)?;
        if let Some((text, source)) = &team_id
            && !is_apple_id(text)
        {
            return Err(refusal(TEAM_ID, source, "must be 10 upper-case letters or digits"));
        }
        let key_id = scalar(layers, registry, KEY_ID)?;
        if let Some((text, source)) = &key_id
            && !is_apple_id(text)
        {
            return Err(refusal(KEY_ID, source, "must be 10 upper-case letters or digits"));
        }
        let topic = scalar(layers, registry, TOPIC)?;
        if let Some((text, source)) = &topic
            && !is_topic(text)
        {
            return Err(refusal(
                TOPIC,
                source,
                "must be 1 to 155 letters, digits, dots, hyphens or underscores, and start with a letter or digit",
            ));
        }
        let apns = match (team_id, key_id, topic) {
            (None, None, None) => None,
            (Some((team_id, _)), Some((key_id, _)), Some((topic, _))) => Some(ApnsConfig { team_id, key_id, topic }),
            (team_id, key_id, topic) => {
                let given = [(TEAM_ID, team_id), (KEY_ID, key_id), (TOPIC, topic)];
                let missing = given.iter().find(|(_, value)| value.is_none()).map_or(TEAM_ID, |(key, _)| *key);
                let (set, source) = given
                    .iter()
                    .find_map(|(key, value)| value.as_ref().map(|(_, source)| (*key, source)))
                    .ok_or_else(|| anyhow!("the setting {missing} is required"))?;
                return Err(anyhow!(
                    "the setting {missing} is required when {set} is set ({}); {TEAM_ID}, {KEY_ID} and {TOPIC} go together",
                    source.describe(set)
                ));
            }
        };
        let sends_per_minute = whole(layers, registry, SENDS_PER_MINUTE, 1, MAX_SENDS_PER_MINUTE)?
            .map_or(Ok(defaults.sends_per_minute), |(value, _)| u32::try_from(value))
            .map_err(|_| anyhow!("the setting {SENDS_PER_MINUTE} does not fit a 32-bit count"))?;
        Ok(PushSettings { transport, apns, sends_per_minute })
    }

    /// The topic for the check of an iOS registration.
    pub fn apns_topic(&self) -> Option<&str> {
        self.apns.as_ref().map(|apns| apns.topic.as_str())
    }
}
