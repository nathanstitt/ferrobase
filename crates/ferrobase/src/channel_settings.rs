//! The settings of channels (spec 2d section 19): `channels.maxSubscriptions`, `channels.maxMessageBytes`,
//! `channels.publishPerSecond` and `channels.queueMessages`. Each is a deployment key with a flag of `serve`; the values go
//! into the `Limits` of the hub, and `ready.limits` tells a client the first two.
use std::collections::BTreeMap;

use anyhow::Context as _;
use ferrobase_config::{KeySpec, Layers, Level, Place, Registry};
use ferrobase_sync::limits::{CHANNEL_MESSAGE_BYTES, CHANNEL_PUBLISH_PER_SECOND, CHANNEL_QUEUE, MAX_CHANNELS};

use crate::serve_settings::whole;

/// A key of the org (plan 9-1, ruling 8): the limits of the channels of one app, as `sync.maxConnections`.
const fn key(key: &'static str) -> KeySpec {
    KeySpec { key, place: Place::Deployment, repeat: false, level: Level::Org }
}

/// The four keys of channels, each a deployment value (env, flag or file).
pub const KEYS: [KeySpec; 4] =
    [key("channels.maxSubscriptions"), key("channels.maxMessageBytes"), key("channels.publishPerSecond"), key("channels.queueMessages")];

/// The flag of each key of [`KEYS`].
pub const FLAGS: [(&str, &str); 4] = [
    ("channels.maxSubscriptions", "--channels-max-subscriptions"),
    ("channels.maxMessageBytes", "--channels-max-message-bytes"),
    ("channels.publishPerSecond", "--channels-publish-per-second"),
    ("channels.queueMessages", "--channels-queue-messages"),
];

/// The most that `channels.maxSubscriptions` may be.
pub const MAX_SUBSCRIPTIONS_LIMIT: u64 = 1_000;
/// The most that `channels.maxMessageBytes` may be: the bound of the `maxBytes` of a channel (64 KiB).
pub const MAX_MESSAGE_BYTES_LIMIT: u64 = 65_536;
/// The most that `channels.publishPerSecond` may be: the bound of the `publishPerSecond` of a channel.
pub const PUBLISH_PER_SECOND_LIMIT: u64 = 50;
/// The most that `channels.queueMessages` may be.
pub const QUEUE_MESSAGES_LIMIT: u64 = 65_536;

/// The values of the keys of channels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChannelSettings {
    /// `channels.maxSubscriptions`: the channel subscriptions of one connection (1 to 1,000, default 64).
    pub max_subscriptions: usize,
    /// `channels.maxMessageBytes`: the largest message of a channel with no `maxBytes`, from a client or from server code
    /// (1 to 65,536, default 16,384).
    pub max_message_bytes: usize,
    /// `channels.publishPerSecond`: the client publishes of one subscription in each second, for a channel with no
    /// `publishPerSecond` (1 to 50, default 10).
    pub publish_per_second: u32,
    /// `channels.queueMessages`: the messages that the queue of one connection holds (1 to 65,536, default 256).
    pub queue_messages: usize,
}

impl Default for ChannelSettings {
    fn default() -> Self {
        ChannelSettings {
            max_subscriptions: MAX_CHANNELS,
            max_message_bytes: CHANNEL_MESSAGE_BYTES,
            publish_per_second: CHANNEL_PUBLISH_PER_SECOND,
            queue_messages: CHANNEL_QUEUE,
        }
    }
}

/// What the command line of `serve` gives for the keys of channels: a flag that is not given is `None`, and the layers
/// decide.
#[derive(Debug, Clone, Default, clap::Args)]
pub struct ChannelFlags {
    /// The most channel subscriptions of one connection (1 to 1000; default 64). A chsub beyond it gets
    /// too_many_channels.
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(u32).range(1..=1000))]
    pub channels_max_subscriptions: Option<u32>,
    /// The largest message, in bytes of its JSON text, of a channel that does not give maxBytes (1 to 65536; default
    /// 16384). A larger message gets message_too_large.
    #[arg(long, value_name = "BYTES", value_parser = clap::value_parser!(u32).range(1..=65_536))]
    pub channels_max_message_bytes: Option<u32>,
    /// The client publishes of one channel subscription in each second, for a channel that does not give
    /// publishPerSecond (1 to 50; default 10).
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(u32).range(1..=50))]
    pub channels_publish_per_second: Option<u32>,
    /// The channel messages that the queue of one connection holds (1 to 65536; default 256). When it is full, the
    /// oldest message goes and the client gets a chgap.
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(u32).range(1..=65_536))]
    pub channels_queue_messages: Option<u32>,
}

impl ChannelFlags {
    /// The key of each flag that is given.
    #[must_use]
    pub fn given_keys(&self) -> Vec<&'static str> {
        let given = [
            (self.channels_max_subscriptions.is_some(), "channels.maxSubscriptions"),
            (self.channels_max_message_bytes.is_some(), "channels.maxMessageBytes"),
            (self.channels_publish_per_second.is_some(), "channels.publishPerSecond"),
            (self.channels_queue_messages.is_some(), "channels.queueMessages"),
        ];
        given.into_iter().filter_map(|(is_given, key)| is_given.then_some(key)).collect()
    }
}

impl ChannelSettings {
    /// The named flag of each key, by key, for the messages of the layers.
    #[must_use]
    pub fn flag_names() -> BTreeMap<String, String> {
        FLAGS.iter().map(|(key, flag)| ((*key).to_string(), (*flag).to_string())).collect()
    }

    /// The value of each key: the flag if given, else the layers, else the default.
    ///
    /// # Errors
    /// A value that is not a whole number in the range of its key; the message names the key and its source.
    pub fn resolve(flags: &ChannelFlags, layers: &Layers, registry: &Registry) -> anyhow::Result<ChannelSettings> {
        let defaults = ChannelSettings::default();
        let from = |key: &str, max: u64, flag: Option<u32>, default: u64| -> anyhow::Result<u64> {
            match flag {
                Some(value) => Ok(u64::from(value)),
                None => Ok(whole(layers, registry, key, 1, max)?.map_or(default, |(value, _)| value)),
            }
        };
        let size = |key: &str, max: u64, flag: Option<u32>, default: usize| -> anyhow::Result<usize> {
            let value = from(key, max, flag, u64::try_from(default).unwrap_or(u64::MAX))?;
            usize::try_from(value).with_context(|| format!("the setting {key} does not fit this machine"))
        };
        let per_second = from(
            "channels.publishPerSecond",
            PUBLISH_PER_SECOND_LIMIT,
            flags.channels_publish_per_second,
            u64::from(defaults.publish_per_second),
        )?;
        Ok(ChannelSettings {
            max_subscriptions: size(
                "channels.maxSubscriptions",
                MAX_SUBSCRIPTIONS_LIMIT,
                flags.channels_max_subscriptions,
                defaults.max_subscriptions,
            )?,
            max_message_bytes: size(
                "channels.maxMessageBytes",
                MAX_MESSAGE_BYTES_LIMIT,
                flags.channels_max_message_bytes,
                defaults.max_message_bytes,
            )?,
            publish_per_second: u32::try_from(per_second).with_context(|| "the setting channels.publishPerSecond does not fit")?,
            queue_messages: size("channels.queueMessages", QUEUE_MESSAGES_LIMIT, flags.channels_queue_messages, defaults.queue_messages)?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_key_has_a_flag() {
        assert!(!KEYS.is_empty());
        for spec in KEYS {
            assert!(FLAGS.iter().any(|(key, _)| *key == spec.key), "{} has no flag", spec.key);
        }
    }
}
