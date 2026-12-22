//! The expansion of a calendar object in a time range (spec 14.3 steps 3 and 5; RFC 4791 9.9; rulings 13, P5, P6).

use calcard::common::timezone::Tz;
use calcard::icalendar::{ICalendar, ICalendarComponent, ICalendarComponentType, ICalendarProperty, ICalendarValue};
use chrono::{DateTime, NaiveDate, NaiveDateTime};

use super::index::{Override, Reader, Series};
use super::series::invalid_data;
use super::zones::{Zones, resolve_zones};
use crate::DavError;

/// A time range in ms UTC, start inclusive, end exclusive (RFC 4791 9.9).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Window {
    /// The start, in ms UTC.
    pub start: i64,
    /// The end, in ms UTC.
    pub end: i64,
}

/// The bounds of one expansion.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Caps {
    /// `maxSeriesInstances`: the most starts of the walk of one series.
    pub walk: usize,
    /// What is left of `maxExpandInstances` for the REPORT.
    pub hits: usize,
    /// What is left of 10 x `maxSeriesInstances` walk steps for the REPORT.
    pub steps: usize,
}

/// One instance that overlaps the window.
#[derive(Debug, Clone, PartialEq)]
pub struct Instance {
    /// The index in `ICalendar::components` of the component whose properties the instance has.
    pub comp: u32,
    /// The start, in ms UTC.
    pub start: i64,
    /// The end, in ms UTC.
    pub end: i64,
    /// The RECURRENCE-ID of the instance, in ms UTC; `None` for a component that does not recur.
    pub recurrence_id: Option<i64>,
    /// True when the start is a DATE.
    pub all_day: bool,
    /// The STATUS of the component.
    pub status: Option<String>,
    /// The TRANSP of the component.
    pub transp: Option<String>,
}

/// The instances of one text in a window.
#[derive(Debug, Clone, PartialEq)]
pub struct Expanded {
    /// The instances, in the order of their start.
    pub instances: Vec<Instance>,
    /// True when more than `Caps::hits` instances overlap the window: the caller answers 507.
    pub hits_cut: bool,
    /// True when the walk of the series stopped at `Caps::walk` starts before the window end.
    pub walk_cut: bool,
    /// The walk steps that the expansion used, the one past the walk limit included. Above `Caps::steps`, the steps of
    /// the REPORT are used up: the caller answers 507. Else the caller takes them from what is left.
    pub steps_used: usize,
}

/// RFC 4791 9.9 overlap rules for VEVENT and VTODO, over `series::local_starts`, with the zones of `resolve_zones`.
///
/// # Errors
///
/// 400 `valid-calendar-data` for a text that `dav` cannot read.
pub fn expand(ical: &ICalendar, window: &Window, caps: &Caps, default_tz: Option<chrono_tz::Tz>) -> Result<Expanded, DavError> {
    let (zones, _) = resolve_zones(ical);
    expand_in(ical, &zones, window, caps, default_tz)
}

/// [`expand`] with the zones `zones` of the text, so that a caller computes the zones of one VTIMEZONE text one time
/// (ruling 13). A floating time is in `default_tz`, else in UTC (spec 14.5).
///
/// The master (the first component with no RECURRENCE-ID) is walked from its DTSTART to one day after the window end,
/// with at most `min(caps.walk, caps.steps)` RRULE starts. Each override is its own instance, kept when it overlaps the
/// window (G4). At most `caps.hits` instances are kept; one more sets `hits_cut`. A walk that needs more than
/// `caps.steps` starts gives `steps_used > caps.steps`: the caller answers 507 (ruling 13, P6). A walk cut at
/// `caps.walk` sets `walk_cut`: the caller writes the `warn` line `dav_series_walk_cut`.
///
/// # Errors
///
/// 400 `valid-calendar-data` for a text with no VEVENT or VTODO, a time that does not parse, a TZID with no zone, or an
/// RRULE that does not parse.
pub fn expand_in(
    ical: &ICalendar,
    zones: &Zones,
    window: &Window,
    caps: &Caps,
    default_tz: Option<chrono_tz::Tz>,
) -> Result<Expanded, DavError> {
    let reader = Reader { zones, floating: default_tz.map_or(Tz::UTC, Tz::Tz) };
    let mut items: Vec<(u32, &ICalendarComponent)> = Vec::new();
    for (at, component) in ical.components.iter().enumerate() {
        if matches!(component.component_type, ICalendarComponentType::VEvent | ICalendarComponentType::VTodo) {
            items.push((u32::try_from(at).map_err(|_| invalid_data())?, component));
        }
    }
    // One kind for the text, as `index_of` reads it: a PUT refuses a text of two kinds (spec 14.4; X18).
    let todo = items.first().ok_or_else(invalid_data)?.1.component_type == ICalendarComponentType::VTodo;
    let master = items.iter().find(|(_, component)| !component.is_recurrence_override());
    let master_base = match master {
        Some((_, component)) => reader.base(component, todo)?,
        None => None,
    };
    let mut overrides = Vec::new();
    let mut moved = Vec::new();
    for (at, component) in items.iter().filter(|(_, component)| component.is_recurrence_override()) {
        overrides.push(reader.read_override(component, todo, master_base)?);
        moved.push((*at, Shape::of(&reader, component, todo)?));
    }

    let mut kept = Kept { window, hits: caps.hits, instances: Vec::new(), cut: false };
    let (mut walk_cut, mut steps_used) = (false, 0);
    if let Some((at, component)) = master {
        let shape = Shape::of(&reader, component, todo)?;
        let rrule = match component.property(&ICalendarProperty::Rrule).and_then(|entry| entry.values.first()) {
            Some(ICalendarValue::RecurrenceRule(rule)) => Some(&**rule),
            Some(_) => return Err(invalid_data()),
            None => None,
        };
        match master_base {
            // A VTODO with no DTSTART does not recur: its DUE or CREATED is not a series start.
            Some(base) if shape.has_start => {
                let series = Series { reader: &reader, master: component, base, overrides: &overrides, max: caps.walk };
                let walked = series.occurrences(rrule, walk_end(window, &overrides)?, caps.walk.min(caps.steps))?;
                steps_used = walked.steps;
                walk_cut = walked.cut && caps.walk <= caps.steps;
                let recurring = rrule.is_some()
                    || !overrides.is_empty()
                    || component.entries.iter().any(|entry| entry.name == ICalendarProperty::Rdate && !entry.values.is_empty());
                for item in walked.list {
                    let (comp, shape) = match item.moved_by.and_then(|index| moved.get(index)) {
                        Some((comp, shape)) => (*comp, shape),
                        None => (*at, &shape),
                    };
                    kept.offer(shape, comp, item.start, item.end, recurring.then_some(item.rid));
                }
            }
            base => {
                let (start, end) = match base {
                    Some((start, length)) => (start.instant(), length.end(&start)),
                    None => {
                        let completed = shape.completed().unwrap_or(0);
                        (completed, completed)
                    }
                };
                kept.offer(&shape, *at, start, end, None);
            }
        }
    }
    for (item, (comp, shape)) in overrides.iter().zip(&moved) {
        kept.offer(shape, *comp, item.start, item.end, Some(item.rid));
    }
    let mut instances = kept.instances;
    instances.sort_by_key(|item| (item.start, item.comp, item.recurrence_id));
    Ok(Expanded { instances, hits_cut: kept.cut, walk_cut, steps_used })
}

/// One day in ms.
const DAY_MS: i64 = 86_400_000;

/// The end of the walk, as a local time: one day after the window end (more than any UTC offset), and more by the
/// largest backward shift of a THISANDFUTURE override, so that a later instance that it moves into the window is walked.
fn walk_end(window: &Window, overrides: &[Override]) -> Result<NaiveDateTime, DavError> {
    let back = overrides.iter().filter(|item| item.this_and_future).map(|item| item.rid.saturating_sub(item.start)).max().unwrap_or(0);
    let last = NaiveDate::from_ymd_opt(9999, 12, 31).and_then(|day| day.and_hms_opt(23, 59, 59)).ok_or_else(invalid_data)?;
    let end = window.end.saturating_add(DAY_MS).saturating_add(back.max(0));
    Ok(DateTime::from_timestamp_millis(end).map_or(last, |at| at.naive_utc().min(last)))
}

/// The overlap rule of a component: the row of the tables of RFC 4791 9.9 that its properties select.
#[derive(Debug, Clone, Copy)]
enum Rule {
    /// A VEVENT. A span of more than 0: `window start < end AND window end > start`. A span of 0 (no DTEND and no
    /// DURATION (G10), a DURATION of 0, or DTEND equal to DTSTART) is a point: `window start <= start AND window end >
    /// start` (controller ruling of the Task 7 review: each zero-length form gives the same answer).
    Event,
    /// A VTODO with DTSTART and DURATION.
    TodoDuration,
    /// A VTODO with DTSTART and DUE.
    TodoDue,
    /// A VTODO with DTSTART only.
    TodoStart,
    /// A VTODO with DUE and no DTSTART.
    TodoDueOnly,
    /// A VTODO with no DTSTART and no DUE: by COMPLETED and CREATED; with neither, each window (spec 14.6).
    TodoDone { completed: Option<i64>, created: Option<i64> },
}

impl Rule {
    /// True when the instance from `start` to `end` overlaps `window` (G13 for a VTODO).
    fn overlaps(self, window: &Window, start: i64, end: i64) -> bool {
        let Window { start: from, end: to } = *window;
        match self {
            Rule::Event if end > start => from < end && to > start,
            Rule::Event | Rule::TodoStart => from <= start && to > start,
            Rule::TodoDuration => from <= end && (to > start || to >= end),
            Rule::TodoDue => (from < end || from <= start) && (to > start || to >= end),
            Rule::TodoDueOnly => from < end && to >= end,
            Rule::TodoDone { completed: Some(completed), created: Some(created) } => {
                (from <= created || from <= completed) && (to >= created || to >= completed)
            }
            Rule::TodoDone { completed: Some(completed), created: None } => from <= completed && to >= completed,
            Rule::TodoDone { completed: None, created: Some(created) } => to > created,
            Rule::TodoDone { completed: None, created: None } => true,
        }
    }
}

/// What an instance takes from its component.
#[derive(Debug, Clone)]
struct Shape {
    rule: Rule,
    has_start: bool,
    all_day: bool,
    status: Option<String>,
    transp: Option<String>,
}

impl Shape {
    fn of(reader: &Reader<'_>, component: &ICalendarComponent, todo: bool) -> Result<Shape, DavError> {
        let has = |name: &ICalendarProperty| component.property(name).is_some();
        let has_start = has(&ICalendarProperty::Dtstart);
        let rule = if !todo {
            Rule::Event
        } else {
            match (has_start, has(&ICalendarProperty::Due), has(&ICalendarProperty::Duration)) {
                (true, true, _) => Rule::TodoDue,
                (true, false, true) => Rule::TodoDuration,
                (true, false, false) => Rule::TodoStart,
                (false, true, _) => Rule::TodoDueOnly,
                (false, false, _) => Rule::TodoDone {
                    completed: reader.prop(component, &ICalendarProperty::Completed)?.map(|when| when.instant()),
                    created: reader.prop(component, &ICalendarProperty::Created)?.map(|when| when.instant()),
                },
            }
        };
        let first = match reader.prop(component, &ICalendarProperty::Dtstart)? {
            Some(start) => Some(start),
            None if todo => reader.prop(component, &ICalendarProperty::Due)?,
            None => None,
        };
        Ok(Shape {
            rule,
            has_start,
            all_day: first.is_some_and(|when| when.date),
            status: text_of(component, &ICalendarProperty::Status),
            transp: text_of(component, &ICalendarProperty::Transp),
        })
    }

    /// COMPLETED of a VTODO with no DTSTART and no DUE.
    fn completed(&self) -> Option<i64> {
        match self.rule {
            Rule::TodoDone { completed, .. } => completed,
            _ => None,
        }
    }
}

/// The first text value of the property `name`.
fn text_of(component: &ICalendarComponent, name: &ICalendarProperty) -> Option<String> {
    component.property(name).and_then(|entry| entry.values.first()).and_then(ICalendarValue::as_text).map(str::to_string)
}

/// The instances that overlap the window, at most `hits` of them.
struct Kept<'a> {
    window: &'a Window,
    hits: usize,
    instances: Vec<Instance>,
    cut: bool,
}

impl Kept<'_> {
    fn offer(&mut self, shape: &Shape, comp: u32, start: i64, end: i64, recurrence_id: Option<i64>) {
        if self.cut || !shape.rule.overlaps(self.window, start, end) {
            return;
        }
        if self.instances.len() >= self.hits {
            self.cut = true;
            return;
        }
        self.instances.push(Instance {
            comp,
            start,
            end,
            recurrence_id,
            all_day: shape.all_day,
            status: shape.status.clone(),
            transp: shape.transp.clone(),
        });
    }
}
