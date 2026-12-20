//! Channels of Rust packages (plan 2d-2, Task 8; spec 2d section 9; rulings 17-20). A Rust package gives its channels with
//! [`crate::rust_package::RustPackage::channels`]; the binary checks them at the start ([`check_channels`]) with the same
//! codes as `channels.define` of JS, keeps the channels of each active package in a table beside the JS table, and the hub
//! runs their rules as it runs the rules of a JS channel.
//!
//! A Rust package publishes through [`PackageChannels`] (`PackageContext::channels`). The publish goes out at once (ruling
//! 18): a package that writes and then publishes calls `publish` after its `PackageDb::write` returned, and the write has
//! committed then, so a subscriber gets the commit of the write before the message.
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use ferrobase_data::{CollectionName, PackageAccess, PackageName, Schema, User, is_ulid};
use ferrobase_js::channels::{MAX_CHANNEL_KEY_BYTES, MAX_CHANNEL_MESSAGE_BYTES, MAX_CHANNEL_PUBLISH_PER_SECOND, RowCan};
use ferrobase_js::rpc::{MAX_FUNCTION_NAME_CHARS, function_name_ok};
use serde_json::Value;

use crate::package_rpc::{CallerDb, RustCall};
use crate::rust_package::{PackageError, PackageFuture};

/// The handler of a function rule: it gets the call and decides. `Ok(true)` lets the user pass; `Ok(false)`, an `Err`, a
/// panic and a run past the call limit refuse.
pub type RustRuleHandler = Arc<dyn Fn(RustRuleCall) -> PackageFuture<'static, Result<bool, PackageError>> + Send + Sync>;

/// One channel of a Rust package (ruling 17). `name` is the short name; the full name is `<package>.<name>`.
#[derive(Clone)]
pub struct RustChannel {
    /// The short name: `^[a-z][a-zA-Z0-9]{0,63}$`.
    pub name: &'static str,
    /// Who may subscribe.
    pub subscribe: RustChannelRule,
    /// Who may publish from a client; `None` when no client may.
    pub publish: Option<RustChannelRule>,
    /// The largest `data` of a message in bytes of JSON text (1 to 65,536); `None` for the setting
    /// `channels.maxMessageBytes`.
    pub max_bytes: Option<usize>,
    /// The client publishes of one subscription in each second (1 to 50); `None` for the setting
    /// `channels.publishPerSecond`.
    pub publish_per_second: Option<u32>,
}

impl std::fmt::Debug for RustChannel {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("RustChannel")
            .field("name", &self.name)
            .field("subscribe", &self.subscribe)
            .field("publish", &self.publish)
            .field("max_bytes", &self.max_bytes)
            .field("publish_per_second", &self.publish_per_second)
            .finish()
    }
}

/// A rule of a Rust channel, with the meaning and the checks of a JS rule (spec 9.1).
#[derive(Clone)]
pub enum RustChannelRule {
    /// Each connection with a user. Any key, or none.
    SignedIn,
    /// The key is a row id of `collection`: the user passes when the rule of `can` passes on that row. The hub checks the
    /// row again after each commit that can change the rule.
    Row {
        /// The collection, as `<package>/<collection>`.
        collection: &'static str,
        /// The rule that decides: only the read or the update rule (a create or a delete rule on a row that has only its id
        /// could pass for any id).
        can: RowCan,
    },
    /// Server code decides (ruling 19): the handler runs as a task under `serverCode.callLimitMs`, and its `true` holds for
    /// the life of the subscription. Use `spawn_blocking` for blocking work: the limit drops the future at an `.await`, and
    /// cannot stop a thread that never yields.
    Function(RustRuleHandler),
}

impl std::fmt::Debug for RustChannelRule {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RustChannelRule::SignedIn => formatter.write_str("SignedIn"),
            RustChannelRule::Row { collection, can } => {
                formatter.debug_struct("Row").field("collection", collection).field("can", can).finish()
            }
            RustChannelRule::Function(_) => formatter.write_str("Function"),
        }
    }
}

/// What a function rule gets: the user, the key, and a database that acts for the user ([`CallerDb`]: the rules of the
/// user hold, the user is read again before each write, and a token that may not write has no write). A rule has no
/// database of the package with full authority, as a JS rule has no `ctx.admin.db`.
#[derive(Clone)]
pub struct RustRuleCall {
    call: RustCall,
    key: Option<String>,
}

impl RustRuleCall {
    /// For the binary: the rule call over `call` (the user of the connection, its recheck and the record of its writes),
    /// with the key of the subscription.
    #[must_use]
    pub fn new(call: RustCall, key: Option<String>) -> RustRuleCall {
        RustRuleCall { call, key }
    }

    /// The user of the connection.
    #[must_use]
    pub fn user(&self) -> &User {
        self.call.user()
    }

    /// The key of the subscription; `None` when the `chsub` had no `:`.
    #[must_use]
    pub fn key(&self) -> Option<&str> {
        self.key.as_deref()
    }

    /// The database as the user sees it.
    #[must_use]
    pub fn db(&self) -> CallerDb {
        self.call.db()
    }

    /// A setting of the package.
    #[must_use]
    pub fn setting(&self, key: &str) -> Option<&Value> {
        self.call.setting(key)
    }
}

/// The publish side that the binary gives a Rust package (over `Hub::publish`).
pub trait ChannelPublisher: Send + Sync {
    /// Puts `data` in the queues of the subscriptions of `channel` (`<package>.<name>`) and `key`, with `from: null`. It
    /// does not block, and it returns when the message is in the queues.
    fn publish(&self, channel: &str, key: Option<&str>, data: Value);

    /// The bound in bytes of the JSON text of the data of a channel with no `max_bytes`: the setting
    /// `channels.maxMessageBytes`.
    fn max_message_bytes(&self) -> usize;
}

/// What a publish checks of one channel of the package.
#[derive(Debug, Clone, Copy)]
struct Bounds {
    /// The subscribe rule is a row rule: the key is a row id.
    row_key: bool,
    max_bytes: Option<usize>,
}

/// The handle of `PackageContext::channels()`: a package publishes to its own channels.
#[derive(Clone)]
pub struct PackageChannels {
    package: PackageName,
    publisher: Arc<dyn ChannelPublisher>,
    channels: Arc<BTreeMap<String, Bounds>>,
}

impl std::fmt::Debug for PackageChannels {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("PackageChannels").field("package", &self.package).field("channels", &self.channels).finish_non_exhaustive()
    }
}

fn refusal(code: &'static str, message: String) -> PackageError {
    PackageError { code, message }
}

/// Whether `key` is a valid key: 1 to [`MAX_CHANNEL_KEY_BYTES`] bytes, with no control character and no U+2028 or U+2029.
/// The twin of the check of a `chsub` and of `channels.publish` of JS.
fn channel_key_ok(key: &str) -> bool {
    !key.is_empty() && key.len() <= MAX_CHANNEL_KEY_BYTES && !key.chars().any(|c| c.is_control() || c == '\u{2028}' || c == '\u{2029}')
}

impl PackageChannels {
    /// For the binary: the handle of the package `package` with its checked channels `channels`, over `publisher`.
    #[must_use]
    pub fn new(package: PackageName, publisher: Arc<dyn ChannelPublisher>, channels: &[RustChannel]) -> PackageChannels {
        let channels = channels
            .iter()
            .map(|channel| {
                let row_key = matches!(channel.subscribe, RustChannelRule::Row { .. });
                (channel.name.to_string(), Bounds { row_key, max_bytes: channel.max_bytes })
            })
            .collect();
        PackageChannels { package, publisher, channels: Arc::new(channels) }
    }

    /// Publishes `data` to the channel `channel` (the full name `<package>.<name>`) and `key` (ruling 18). The message goes
    /// out at once: publish after the `PackageDb::write` whose commit the message must follow.
    ///
    /// # Errors
    /// As `channels.publish` of JS: `unknown_channel` (the package has no such channel), `channel_name_package` (a channel of
    /// another package), `invalid_channel_key` (the key does not fit the rules of a `chsub`; a channel with a row rule takes
    /// a row id), `message_too_large` (the JSON text of `data` is larger than the `max_bytes` of the channel, else than
    /// `channels.maxMessageBytes`).
    pub fn publish(&self, channel: &str, key: Option<&str>, data: Value) -> Result<(), PackageError> {
        let package = self.package.as_str();
        let Some((owner, short)) = channel.split_once('.') else {
            return Err(refusal("unknown_channel", format!("the package {package} defines no channel {channel}")));
        };
        if owner != package {
            return Err(refusal(
                "channel_name_package",
                format!("the channel {channel} is not a channel of the package {package}: a package publishes only to its own channels"),
            ));
        }
        let Some(bounds) = self.channels.get(short) else {
            return Err(refusal("unknown_channel", format!("the package {package} defines no channel {channel}")));
        };
        if key.is_some_and(|key| !channel_key_ok(key)) {
            return Err(refusal(
                "invalid_channel_key",
                format!("a channel key has 1 to {MAX_CHANNEL_KEY_BYTES} bytes and no control character, U+2028 or U+2029"),
            ));
        }
        if bounds.row_key && !key.is_some_and(is_ulid) {
            return Err(refusal("invalid_channel_key", format!("the key of the channel {channel} is a row id")));
        }
        let max_bytes = bounds.max_bytes.unwrap_or_else(|| self.publisher.max_message_bytes());
        // A `Value` always serializes; a failure counts as too large.
        let bytes = serde_json::to_vec(&data).map_or(usize::MAX, |text| text.len());
        if bytes > max_bytes {
            return Err(refusal(
                "message_too_large",
                format!("the data of a message of the channel {channel} has at most {max_bytes} bytes of JSON text"),
            ));
        }
        self.publisher.publish(channel, key, data);
        Ok(())
    }
}

/// The code of a bad option or rule of a channel: the code of a bad registration option of JS (fact B4).
const REGISTRATION: &str = "registration";

/// Checks the channels of the package `package` at its start (ruling 20), with the codes of `channels.define` of JS: a name
/// that starts with another package is `channel_name_package`, a name that is no short name is `registration`, two channels
/// with one name are `channel_name_taken`, a `max_bytes` that is not 1 to 65,536 or a `publish_per_second` that is not 1 to
/// 50 is `registration`, and a row rule names a collection of `schema` that the package can address (`collection_not_a_peer`
/// for a collection of a package that is not a peer, else `registration`).
///
/// # Errors
/// `PackageError` with one of the codes above.
pub fn check_channels(package: &str, channels: &[RustChannel], schema: &Schema, access: &PackageAccess) -> Result<(), PackageError> {
    let mut seen = BTreeSet::new();
    let owner_name =
        PackageName::parse(package).map_err(|error| refusal(REGISTRATION, format!("the package name {package} is not valid: {error}")))?;
    for channel in channels {
        let name = channel.name;
        if let Some((owner, _)) = name.split_once('.')
            && owner != package
        {
            return Err(refusal(
                "channel_name_package",
                format!(
                    "the channel `{name}` of the package {package} must not start with `{owner}.`: the full name is `{package}.<name>`"
                ),
            ));
        }
        if !function_name_ok(name) {
            return Err(refusal(
                REGISTRATION,
                format!(
                    "the channel `{name}` of the package {package} has no valid name: 1 to {MAX_FUNCTION_NAME_CHARS} characters of `[a-z][a-zA-Z0-9]*`, with no package part"
                ),
            ));
        }
        if !seen.insert(name) {
            return Err(refusal("channel_name_taken", format!("the package {package} defines the channel `{package}.{name}` twice")));
        }
        if channel.max_bytes.is_some_and(|bytes| !(1..=MAX_CHANNEL_MESSAGE_BYTES).contains(&bytes)) {
            return Err(refusal(
                REGISTRATION,
                format!("the `max_bytes` of `{package}.{name}` must be a whole number from 1 to {MAX_CHANNEL_MESSAGE_BYTES}"),
            ));
        }
        if channel.publish_per_second.is_some_and(|count| !(1..=MAX_CHANNEL_PUBLISH_PER_SECOND).contains(&count)) {
            return Err(refusal(
                REGISTRATION,
                format!("the `publish_per_second` of `{package}.{name}` must be a whole number from 1 to {MAX_CHANNEL_PUBLISH_PER_SECOND}"),
            ));
        }
        for rule in std::iter::once(&channel.subscribe).chain(channel.publish.as_ref()) {
            if let RustChannelRule::Row { collection, .. } = rule {
                check_row_collection(&owner_name, &format!("{package}.{name}"), collection, schema, access)?;
            }
        }
    }
    Ok(())
}

/// The collection of a row rule: a collection of `schema` that `package` can address. As for a JS rule, a package learns
/// nothing about a collection that it cannot address, not even that it does not exist.
fn check_row_collection(
    package: &PackageName,
    channel: &str,
    address: &str,
    schema: &Schema,
    access: &PackageAccess,
) -> Result<(), PackageError> {
    let missing = || refusal(REGISTRATION, format!("the collection `{address}` of a row rule of `{channel}` does not exist in the schema"));
    let parsed = CollectionName::parse(address).ok();
    if parsed.as_ref().and_then(CollectionName::package).is_some_and(|owner| !access.is_installed(owner.as_str())) {
        return Err(missing());
    }
    if let Some(collection) = &parsed
        && !access.can_address(package, collection.package())
    {
        return Err(refusal(
            "collection_not_a_peer",
            format!("a row rule of `{channel}` names {address}, a collection of a package that is not a peer of {package}"),
        ));
    }
    match parsed {
        Some(collection) if schema.collections.contains_key(&collection) => Ok(()),
        _ => Err(missing()),
    }
}
