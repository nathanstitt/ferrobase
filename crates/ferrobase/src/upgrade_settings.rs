//! The settings of the upgrades on a schedule (lane D): the keys `upgrades.*` and the windows that they name. Each key
//! has a place in `package.json`. A refusal names the key and its source, never the value.
use std::fmt;

use anyhow::bail;
use chrono::{DateTime, NaiveDate, TimeDelta, TimeZone as _, Utc};
use ferrobase_config::{AppKey, KeySpec, Layers, Level, Place, Raw, Registry, Source, app_key};
use ferrobase_data::PackageName;
use ferrobase_js::job_name_ok;

use crate::serve_settings::scalar;
use crate::stored_settings::{CheckReason, key_fault};

const AUTO: &str = "upgrades.auto";
const RESULT_JOB: &str = "upgrades.resultJob";
const TIME_ZONE: &str = "upgrades.timeZone";
const WINDOW: &str = "upgrades.window";

const MINUTES_PER_DAY: u16 = 24 * 60;

const fn key(key: &'static str) -> KeySpec {
    KeySpec { key, place: Place::Start, repeat: false, level: Level::Org }
}

/// The keys `upgrades.*`. `serve_settings::registry()` and `serve_settings::dev_registry()` add them.
pub const KEYS: &[KeySpec] = &[key(AUTO), key(RESULT_JOB), key(TIME_ZONE), key(WINDOW)];

/// `upgrades.window`: a time of each day, in the zone of the settings. It can pass midnight.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Window {
    /// The minute of the day.
    start: u16,
    /// The minute of the day; never `start`.
    end: u16,
}

impl Window {
    /// The window of `HH:MM-HH:MM`, or `None` for another text and for two equal times.
    #[must_use]
    pub fn parse(text: &str) -> Option<Window> {
        fn two_digits(text: &str, max: u16) -> Option<u16> {
            let digits = text.len() == 2 && text.bytes().all(|byte| byte.is_ascii_digit());
            text.parse().ok().filter(|value| digits && *value <= max)
        }
        fn minute_of_day(text: &str) -> Option<u16> {
            let (hour, minute) = text.split_once(':')?;
            Some(two_digits(hour, 23)? * 60 + two_digits(minute, 59)?)
        }
        let (start, end) = text.split_once('-')?;
        let (start, end) = (minute_of_day(start)?, minute_of_day(end)?);
        (start != end).then_some(Window { start, end })
    }

    fn minutes(self) -> u16 {
        if self.end > self.start { self.end - self.start } else { self.end + MINUTES_PER_DAY - self.start }
    }
}

/// The text `HH:MM-HH:MM`.
impl fmt::Display for Window {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Window { start, end } = *self;
        write!(f, "{:02}:{:02}-{:02}:{:02}", start / 60, start % 60, end / 60, end % 60)
    }
}

/// `upgrades.resultJob`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResultJob {
    /// The package that owns the job.
    pub package: String,
    /// The name of the job in its package.
    pub job: String,
}

impl ResultJob {
    /// The job of `<package>.<job>`, split at the first dot: a job name can hold dots, a package name cannot.
    fn parse(text: &str) -> Option<ResultJob> {
        let (package, job) = text.split_once('.')?;
        PackageName::parse(package).ok()?;
        job_name_ok(job).then(|| ResultJob { package: package.to_string(), job: job.to_string() })
    }
}

/// The values of the keys `upgrades.*`.
#[derive(Clone, Debug, PartialEq)]
pub struct UpgradeSettings {
    /// `upgrades.auto`.
    pub auto: bool,
    /// `upgrades.window`.
    pub window: Window,
    /// `upgrades.timeZone`.
    pub zone: chrono_tz::Tz,
    /// `upgrades.resultJob`.
    pub result_job: Option<ResultJob>,
}

impl Default for UpgradeSettings {
    fn default() -> Self {
        UpgradeSettings { auto: false, window: Window { start: 3 * 60, end: 5 * 60 }, zone: chrono_tz::UTC, result_job: None }
    }
}

/// Where a time is in relation to the windows; the times are milliseconds of UTC.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowAt {
    /// The time is in the window that has these ends.
    Inside {
        /// The start of the window.
        start_ms: i64,
        /// The first time after the window.
        end_ms: i64,
    },
    /// The time is in no window.
    Before {
        /// The next start; `i64::MAX` for a time that no calendar holds.
        start_ms: i64,
    },
}

/// The text of a key and its source; `None` when no layer has the key. A value of `package.json` and a stored value must
/// be a JSON string.
fn text_of(layers: &Layers, registry: &Registry, key: &str) -> anyhow::Result<Option<(String, Source)>> {
    match layers.raw(registry, key) {
        Some((Raw::Json(serde_json::Value::String(text)), source)) => Ok(Some((text, source))),
        Some((Raw::Json(_), source)) => {
            Err(key_fault(key, CheckReason::NotValid, format!("the setting {key} ({}): must be a text", source.describe(key))))
        }
        _ => scalar(layers, registry, key),
    }
}

/// The value of `key` as `parse` reads it; `None` when no layer has the key.
fn parsed<T>(layers: &Layers, registry: &Registry, key: &str, form: &str, parse: impl Fn(&str) -> Option<T>) -> anyhow::Result<Option<T>> {
    let Some((text, source)) = text_of(layers, registry, key)? else { return Ok(None) };
    let value = parse(&text)
        .ok_or_else(|| key_fault(key, CheckReason::NotValid, format!("the setting {key} ({}): must be {form}", source.describe(key))))?;
    Ok(Some(value))
}

/// Refuses a member of `ferrobase.upgrades` that is not a key: a wrong name would else leave the default with no notice.
fn check_section(layers: &Layers) -> anyhow::Result<()> {
    let Ok(section) = app_key(&layers.package_json, AppKey::Upgrades) else {
        bail!("package.json ferrobase must be an object");
    };
    let Some(section) = section else { return Ok(()) };
    let Some(members) = section.as_object() else { bail!("package.json ferrobase.upgrades must be an object") };
    for member in members.keys() {
        let name = format!("upgrades.{member}");
        if !KEYS.iter().any(|spec| spec.key == name) {
            bail!("package.json ferrobase.{name} is not a known setting");
        }
    }
    Ok(())
}

impl UpgradeSettings {
    /// The settings from the layers: a key that no layer gives has its default.
    ///
    /// # Errors
    /// An `invalid_config` refusal: a value that does not fit its key, or a member of `ferrobase.upgrades` that is not a
    /// key.
    pub fn resolve(layers: &Layers, registry: &Registry) -> anyhow::Result<UpgradeSettings> {
        Self::values(layers, registry).map_err(|error| crate::invalid_config(format!("{error:#}")))
    }

    /// The check of [`UpgradeSettings::resolve`] with the error of the refused key, for the check of a section.
    pub(crate) fn check(layers: &Layers, registry: &Registry) -> anyhow::Result<()> {
        Self::values(layers, registry).map(drop)
    }

    fn values(layers: &Layers, registry: &Registry) -> anyhow::Result<UpgradeSettings> {
        check_section(layers)?;
        let default = UpgradeSettings::default();
        let auto = parsed(layers, registry, AUTO, "off or on", |text| match text {
            "off" => Some(false),
            "on" => Some(true),
            _ => None,
        })?;
        let window = parsed(layers, registry, WINDOW, "HH:MM-HH:MM, two different times from 00:00 to 23:59", Window::parse)?;
        let zone = parsed(layers, registry, TIME_ZONE, "the IANA name of a time zone, such as Europe/Berlin", |text| {
            text.parse::<chrono_tz::Tz>().ok()
        })?;
        let result_job = parsed(layers, registry, RESULT_JOB, "<package>.<job>", ResultJob::parse)?;
        Ok(UpgradeSettings {
            auto: auto.unwrap_or(default.auto),
            window: window.unwrap_or(default.window),
            zone: zone.unwrap_or(default.zone),
            result_job,
        })
    }

    /// The window that holds `now_ms`, or the next start.
    #[must_use]
    pub fn window_at(&self, now_ms: i64) -> WindowAt {
        let never = WindowAt::Before { start_ms: i64::MAX };
        let Some(now) = DateTime::<Utc>::from_timestamp_millis(now_ms) else { return never };
        let today = now.with_timezone(&self.zone).date_naive();
        let length_ms = i64::from(self.window.minutes()) * 60_000;
        // Yesterday: its window can pass midnight. Tomorrow: the next start after the window of today.
        let days = [today.pred_opt(), Some(today), today.succ_opt()];
        for start_ms in days.into_iter().flatten().filter_map(|day| self.start_on(day)) {
            let end_ms = start_ms.saturating_add(length_ms);
            if now_ms < end_ms {
                return if start_ms <= now_ms { WindowAt::Inside { start_ms, end_ms } } else { WindowAt::Before { start_ms } };
            }
        }
        never
    }

    /// The start of the window of `day`: a local time that the zone skips moves to the first minute that it has, and a
    /// local time that it has two times is the first one.
    fn start_on(&self, day: NaiveDate) -> Option<i64> {
        let local = day.and_hms_opt(u32::from(self.window.start / 60), u32::from(self.window.start % 60), 0)?;
        // No zone skips more than one day.
        (0..=i64::from(MINUTES_PER_DAY))
            .find_map(|skipped| self.zone.from_local_datetime(&(local + TimeDelta::minutes(skipped))).earliest())
            .map(|start| start.timestamp_millis())
    }

    /// The warn line `auto_upgrades_on` of a start, when `upgrades.auto` is on from a source that the deployment did not
    /// choose. Only a start calls it, so that a write of a key writes no line.
    pub fn warn_at_start(&self, layers: &Layers, registry: &Registry) {
        if !self.auto {
            return;
        }
        let source = match layers.raw(registry, AUTO) {
            Some((_, Source::Package)) => "package.json",
            Some((_, Source::Stored)) => "the database",
            _ => return,
        };
        tracing::warn!(
            event = "auto_upgrades_on",
            key = AUTO,
            source,
            "auto_upgrades_on: the setting {AUTO} is on in {source}: packages can change with no action of an operator"
        );
    }
}
