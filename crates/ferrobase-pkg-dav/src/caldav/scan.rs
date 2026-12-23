//! The structure check of a calendar text before `calcard` reads it (D1; rulings P8, P9; S15). The lenient parser of
//! `calcard` accepts a cut text and a BEGIN with no END of its name, and it has no bound on the count of components,
//! properties or values. So `dav` reads the unfolded lines of the text one time first: one root `VCALENDAR`, each BEGIN
//! with its END of the same name, nothing after the last END, at most 8 levels, 10,000 components, 100,000 properties
//! and 10,000 RDATE and EXDATE values, and no RRULE number above 65,535 (a COUNT above 32 bits is refused too: the crate
//! would cut it). Each failure is 400 `valid-calendar-data`.

use crate::DavError;
use crate::caldav::series::invalid_data;

/// The limits of the structure check (P8, P9).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScanLimits {
    /// The most levels of components (the root `VCALENDAR` is level 1).
    pub max_levels: usize,
    /// The most components (the root included).
    pub max_components: usize,
    /// The most properties (BEGIN and END lines are not properties).
    pub max_properties: usize,
    /// The most RDATE and EXDATE values, all together.
    pub max_date_values: usize,
    /// The largest number in an RRULE but its COUNT and UNTIL.
    pub max_rule_number: u64,
    /// The largest COUNT of an RRULE: the type of the crate holds 32 bits.
    pub max_count: u64,
}

impl ScanLimits {
    /// The limits of rulings P8 and P9.
    pub const DEFAULT: ScanLimits = ScanLimits {
        max_levels: 8,
        max_components: 10_000,
        max_properties: 100_000,
        max_date_values: 10_000,
        max_rule_number: 65_535,
        max_count: u32::MAX as u64,
    };
}

/// [`scan_with`] with the limits of rulings P8 and P9.
///
/// # Errors
/// 400 `valid-calendar-data` as [`scan_with`] says.
pub fn scan(text: &str) -> Result<(), DavError> {
    scan_with(text, &ScanLimits::DEFAULT)
}

/// The structure check of `text` with `limits`.
///
/// # Errors
/// 400 `valid-calendar-data` for a text whose first line is not `BEGIN:VCALENDAR`, a BEGIN with no END of its name (a
/// cut text too), an END with no BEGIN, a line after the last END, a second root, a line that is not a property, and a
/// count or a number over `limits`.
pub fn scan_with(text: &str, limits: &ScanLimits) -> Result<(), DavError> {
    let mut stack: Vec<String> = Vec::new();
    let (mut components, mut properties, mut date_values) = (0_usize, 0_usize, 0_usize);
    let mut ended = false;
    for line in unfolded(text) {
        if line.is_empty() {
            continue;
        }
        if ended {
            return Err(invalid_data());
        }
        let (name, value) = split_line(&line).ok_or_else(invalid_data)?;
        if name.eq_ignore_ascii_case("BEGIN") {
            let kind = value.trim().to_ascii_uppercase();
            if (stack.is_empty() && kind != "VCALENDAR") || kind.is_empty() {
                return Err(invalid_data());
            }
            components += 1;
            stack.push(kind);
            if stack.len() > limits.max_levels || components > limits.max_components {
                return Err(invalid_data());
            }
            continue;
        }
        if name.eq_ignore_ascii_case("END") {
            let open = stack.pop().ok_or_else(invalid_data)?;
            if !open.eq_ignore_ascii_case(value.trim()) {
                return Err(invalid_data());
            }
            ended = stack.is_empty();
            continue;
        }
        if stack.is_empty() {
            return Err(invalid_data());
        }
        properties += 1;
        if properties > limits.max_properties {
            return Err(invalid_data());
        }
        if name.eq_ignore_ascii_case("RDATE") || name.eq_ignore_ascii_case("EXDATE") {
            date_values += value.split(',').count();
            if date_values > limits.max_date_values {
                return Err(invalid_data());
            }
        }
        if name.eq_ignore_ascii_case("RRULE") && !rule_numbers_hold(value, limits) {
            return Err(invalid_data());
        }
    }
    if !ended {
        return Err(invalid_data());
    }
    Ok(())
}

/// The lines of `text` with the folds of RFC 5545 section 3.1 undone: a line that starts with a space or a tab goes on
/// the line before it, with no first character. A line ends with CRLF or LF.
fn unfolded(text: &str) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    for raw in text.split('\n') {
        let raw = raw.strip_suffix('\r').unwrap_or(raw);
        match (raw.strip_prefix([' ', '\t']), lines.last_mut()) {
            (Some(rest), Some(last)) => last.push_str(rest),
            _ => lines.push(raw.to_string()),
        }
    }
    lines
}

/// The name and the value of a content line: the name ends at the first `;` or `:`, and the value starts after the
/// first `:` that is not in a quoted parameter value. `None` for a line with no value.
fn split_line(line: &str) -> Option<(&str, &str)> {
    let name_end = line.find([';', ':'])?;
    let mut quoted = false;
    for (at, character) in line.char_indices().skip_while(|(at, _)| *at < name_end) {
        match character {
            '"' => quoted = !quoted,
            ':' if !quoted => return Some((&line[..name_end], &line[at + 1..])),
            _ => {}
        }
    }
    None
}

/// True when each number of the RRULE value `rule` is within `limits`: COUNT up to `max_count`, each other part up to
/// `max_rule_number`. UNTIL is a date, not a number.
fn rule_numbers_hold(rule: &str, limits: &ScanLimits) -> bool {
    rule.split(';').all(|part| {
        let (key, value) = part.split_once('=').unwrap_or((part, ""));
        if key.trim().eq_ignore_ascii_case("UNTIL") {
            return true;
        }
        let bound = if key.trim().eq_ignore_ascii_case("COUNT") { limits.max_count } else { limits.max_rule_number };
        value.split(|c: char| !c.is_ascii_digit()).filter(|digits| !digits.is_empty()).all(|digits| {
            // A number of more digits than a u64 holds is above each bound.
            digits.parse::<u64>().is_ok_and(|number| number <= bound)
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fold_joins_the_line_before() {
        assert_eq!(unfolded("A:1\r\n 2\r\n\tB\r\nC:3"), ["A:12B", "C:3"]);
    }

    #[test]
    fn the_value_starts_after_the_first_colon_outside_quotes() {
        assert_eq!(split_line("DTSTART;TZID=\"a:b\":2026"), Some(("DTSTART", "2026")));
        assert_eq!(split_line("SUMMARY:a:b"), Some(("SUMMARY", "a:b")));
        assert_eq!(split_line("NOVALUE"), None);
    }

    #[test]
    fn the_rule_numbers_have_their_bounds() {
        let limits = ScanLimits::DEFAULT;
        assert!(rule_numbers_hold("FREQ=DAILY;INTERVAL=65535;UNTIL=20261231T000000Z", &limits));
        assert!(!rule_numbers_hold("FREQ=DAILY;INTERVAL=65536", &limits));
        assert!(!rule_numbers_hold("FREQ=YEARLY;BYDAY=70000MO", &limits));
        assert!(rule_numbers_hold("FREQ=DAILY;COUNT=200000", &limits));
        assert!(!rule_numbers_hold("FREQ=DAILY;COUNT=4294967296", &limits));
        assert!(!rule_numbers_hold("FREQ=DAILY;COUNT=99999999999999999999999", &limits));
    }
}
