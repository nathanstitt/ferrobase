//! The settings of a seed run (plan 4d, rulings 13, 18 and 46): `seed.clock`, `seed.utcOffsetMinutes`, `seed.env` and
//! `seed.limitMs`. Each is a start-time key: the env `FERROBASE_SEED_CLOCK`, the file section `[seed]`, and
//! `ferrobase.seed.*` in `package.json`. A refusal names the key and its source and holds no value of a secret (these
//! keys hold none).
use std::time::Duration;

use anyhow::anyhow;
use ferrobase_config::{KeySpec, Layers, Level, Place, Raw, Registry, Source};
use ferrobase_data::seed::{SeedStart, day_of_text};
use ferrobase_js::seed::SeedEnv;

use crate::serve_settings::scalar;

/// The keys `seed.clock`, `seed.utcOffsetMinutes`, `seed.env` and `seed.limitMs` (rulings 13, 18, 46).
/// `serve_settings::registry()` and `dev_registry()` add them. Each is a key of the org.
pub const KEYS: &[KeySpec] = &[
    KeySpec { key: "seed.clock", place: Place::Start, repeat: false, level: Level::Org },
    KeySpec { key: "seed.utcOffsetMinutes", place: Place::Start, repeat: false, level: Level::Org },
    KeySpec { key: "seed.env", place: Place::Start, repeat: false, level: Level::Org },
    KeySpec { key: "seed.limitMs", place: Place::Start, repeat: false, level: Level::Org },
];

/// The default call limit and turn limit of a seed, in ms (ruling 46).
pub const DEFAULT_LIMIT_MS: u64 = 600_000;

/// The most that `seed.limitMs` takes: one day.
pub const MAX_LIMIT_MS: u64 = 86_400_000;

/// `seed.clock`: `fixed` (the default), `today`, `now` or a day `YYYY-MM-DD` (ruling 18).
///
/// # Errors
/// `invalid_config` for another value, including a day that the calendar does not have; the message names the key and its
/// source, not the value.
pub fn seed_start_of(layers: &Layers, registry: &Registry) -> anyhow::Result<SeedStart> {
    let Some((text, source)) = text_of(layers, registry, "seed.clock")? else { return Ok(SeedStart::Fixed) };
    match text.as_str() {
        "fixed" => Ok(SeedStart::Fixed),
        "today" => Ok(SeedStart::Today),
        "now" => Ok(SeedStart::Now),
        day => day_of_text(day).map(SeedStart::Day).ok_or_else(|| {
            crate::invalid_config(format!(
                "the setting seed.clock ({}): must be fixed, today, now or a day YYYY-MM-DD from 1970-01-01 to 9999-12-31",
                source.describe("seed.clock")
            ))
        }),
    }
}

/// The most minutes that `seed.utcOffsetMinutes` takes either side of UTC: 14 hours, the widest offset in use.
pub const MAX_UTC_OFFSET_MINUTES: i16 = 840;

/// `seed.utcOffsetMinutes`: the minutes that the seed's local midnight comes before UTC midnight. An optional `+` or `-`,
/// then digits, from -840 to 840; 0 when no layer has the key.
///
/// # Errors
/// `invalid_config` for another value; the message names the key and its source, not the value.
pub fn seed_utc_offset_of(layers: &Layers, registry: &Registry) -> anyhow::Result<i16> {
    let key = "seed.utcOffsetMinutes";
    let Some((text, source)) = text_of(layers, registry, key)? else { return Ok(0) };
    // `i16::from_str` takes an optional sign and then ASCII digits only: no space, no point, no exponent.
    match text.parse::<i16>() {
        Ok(minutes) if (-MAX_UTC_OFFSET_MINUTES..=MAX_UTC_OFFSET_MINUTES).contains(&minutes) => Ok(minutes),
        _ => Err(crate::invalid_config(format!(
            "the setting {key} ({}): must be a whole number of minutes from -{MAX_UTC_OFFSET_MINUTES} to {MAX_UTC_OFFSET_MINUTES}",
            source.describe(key)
        ))),
    }
}

/// `--env` first, then `seed.env`, then `default`.
///
/// # Errors
/// `seed_env_name` for a name that does not match `^[a-z][a-z0-9-]{0,31}$`; the message names where the name came from.
pub fn seed_env_of(flag: Option<&str>, layers: &Layers, registry: &Registry, default: &str) -> anyhow::Result<SeedEnv> {
    let (name, from) = match flag {
        Some(name) => (name.to_string(), "--env".to_string()),
        None => match text_of(layers, registry, "seed.env")? {
            Some((name, source)) => (name, format!("the setting seed.env, {}", source.describe("seed.env"))),
            None => (default.to_string(), "the default".to_string()),
        },
    };
    SeedEnv::parse(&name).map_err(|error| anyhow!("{error} ({from})"))
}

/// `--seed-limit-ms` first, then `seed.limitMs`, then 600,000 ms (1 to 86,400,000; `invalid_config` else).
///
/// # Errors
/// `invalid_config` for a limit out of the range.
pub fn seed_limit_of(flag: Option<u64>, layers: &Layers, registry: &Registry) -> anyhow::Result<Duration> {
    let (value, from) = match flag {
        Some(value) => (Some(value), "--seed-limit-ms".to_string()),
        None => match text_of(layers, registry, "seed.limitMs")? {
            Some((text, source)) => {
                (text.trim().parse::<u64>().ok(), format!("the setting seed.limitMs, {}", source.describe("seed.limitMs")))
            }
            None => return Ok(Duration::from_millis(DEFAULT_LIMIT_MS)),
        },
    };
    match value {
        Some(ms) if (1..=MAX_LIMIT_MS).contains(&ms) => Ok(Duration::from_millis(ms)),
        _ => Err(crate::invalid_config(format!("the seed limit ({from}) must be a whole number of ms from 1 to {MAX_LIMIT_MS}"))),
    }
}

/// The text of `key` with its source: a text of the flags, the env or the file, or a string or a number of
/// `package.json`. `None` when no layer has the key.
fn text_of(layers: &Layers, registry: &Registry, key: &str) -> anyhow::Result<Option<(String, Source)>> {
    match layers.raw(registry, key) {
        Some((Raw::Json(serde_json::Value::String(text)), source)) => Ok(Some((text, source))),
        Some((Raw::Json(serde_json::Value::Number(number)), source)) => Ok(Some((number.to_string(), source))),
        Some((Raw::Json(_), source)) => {
            Err(crate::invalid_config(format!("the setting {key} ({}): must be a text or a number", source.describe(key))))
        }
        _ => scalar(layers, registry, key),
    }
}
