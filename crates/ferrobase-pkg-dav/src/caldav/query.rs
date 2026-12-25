//! The `calendar-query` REPORT (spec 14.3; rulings 12, 13, P6, P7, P10; S1, S12, S16, S17, S24, S32, S34, S35).
//!
//! 1. The candidates are the live rows of the calendar that the index can match (ruling 12), read as the user
//!    (`as_user`, S1) with `find_within` in pages of `PAGE_ROWS` rows and `PAGE_BYTES` stored bytes (P7). A VTODO
//!    query and a query with no `time-range` on the component read each live row of the calendar (P10).
//! 2. Each candidate's text is the text that GET answers (`object_text`: the merged text when the web app changed the
//!    row). The structure check, the parse, the filter, the expansion and the `calendar-data` of a row run in
//!    `resolve::blocking` (S35). A text that does not parse is left out with one `warn` line that names the row id only
//!    (S32).
//! 3. All expansions of one REPORT keep at most `maxExpandInstances` instances and walk at most 10 x
//!    `maxSeriesInstances` steps (rulings 13, P6); the answer body is at most `maxAnswerBytes`. Past one of them the
//!    REPORT is 507 `number-of-matches-within-limits`.
//! 4. The request keeps no row after its response part is made: each page is consumed row by row.

use std::cell::{Cell, RefCell};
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
use ferrobase_packages::package_data::PackageData;

use super::calendar_data::{DataRequest, data_request_of, render};
use super::expand::{Caps, Expanded, Window, expand_in};
use super::filter::{CompFilter, TimeRange, Timed, filter_of, matches};
use super::home::CalendarRef;
use super::index::Reader;
use super::zones::{Zones, resolve_zones};
use crate::error::{DavError, Precondition};
use crate::methods::Target;
use crate::methods::lock::Walker;
use crate::object::get::object_text;
use crate::object::{ObjectEntry, PAGE_BYTES, PAGE_ROWS};
use crate::parent::data_of;
use crate::path::{DavPath, Href};
use crate::props::{Text, no_text_of_one, prop_values_with};
use crate::resolve::{Resource, blocking, read_error, text_of};
use crate::xml::names::{NS_CALDAV, PropName};
use crate::xml::read::{PropRequest, parse_raw, prop_request_of};
use crate::xml::write::{MsResponse, PropStat, PropValue, multistatus_close, multistatus_open, response_xml};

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

impl Budget {
    /// The full budget of one REPORT from the settings.
    #[must_use]
    pub fn of(settings: &crate::settings::DavSettings) -> Budget {
        Budget {
            hits: settings.max_expand_instances,
            steps: settings.max_series_instances.saturating_mul(10),
            walk: settings.max_series_instances,
        }
    }
}

/// 507 `number-of-matches-within-limits` (rulings 13, P6).
pub(crate) fn too_many() -> DavError {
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
    alarm_capped: Cell<bool>,
    cache: RefCell<Vec<(Window, Rc<Expanded>)>>,
    fault: RefCell<Option<DavError>>,
}

/// The most time that a relative alarm trigger, with its repeats, may reach from its instance: 366 days. A farther alarm
/// does not match a VALARM time-range, so that one writer cannot make the window of each reader's query grow (and give
/// 507) with one far trigger.
pub const MAX_ALARM_REACH_MS: i64 = 366 * 86_400_000;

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
            alarm_capped: Cell::new(false),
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

    /// True when an alarm reached past [`MAX_ALARM_REACH_MS`] and did not match (the caller writes
    /// `dav_alarm_reach_capped`).
    #[must_use]
    pub fn alarm_capped(&self) -> bool {
        self.alarm_capped.get()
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
                let reach = offset.saturating_abs().saturating_add(every.saturating_mul(repeat));
                if reach > MAX_ALARM_REACH_MS {
                    self.alarm_capped.set(true);
                    return Ok(false);
                }
                let reach = reach.saturating_add(1);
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

fn field(name: &str) -> Box<Expr> {
    Box::new(Expr::Field(name.to_string()))
}

fn int(value: i64) -> Box<Expr> {
    Box::new(Expr::Value(Scalar::Int(value)))
}

fn text(value: &str) -> Box<Expr> {
    Box::new(Expr::Value(Scalar::Text(value.to_string())))
}

/// The terms of the scope of a REPORT (ruling P4): the rows of the calendar `parent` that are not soft-deleted.
pub(crate) fn live_in(entry: &ObjectEntry, parent: &str) -> Vec<Expr> {
    let mut terms = vec![Expr::Eq(field(&entry.map.parent), text(parent))];
    terms.extend(entry.map.deleted_at.as_ref().map(|deleted| Expr::IsNull(field(deleted))));
    terms
}

/// The candidate filter of ruling 12 for `filter`, as terms on the columns that the entry maps: the calendar, live rows,
/// and for one `comp-filter` of VEVENT or VTODO its component; for a VEVENT with a `time-range` also
/// `start < E and (recurrenceEnd is null or recurrenceEnd >= S or end >= S or rrule is not null)`. A term whose column
/// the entry does not map is left out; the group in parentheses is left out when one of `recurrenceEnd` and `rrule` is
/// not mapped (a term left out of it would narrow the set). The filter is a superset: the exact test decides.
fn candidates(entry: &ObjectEntry, parent: &str, filter: &CompFilter) -> Expr {
    let column = |key: &str| entry.map.index.get(key).cloned();
    let mut terms = live_in(entry, parent);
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

/// The parts of the `calendar-query` body `raw`. The `timezone` element is a client text that `calcard` reads (after the
/// structure check): the caller runs this in `resolve::blocking` (spec 7.3, S35).
fn query_body(raw: &str, limits: crate::xml::XmlLimits) -> Result<QueryBody, DavError> {
    let root = parse_raw(raw, limits)?;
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

/// What the test of one row gives.
enum Tested {
    /// The text does not match.
    No,
    /// The text matches; the `calendar-data` when the request asks for it.
    Yes(Option<String>),
    /// The text does not parse (S32).
    Unreadable,
    /// The text parses, but its times cannot be read (a TZID that no VTIMEZONE and no zone table has).
    Unexpandable,
}

/// The `Tested` of a fault of the filter or the expansion: a 400 (the text of this row) leaves the row out; another
/// fault (507 past the budget, a fault of the server) stops the REPORT.
fn of_fault(error: DavError) -> Result<Tested, DavError> {
    match error {
        DavError::Status { status: 400, .. } => Ok(Tested::Unexpandable),
        error => Err(error),
    }
}

/// The test of one text: the structure check, the parse, the filter and the `calendar-data` (spec 14.3 steps 2-4). The
/// zones are found for each text (Task 4 `resolve_zones`: its VTIMEZONEs, the TZIDs it names and its sample year), so no
/// text uses the zones of another. No filter (a multiget, a sync) matches each text; with no `calendar-data` either, or
/// with a `calendar-data` of the whole text (no `comp`, `expand` or `limit-recurrence-set`: `render` gives the text as
/// it is), the text is not parsed. Gives the test, what the caller logs, and the budget left.
fn test_text(
    text: &[u8],
    filter: Option<&CompFilter>,
    data: Option<&DataRequest>,
    zone: Option<chrono_tz::Tz>,
    budget: Budget,
) -> Result<(Tested, Notes, Budget), DavError> {
    let none = Notes::default();
    if filter.is_none() && data.is_none() {
        return Ok((Tested::Yes(None), none, budget));
    }
    let Ok(text) = std::str::from_utf8(text) else { return Ok((Tested::Unreadable, none, budget)) };
    let whole = data.is_some_and(|request| request.comps.is_none() && request.expand.is_none() && request.limit_recurrence_set.is_none());
    if filter.is_none() && whole {
        return Ok((Tested::Yes(Some(text.to_string())), none, budget));
    }
    if super::scan::scan(text).is_err() {
        return Ok((Tested::Unreadable, none, budget));
    }
    let Entry::ICalendar(ical) = Parser::new(text).entry() else { return Ok((Tested::Unreadable, none, budget)) };
    let (zones, _) = resolve_zones(&ical);
    let expander = Expander::new(&ical, &zones, zone, budget);
    let found = match filter {
        Some(filter) => evaluate(&ical, filter, &expander),
        None => Ok(true),
    };
    let tested = match found {
        Ok(false) => Tested::No,
        Ok(true) => match data {
            None => Tested::Yes(None),
            Some(request) => match request.expand.or(request.limit_recurrence_set).map(|window| expander.expanded(window)).transpose() {
                Ok(expanded) => Tested::Yes(Some(render(text, &ical, request, expanded.as_deref()))),
                Err(error) => of_fault(error)?,
            },
        },
        Err(error) => of_fault(error)?,
    };
    let notes = Notes { walk_cut: expander.walk_cut(), alarm_capped: expander.alarm_capped() };
    Ok((tested, notes, expander.budget()))
}

/// What the test of one text tells the caller to log.
#[derive(Debug, Clone, Copy, Default)]
struct Notes {
    /// A walk stopped at `maxSeriesInstances`.
    walk_cut: bool,
    /// An alarm reached past [`MAX_ALARM_REACH_MS`].
    alarm_capped: bool,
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
        return Err(crate::methods::report::unsupported());
    };
    let (raw, limits) = (raw.to_string(), target.state.settings.xml_limits());
    let body = blocking(move || query_body(&raw, limits)).await?;
    match headers.get("depth").map(|value| value.to_str().map(str::trim)) {
        None | Some(Ok("0")) => {
            // A client that leaves out Depth sees an empty calendar: this line tells why.
            tracing::debug!(event = "dav_query_depth_0", "a calendar-query with Depth 0 queries the calendar itself: no object");
            return Ok(multistatus_close(multistatus_open()));
        }
        Some(Ok("1" | "infinity")) => {}
        _ => return Err(DavError::Status { status: 400, precondition: None, code: "dav_depth_invalid" }),
    }
    let body = query_body_xml(target, calendar, path_user, body).await?;
    Ok(multistatus_close(body))
}

/// The multistatus body (with no end tag) of the objects of `calendar` that match `body`, at most `maxAnswerBytes`.
async fn query_body_xml(target: &Target<'_>, calendar: &CalendarRef, path_user: &str, body: QueryBody) -> Result<String, DavError> {
    let Target { state, user, .. } = *target;
    let objects = ObjectEntry::of_calendar(&calendar.entry);
    let QueryBody { props, filter, data, zone } = body;
    let (props, data) = split_data(props, data);
    let (filter, data) = (Arc::new(filter), Arc::new(data));
    let zone = zone.or_else(|| calendar.zone());
    let mut budget = Budget::of(&state.settings);
    let data_handle = data_of(state, user)?;
    let mut walker = Walker::default();
    let mut parts = AnswerBody::new(state.settings.max_answer_bytes);
    let asked =
        Asked { by: By::Query, target, calendar, path_user, objects: &objects, filter: Some(&filter), data: &data, props: &props, zone };
    let mut pages = Pages::new(candidates(&objects, &calendar.parent_id, &filter));
    let mut listed = Vec::new();
    while let Some(rows) = pages.next(&data_handle, &objects).await? {
        for row in rows {
            let member = text_of(&row, "id").map(|id| (id.to_string(), (objects.name_of(&row), false)));
            let Some(part) = row_part(&asked, row, &mut budget, &mut walker).await? else { continue };
            parts.push(&part)?;
            listed.extend(member);
        }
    }
    walker.report("REPORT", &crate::locks::lock_path(target.path));
    crate::sync::note_listed(state, user, &crate::sync::SyncScope::of_calendar(calendar), listed).await;
    Ok(parts.into_string())
}

/// The answer body of a REPORT (P6, S16): the multistatus start tag and the parts, at most `limit` bytes
/// (`maxAnswerBytes`), checked before each part is added. A tail that must always fit (the 507 `response` of a cut
/// answer) has its bytes kept free with [`AnswerBody::reserve`].
pub(crate) struct AnswerBody {
    buf: String,
    limit: usize,
}

impl AnswerBody {
    /// A body with the multistatus start tag and the bound `limit`.
    pub(crate) fn new(limit: usize) -> AnswerBody {
        AnswerBody { buf: multistatus_open(), limit }
    }

    /// True when `more` bytes fit after the body.
    pub(crate) fn fits(&self, more: usize) -> bool {
        self.buf.len().saturating_add(more) <= self.limit
    }

    /// Adds `part`.
    ///
    /// # Errors
    /// 507 `number-of-matches-within-limits` when it does not fit.
    pub(crate) fn push(&mut self, part: &str) -> Result<(), DavError> {
        if !self.fits(part.len()) {
            return Err(too_many());
        }
        self.buf.push_str(part);
        Ok(())
    }

    /// Keeps `bytes` free for a tail that [`AnswerBody::push_reserved`] adds.
    pub(crate) fn reserve(&mut self, bytes: usize) {
        self.limit = self.limit.saturating_sub(bytes);
    }

    /// Adds a tail whose bytes [`AnswerBody::reserve`] kept free, with no check.
    pub(crate) fn push_reserved(&mut self, part: &str) {
        self.buf.push_str(part);
    }

    /// The body, with no end tag.
    pub(crate) fn into_string(self) -> String {
        self.buf
    }
}

/// The properties of a REPORT body and its `calendar-data` request: `calendar-data` is answered by the REPORT, the other
/// properties by `prop_values`. The request is `None` when the body does not ask for `calendar-data`.
pub(crate) fn split_data(props: PropRequest, data: Option<DataRequest>) -> (PropRequest, Option<DataRequest>) {
    split_named(props, data, &PropName::new(NS_CALDAV, "calendar-data"))
}

/// The properties of a REPORT body and the request of its data property `data_name` (`calendar-data` or
/// `address-data`): the data is answered by the REPORT, the other properties by `prop_values`. The request is `None` when
/// the body does not ask for the data.
pub(crate) fn split_named<T: Default>(props: PropRequest, data: Option<T>, data_name: &PropName) -> (PropRequest, Option<T>) {
    match props {
        PropRequest::Prop(names) => {
            let wants_data = names.contains(data_name);
            let rest = names.into_iter().filter(|name| name != data_name).collect();
            (PropRequest::Prop(rest), if wants_data { Some(data.unwrap_or_default()) } else { None })
        }
        other => (other, None),
    }
}

/// The pages of the rows of a collection that match a filter, read as the handle of the caller (P7): at most
/// [`PAGE_ROWS`] rows and [`PAGE_BYTES`] stored bytes in one page, in id order. A row larger than a page alone is left
/// out with a `warn` line `dav_row_too_large`.
pub(crate) struct Pages {
    /// The filter; `None` is each row that the handle reads.
    base: Option<Expr>,
    /// The first id of the next page: `id >= from` after a byte stop, `id > from` after a full page.
    from: Option<(String, bool)>,
    done: bool,
}

impl Pages {
    /// The pages of the rows that match `base`.
    pub(crate) fn new(base: Expr) -> Pages {
        Pages { base: Some(base), from: None, done: false }
    }

    /// The pages of each row that the handle reads.
    pub(crate) fn all() -> Pages {
        Pages { base: None, from: None, done: false }
    }

    /// The next page of the object rows of `objects` (it can be empty); `None` after the last page.
    ///
    /// # Errors
    /// 503 for a stopped read; 500 for a fault of the storage.
    pub(crate) async fn next(&mut self, data: &PackageData, objects: &ObjectEntry) -> Result<Option<Vec<Row>>, DavError> {
        self.next_in(data, &objects.map.collection, &objects.name).await
    }

    /// The next page of the rows of `collection` (it can be empty); `None` after the last page. `label` names the rows
    /// in the `warn` line of a row that is too large.
    ///
    /// # Errors
    /// 503 for a stopped read; 500 for a fault of the storage.
    pub(crate) async fn next_in(&mut self, data: &PackageData, collection: &str, label: &str) -> Result<Option<Vec<Row>>, DavError> {
        if self.done {
            return Ok(None);
        }
        let max_bytes = NonZeroU64::new(PAGE_BYTES).ok_or_else(crate::auth::server_error)?;
        let order = [OrderTerm { field: "id".to_string(), direction: Direction::Asc, nulls: Nulls::First }];
        let mut terms: Vec<Expr> = self.base.iter().cloned().collect();
        match &self.from {
            Some((id, true)) => terms.push(Expr::Gte(field("id"), text(id))),
            Some((id, false)) => terms.push(Expr::Gt(field("id"), text(id))),
            None => {}
        }
        let page_filter = (!terms.is_empty()).then_some(Expr::And(terms));
        let (read, collection) = (data.clone(), collection.to_string());
        let page = blocking(move || {
            read.find_within(&collection, page_filter.as_ref(), &order, PAGE_ROWS, max_bytes).map_err(|error| read_error(&error))
        })
        .await?;
        let (count, stop) = (page.rows.len(), page.stop);
        let last = page.rows.last().and_then(|row| text_of(row, "id")).map(str::to_string);
        self.from = match (stop, last) {
            (Some(stop), _) if count == 0 => {
                tracing::warn!(event = "dav_row_too_large", entry = %label, row = %stop.next, "a row is larger than a page of a report: it is left out");
                Some((String::from(stop.next), false))
            }
            (Some(stop), _) => Some((String::from(stop.next), true)),
            (None, Some(last)) if count == PAGE_ROWS => Some((last, false)),
            _ => {
                self.done = true;
                None
            }
        };
        Ok(Some(page.rows))
    }
}

/// The REPORT that asks for the rows: it decides what a row with no text gives.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum By {
    /// A `calendar-query`: a row that the filter cannot test is left out with a `warn` line.
    Query,
    /// A `calendar-multiget`: the client names the row, so a readable row is never 404 (ruling T9-A).
    Multiget,
    /// A `sync-collection`: a readable row is never sent as gone; a fault fails the REPORT, with no new token.
    Sync,
}

impl By {
    /// True when the client names the row (a multiget) or knows it (a sync): a text that does not parse gives its GET
    /// text, not a left-out row (S32, ruling T9-A).
    fn named(self) -> bool {
        self != By::Query
    }
}

/// What the test of each row needs of the request.
pub(crate) struct Asked<'a> {
    /// The REPORT.
    pub by: By,
    /// The request.
    pub target: &'a Target<'a>,
    /// The calendar of the request.
    pub calendar: &'a CalendarRef,
    /// The user of the path (the hrefs of the answer).
    pub path_user: &'a str,
    /// The objects of the calendar's entry.
    pub objects: &'a ObjectEntry,
    /// The filter; none (a multiget) matches each row.
    pub filter: Option<&'a Arc<CompFilter>>,
    /// The `calendar-data` request, when the body asks for it.
    pub data: &'a Arc<Option<DataRequest>>,
    /// The other properties.
    pub props: &'a PropRequest,
    /// The zone of a floating time.
    pub zone: Option<chrono_tz::Tz>,
}

impl Asked<'_> {
    /// The path of the object `row` in the calendar of the request, at the user of the path.
    pub(crate) fn path_of(&self, row: &Row) -> DavPath {
        DavPath::CalObject {
            user: self.path_user.to_string(),
            entry: self.calendar.entry.name.clone(),
            parent: self.calendar.parent_id.clone(),
            href: self.objects.name_of(row),
        }
    }
}

/// The XML of the response of `href` with `propstats`: no propstat is a 200 status.
pub(crate) fn response_of(href: String, propstats: Vec<PropStat>) -> String {
    let response =
        if propstats.is_empty() { MsResponse::Status { href, status: 200, error: None } } else { MsResponse::Props { href, propstats } };
    response_xml(&response)
}

/// The response part of one candidate row, or `None` when it does not match or has no text. The row is dropped when its
/// part is made.
async fn row_part(asked: &Asked<'_>, row: Row, budget: &mut Budget, walker: &mut Walker) -> Result<Option<String>, DavError> {
    let path = asked.path_of(&row);
    let href = Href::of(asked.target.root, &path);
    Ok(row_propstats(asked, &path, row, budget, walker).await?.map(|propstats| response_of(href, propstats)))
}

/// The propstats of one row at `path`, or `None` when it does not match or has no text. A text that does not parse, or
/// whose times cannot be read, has its `warn` line; a query leaves it out (S32), a multiget or a sync answers it
/// (ruling T9-A): `calendar-data` is the GET text when the request asks for no expansion, else a 500 propstat. The row is
/// dropped when its propstats are made.
///
/// A `read` hook that refuses the row hides it (`None`, S33). A `read` hook that fails is a fault, not a refusal (final
/// review A, I1): a sync fails with it (500, no new token, so the client never deletes a readable row); a multiget
/// answers the row with its text properties in a 500 propstat; a query leaves the row out with a `warn` line
/// `dav_read_hook_failed`.
///
/// # Errors
/// 507 past the budget; the faults of the reads; in a sync, the fault of a `read` hook.
pub(crate) async fn row_propstats(
    asked: &Asked<'_>,
    path: &DavPath,
    mut row: Row,
    budget: &mut Budget,
    walker: &mut Walker,
) -> Result<Option<Vec<PropStat>>, DavError> {
    let Asked { by, target, calendar, objects, filter, data, props, zone, .. } = *asked;
    let id = text_of(&row, "id").unwrap_or_default().to_string();
    let text = match object_text(target.state, target.user, target.mapping, objects, calendar.zone(), &row).await {
        Ok(text) => text,
        Err(error @ DavError::HookFailed { .. }) => match by {
            By::Sync => return Err(error),
            By::Multiget => {
                row.remove(&objects.map.raw);
                let resource = Resource::CalObject(Box::new(calendar.clone()), row);
                let data_name = data.is_some().then(|| PropName::new(NS_CALDAV, "calendar-data"));
                return hook_failed_propstats(target, path, &resource, props, data_name, walker).await.map(Some);
            }
            By::Query => {
                tracing::warn!(event = "dav_read_hook_failed", entry = %objects.name, row = %id, "the read hook of a row failed: the query leaves it out");
                return Ok(None);
            }
        },
        // A text that this one object cannot give (a refusing `read` hook, S33; a row that went away): it has its own
        // log line.
        Err(error) if no_text_of_one(&error) => return Ok(None),
        Err(error) => return Err(error),
    };
    row.remove(&objects.map.raw);
    let named = by.named();
    // A request whose `calendar-data` is the text as it is (no expansion): the GET text answers it (ruling T9-A).
    let plain = data.as_ref().as_ref().is_some_and(|request| request.expand.is_none() && request.limit_recurrence_set.is_none());
    let (filter, data) = (filter.cloned(), data.clone());
    let (etag, length, bytes) = (text.etag, text.bytes.len(), text.bytes);
    let left = *budget;
    let (tested, notes, left, bytes) = blocking(move || {
        let (tested, notes, left) = test_text(&bytes, filter.as_deref(), data.as_ref().as_ref(), zone, left)?;
        Ok((tested, notes, left, bytes))
    })
    .await?;
    *budget = left;
    if notes.alarm_capped {
        tracing::warn!(event = "dav_alarm_reach_capped", entry = %objects.name, row = %id, "an alarm reaches more than 366 days from its event: it matches no alarm range");
    }
    if notes.walk_cut {
        tracing::warn!(event = "dav_series_walk_cut", entry = %objects.name, row = %id, "a series has more instances than maxSeriesInstances: the query misses the later ones");
    }
    let calendar_data = match tested {
        Tested::No => return Ok(None),
        Tested::Unreadable if !named => {
            tracing::warn!(event = "dav_text_unreadable", entry = %objects.name, row = %id, "a stored text does not parse: the query leaves it out");
            return Ok(None);
        }
        Tested::Unexpandable if !named => {
            tracing::warn!(event = "dav_text_unexpandable", entry = %objects.name, row = %id, "the times of a stored text cannot be read: the query leaves it out");
            return Ok(None);
        }
        // A multiget names the row, so the row is never 404 (ruling T9-A).
        Tested::Unreadable | Tested::Unexpandable => {
            let event = if matches!(tested, Tested::Unreadable) { "dav_text_unreadable" } else { "dav_text_unexpandable" };
            tracing::warn!(event, entry = %objects.name, row = %id, "a stored text cannot be parsed or expanded: the multiget gives its GET text, or a 500 calendar-data");
            match String::from_utf8(bytes) {
                Ok(text) if plain => Data::Text(text),
                _ => Data::Failed,
            }
        }
        Tested::Yes(Some(text)) => Data::Text(text),
        Tested::Yes(None) => Data::None,
    };
    let known = Text::Known(etag, length);
    let resource = Resource::CalObject(Box::new(calendar.clone()), row);
    let mut propstats = prop_values_with(target, path, &resource, props, walker, known).await?;
    add_data(&mut propstats, PropName::new(NS_CALDAV, "calendar-data"), calendar_data);
    Ok(Some(propstats))
}

/// Adds the data property `data_name` (`calendar-data` or `address-data`) of one response to its `propstats`: a text to
/// the 200 propstat, a failure in a 500 propstat of its own.
pub(crate) fn add_data(propstats: &mut Vec<PropStat>, data_name: PropName, data: Data) {
    match data {
        Data::None => {}
        Data::Text(text) => {
            let value = (data_name, PropValue::Text(text));
            match propstats.iter_mut().find(|propstat| propstat.status == 200) {
                Some(found) => found.props.push(value),
                None => propstats.insert(0, PropStat { status: 200, props: vec![value], error: None }),
            }
        }
        // The other properties keep their status (RFC 4918 9.2: a status for each property).
        Data::Failed => propstats.push(PropStat { status: 500, props: vec![(data_name, PropValue::Empty)], error: None }),
    }
}

/// The propstats of a multiget row (`resource`, at `path`) whose `read` hook failed (final review A, I1; ruling T9-A):
/// the properties that need the text (`getetag`, `getcontentlength` and the data property `data_name`, when the request
/// asks for it) are in one 500 propstat with no value; the other properties keep their status. The hook is not called
/// again for them.
///
/// # Errors
/// The faults of the reads.
pub(crate) async fn hook_failed_propstats(
    target: &Target<'_>,
    path: &DavPath,
    resource: &Resource,
    props: &PropRequest,
    data_name: Option<PropName>,
    walker: &mut Walker,
) -> Result<Vec<PropStat>, DavError> {
    let text_names = [PropName::dav("getetag"), PropName::dav("getcontentlength")];
    let mut failed: Vec<PropName> = match props {
        PropRequest::Prop(names) => names.iter().filter(|name| text_names.contains(name)).cloned().collect(),
        PropRequest::AllProp { .. } => text_names.to_vec(),
        PropRequest::PropName => Vec::new(),
    };
    failed.extend(data_name);
    let mut propstats = prop_values_with(target, path, resource, props, walker, Text::Failed).await?;
    // With no text the two properties are in the 404 propstat: they move to the 500 propstat.
    for propstat in &mut propstats {
        propstat.props.retain(|(name, _)| !failed.contains(name));
    }
    propstats.retain(|propstat| !propstat.props.is_empty());
    if !failed.is_empty() {
        propstats.push(PropStat { status: 500, props: failed.into_iter().map(|name| (name, PropValue::Empty)).collect(), error: None });
    }
    Ok(propstats)
}

/// The data property (`calendar-data` or `address-data`) of one response.
pub(crate) enum Data {
    /// Not asked.
    None,
    /// The text.
    Text(String),
    /// Asked, and the text cannot give it (an expansion of a text that does not parse): a 500 propstat.
    Failed,
}
