//! The settings of Yjs documents (spec 2d section 19): the keys `yjs.*`. Each is a key of the org with a flag of `serve`;
//! the values go into `Limits::yjs` of the hub (`backend.rs`), and `ready.limits` tells a client seven of them.
//!
//! Each key has a default (spec 19) and a range. The largest value of a count or a size is 10 times its default, but:
//! - `yjs.maxStateBytes` and `yjs.maxTransferBytes`: at most 134,217,728 bytes, the `max_input_bytes` of the decode
//!   limits (plan 2d-3 ruling 25). An operator can lower them, not raise them.
//! - `yjs.applyBudgetBytes`: 536,870,912 to 68,719,476,736 bytes (ruling 32).
//! - `yjs.maxUpdateBytes` and `yjs.chunkBytes`: one frame stays at or below `MAX_FRAME_BYTES` with its headers (spec
//!   12.4), so their largest values are the frame less 25 and less 46 bytes.
//! - `yjs.compactRatio`: 0.01 to 1.0.
//!
//! The decode limits (`Limits::yjs.read_limits`) are not a key and have no flag (ruling 25): they are always
//! `ferrobase_yjs::PRODUCTION_READ_LIMITS`.
//!
//! A value out of its range, from a flag, an env variable or the file, refuses the start with `invalid_config`, and the
//! message names the key and the range.
use std::time::Duration;

use ferrobase_config::{KeySpec, Layers, Level, Place, Registry};
use ferrobase_sync::limits::YjsLimits;

use crate::serve_settings::{scalar, whole};

/// A key of the org, as the keys of channels (plan 9-1, ruling 8).
const fn key(key: &'static str) -> KeySpec {
    KeySpec { key, place: Place::Deployment, repeat: false, level: Level::Org }
}

/// The keys of Yjs documents, each a deployment value (env, flag or file).
pub const KEYS: &[KeySpec] = &[
    key("yjs.appendDelayMs"),
    key("yjs.applyBudgetBytes"),
    key("yjs.awarenessBytes"),
    key("yjs.awarenessPerSecond"),
    key("yjs.batchMaxBytes"),
    key("yjs.batchWindowMs"),
    key("yjs.chunkBytes"),
    key("yjs.chunkWindow"),
    key("yjs.compactLogBytes"),
    key("yjs.compactMaxRows"),
    key("yjs.compactRatio"),
    key("yjs.maxDocumentsPerConnection"),
    key("yjs.maxOpenDocuments"),
    key("yjs.maxStateBytes"),
    key("yjs.maxTransferBytes"),
    key("yjs.maxUpdateBytes"),
    key("yjs.parkAfterMs"),
    key("yjs.rateBurst"),
    key("yjs.ratePerSecond"),
    key("yjs.reassemblyBytes"),
    key("yjs.textDelayMs"),
    key("yjs.transferIdleMs"),
];

/// The flag of each key of [`KEYS`].
pub const FLAGS: &[(&str, &str)] = &[
    ("yjs.appendDelayMs", "--yjs-append-delay-ms"),
    ("yjs.applyBudgetBytes", "--yjs-apply-budget-bytes"),
    ("yjs.awarenessBytes", "--yjs-awareness-bytes"),
    ("yjs.awarenessPerSecond", "--yjs-awareness-per-second"),
    ("yjs.batchMaxBytes", "--yjs-batch-max-bytes"),
    ("yjs.batchWindowMs", "--yjs-batch-window-ms"),
    ("yjs.chunkBytes", "--yjs-chunk-bytes"),
    ("yjs.chunkWindow", "--yjs-chunk-window"),
    ("yjs.compactLogBytes", "--yjs-compact-log-bytes"),
    ("yjs.compactMaxRows", "--yjs-compact-max-rows"),
    ("yjs.compactRatio", "--yjs-compact-ratio"),
    ("yjs.maxDocumentsPerConnection", "--yjs-max-documents-per-connection"),
    ("yjs.maxOpenDocuments", "--yjs-max-open-documents"),
    ("yjs.maxStateBytes", "--yjs-max-state-bytes"),
    ("yjs.maxTransferBytes", "--yjs-max-transfer-bytes"),
    ("yjs.maxUpdateBytes", "--yjs-max-update-bytes"),
    ("yjs.parkAfterMs", "--yjs-park-after-ms"),
    ("yjs.rateBurst", "--yjs-rate-burst"),
    ("yjs.ratePerSecond", "--yjs-rate-per-second"),
    ("yjs.reassemblyBytes", "--yjs-reassembly-bytes"),
    ("yjs.textDelayMs", "--yjs-text-delay-ms"),
    ("yjs.transferIdleMs", "--yjs-transfer-idle-ms"),
];

/// The most that `yjs.maxStateBytes` and `yjs.maxTransferBytes` may be: `PRODUCTION_READ_LIMITS.max_input_bytes`
/// (ruling 25), 134,217,728 bytes.
pub const MAX_INPUT_BYTES_LIMIT: u64 = 134_217_728;

// The build fails when the decode limit of production and this bound part: both are held at the same number here (a
// `const` cannot convert `usize` to `u64` with no cast).
const _: () = assert!(MAX_INPUT_BYTES_LIMIT == 134_217_728 && ferrobase_yjs::PRODUCTION_READ_LIMITS.max_input_bytes == 134_217_728);
/// The least that `yjs.applyBudgetBytes` may be (ruling 32): one apply at `max_structs` is about 381 MiB.
pub const APPLY_BUDGET_MIN: u64 = 536_870_912;
/// The most that `yjs.applyBudgetBytes` may be (ruling 32): 64 GiB.
pub const APPLY_BUDGET_MAX: u64 = 68_719_476_736;
/// The most that `yjs.maxUpdateBytes` may be: an update frame with its header of 25 bytes fills one frame.
pub const MAX_UPDATE_BYTES_LIMIT: u64 = 1_048_551;
/// The most that `yjs.chunkBytes` may be: a chunk frame with its headers (25 + 21 bytes) fills one frame.
pub const CHUNK_BYTES_LIMIT: u64 = 1_048_530;
/// The least and the most of `yjs.compactRatio`.
pub const COMPACT_RATIO_RANGE: (f64, f64) = (0.01, 1.0);

/// The values of the keys `yjs.*`, as the hub takes them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct YjsSettings {
    /// The bounds of the hub (`Limits::yjs`), with `read_limits` always `PRODUCTION_READ_LIMITS`.
    pub limits: YjsLimits,
}

/// What the command line of `serve` gives for the keys `yjs.*`: a flag that is not given is `None`, and the layers decide.
/// The range of each is checked in [`YjsSettings::resolve`], so that a flag out of range is `invalid_config` with the
/// message of the key, as a value of the env or the file is.
#[derive(Debug, Clone, Default, clap::Args)]
pub struct YjsFlags {
    /// The default pause before an after-append job, in ms (0 to 300000; default 30000).
    #[arg(long, value_name = "MS")]
    pub yjs_append_delay_ms: Option<u64>,
    /// The estimated memory of all Yjs applies that run at once, in bytes (536870912 to 68719476736; default
    /// 1073741824). An apply over it gets server_busy.
    #[arg(long, value_name = "BYTES")]
    pub yjs_apply_budget_bytes: Option<u64>,
    /// The largest awareness update, in bytes (1 to 163840; default 16384).
    #[arg(long, value_name = "BYTES")]
    pub yjs_awareness_bytes: Option<u64>,
    /// The awareness frames of one connection for one document in each second (1 to 200; default 20).
    #[arg(long, value_name = "N")]
    pub yjs_awareness_per_second: Option<u64>,
    /// The size at which a batch of a Yjs room closes, in bytes (1 to 10485760; default 1048576).
    #[arg(long, value_name = "BYTES")]
    pub yjs_batch_max_bytes: Option<u64>,
    /// The longest time that a batch of a Yjs room stays open, in ms (1 to 200; default 20).
    #[arg(long, value_name = "MS")]
    pub yjs_batch_window_ms: Option<u64>,
    /// The most data bytes of one chunk (1 to 1048530; default 262144).
    #[arg(long, value_name = "BYTES")]
    pub yjs_chunk_bytes: Option<u64>,
    /// The chunks in flight with no chunk_ack (1 to 80; default 8).
    #[arg(long, value_name = "N")]
    pub yjs_chunk_window: Option<u64>,
    /// The log size below which a Yjs room does not compact, in bytes (1 to 10485760; default 1048576).
    #[arg(long, value_name = "BYTES")]
    pub yjs_compact_log_bytes: Option<u64>,
    /// The log rows at which a Yjs room compacts (1 to 20000; default 2000).
    #[arg(long, value_name = "N")]
    pub yjs_compact_max_rows: Option<u64>,
    /// A Yjs room compacts when its log passes this part of its checkpoint (0.01 to 1.0; default 0.25).
    #[arg(long, value_name = "RATIO")]
    pub yjs_compact_ratio: Option<f64>,
    /// The open Yjs documents of one connection (1 to 320; default 32).
    #[arg(long, value_name = "N")]
    pub yjs_max_documents_per_connection: Option<u64>,
    /// The Yjs rooms that the server holds in memory (1 to 10000; default 1000).
    #[arg(long, value_name = "N")]
    pub yjs_max_open_documents: Option<u64>,
    /// The largest encoded state of one Yjs document, in bytes (1 to 134217728; default 134217728).
    #[arg(long, value_name = "BYTES")]
    pub yjs_max_state_bytes: Option<u64>,
    /// The largest reassembled transfer, in bytes (1 to 134217728; default 67108864).
    #[arg(long, value_name = "BYTES")]
    pub yjs_max_transfer_bytes: Option<u64>,
    /// The largest client update that is not the first diff after a state_reply, in bytes (1 to 1048551; default
    /// 262144).
    #[arg(long, value_name = "BYTES")]
    pub yjs_max_update_bytes: Option<u64>,
    /// The idle time before a Yjs room with no connection parks, in ms (1 to 18000000; default 1800000).
    #[arg(long, value_name = "MS")]
    pub yjs_park_after_ms: Option<u64>,
    /// The size of the binary bucket of one connection, in frames (1 to 4000; default 400).
    #[arg(long, value_name = "N")]
    pub yjs_rate_burst: Option<u64>,
    /// The refill of the binary bucket of one connection, in frames a second (1 to 1000; default 100).
    #[arg(long, value_name = "N")]
    pub yjs_rate_per_second: Option<u64>,
    /// The bytes of all reassembly buffers of the server (1 to 5368709120, and at least yjs.maxTransferBytes; default
    /// 536870912).
    #[arg(long, value_name = "BYTES")]
    pub yjs_reassembly_bytes: Option<u64>,
    /// The pause before a Yjs room extracts the text of a document, in ms (0 to 100000; default 10000).
    #[arg(long, value_name = "MS")]
    pub yjs_text_delay_ms: Option<u64>,
    /// A transfer with no chunk for this long is dropped, in ms (1 to 300000; default 30000).
    #[arg(long, value_name = "MS")]
    pub yjs_transfer_idle_ms: Option<u64>,
}

impl YjsFlags {
    /// The key of each flag that is given.
    #[must_use]
    pub fn given_keys(&self) -> Vec<&'static str> {
        let given = [
            (self.yjs_append_delay_ms.is_some(), "yjs.appendDelayMs"),
            (self.yjs_apply_budget_bytes.is_some(), "yjs.applyBudgetBytes"),
            (self.yjs_awareness_bytes.is_some(), "yjs.awarenessBytes"),
            (self.yjs_awareness_per_second.is_some(), "yjs.awarenessPerSecond"),
            (self.yjs_batch_max_bytes.is_some(), "yjs.batchMaxBytes"),
            (self.yjs_batch_window_ms.is_some(), "yjs.batchWindowMs"),
            (self.yjs_chunk_bytes.is_some(), "yjs.chunkBytes"),
            (self.yjs_chunk_window.is_some(), "yjs.chunkWindow"),
            (self.yjs_compact_log_bytes.is_some(), "yjs.compactLogBytes"),
            (self.yjs_compact_max_rows.is_some(), "yjs.compactMaxRows"),
            (self.yjs_compact_ratio.is_some(), "yjs.compactRatio"),
            (self.yjs_max_documents_per_connection.is_some(), "yjs.maxDocumentsPerConnection"),
            (self.yjs_max_open_documents.is_some(), "yjs.maxOpenDocuments"),
            (self.yjs_max_state_bytes.is_some(), "yjs.maxStateBytes"),
            (self.yjs_max_transfer_bytes.is_some(), "yjs.maxTransferBytes"),
            (self.yjs_max_update_bytes.is_some(), "yjs.maxUpdateBytes"),
            (self.yjs_park_after_ms.is_some(), "yjs.parkAfterMs"),
            (self.yjs_rate_burst.is_some(), "yjs.rateBurst"),
            (self.yjs_rate_per_second.is_some(), "yjs.ratePerSecond"),
            (self.yjs_reassembly_bytes.is_some(), "yjs.reassemblyBytes"),
            (self.yjs_text_delay_ms.is_some(), "yjs.textDelayMs"),
            (self.yjs_transfer_idle_ms.is_some(), "yjs.transferIdleMs"),
        ];
        given.into_iter().filter_map(|(is_given, key)| is_given.then_some(key)).collect()
    }
}

/// The range of a whole key: the least and the most value.
struct Range {
    min: u64,
    max: u64,
}

/// The range of a count or a size: 1 to 10 times its default.
fn ten_times(default: u64) -> Range {
    Range { min: 1, max: default.saturating_mul(10) }
}

/// `value` as a `u64`; each `usize` of this crate's targets fits.
fn wide(value: usize) -> u64 {
    u64::try_from(value).unwrap_or(u64::MAX)
}

/// `value` as a `u64` of milliseconds.
fn millis(value: Duration) -> u64 {
    u64::try_from(value.as_millis()).unwrap_or(u64::MAX)
}

impl YjsSettings {
    /// The value of each key: the flag if given, else the layers, else the default.
    ///
    /// # Errors
    /// An `invalid_config` refusal for a value that is not a number in the range of its key (from a flag, the env or the
    /// file), or for `yjs.reassemblyBytes` below `yjs.maxTransferBytes`; the message names the key and its range.
    pub fn resolve(flags: &YjsFlags, layers: &Layers, registry: &Registry) -> anyhow::Result<YjsSettings> {
        Self::read(flags, layers, registry).map_err(|error| crate::invalid_config(format!("{error:#}")))
    }

    /// [`YjsSettings::resolve`] with plain errors; `resolve` makes each an `invalid_config` refusal.
    fn read(flags: &YjsFlags, layers: &Layers, registry: &Registry) -> anyhow::Result<YjsSettings> {
        let d = YjsLimits::default();
        let value = |key: &str, range: Range, flag: Option<u64>, default: u64| -> anyhow::Result<u64> {
            match flag {
                Some(given) if (range.min..=range.max).contains(&given) => Ok(given),
                Some(given) => {
                    anyhow::bail!(
                        "the setting {key} (--{}): must be a whole number from {} to {}; it is {given}",
                        flag_of(key),
                        range.min,
                        range.max
                    )
                }
                None => Ok(whole(layers, registry, key, range.min, range.max)?.map_or(default, |(value, _)| value)),
            }
        };
        let size = |key: &str, range: Range, flag: Option<u64>, default: usize| -> anyhow::Result<usize> {
            let found = value(key, range, flag, wide(default))?;
            usize::try_from(found).map_err(|_| anyhow::anyhow!("the setting {key} does not fit this machine"))
        };
        let per_second = |key: &str, flag: Option<u64>, default: u32| -> anyhow::Result<u32> {
            let found = value(key, ten_times(u64::from(default)), flag, u64::from(default))?;
            u32::try_from(found).map_err(|_| anyhow::anyhow!("the setting {key} does not fit"))
        };
        let delay = |key: &str, range: Range, flag: Option<u64>, default: Duration| -> anyhow::Result<Duration> {
            value(key, range, flag, millis(default)).map(Duration::from_millis)
        };
        let input_bytes = || Range { min: 1, max: MAX_INPUT_BYTES_LIMIT };
        let limits = YjsLimits {
            max_documents_per_connection: size(
                "yjs.maxDocumentsPerConnection",
                ten_times(wide(d.max_documents_per_connection)),
                flags.yjs_max_documents_per_connection,
                d.max_documents_per_connection,
            )?,
            max_open_documents: size(
                "yjs.maxOpenDocuments",
                ten_times(wide(d.max_open_documents)),
                flags.yjs_max_open_documents,
                d.max_open_documents,
            )?,
            max_update_bytes: size(
                "yjs.maxUpdateBytes",
                Range { min: 1, max: MAX_UPDATE_BYTES_LIMIT },
                flags.yjs_max_update_bytes,
                d.max_update_bytes,
            )?,
            chunk_bytes: size("yjs.chunkBytes", Range { min: 1, max: CHUNK_BYTES_LIMIT }, flags.yjs_chunk_bytes, d.chunk_bytes)?,
            chunk_window: size("yjs.chunkWindow", ten_times(wide(d.chunk_window)), flags.yjs_chunk_window, d.chunk_window)?,
            max_transfer_bytes: value("yjs.maxTransferBytes", input_bytes(), flags.yjs_max_transfer_bytes, d.max_transfer_bytes)?,
            reassembly_bytes: value("yjs.reassemblyBytes", ten_times(d.reassembly_bytes), flags.yjs_reassembly_bytes, d.reassembly_bytes)?,
            transfer_idle: delay("yjs.transferIdleMs", ten_times(millis(d.transfer_idle)), flags.yjs_transfer_idle_ms, d.transfer_idle)?,
            max_state_bytes: value("yjs.maxStateBytes", input_bytes(), flags.yjs_max_state_bytes, d.max_state_bytes)?,
            awareness_bytes: size("yjs.awarenessBytes", ten_times(wide(d.awareness_bytes)), flags.yjs_awareness_bytes, d.awareness_bytes)?,
            awareness_per_second: per_second("yjs.awarenessPerSecond", flags.yjs_awareness_per_second, d.awareness_per_second)?,
            rate_per_second: per_second("yjs.ratePerSecond", flags.yjs_rate_per_second, d.rate_per_second)?,
            rate_burst: per_second("yjs.rateBurst", flags.yjs_rate_burst, d.rate_burst)?,
            batch_window: delay("yjs.batchWindowMs", ten_times(millis(d.batch_window)), flags.yjs_batch_window_ms, d.batch_window)?,
            batch_max_bytes: size("yjs.batchMaxBytes", ten_times(wide(d.batch_max_bytes)), flags.yjs_batch_max_bytes, d.batch_max_bytes)?,
            compact_log_bytes: value(
                "yjs.compactLogBytes",
                ten_times(d.compact_log_bytes),
                flags.yjs_compact_log_bytes,
                d.compact_log_bytes,
            )?,
            compact_ratio: ratio(flags.yjs_compact_ratio, layers, registry, d.compact_ratio)?,
            compact_max_rows: value("yjs.compactMaxRows", ten_times(d.compact_max_rows), flags.yjs_compact_max_rows, d.compact_max_rows)?,
            park_after: delay("yjs.parkAfterMs", ten_times(millis(d.park_after)), flags.yjs_park_after_ms, d.park_after)?,
            append_delay: delay(
                "yjs.appendDelayMs",
                Range { min: 0, max: millis(d.append_delay).saturating_mul(10) },
                flags.yjs_append_delay_ms,
                d.append_delay,
            )?,
            text_delay: delay(
                "yjs.textDelayMs",
                Range { min: 0, max: millis(d.text_delay).saturating_mul(10) },
                flags.yjs_text_delay_ms,
                d.text_delay,
            )?,
            apply_budget_bytes: value(
                "yjs.applyBudgetBytes",
                Range { min: APPLY_BUDGET_MIN, max: APPLY_BUDGET_MAX },
                flags.yjs_apply_budget_bytes,
                d.apply_budget_bytes,
            )?,
            // Ruling 25: never a key and never a flag.
            read_limits: ferrobase_yjs::PRODUCTION_READ_LIMITS,
        };
        if limits.reassembly_bytes < limits.max_transfer_bytes {
            anyhow::bail!(
                "the setting yjs.reassemblyBytes is {}, below yjs.maxTransferBytes {}: the reassembly buffers could not hold one transfer",
                limits.reassembly_bytes,
                limits.max_transfer_bytes
            );
        }
        Ok(YjsSettings { limits })
    }
}

/// The flag of `key`, without its `--`.
fn flag_of(key: &str) -> &'static str {
    FLAGS.iter().find(|(name, _)| *name == key).map_or("yjs-flag", |(_, flag)| flag.trim_start_matches("--"))
}

/// `yjs.compactRatio`: the flag if given, else the layers, else the default; 0.01 to 1.0.
fn ratio(flag: Option<f64>, layers: &Layers, registry: &Registry, default: f64) -> anyhow::Result<f64> {
    let key = "yjs.compactRatio";
    let (min, max) = COMPACT_RATIO_RANGE;
    let (found, place) = match flag {
        Some(value) => (Some(value), "--yjs-compact-ratio".to_string()),
        None => match scalar(layers, registry, key)? {
            Some((text, source)) => (text.trim().parse::<f64>().ok(), source.describe(key)),
            None => return Ok(default),
        },
    };
    match found {
        Some(value) if (min..=max).contains(&value) => Ok(value),
        _ => anyhow::bail!("the setting {key} ({place}): must be a number from {min} to {max}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_key_has_a_flag_and_the_lists_are_in_key_order() {
        assert_eq!(KEYS.len(), FLAGS.len());
        for (spec, (key, flag)) in KEYS.iter().zip(FLAGS) {
            assert_eq!(spec.key, *key);
            assert!(flag.starts_with("--yjs-"), "{flag}");
        }
        assert!(KEYS.windows(2).all(|pair| pair[0].key < pair[1].key), "the keys are in key order");
    }

    #[test]
    fn the_frame_bounds_leave_room_for_the_headers() {
        use ferrobase_sync::{
            limits::MAX_FRAME_BYTES,
            yjs_wire::{CHUNK_HEADER_BYTES, HEADER_BYTES},
        };
        let frame = u64::try_from(MAX_FRAME_BYTES).unwrap();
        let (header, chunk_header) = (u64::try_from(HEADER_BYTES).unwrap(), u64::try_from(CHUNK_HEADER_BYTES).unwrap());
        assert_eq!(MAX_UPDATE_BYTES_LIMIT, frame - header);
        assert_eq!(CHUNK_BYTES_LIMIT, frame - header - chunk_header);
    }
}
