//! The `calendar-query` REPORT (spec 14.3; rulings 12, 13, P6, P7, P10; S1, S12, S16, S17, S24, S32, S34, S35).
//!
//! 1. The candidates are the live rows of the calendar that the index can match (ruling 12), read as the user
//!    (`as_user`, S1) with `find_within` in pages of [`PAGE_ROWS`] rows and [`PAGE_BYTES`] stored bytes (P7). A VTODO
//!    query and a query with no `time-range` on the component read each live row of the calendar (P10).
//! 2. Each candidate's text is the text that GET answers (`object_text`: the merged text when the web app changed the
//!    row). The structure check, the parse, the filter, the expansion and the `calendar-data` of a row run in
//!    `resolve::blocking` (S35). A text that does not parse is left out with one `warn` line that names the row id only
//!    (S32).
//! 3. All expansions of one REPORT keep at most `maxExpandInstances` instances and walk at most 10 x
//!    `maxSeriesInstances` steps (rulings 13, P6); the answer body is at most [`ANSWER_BYTES`]. Past one of them the
//!    REPORT is 507 `number-of-matches-within-limits`.
//! 4. The request keeps no row after its response part is made: each page is consumed row by row.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::num::NonZeroU64;
use std::rc::Rc;
use std::sync::Arc;

use axum::http::HeaderMap;
use axum::response::Response;
use calcard::icalendar::{
    ICalendar, ICalendarComponent, ICalendarComponentType, ICalendarDuration, ICalendarParameterValue, ICalendarProperty, ICalendarRelated,
    ICalendarValue,
};
use calcard::{Entry, Parser};
use ferrobase_data::{Direction, Expr, Nulls, OrderTerm, Row, Scalar};

use super::calendar_data::{DataRequest, data_request_of, render};
use super::expand::{Caps, Expanded, Window, expand_in};
use super::filter::{CompFilter, TimeRange, Timed, filter_of, matches};
use super::home::{CalendarRef, data_of};
use super::index::Reader;
use super::zones::{Zones, resolve_zones};
use crate::error::{DavError, Precondition};
use crate::methods::Target;
use crate::methods::lock::Walker;
use crate::object::get::object_text;
use crate::object::{ObjectEntry, PAGE_BYTES, PAGE_ROWS};
use crate::path::{DavPath, Href};
use crate::props::{no_text_of_one, prop_values_with};
use crate::resolve::{Resource, blocking, read_error, text_of};
use crate::xml::names::{NS_CALDAV, PropName};
use crate::xml::read::{PropRequest, parse_raw, prop_request_of};
use crate::xml::write::{MsResponse, PropStat, PropValue, multistatus_of_parts, response_xml};

/// The most bytes of the answer body of one REPORT (P6): 64 MiB.
pub const ANSWER_BYTES: usize = 64 * 1024 * 1024;

/// What is left of the limits of one REPORT (rulings 13, P6).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Budget {
    /// What is left of `maxExpandInstances`.
    pub hits: usize,
    /// What is left of 10 x `maxSeriesInstances` walk steps.
    pub steps: usize,
    /// `maxSeriesInstances`: the walk of one series.
    pub walk: usize,
}

/// 507 `number-of-matches-within-limits` (rulings 13, P6).
fn too_many() -> DavError {
    DavError::Status { status: 507, precondition: Some(Precondition::dav("number-of-matches-within-limits")), code: "dav_query_too_large" }
}

/// The window of a `time-range`; no bound is the end of the time line.
fn window_of(range: &TimeRange) -> Window {
    Window { start: range.start.unwrap_or(i64::MIN), end: range.end.unwrap_or(i64::MAX) }
}

/// True when `at` is in `range` (start inclusive, end exclusive).
fn in_range(range: &TimeRange, at: i64) -> bool {
    range.start.is_none_or(|start| at >= start) && range.end.is_none_or(|end| at < end)
}

/// The exact length of a DURATION in ms (a day is 24 hours: an alarm offset, RFC 5545 3.8.6.3).
fn duration_ms(duration: &ICalendarDuration) -> i64 {
    let days = i64::from(duration.weeks) * 7 + i64::from(duration.days);
    let seconds = days * 86_400 + i64::from(duration.hours) * 3_600 + i64::from(duration.minutes) * 60 + i64::from(duration.seconds);
    if duration.neg { -seconds * 1000 } else { seconds * 1000 }
}

/// True when one of the triggers `first`, `first + every`, … (`repeat` more) is in `range`. The count is computed, not
/// walked: a REPEAT is client text.
fn trigger_in(range: &TimeRange, first: i64, every: i64, repeat: i64) -> bool {
    if every <= 0 || repeat <= 0 {
        return in_range(range, first);
    }
    let start = i128::from(range.start.unwrap_or(i64::MIN));
    let (first, every) = (i128::from(first), i128::from(every));
    // The first repeat at or after the range start.
    let k = if first >= start { 0 } else { (start - first + every - 1) / every };
    let at = first + k * every;
    k <= i128::from(repeat) && range.end.is_none_or(|end| at < i128::from(end))
}

/// The time tests of one text: its instances in a window, with the zones of the text and the budget of the REPORT. Each
/// expansion of one window runs once; each takes its instances and its steps from the budget.
pub struct Expander<'a> {
    ical: &'a ICalendar,
    zones: &'a Zones,
    default_tz: Option<chrono_tz::Tz>,
    budget: Cell<Budget>,
    walk_cut: Cell<bool>,
    cache: RefCell<Vec<(Window, Rc<Expanded>)>>,
    fault: RefCell<Option<DavError>>,
}

impl<'a> Expander<'a> {
    /// The tests of `ical` with its zones, the zone of a floating time and the budget left.
    #[must_use]
    pub fn new(ical: &'a ICalendar, zones: &'a Zones, default_tz: Option<chrono_tz::Tz>, budget: Budget) -> Expander<'a> {
        Expander {
            ical,
            zones,
            default_tz,
            budget: Cell::new(budget),
            walk_cut: Cell::new(false),
            cache: RefCell::new(Vec::new()),
            fault: RefCell::new(None),
        }
    }

    /// What is left of the budget.
    #[must_use]
    pub fn budget(&self) -> Budget {
        self.budget.get()
    }

    /// True when a walk stopped at `maxSeriesInstances` (the caller writes `dav_series_walk_cut`).
    #[must_use]
    pub fn walk_cut(&self) -> bool {
        self.walk_cut.get()
    }

    /// The instances in `window`, taken from the budget.
    ///
    /// # Errors
    /// 507 `number-of-matches-within-limits` past the budget; 400 for a text that cannot be read.
    pub fn expanded(&self, window: Window) -> Result<Rc<Expanded>, DavError> {
        if let Some((_, found)) = self.cache.borrow().iter().find(|(seen, _)| *seen == window) {
            return Ok(found.clone());
        }
        let budget = self.budget.get();
        let caps = Caps { walk: budget.walk, hits: budget.hits, steps: budget.steps };
        let expanded = expand_in(self.ical, self.zones, &window, &caps, self.default_tz)?;
        if expanded.hits_cut || expanded.steps_used > budget.steps {
            return Err(too_many());
        }
        self.budget.set(Budget {
            hits: budget.hits.saturating_sub(expanded.instances.len()),
            steps: budget.steps.saturating_sub(expanded.steps_used),
            walk: budget.walk,
        });
        self.walk_cut.set(self.walk_cut.get() || expanded.walk_cut);
        let expanded = Rc::new(expanded);
        self.cache.borrow_mut().push((window, expanded.clone()));
        Ok(expanded)
    }

    /// The answer of one `time-range`. A fault is kept for [`evaluate`] and the answer is false.
    #[must_use]
    pub fn test(&self, timed: Timed<'_>, range: &TimeRange) -> bool {
        match self.try_test(timed, range) {
            Ok(holds) => holds,
            Err(error) => {
                self.fault.borrow_mut().get_or_insert(error);
                false
            }
        }
    }

    fn component(&self, id: u32) -> Option<&'a ICalendarComponent> {
        usize::try_from(id).ok().and_then(|at| self.ical.components.get(at))
    }

    fn try_test(&self, timed: Timed<'_>, range: &TimeRange) -> Result<bool, DavError> {
        let id = match timed {
            Timed::Component(id) | Timed::Property(id, _) => id,
        };
        let Some(found) = self.component(id) else { return Ok(false) };
        let item = matches!(found.component_type, ICalendarComponentType::VEvent | ICalendarComponentType::VTodo);
        let alarm = found.component_type == ICalendarComponentType::VAlarm;
        match timed {
            // RFC 4791 9.9: an instance of the component overlaps the range.
            Timed::Component(_) if item => Ok(self.expanded(window_of(range))?.instances.iter().any(|instance| instance.comp == id)),
            Timed::Component(_) if alarm => self.alarm_in(id, found, range),
            Timed::Component(_) => Ok(false),
            // The start of an instance of the component is in the range.
            Timed::Property(_, entry) if item && entry.name == ICalendarProperty::Dtstart => {
                Ok(self.expanded(window_of(range))?.instances.iter().any(|instance| instance.comp == id && in_range(range, instance.start)))
            }
            Timed::Property(_, entry) if alarm && entry.name == ICalendarProperty::Trigger => self.alarm_in(id, found, range),
            // Another time property: its own value.
            Timed::Property(_, entry) => {
                if !matches!(entry.values.first(), Some(ICalendarValue::PartialDateTime(_))) {
                    return Ok(false);
                }
                let alone = ICalendarComponent {
                    component_type: found.component_type.clone(),
                    entries: vec![entry.clone()],
                    component_ids: Vec::new(),
                };
                let reader = Reader { zones: self.zones, floating: self.floating() };
                Ok(reader.prop(&alone, &entry.name)?.is_some_and(|when| in_range(range, when.instant())))
            }
        }
    }

    fn floating(&self) -> calcard::common::timezone::Tz {
        self.default_tz.map_or(calcard::common::timezone::Tz::UTC, calcard::common::timezone::Tz::Tz)
    }

    /// RFC 4791 9.9 for a VALARM: a trigger of the alarm `id` (with its REPEAT) is in the range. A relative trigger is
    /// computed against each instance of its component (RELATED=START or END).
    fn alarm_in(&self, id: u32, alarm: &ICalendarComponent, range: &TimeRange) -> Result<bool, DavError> {
        let Some(trigger) = alarm.property(&ICalendarProperty::Trigger) else { return Ok(false) };
        let every = match alarm.property(&ICalendarProperty::Duration).and_then(|entry| entry.values.first()) {
            Some(ICalendarValue::Duration(duration)) => duration_ms(duration),
            _ => 0,
        };
        let repeat = match alarm.property(&ICalendarProperty::Repeat).and_then(|entry| entry.values.first()) {
            Some(ICalendarValue::Integer(count)) if every > 0 => *count,
            _ => 0,
        };
        match trigger.values.first() {
            Some(ICalendarValue::PartialDateTime(_)) => {
                let reader = Reader { zones: self.zones, floating: self.floating() };
                Ok(reader.prop(alarm, &ICalendarProperty::Trigger)?.is_some_and(|when| trigger_in(range, when.instant(), every, repeat)))
            }
            Some(ICalendarValue::Duration(offset)) => {
                let offset = duration_ms(offset);
                let at_end =
                    trigger.params.iter().any(|param| matches!(param.value, ICalendarParameterValue::Related(ICalendarRelated::End)));
                let Some(parent) = (0u32..).zip(&self.ical.components).find(|(_, item)| item.component_ids.contains(&id)).map(|(at, _)| at)
                else {
                    return Ok(false);
                };
                // An instance whose trigger is in the range overlaps the range widened by the offset and the repeats.
                let reach = offset.saturating_abs().saturating_add(every.saturating_mul(repeat)).saturating_add(1);
                let window = window_of(range);
                let wide = Window { start: window.start.saturating_sub(reach), end: window.end.saturating_add(reach) };
                Ok(self.expanded(wide)?.instances.iter().filter(|instance| instance.comp == parent).any(|instance| {
                    let base = if at_end { instance.end } else { instance.start };
                    trigger_in(range, base.saturating_add(offset), every, repeat)
                }))
            }
            _ => Ok(false),
        }
    }

    fn take_fault(&self) -> Option<DavError> {
        self.fault.borrow_mut().take()
    }
}

/// True when `ical` matches `filter`, with the time tests of `expander`.
///
/// # Errors
/// 507 `number-of-matches-within-limits` past the budget; 400 for a text that cannot be read.
pub fn evaluate(ical: &ICalendar, filter: &CompFilter, expander: &Expander<'_>) -> Result<bool, DavError> {
    let found = matches(ical, filter, &|timed, range| expander.test(timed, range));
    match expander.take_fault() {
        Some(error) => Err(error),
        None => Ok(found),
    }
}

/// 403 `supported-report`.
fn unsupported_report() -> DavError {
    DavError::Status { status: 403, precondition: Some(Precondition::dav("supported-report")), code: "supported_report" }
}

fn field(name: &str) -> Box<Expr> {
    Box::new(Expr::Field(name.to_string()))
}

fn int(value: i64) -> Box<Expr> {
    Box::new(Expr::Value(Scalar::Int(value)))
}

fn text(value: &str) -> Box<Expr> {
    Box::new(Expr::Value(Scalar::Text(value.to_string())))
}

/// The candidate filter of ruling 12 for `filter`, as terms on the columns that the entry maps: the calendar, live rows,
/// and for one `comp-filter` of VEVENT or VTODO its component; for a VEVENT with a `time-range` also
/// `start < E and (recurrenceEnd is null or recurrenceEnd >= S or end >= S or rrule is not null)`. A term whose column
/// the entry does not map is left out; the group in parentheses is left out when one of `recurrenceEnd` and `rrule` is
/// not mapped (a term left out of it would narrow the set). The filter is a superset: the exact test decides.
fn candidates(entry: &ObjectEntry, parent: &str, filter: &CompFilter) -> Expr {
    let column = |key: &str| entry.map.index.get(key).cloned();
    let mut terms = vec![Expr::Eq(field(&entry.map.parent), text(parent))];
    terms.extend(entry.map.deleted_at.as_ref().map(|deleted| Expr::IsNull(field(deleted))));
    let [only] = filter.comps.as_slice() else { return Expr::And(terms) };
    if only.is_not_defined || !matches!(only.name.as_str(), "VEVENT" | "VTODO") {
        return Expr::And(terms);
    }
    if let Some(component) = column("component") {
        terms.push(Expr::Eq(field(&component), text(&only.name)));
    }
    // A VTODO has no time part (P10): a task with no dates matches each range by the table of RFC 4791 9.9.
    let Some(range) = only.time_range.filter(|_| only.name == "VEVENT") else { return Expr::And(terms) };
    if let (Some(end), Some(start)) = (range.end, column("start")) {
        terms.push(Expr::Lt(field(&start), int(end)));
    }
    if let (Some(start), Some(recurrence_end), Some(rrule)) = (range.start, column("recurrenceEnd"), column("rrule")) {
        let mut any = vec![
            Expr::IsNull(field(&recurrence_end)),
            Expr::Gte(field(&recurrence_end), int(start)),
            Expr::Not(Box::new(Expr::IsNull(field(&rrule)))),
        ];
        any.extend(column("end").map(|end| Expr::Gte(field(&end), int(start))));
        terms.push(Expr::Or(any));
    }
    Expr::And(terms)
}

/// The parts of a `calendar-query` body.
struct QueryBody {
    props: PropRequest,
    filter: CompFilter,
    data: Option<DataRequest>,
    zone: Option<chrono_tz::Tz>,
}

fn query_body(raw: &str, target: &Target<'_>) -> Result<QueryBody, DavError> {
    let root = parse_raw(raw, target.state.settings.xml_limits())?;
    let filter = filter_of(&root)?;
    let data = data_request_of(&root)?;
    // RFC 4791 9.8: the zone of a floating time, else the zone of the calendar.
    let zone = match root.elements().find(|child| child.name.ns == NS_CALDAV && child.name.local == "timezone") {
        Some(element) => Some(super::props::zone_of(&element.text()).and_then(|name| name.parse().ok()).ok_or(DavError::Status {
            status: 400,
            precondition: Some(Precondition::caldav("valid-calendar-data")),
            code: "dav_timezone_invalid",
        })?),
        None => None,
    };
    let props = prop_request_of(&root).unwrap_or(PropRequest::Prop(Vec::new()));
    Ok(QueryBody { props, filter, data, zone })
}

/// The key of the zones of a text: its VTIMEZONE components as written. Texts with the same key share one
/// `resolve_zones` in a request (ruling 13).
fn zones_key(ical: &ICalendar) -> String {
    let mut key = String::new();
    for component in &ical.components {
        if matches!(
            component.component_type,
            ICalendarComponentType::VTimezone | ICalendarComponentType::Standard | ICalendarComponentType::Daylight
        ) {
            key.push_str(component.component_type.as_str());
            for entry in &component.entries {
                // A write into a `String` does not fail.
                let _ = entry.write_to(&mut key);
            }
        }
    }
    key
}

/// What the test of one row gives.
enum Tested {
    /// The text does not match.
    No,
    /// The text matches; the `calendar-data` when the request asks for it.
    Yes(Option<String>),
    /// The text cannot be read (S32).
    Unreadable,
}

/// The state that the tests of the rows of one request share: the budget and the zones of each VTIMEZONE text.
struct Run {
    budget: Budget,
    zones: HashMap<String, Zones>,
}

/// The test of one text: the structure check, the parse, the filter and the `calendar-data` (spec 14.3 steps 2-4).
fn test_text(
    text: &[u8],
    filter: &CompFilter,
    data: Option<&DataRequest>,
    zone: Option<chrono_tz::Tz>,
    run: &mut Run,
) -> Result<(Tested, bool), DavError> {
    let Ok(text) = std::str::from_utf8(text) else { return Ok((Tested::Unreadable, false)) };
    if super::scan::scan(text).is_err() {
        return Ok((Tested::Unreadable, false));
    }
    let Entry::ICalendar(ical) = Parser::new(text).entry() else { return Ok((Tested::Unreadable, false)) };
    let zones = run.zones.entry(zones_key(&ical)).or_insert_with(|| resolve_zones(&ical).0).clone();
    let expander = Expander::new(&ical, &zones, zone, run.budget);
    let tested = match evaluate(&ical, filter, &expander) {
        Ok(false) => Tested::No,
        Ok(true) => match data {
            None => Tested::Yes(None),
            Some(request) => match request.expand.or(request.limit_recurrence_set).map(|window| expander.expanded(window)).transpose() {
                Ok(expanded) => Tested::Yes(Some(render(text, &ical, request, expanded.as_deref()))),
                Err(error @ DavError::Status { status: 507, .. }) => return Err(error),
                Err(_) => Tested::Unreadable,
            },
        },
        Err(error @ DavError::Status { status: 507, .. }) => return Err(error),
        // A text that parses but whose times cannot be read (a TZID with no zone): left out, as a text that does not
        // parse.
        Err(_) => Tested::Unreadable,
    };
    run.budget = expander.budget();
    Ok((tested, expander.walk_cut()))
}

/// The answer of a `calendar-query` of the calendar of `target` (spec 14.3). `Depth: 1` (or `infinity`) queries the
/// objects of the calendar; `Depth: 0`, or none (RFC 3253), queries the calendar itself, which is no calendar object: an
/// empty answer.
///
/// # Errors
/// 403 `supported-report` on another resource than a calendar; the refusals of the body (S17, S34); 507
/// `number-of-matches-within-limits` (rulings 13, P6); 503 for a stopped read; 500 for a fault of the storage.
pub async fn calendar_query(target: &Target<'_>, headers: &HeaderMap, raw: &str) -> Result<Response, DavError> {
    let (Resource::Calendar(calendar), DavPath::Calendar { user: path_user, .. }) = (target.resource, target.path) else {
        return Err(unsupported_report());
    };
    let body = query_body(raw, target)?;
    match headers.get("depth").map(|value| value.to_str().map(str::trim)) {
        None | Some(Ok("0")) => return Ok(multistatus_of_parts("")),
        Some(Ok("1" | "infinity")) => {}
        _ => return Err(DavError::Status { status: 400, precondition: None, code: "dav_depth_invalid" }),
    }
    let parts = query_parts(target, calendar, path_user, body).await?;
    Ok(multistatus_of_parts(&parts))
}

/// The response parts of the objects of `calendar` that match `body`.
async fn query_parts(target: &Target<'_>, calendar: &CalendarRef, path_user: &str, body: QueryBody) -> Result<String, DavError> {
    let Target { state, user, .. } = *target;
    let objects = ObjectEntry::of_calendar(&calendar.entry);
    let data_name = PropName::new(NS_CALDAV, "calendar-data");
    let QueryBody { props, filter, data, zone } = body;
    // `calendar-data` is answered here; the other properties by `prop_values`.
    let (props, data) = match props {
        PropRequest::Prop(names) => {
            let wants_data = names.contains(&data_name);
            let rest = names.into_iter().filter(|name| *name != data_name).collect();
            (PropRequest::Prop(rest), if wants_data { Some(data.unwrap_or_default()) } else { None })
        }
        other => (other, None),
    };
    let (filter, data) = (Arc::new(filter), Arc::new(data));
    let zone = zone.or_else(|| calendar.zone());
    let settings = &state.settings;
    let mut run = Some(Run {
        budget: Budget {
            hits: settings.max_expand_instances,
            steps: settings.max_series_instances.saturating_mul(10),
            walk: settings.max_series_instances,
        },
        zones: HashMap::new(),
    });
    let data_handle = data_of(state, user)?;
    let max_bytes = NonZeroU64::new(PAGE_BYTES).ok_or_else(crate::auth::server_error)?;
    let base = candidates(&objects, &calendar.parent_id, &filter);
    let order = [OrderTerm { field: "id".to_string(), direction: Direction::Asc, nulls: Nulls::First }];
    let mut walker = Walker::default();
    let mut parts = String::new();
    let asked = Asked { target, calendar, path_user, objects: &objects, filter: &filter, data: &data, props: &props, zone };
    // The first id of the next page: `id >= from` after a byte stop, `id > from` after a full page (P7).
    let mut from: Option<(String, bool)> = None;
    loop {
        let mut terms = vec![base.clone()];
        match &from {
            Some((id, true)) => terms.push(Expr::Gte(field("id"), text(id))),
            Some((id, false)) => terms.push(Expr::Gt(field("id"), text(id))),
            None => {}
        }
        let (read, collection, page_filter, order) = (data_handle.clone(), objects.map.collection.clone(), Expr::And(terms), order.clone());
        let page = blocking(move || {
            read.find_within(&collection, Some(&page_filter), &order, PAGE_ROWS, max_bytes).map_err(|error| read_error(&error))
        })
        .await?;
        let (count, stop) = (page.rows.len(), page.stop);
        let last = page.rows.last().and_then(|row| text_of(row, "id")).map(str::to_string);
        for row in page.rows {
            let Some(part) = row_part(&asked, row, &mut run, &mut walker).await? else { continue };
            parts.push_str(&part);
            if parts.len() > ANSWER_BYTES {
                return Err(too_many());
            }
        }
        from = match (stop, last) {
            (Some(stop), _) if count == 0 => {
                tracing::warn!(event = "dav_row_too_large", entry = %objects.name, row = %stop.next, "a row is larger than a page of a query: it is left out");
                Some((String::from(stop.next), false))
            }
            (Some(stop), _) => Some((String::from(stop.next), true)),
            (None, Some(last)) if count == PAGE_ROWS => Some((last, false)),
            _ => break,
        };
    }
    walker.report("REPORT", &crate::locks::lock_path(target.path));
    Ok(parts)
}

/// What the test of each row needs of the request.
struct Asked<'a> {
    /// The request.
    target: &'a Target<'a>,
    /// The calendar of the request.
    calendar: &'a CalendarRef,
    /// The user of the path (the hrefs of the answer).
    path_user: &'a str,
    /// The objects of the calendar's entry.
    objects: &'a ObjectEntry,
    /// The filter.
    filter: &'a Arc<CompFilter>,
    /// The `calendar-data` request, when the body asks for it.
    data: &'a Arc<Option<DataRequest>>,
    /// The other properties.
    props: &'a PropRequest,
    /// The zone of a floating time.
    zone: Option<chrono_tz::Tz>,
}

/// The response part of one candidate row, or `None` when it does not match or has no text. The row is dropped when its
/// part is made.
async fn row_part(asked: &Asked<'_>, mut row: Row, run: &mut Option<Run>, walker: &mut Walker) -> Result<Option<String>, DavError> {
    let Asked { target, calendar, path_user, objects, filter, data, props, zone } = *asked;
    let id = text_of(&row, "id").unwrap_or_default().to_string();
    let text = match object_text(target.state, target.user, target.mapping, objects, calendar.zone(), &row).await {
        Ok(text) => text,
        // A text that this one object cannot give (a failed or refusing `read` hook, S33): it has its own log line.
        Err(error) if no_text_of_one(&error) => return Ok(None),
        Err(error) => return Err(error),
    };
    row.remove(&objects.map.raw);
    let (filter, data) = (filter.clone(), data.clone());
    let mut state = run.take().ok_or_else(crate::auth::server_error)?;
    let (etag, length, bytes) = (text.etag, text.bytes.len(), text.bytes);
    let (tested, walk_cut, state) = blocking(move || {
        let (tested, walk_cut) = test_text(&bytes, &filter, data.as_ref().as_ref(), zone, &mut state)?;
        Ok((tested, walk_cut, state))
    })
    .await?;
    *run = Some(state);
    if walk_cut {
        tracing::warn!(event = "dav_series_walk_cut", entry = %objects.name, row = %id, "a series has more instances than maxSeriesInstances: the query misses the later ones");
    }
    let calendar_data = match tested {
        Tested::No => return Ok(None),
        Tested::Unreadable => {
            tracing::warn!(event = "dav_text_unreadable", entry = %objects.name, row = %id, "a stored text does not parse: the query leaves it out");
            return Ok(None);
        }
        Tested::Yes(calendar_data) => calendar_data,
    };
    let path = DavPath::CalObject {
        user: path_user.to_string(),
        entry: calendar.entry.name.clone(),
        parent: calendar.parent_id.clone(),
        href: objects.name_of(&row),
    };
    let href = Href::of(target.root, &path);
    let known = Some((etag, length));
    let resource = Resource::CalObject(Box::new(calendar.clone()), row);
    let mut propstats = prop_values_with(target, &path, &resource, props, walker, known).await?;
    if let Some(calendar_data) = calendar_data {
        let value = (PropName::new(NS_CALDAV, "calendar-data"), PropValue::Text(calendar_data));
        match propstats.iter_mut().find(|propstat| propstat.status == 200) {
            Some(found) => found.props.push(value),
            None => propstats.insert(0, PropStat { status: 200, props: vec![value], error: None }),
        }
    }
    let response =
        if propstats.is_empty() { MsResponse::Status { href, status: 200, error: None } } else { MsResponse::Props { href, propstats } };
    Ok(Some(response_xml(&response)))
}
