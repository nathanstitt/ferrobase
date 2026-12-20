//! The settings of the log (plan ruling 15): the keys `log.*`. `log.sentry.dsn` is a secret key: it is never read here,
//! never in the configuration file and never in a message. A refusal names the key, its source and the rule; it holds
//! no value.
use anyhow::anyhow;
use ferrobase_config::{KeySpec, Layers, Level, Place, Registry, Source};
use ferrobase_log::{database::DatabaseConfig, line::parse_level};
use tracing::level_filters::LevelFilter;

use crate::serve_settings::{scalar, whole};

const MAX_KEEP_DAYS: u64 = 3650;
const MAX_ENVIRONMENT_CHARS: usize = 64;

/// A key of the log. The keys `log.sentry.*` are of the shard (plan 9-1, ruling 8): only the supervisor gives the
/// Sentry of an org.
const fn log_key(key: &'static str, place: Place, level: Level) -> KeySpec {
    KeySpec { key, place, repeat: false, level }
}

/// The settings of the log. `Debug` is derived: no field holds a secret.
#[derive(Debug, Clone, PartialEq)]
pub struct LogSettings {
    /// `log.sqliteLevel`: the lowest level of the log database; `off` makes no database.
    pub sqlite_level: LevelFilter,
    /// `log.keepDays`: the days that a line is kept.
    pub keep_days: u32,
    /// `log.sentry.environment`.
    pub sentry_environment: String,
    /// `log.sentry.sampleRate`: from 0 to 1.
    pub sentry_sample_rate: f32,
}

impl Default for LogSettings {
    fn default() -> Self {
        LogSettings { sqlite_level: LevelFilter::INFO, keep_days: 14, sentry_environment: "production".to_owned(), sentry_sample_rate: 1.0 }
    }
}

/// A refusal with the key, the source and the rule, and no value.
fn refusal(key: &str, source: &Source, rule: &str) -> anyhow::Error {
    anyhow!("the setting {key} ({}): {rule}", source.describe(key))
}

impl LogSettings {
    /// The keys `log.*`: four deployment values and the secret `log.sentry.dsn`.
    pub const KEYS: &'static [KeySpec] = &[
        log_key("log.sqliteLevel", Place::Deployment, Level::Org),
        log_key("log.keepDays", Place::Deployment, Level::Org),
        log_key("log.sentry.dsn", Place::Secret, Level::Shard),
        log_key("log.sentry.environment", Place::Deployment, Level::Shard),
        log_key("log.sentry.sampleRate", Place::Deployment, Level::Shard),
    ];

    /// The settings from the layers: a key that no layer gives has its default. The DSN is not read here: the secret
    /// store holds it, and its rules are those of the Sentry client.
    ///
    /// # Errors
    /// A value that the rules refuse; the message names the key, the source and the rule, and holds no value.
    pub fn resolve(layers: &Layers, registry: &Registry) -> anyhow::Result<LogSettings> {
        let defaults = LogSettings::default();
        let sqlite_level = match scalar(layers, registry, "log.sqliteLevel")? {
            None => defaults.sqlite_level,
            Some((text, source)) => {
                parse_level(&text).ok_or_else(|| refusal("log.sqliteLevel", &source, "must be off, error, warn, info, debug or trace"))?
            }
        };
        let keep_days =
            whole(layers, registry, "log.keepDays", 1, MAX_KEEP_DAYS)?.map_or(Ok(defaults.keep_days), |(value, _)| u32::try_from(value))?;
        let sentry_environment = match scalar(layers, registry, "log.sentry.environment")? {
            None => defaults.sentry_environment,
            Some((text, source)) => {
                let fits = (1..=MAX_ENVIRONMENT_CHARS).contains(&text.chars().count())
                    && text.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'));
                if !fits {
                    return Err(refusal("log.sentry.environment", &source, "must be 1 to 64 characters of A-Z a-z 0-9 _ . -"));
                }
                text
            }
        };
        let sentry_sample_rate = match scalar(layers, registry, "log.sentry.sampleRate")? {
            None => defaults.sentry_sample_rate,
            // No trim, as for the level and the environment: a value with a space around it is refused.
            Some((text, source)) => match text.parse::<f32>() {
                // `-0.0` is in the range; it is stored as `0.0`.
                Ok(rate) if rate.is_finite() && (0.0..=1.0).contains(&rate) => rate.abs(),
                _ => return Err(refusal("log.sentry.sampleRate", &source, "must be a decimal from 0 to 1")),
            },
        };
        Ok(LogSettings { sqlite_level, keep_days, sentry_environment, sentry_sample_rate })
    }

    /// The database part, or none for `off`.
    #[must_use]
    pub fn database(&self) -> Option<DatabaseConfig> {
        (self.sqlite_level != LevelFilter::OFF).then_some(DatabaseConfig { level: self.sqlite_level, keep_days: self.keep_days })
    }
}
