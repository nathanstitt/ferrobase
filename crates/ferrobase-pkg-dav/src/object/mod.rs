//! What calendar objects and contacts share (plan dav-3): the values of the index columns of one object and their
//! mark ([`mark`], spec 16.3, ruling 6), the ETag ([`etag`], spec 16.4), the codec of a text ([`ObjectCodec`]), the PUT
//! pipeline of spec 16.1 ([`put`]), the DELETE ([`delete`]), the COPY and MOVE of an object ([`copymove`]), the text
//! that GET answers ([`get`]: the raw text, a built text or a merged text), and the content lines that a built or merged
//! text writes and reads ([`build`], [`merge`]).

pub mod build;
pub mod copymove;
pub mod delete;
pub mod etag;
pub mod get;
pub mod mark;
pub mod merge;
pub mod put;

use std::collections::BTreeMap;
use std::num::NonZeroU64;
use std::sync::Arc;

use calcard::icalendar::ICalendar;
use calcard::vcard::VCard;
use ferrobase_data::{Direction, Expr, Nulls, OrderTerm, PackageName, Row, Scalar};
use ferrobase_packages::package_data::PackageData;

use crate::auth::server_error;
use crate::caldav::entry::{CalendarEntryTyped, ObjectMap};
use crate::carddav::entry::BookEntryTyped;
use crate::resolve::{read_error, text_of};
use crate::{DavError, Precondition};

pub use delete::delete_object;
pub use put::put_object;

/// The values of the index columns of one object, by the spec's key (ruling 6). A value is JSON as the column stores it.
#[derive(Debug, Clone, PartialEq)]
pub struct IndexValues(pub BTreeMap<&'static str, serde_json::Value>);

/// What a calendar object and a contact share (dav-4 implements it for vCard).
pub trait ObjectCodec: Send + Sync + 'static {
    /// `text/calendar` or `text/vcard`.
    fn content_type(&self) -> &'static str;
    /// The file extension of a web-made row's name: `ics` or `vcf` (spec 10.1).
    fn extension(&self) -> &'static str;
    /// Parse and check (spec 14.4 / 15): the parsed text, its index and its UID, or the precondition refusal.
    ///
    /// # Errors
    /// The refusal of the precondition that the text fails.
    fn check(&self, text: &str, ctx: &CodecCtx) -> Result<(Parsed, IndexValues, String), DavError>;
    /// The index of a stored text in `ctx` (a MOVE into a calendar of another zone): the parse and the index only, with
    /// no precondition and no limit of a new text. The stored text passed `check` when it was written.
    ///
    /// # Errors
    /// The refusal of a text that does not parse or gives no index.
    fn index(&self, text: &str, ctx: &CodecCtx) -> Result<IndexValues, DavError>;
    /// Build a text from index values (spec 16.2): the same values and `ctx` give the same bytes.
    fn build(&self, values: &IndexValues, ctx: &CodecCtx) -> String;
    /// Merge the index values `current` into the stored text `raw`, whose own index values are `stored` (spec 16.3): the
    /// properties of the values that differ are set, each other line stays. No value that differs: `raw`.
    ///
    /// # Errors
    /// The refusal of a stored text that does not parse.
    fn merge(&self, raw: &str, stored: &IndexValues, current: &IndexValues, ctx: &CodecCtx) -> Result<String, DavError>;
}

/// The object map with the spec's keys: `ObjectMap<IndexKey>` of Task 3 through `IndexKey::spec_key` (dav-4 maps its own
/// enum the same way).
pub type ObjectMapAny = ObjectMap<&'static str>;

/// What `check`, `build` and `merge` need beyond the text and the index values.
#[derive(Debug, Clone, PartialEq)]
pub struct CodecCtx {
    /// The zone of the calendar: the zone of a floating time. `None`: UTC.
    pub calendar_tz: Option<chrono_tz::Tz>,
    /// `maxSeriesInstances`.
    pub max_series_instances: usize,
    /// The `objects.modified` value of the row in ms UTC (ruling 8: `DTSTAMP` of a built text; never the clock).
    pub modified: Option<i64>,
    /// The components that the entry serves.
    pub components: Vec<String>,
    /// The entry and the row id that a log line of the check names (ruling 13: `dav_series_walk_cut`).
    pub subject: (String, String),
}

/// The parsed text of `check`.
#[derive(Debug, Clone, PartialEq)]
pub enum Parsed {
    /// An iCalendar text.
    ICal(ICalendar),
    /// A vCard text.
    VCard(VCard),
}

/// The outcome of a PUT.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PutOutcome {
    /// A new row: 201.
    Created {
        /// The ETag of the stored text.
        etag: String,
    },
    /// A row that existed: 204.
    Replaced {
        /// The ETag of the stored text.
        etag: String,
    },
}

/// One entry of objects: its name, its package, its object map and its codec.
#[derive(Clone)]
pub struct ObjectEntry {
    /// The name of the entry.
    pub name: String,
    /// The package of the entry: its hooks run.
    pub package: PackageName,
    /// The object map with the spec's keys.
    pub map: ObjectMapAny,
    /// The codec of the texts.
    pub codec: Arc<dyn ObjectCodec>,
    /// The components that the entry serves (empty for an address book).
    pub components: Vec<String>,
}

impl ObjectEntry {
    /// The object entry of the calendar entry `entry`, with the iCalendar codec.
    #[must_use]
    pub fn of_calendar(entry: &CalendarEntryTyped) -> ObjectEntry {
        let objects = &entry.objects;
        ObjectEntry {
            name: entry.name.clone(),
            package: entry.package.clone(),
            map: ObjectMap {
                collection: objects.collection.clone(),
                parent: objects.parent.clone(),
                raw: objects.raw.clone(),
                mark: objects.mark.clone(),
                href: objects.href.clone(),
                deleted_at: objects.deleted_at.clone(),
                modified: objects.modified.clone(),
                index: objects.index.iter().map(|(key, column)| (key.spec_key(), column.clone())).collect(),
            },
            codec: Arc::new(crate::caldav::codec::ICalCodec),
            components: entry.components.clone(),
        }
    }

    /// The object entry of the address-book entry `entry`, with the vCard codec (ruling 2: the keys of the mark are the
    /// spec's keys of [`CardKey`](crate::carddav::entry::CardKey)). An address book serves no components.
    #[must_use]
    pub fn of_book(entry: &BookEntryTyped) -> ObjectEntry {
        let objects = &entry.objects;
        ObjectEntry {
            name: entry.name.clone(),
            package: entry.package.clone(),
            map: ObjectMap {
                collection: objects.collection.clone(),
                parent: objects.parent.clone(),
                raw: objects.raw.clone(),
                mark: objects.mark.clone(),
                href: objects.href.clone(),
                deleted_at: objects.deleted_at.clone(),
                modified: objects.modified.clone(),
                index: objects.index.iter().map(|(key, column)| (key.spec_key(), column.clone())).collect(),
            },
            codec: Arc::new(crate::carddav::codec::VCardCodec { versions: entry.versions.clone() }),
            components: Vec::new(),
        }
    }

    /// True for an entry of cards (vCard texts).
    #[must_use]
    pub fn is_card(&self) -> bool {
        self.codec.extension() == "vcf"
    }

    /// The `kind` of the input of a hook of the entry (spec 9.5): `addressbooks` for vCard texts, else `calendars`.
    #[must_use]
    pub fn hook_kind(&self) -> &'static str {
        if self.is_card() { crate::hooks::KIND_ADDRESSBOOKS } else { crate::hooks::KIND_CALENDARS }
    }

    /// The precondition `local` in the namespace of the entry: CardDAV for cards, else CalDAV.
    fn precondition(&self, local: &'static str) -> Precondition {
        if self.is_card() { Precondition::carddav(local) } else { Precondition::caldav(local) }
    }

    /// 415 `supported-calendar-data` or `supported-address-data` (`dav_unsupported_type`): a `Content-Type` that is not
    /// the type of the entry's texts.
    #[must_use]
    pub fn unsupported_type(&self) -> DavError {
        let local = if self.is_card() { "supported-address-data" } else { "supported-calendar-data" };
        DavError::Status { status: 415, precondition: Some(self.precondition(local)), code: "dav_unsupported_type" }
    }

    /// 413 `max-resource-size` in the namespace of the entry.
    #[must_use]
    pub fn too_large(&self) -> DavError {
        DavError::Status { status: 413, precondition: Some(self.precondition("max-resource-size")), code: "dav_too_large" }
    }

    /// 400 `valid-calendar-data` or `valid-address-data`: a body that is not a text of the entry (not UTF-8).
    #[must_use]
    pub fn invalid_data(&self) -> DavError {
        if self.is_card() { crate::carddav::scan::invalid_card() } else { crate::caldav::series::invalid_data() }
    }

    /// The spec keys that the entry maps: the keys of the mark (ruling 6).
    #[must_use]
    pub fn mapped_keys(&self) -> Vec<&'static str> {
        self.map.index.keys().copied().collect()
    }

    /// The key of a row in `_dav_props` (spec 13.5): `<entry>:<row id>`.
    #[must_use]
    pub fn props_key(&self, id: &str) -> String {
        format!("{}:{id}", self.name)
    }

    /// The name of the row `row` in its calendar: its `href`, or `<row id>.<extension>` for a row with none (spec 10.1).
    #[must_use]
    pub fn name_of(&self, row: &Row) -> String {
        match (text_of(row, &self.map.href), text_of(row, "id")) {
            (Some(href), _) => href.to_string(),
            (None, Some(id)) => format!("{id}.{}", self.codec.extension()),
            (None, None) => String::new(),
        }
    }

    /// The stored raw text of `row`; empty for a row with none (a row of the web app).
    #[must_use]
    pub fn raw_of<'a>(&self, row: &'a Row) -> &'a str {
        text_of(row, &self.map.raw).unwrap_or_default()
    }

    /// The condition that a row is not soft-deleted, when the entry has the column (ruling P4).
    fn live(&self) -> Option<Expr> {
        self.map.deleted_at.as_ref().map(|column| Expr::IsNull(field(column)))
    }
}

/// The most rows of one page of an object read (plan ruling P7).
pub(crate) const PAGE_ROWS: usize = 50;

/// The most stored bytes of one page of an object read (plan ruling P7): 64 MiB.
pub(crate) const PAGE_BYTES: u64 = 64 * 1024 * 1024;

fn field(name: &str) -> Box<Expr> {
    Box::new(Expr::Field(name.to_string()))
}

fn eq(name: &str, text: &str) -> Expr {
    Expr::Eq(field(name), Box::new(Expr::Value(Scalar::Text(text.to_string()))))
}

fn by_id() -> [OrderTerm; 1] {
    [OrderTerm { field: "id".to_string(), direction: Direction::Asc, nulls: Nulls::First }]
}

/// 507 `dav_row_too_large`: a row whose stored bytes alone are above one page (P7). Only the web app can write one.
pub(crate) fn row_too_large() -> DavError {
    DavError::Status { status: 507, precondition: None, code: "dav_row_too_large" }
}

/// The rows of `entry` in the calendar `parent` that match `filter`, as `data` reads them, at most `limit` (1 to
/// [`PAGE_ROWS`]), in one page of at most [`PAGE_BYTES`] (P7). A row that is larger than the page alone is 507
/// `dav_row_too_large`, with a `warn` line that names the entry and the row id.
fn rows_where(data: &PackageData, entry: &ObjectEntry, parent: &str, filter: Vec<Expr>, limit: usize) -> Result<Vec<Row>, DavError> {
    let max_bytes = NonZeroU64::new(PAGE_BYTES).ok_or_else(server_error)?;
    let mut all = vec![eq(&entry.map.parent, parent)];
    all.extend(filter);
    let page = data
        .find_within(&entry.map.collection, Some(&Expr::And(all)), &by_id(), limit.clamp(1, PAGE_ROWS), max_bytes)
        .map_err(|error| read_error(&error))?;
    if page.rows.is_empty()
        && let Some(stop) = page.stop
    {
        tracing::warn!(event = "dav_row_too_large", entry = %entry.name, row = %stop.next, "a row is larger than a page: it is left out");
        return Err(row_too_large());
    }
    Ok(page.rows)
}

/// The live row of `entry` that a client sees at `name` in the calendar `parent`, read as `data` (the user): the row whose
/// `href` is `name`, else for a name `<row id>.<extension>` the row with that id and no `href` (spec 10.1). A hidden or a
/// soft-deleted row is missing (ruling P4).
///
/// # Errors
/// 507 `dav_row_too_large` (P7); 503 for a stopped read; 500 for a fault of the storage.
pub(crate) fn object_named(data: &PackageData, entry: &ObjectEntry, parent: &str, name: &str) -> Result<Option<Row>, DavError> {
    let mut filter = vec![eq(&entry.map.href, name)];
    filter.extend(entry.live());
    if let Some(row) = rows_where(data, entry, parent, filter, 1)?.into_iter().next() {
        return Ok(Some(row));
    }
    let Some(id) = name.strip_suffix(&format!(".{}", entry.codec.extension())) else { return Ok(None) };
    let mut filter = vec![eq("id", id), Expr::Or(vec![Expr::IsNull(field(&entry.map.href)), eq(&entry.map.href, "")])];
    filter.extend(entry.live());
    Ok(rows_where(data, entry, parent, filter, 1)?.into_iter().next())
}

/// The live row `id` of `entry` in the calendar `parent`, as `data` reads it (one row of a listing, read again with its
/// text, fix round 1 C1).
///
/// # Errors
/// 507 `dav_row_too_large` (P7); 503 for a stopped read; 500 for a fault of the storage.
pub(crate) fn object_by_id(data: &PackageData, entry: &ObjectEntry, parent: &str, id: &str) -> Result<Option<Row>, DavError> {
    let mut filter = vec![eq("id", id)];
    filter.extend(entry.live());
    Ok(rows_where(data, entry, parent, filter, 1)?.into_iter().next())
}

/// The live rows of `entry` in the calendar `parent` whose UID is `uid`, as `data` reads them (ruling 9: a row that the
/// user cannot read does not conflict), at most 3: the check of `no-uid-conflict` needs one row that is not one of the
/// (at most two) rows of the write, the moved row and the replaced row.
///
/// # Errors
/// 507 `dav_row_too_large` (P7); 503 for a stopped read; 500 for a fault of the storage, and for an entry with no UID
/// column (the entry check refuses it).
pub(crate) fn rows_of_uid(data: &PackageData, entry: &ObjectEntry, parent: &str, uid: &str) -> Result<Vec<Row>, DavError> {
    let column = entry.map.index.get("uid").ok_or_else(server_error)?;
    let mut filter = vec![eq(column, uid)];
    filter.extend(entry.live());
    rows_where(data, entry, parent, filter, 3)
}

/// The soft-deleted rows of `entry` in the calendar `parent` that still hold the `href` `name`, as `data` reads them (a
/// row that the web app deleted keeps its `href`). A write to `name` sets their `href` to null in its batch (ruling P4).
///
/// # Errors
/// 507 `dav_row_too_large` (P7); 503 for a stopped read; 500 for a fault of the storage.
pub(crate) fn deleted_holders(data: &PackageData, entry: &ObjectEntry, parent: &str, name: &str) -> Result<Vec<Row>, DavError> {
    let Some(column) = &entry.map.deleted_at else { return Ok(Vec::new()) };
    let filter = vec![eq(&entry.map.href, name), Expr::Not(Box::new(Expr::IsNull(field(column))))];
    rows_where(data, entry, parent, filter, 1)
}
