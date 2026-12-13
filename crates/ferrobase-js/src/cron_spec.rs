//! The five-field schedule of `cron.schedule` (docs/plans/2026-12-12-js-runtime-3b.md, ruling 22).
//!
//! The fields are minute, hour, day of the month, month and day of the week, in UTC. The parser keeps one bit for each
//! allowed value. The day rule is the one of cron: when both day fields start with something other than `*`, a day
//! matches when either field matches; when one of them starts with `*`, a day must match both.

/// How far `next_after` looks: one cycle of 400 years of the calendar, which is also a whole number of weeks, so a
/// schedule that matches at all matches within it (a 29 February on a given day of the week included).
const WINDOW_DAYS: i64 = 146_097;

const MONTHS: [&str; 12] = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"];
const WEEKDAYS: [&str; 7] = ["sun", "mon", "tue", "wed", "thu", "fri", "sat"];

/// A five-field schedule in UTC (ruling 22).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CronSpec {
    minutes: u64,
    hours: u32,
    days_of_month: u32,
    months: u16,
    days_of_week: u8,
    /// The field of the day of the month starts with `*`.
    any_day_of_month: bool,
    /// The field of the day of the week starts with `*`.
    any_day_of_week: bool,
}

/// The text of a schedule that does not parse.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct CronError(pub String);

/// The range and the names of one field.
struct Field {
    name: &'static str,
    min: u32,
    max: u32,
    names: &'static [&'static str],
    /// The number of the first name (`jan` is 1, `sun` is 0).
    names_from: u32,
}

const MINUTE: Field = Field { name: "minute", min: 0, max: 59, names: &[], names_from: 0 };
const HOUR: Field = Field { name: "hour", min: 0, max: 23, names: &[], names_from: 0 };
const DAY_OF_MONTH: Field = Field { name: "day of the month", min: 1, max: 31, names: &[], names_from: 0 };
const MONTH: Field = Field { name: "month", min: 1, max: 12, names: &MONTHS, names_from: 1 };
// 7 is Sunday too; the parser folds it to 0.
const DAY_OF_WEEK: Field = Field { name: "day of the week", min: 0, max: 7, names: &WEEKDAYS, names_from: 0 };

impl Field {
    fn error(&self, text: &str, why: &str) -> CronError {
        CronError(format!("the {} field `{text}` {why}", self.name))
    }

    /// One number or name.
    fn value(&self, text: &str, whole: &str, is_end: bool) -> Result<u32, CronError> {
        if !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit()) {
            let number: u32 =
                text.parse().map_err(|_| self.error(whole, &format!("has the number `{text}` out of range {}-{}", self.min, self.max)))?;
            if number < self.min || number > self.max {
                return Err(self.error(whole, &format!("has the number `{text}` out of range {}-{}", self.min, self.max)));
            }
            return Ok(number);
        }
        let lower = text.to_ascii_lowercase();
        match self.names.iter().position(|name| *name == lower) {
            // `fri-sun` ends on Sunday, which is 7 as the end of a range.
            Some(0) if is_end && self.name == DAY_OF_WEEK.name => Ok(7),
            Some(index) => Ok(self.names_from + u32::try_from(index).unwrap_or(0)),
            None => {
                Err(self
                    .error(whole, &format!("has `{text}`, which is not a number{}", if self.names.is_empty() { "" } else { " or a name" })))
            }
        }
    }

    /// The bits of a list of items, and whether the field starts with `*`.
    fn bits(&self, text: &str) -> Result<(u64, bool), CronError> {
        if text.is_empty() {
            return Err(self.error(text, "is empty"));
        }
        let mut bits = 0_u64;
        for item in text.split(',') {
            if item.is_empty() {
                return Err(self.error(text, "has an empty item in its list"));
            }
            let (range, step) = match item.split_once('/') {
                Some((range, step)) => (range, Some(step)),
                None => (item, None),
            };
            let has_step = step.is_some();
            let step = match step {
                None => 1,
                // Digits only: Rust parses `+5` as a number, cron does not.
                Some(step) => match step.parse::<u32>() {
                    Ok(number) if step.bytes().all(|byte| byte.is_ascii_digit()) && (1..=self.max).contains(&number) => number,
                    _ => return Err(self.error(text, &format!("has the step `{step}`: use a whole number from 1 to {}", self.max))),
                },
            };
            let (from, to) = if range == "*" {
                (self.min, if self.max == 7 { 6 } else { self.max })
            } else if let Some((from, to)) = range.split_once('-') {
                let from = self.value(from, text, false)?;
                let to = self.value(to, text, true)?;
                if from > to {
                    return Err(self.error(text, &format!("has the range `{range}` that goes down")));
                }
                (from, to)
            } else {
                if has_step {
                    return Err(self.error(text, &format!("has a step on `{range}`: a step needs `*` or a range")));
                }
                let value = self.value(range, text, false)?;
                (value, value)
            };
            let mut value = from;
            while value <= to {
                bits |= 1_u64 << (if self.max == 7 && value == 7 { 0 } else { value });
                value += step;
            }
        }
        Ok((bits, text.starts_with('*')))
    }
}

impl CronSpec {
    /// Parses `text`: five fields with `*`, `n`, `a-b`, `a,b`, `*/s`, `a-b/s`; months 1-12 or `jan`-`dec`; days of the
    /// week 0-7 (0 and 7 are Sunday) or `sun`-`sat`. When both day fields are not `*`, a day matches either (the rule
    /// of cron).
    ///
    /// # Errors
    ///
    /// `CronError` with the field and the text that is not valid.
    pub fn parse(text: &str) -> Result<CronSpec, CronError> {
        let fields: Vec<&str> = text.split_whitespace().collect();
        if fields.len() != 5 {
            return Err(CronError(format!(
                "a schedule has 5 fields (minute hour day-of-month month day-of-week), and this one has {}",
                fields.len()
            )));
        }
        let (minutes, _) = MINUTE.bits(fields[0])?;
        let (hours, _) = HOUR.bits(fields[1])?;
        let (days_of_month, any_day_of_month) = DAY_OF_MONTH.bits(fields[2])?;
        let (months, _) = MONTH.bits(fields[3])?;
        let (days_of_week, any_day_of_week) = DAY_OF_WEEK.bits(fields[4])?;
        Ok(CronSpec {
            minutes,
            hours: u32::try_from(hours).unwrap_or(0),
            days_of_month: u32::try_from(days_of_month >> 1).unwrap_or(0),
            months: u16::try_from(months >> 1).unwrap_or(0),
            days_of_week: u8::try_from(days_of_week).unwrap_or(0),
            any_day_of_month,
            any_day_of_week,
        })
    }

    /// The first minute strictly after `after_ms` (ms since the epoch, UTC) that the schedule matches, in ms; `None`
    /// when the schedule never matches (`0 0 30 2 *`): no minute in the next 400 years.
    #[must_use]
    pub fn next_after(&self, after_ms: i64) -> Option<i64> {
        let start_minute = after_ms.div_euclid(60_000).checked_add(1)?;
        let start_day = start_minute.div_euclid(1440);
        let start_in_day = start_minute.rem_euclid(1440);
        let last_day = start_day.checked_add(WINDOW_DAYS)?;
        let mut day = start_day;
        while day <= last_day {
            let (_, month, day_of_month) = civil_from_days(day);
            if self.day_matches(day, month, day_of_month) {
                let from = if day == start_day { start_in_day } else { 0 };
                if let Some(in_day) = self.first_time_from(from) {
                    return day.checked_mul(1440)?.checked_add(in_day)?.checked_mul(60_000);
                }
            }
            day += 1;
        }
        None
    }

    fn day_matches(&self, day: i64, month: u32, day_of_month: u32) -> bool {
        if self.months & (1 << (month - 1)) == 0 {
            return false;
        }
        // 1970-01-01 was a Thursday.
        let weekday = u32::try_from((day + 4).rem_euclid(7)).unwrap_or(0);
        let of_month = self.days_of_month & (1 << (day_of_month - 1)) != 0;
        let of_week = self.days_of_week & (1 << weekday) != 0;
        if self.any_day_of_month || self.any_day_of_week { of_month && of_week } else { of_month || of_week }
    }

    /// The first minute of a day at or after the minute `from` of the day that the hours and minutes allow.
    fn first_time_from(&self, from: i64) -> Option<i64> {
        let mut hour = from / 60;
        let mut minute = from % 60;
        while hour < 24 {
            if self.hours & (1 << hour) != 0 {
                while minute < 60 {
                    if self.minutes & (1 << minute) != 0 {
                        return Some(hour * 60 + minute);
                    }
                    minute += 1;
                }
            }
            hour += 1;
            minute = 0;
        }
        None
    }
}

/// The year, month (1-12) and day of the month of a day count since 1970-01-01 (the algorithm of Howard Hinnant).
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let day_of_era = z.rem_euclid(146_097);
    let year_of_era = (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = u32::try_from(day_of_year - (153 * shifted_month + 2) / 5 + 1).unwrap_or(1);
    let month = u32::try_from(if shifted_month < 10 { shifted_month + 3 } else { shifted_month - 9 }).unwrap_or(1);
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    (year, month, day)
}
