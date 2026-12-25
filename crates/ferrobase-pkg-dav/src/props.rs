//! The properties of a resource in a PROPFIND (spec 13.2): the live properties of its kind, and the dead properties of
//! the signed-in user (spec 13.5). A property that the resource has is 200; another is 404, in its own propstat.

use ferrobase_data::Value;
use ferrobase_data::files::FileRecord;
use jiff::Timestamp;
use jiff::fmt::rfc2822::DateTimePrinter;

use crate::dead_props::DeadProps;
use crate::error::DavError;
use crate::locks::{Lock, LockDepth, LockScope};
use crate::methods::Target;
use crate::methods::lock::Walker;
use crate::path::{DavPath, Href, Root};
use crate::privileges::{Privileges, privileges_of};
use crate::resolve::{Resource, UserView, blocking, text_of, user_view};
use crate::state::DavState;
use crate::xml::names::{NS_CALDAV, NS_CALSERVER, NS_CARDDAV, PropName};
use crate::xml::read::PropRequest;
use crate::xml::text::esc;
use crate::xml::write::{PropStat, PropValue};

/// The live properties of a resource kind (spec 13.2).
pub trait LiveProps {
    /// The names of the live properties of the resource: the list of a `propname`.
    fn names(&self) -> Vec<PropName>;

    /// True when `allprop` gives `name`: the properties of RFC 4918, and `current-user-principal`, so that a client that
    /// probes the context root with an empty body finds its principal. RFC 3744, 4791 and 6352 keep theirs out.
    fn in_allprop(&self, name: &PropName) -> bool {
        name.ns == crate::xml::names::NS_DAV && ALLPROP.contains(&name.local.as_str())
    }

    /// The value of the live property `name`; `None` when the resource has no such property.
    fn value(&self, name: &PropName) -> Option<PropValue>;
}

/// The `DAV:` live properties that `allprop` gives.
const ALLPROP: [&str; 10] = [
    "resourcetype",
    "displayname",
    "getcontentlength",
    "getcontenttype",
    "getetag",
    "getlastmodified",
    "creationdate",
    "supportedlock",
    "lockdiscovery",
    "current-user-principal",
];

/// The value of `supportedlock` (RFC 4918 section 15.10): exclusive and shared write locks.
const SUPPORTED_LOCK: &str = "<D:lockentry><D:lockscope><D:exclusive/></D:lockscope><D:locktype><D:write/></D:locktype></D:lockentry>\
<D:lockentry><D:lockscope><D:shared/></D:lockscope><D:locktype><D:write/></D:locktype></D:lockentry>";

/// The `DAV:` names of the live properties that a resource of a file entry has.
const ROW_NAMES: [&str; 10] = [
    "resourcetype",
    "displayname",
    "getlastmodified",
    "creationdate",
    "supportedlock",
    "lockdiscovery",
    "current-user-principal",
    "current-user-privilege-set",
    "owner",
    "supported-report-set",
];

/// The `DAV:` names that only a file has.
const FILE_NAMES: [&str; 3] = ["getcontentlength", "getcontenttype", "getetag"];

/// The `DAV:` names of the live properties of a calendar object (spec 16.4): its ETag, type and length are of the text
/// that GET answers.
const OBJECT_NAMES: [&str; 11] = [
    "resourcetype",
    "getetag",
    "getcontenttype",
    "getcontentlength",
    "getlastmodified",
    "creationdate",
    "supportedlock",
    "lockdiscovery",
    "current-user-principal",
    "current-user-privilege-set",
    "supported-report-set",
];

/// The names that only a folder has (spec 17.3; plan ruling 12): its sync token and its ctag.
const FOLDER_NAMES: [(&str, &str); 2] = [(crate::xml::names::NS_DAV, "sync-token"), (NS_CALSERVER, "getctag")];

/// The value of `supported-report-set` of a folder: `sync-collection` (plan ruling 12).
const FOLDER_REPORTS: &str = "<D:supported-report><D:report><D:sync-collection/></D:report></D:supported-report>";

/// The names of the context root and of the principal, with their namespaces.
const PRINCIPAL_NAMES: [(&str, &str); 11] = [
    (crate::xml::names::NS_DAV, "resourcetype"),
    (crate::xml::names::NS_DAV, "displayname"),
    (crate::xml::names::NS_DAV, "current-user-principal"),
    (crate::xml::names::NS_DAV, "principal-URL"),
    (crate::xml::names::NS_DAV, "principal-collection-set"),
    (crate::xml::names::NS_DAV, "current-user-privilege-set"),
    (NS_CALDAV, "calendar-home-set"),
    (NS_CARDDAV, "addressbook-home-set"),
    (NS_CALDAV, "schedule-inbox-URL"),
    (NS_CALDAV, "schedule-outbox-URL"),
    (NS_CALDAV, "calendar-user-address-set"),
];

/// The `DAV:` names that only the principal has: its reports (spec 13.2) and its groups (RFC 3744 4.4: none).
const PRINCIPAL_ONLY_NAMES: [&str; 2] = ["supported-report-set", "group-membership"];

/// The value of `supported-report-set` of the principal and of the principal collection (spec 13.2; plan ruling P2).
const PRINCIPAL_REPORTS: &str = "<D:supported-report><D:report><D:expand-property/></D:report></D:supported-report>\
<D:supported-report><D:report><D:principal-property-search/></D:report></D:supported-report>\
<D:supported-report><D:report><D:principal-search-property-set/></D:report></D:supported-report>";

/// The `DAV:` names of a home and of the root folder of an entry.
const HOME_NAMES: [&str; 5] =
    ["resourcetype", "displayname", "current-user-principal", "current-user-privilege-set", "supported-report-set"];

/// True when `name` is a live property of some resource kind: a client cannot set or remove it as a dead property (RFC
/// 4918 `cannot-modify-protected-property`). `displayname` of a row is the one live property that a PROPPATCH writes.
/// A name of the principal (`group-membership`, `principal-collection-set`) is protected on each resource: no client
/// sets it (RFC 3744 4.4, 5.8).
#[must_use]
pub fn is_live_name(name: &PropName) -> bool {
    let dav = name.ns == crate::xml::names::NS_DAV;
    let local = name.local.as_str();
    (dav && (ROW_NAMES.contains(&local) || FILE_NAMES.contains(&local) || PRINCIPAL_ONLY_NAMES.contains(&local)))
        || PRINCIPAL_NAMES.iter().any(|(ns, local)| *ns == name.ns && *local == name.local)
        || FOLDER_NAMES.iter().any(|(ns, local)| *ns == name.ns && *local == name.local)
}

/// The key of a resource in `_dav_props` (spec 13.5): `<entry>:<row id>`; `None` for a resource with no row.
#[must_use]
pub fn resource_key(resource: &Resource) -> Option<String> {
    match resource {
        Resource::Folder(entry, row) | Resource::File(entry, row, _) => text_of(row, "id").map(|id| format!("{}:{id}", entry.name)),
        Resource::Calendar(calendar) => Some(calendar.props_key()),
        Resource::Book(book) => Some(book.props_key()),
        _ => None,
    }
}

/// The time in milliseconds of the time part of a ULID (its first 10 characters of Crockford base 32).
fn ulid_ms(id: &str) -> Option<i64> {
    const ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
    let mut value: i64 = 0;
    for byte in id.as_bytes().get(..10)? {
        let digit = ALPHABET.iter().position(|c| c == byte)?;
        value = value.checked_mul(32)?.checked_add(i64::try_from(digit).ok()?)?;
    }
    Some(value)
}

/// An HTTP date (RFC 9110) of `ms`.
fn http_date(ms: i64) -> Option<String> {
    let at = Timestamp::from_millisecond(ms).ok()?;
    DateTimePrinter::new().timestamp_to_rfc9110_string(&at).ok()
}

/// The HTTP date of the last change of a row (`getlastmodified`, and the `Last-Modified` of a GET): the entry's
/// `modified` column, else the time of its stored file, else the time part of its id.
pub(crate) fn last_modified(entry: &crate::mapping::FileEntry, row: &ferrobase_data::Row, record: Option<&FileRecord>) -> Option<String> {
    let modified = entry.modified.as_ref().and_then(|column| match row.get(column) {
        Some(Value::Int(ms)) => Some(*ms),
        _ => None,
    });
    let ms = modified
        .or_else(|| record.map(|record| record.attached_at.unwrap_or(record.created_at)))
        .or_else(|| text_of(row, "id").and_then(ulid_ms))?;
    http_date(ms)
}

/// An RFC 3339 time in UTC with no fraction of `ms` (the form of `creationdate`, RFC 4918 section 15.1).
fn iso_date(ms: i64) -> Option<String> {
    Some(Timestamp::from_millisecond(ms).ok()?.strftime("%Y-%m-%dT%H:%M:%SZ").to_string())
}

/// The inner XML of `current-user-privilege-set`.
fn privilege_xml(privileges: &Privileges) -> String {
    privileges.names().iter().map(|name| format!("<D:privilege><D:{name}/></D:privilege>")).collect()
}

/// The inner XML of the `lockdiscovery` of `resource` at `path` for `user`: one `activelock` for each live lock that
/// covers it, also a lock of depth infinity on a folder above it at the path of another user (fix round 1, I1); empty
/// outside the file tree, the calendars and the address books. The chains are read through `walker`, the memo of the request: the members of one listing
/// share the chain of their folder (fix round 2, N1).
async fn lock_xml(
    state: &DavState,
    user: &str,
    root: &Root,
    path: &DavPath,
    resource: &Resource,
    walker: &mut Walker,
) -> Result<String, DavError> {
    if !matches!(
        resource,
        Resource::FileEntryRoot(_)
            | Resource::Folder(..)
            | Resource::File(..)
            | Resource::Calendar(_)
            | Resource::CalObject(..)
            | Resource::Book(_)
            | Resource::Card(..)
    ) {
        return Ok(String::new());
    }
    let href = if resource.is_collection() { Href::collection(root, path) } else { Href::of(root, path) };
    let target = crate::methods::lock::filled(state, crate::methods::lock::written(path, resource), walker).await?;
    let now = state.clock.now_ms();
    Ok(state.locks.locks_on(now, &target).iter().map(|lock| active_lock(lock, now, root, user, &href)).collect())
}

/// The whole seconds that `lock` has left at `now`, at least 1 (the value of a `Timeout`, RFC 4918 section 10.7).
#[must_use]
pub fn seconds_left(lock: &Lock, now: i64) -> i64 {
    (lock.expires_at.saturating_sub(now).saturating_add(999) / 1000).max(1)
}

/// The `DAV:activelock` element of `lock` at `now` (RFC 4918 section 14.1), for `user`, of the resource whose href is
/// `href`. A lock of the user shows its owner, its token and its lock root. A lock of another user (on the same row at
/// another path) shows only its scope, its depth and its timeout, with `href` as its lock root: the answer names no
/// path and no owner text of another user.
#[must_use]
pub fn active_lock(lock: &Lock, now: i64, root: &Root, user: &str, href: &str) -> String {
    let scope = match lock.scope {
        LockScope::Exclusive => "exclusive",
        LockScope::Shared => "shared",
    };
    let depth = match lock.depth {
        LockDepth::Zero => "0",
        LockDepth::Infinity => "infinity",
    };
    let mut out =
        format!("<D:activelock><D:locktype><D:write/></D:locktype><D:lockscope><D:{scope}/></D:lockscope><D:depth>{depth}</D:depth>");
    let own = lock.user == user;
    if own && let Some(owner) = &lock.owner {
        // The reader wrote the owner XML back with each namespace declared and each text escaped.
        out.push_str(&format!("<D:owner>{owner}</D:owner>"));
    }
    out.push_str(&format!("<D:timeout>Second-{}</D:timeout>", seconds_left(lock, now)));
    let lock_root = if own { format!("{}{}", root.0, lock.path) } else { href.to_string() };
    if own {
        out.push_str(&format!("<D:locktoken><D:href>{}</D:href></D:locktoken>", esc(&lock.token)));
    }
    out.push_str(&format!("<D:lockroot><D:href>{}</D:href></D:lockroot></D:activelock>", esc(&lock_root)));
    out
}

/// The live properties of one resource, with what its values need.
pub struct Live<'a> {
    root: &'a Root,
    resource: &'a Resource,
    user: &'a str,
    view: Option<UserView>,
    privileges: Option<Privileges>,
    /// The inner XML of `lockdiscovery`: empty for no lock.
    locks: String,
    /// The `getctag` and the `sync-token` of a folder or a calendar, when the request names one of them.
    sync: Option<(String, String)>,
    /// The color of the members row of the user, for a calendar of another user (S10).
    member_color: Option<String>,
    /// The VTIMEZONE text of a calendar, when the request names `calendar-timezone`.
    timezone: Option<String>,
    /// The href of the default calendar of a calendar home (spec 14.1), when the request names it.
    default_calendar: Option<String>,
    /// `maxObjectBytes` and `maxSeriesInstances`: `max-resource-size` and `max-instances` of a calendar.
    limits: (u64, usize),
    /// The ETag and the length of the GET text of a calendar object, when the request names one of them.
    object: Option<(String, usize)>,
}

impl Live<'_> {
    fn principal_href(&self, user: &str) -> String {
        Href::of(self.root, &DavPath::Principal { user: user.to_string() })
    }

    fn own(&self, path: DavPath) -> String {
        Href::of(self.root, &path)
    }

    /// The value of a live property of a folder or a file row.
    fn row_value(&self, local: &str) -> Option<PropValue> {
        let (entry, row, record) = match self.resource {
            Resource::Folder(entry, row) => (entry, row, None),
            Resource::File(entry, row, record) => (entry, row, Some(record.as_deref())),
            _ => return None,
        };
        let id = text_of(row, "id")?;
        let record = record.flatten();
        match local {
            "resourcetype" if matches!(self.resource, Resource::Folder(..)) => {
                Some(PropValue::ResourceType(vec![PropName::dav("collection")]))
            }
            "resourcetype" => Some(PropValue::ResourceType(Vec::new())),
            "displayname" => text_of(row, &entry.name_field).map(|name| PropValue::Text(name.to_string())),
            "getcontentlength" => Some(PropValue::Text(record.map_or(0, |record| record.size).to_string())),
            "getcontenttype" => record.map(|record| PropValue::Text(record.file_type.clone())),
            "getetag" => record.map(|record| PropValue::Text(crate::files::etag_of(record))),
            "getlastmodified" => last_modified(entry, row, record).map(PropValue::Text),
            "creationdate" => ulid_ms(id).and_then(iso_date).map(PropValue::Text),
            "owner" => text_of(row, &entry.owner).map(|owner| PropValue::Href(self.principal_href(owner))),
            _ => None,
        }
    }

    /// The value of a property of the context root or of the principal.
    fn principal_value(&self, name: &PropName) -> Option<PropValue> {
        let view = self.view.as_ref()?;
        let user = view.id.clone();
        let href = |path: DavPath| PropValue::Href(self.own(path));
        match (name.ns.as_str(), name.local.as_str()) {
            (crate::xml::names::NS_DAV, "resourcetype") => {
                let mut types = vec![PropName::dav("collection")];
                if matches!(self.resource, Resource::Principal(_)) {
                    types.push(PropName::dav("principal"));
                }
                Some(PropValue::ResourceType(types))
            }
            (crate::xml::names::NS_DAV, "displayname") => Some(PropValue::Text(view.name.clone())),
            (crate::xml::names::NS_DAV, "principal-URL") => Some(href(DavPath::Principal { user })),
            (crate::xml::names::NS_DAV, "group-membership") => Some(PropValue::Hrefs(Vec::new())),
            (crate::xml::names::NS_DAV, "principal-collection-set") => Some(PropValue::Hrefs(vec![self.own(DavPath::Principals)])),
            (NS_CALDAV, "calendar-home-set") => Some(href(DavPath::CalHome { user })),
            (NS_CARDDAV, "addressbook-home-set") => Some(href(DavPath::CardHome { user })),
            (NS_CALDAV, "schedule-inbox-URL") => Some(href(DavPath::Inbox { user })),
            (NS_CALDAV, "schedule-outbox-URL") => Some(href(DavPath::Outbox { user })),
            (NS_CALDAV, "calendar-user-address-set") => {
                let mailto = (!view.email.is_empty()).then(|| format!("mailto:{}", view.email));
                Some(PropValue::Hrefs(mailto.into_iter().collect()))
            }
            _ => None,
        }
    }
}

impl LiveProps for Live<'_> {
    fn names(&self) -> Vec<PropName> {
        let dav = |names: &[&str]| names.iter().map(|local| PropName::dav(local)).collect::<Vec<_>>();
        match self.resource {
            Resource::Context => PRINCIPAL_NAMES.iter().map(|(ns, local)| PropName::new(ns, local)).collect(),
            Resource::Principal(_) => {
                let mut names: Vec<PropName> = PRINCIPAL_NAMES.iter().map(|(ns, local)| PropName::new(ns, local)).collect();
                names.extend(dav(&PRINCIPAL_ONLY_NAMES));
                names
            }
            Resource::Folder(..) => {
                let mut names = dav(&ROW_NAMES);
                names.extend(FOLDER_NAMES.iter().map(|(ns, local)| PropName::new(ns, local)));
                names
            }
            Resource::File(_, _, record) => {
                let mut names = dav(&ROW_NAMES);
                names.push(PropName::dav("getcontentlength"));
                if record.is_some() {
                    names.extend(dav(&["getcontenttype", "getetag"]));
                }
                names
            }
            Resource::CalHome => {
                let mut names = dav(&HOME_NAMES);
                names.push(PropName::new(NS_CALDAV, "schedule-default-calendar-URL"));
                names
            }
            Resource::Principals
            | Resource::FileHome
            | Resource::CardHome
            | Resource::FileEntryRoot(_)
            | Resource::Inbox
            | Resource::Outbox => dav(&HOME_NAMES),
            Resource::Calendar(_) => {
                // A calendar is lockable (spec 3: class 2), so it has the lock properties of RFC 4918 section 15.
                let mut names = crate::caldav::props::calendar_names();
                names.extend(dav(&["supportedlock", "lockdiscovery"]));
                names
            }
            Resource::Book(_) => {
                // A book is lockable as a calendar is (R-C10).
                let mut names = crate::carddav::props::book_names();
                names.extend(dav(&["supportedlock", "lockdiscovery"]));
                names
            }
            Resource::CalObject(..) | Resource::Card(..) => dav(&OBJECT_NAMES),
            Resource::Missing { .. } => Vec::new(),
        }
    }

    fn value(&self, name: &PropName) -> Option<PropValue> {
        if !self.names().contains(name) {
            return None;
        }
        let local = name.local.as_str();
        match local {
            "current-user-principal" => return Some(PropValue::Href(self.principal_href(self.user))),
            "current-user-privilege-set" => return self.privileges.as_ref().map(|privileges| PropValue::Xml(privilege_xml(privileges))),
            "supportedlock" => return Some(PropValue::Xml(SUPPORTED_LOCK.to_string())),
            "lockdiscovery" if self.locks.is_empty() => return Some(PropValue::Empty),
            "lockdiscovery" => return Some(PropValue::Xml(self.locks.clone())),
            "supported-report-set" if matches!(self.resource, Resource::Folder(..)) => {
                return Some(PropValue::Xml(FOLDER_REPORTS.to_string()));
            }
            "supported-report-set" if matches!(self.resource, Resource::Principal(_) | Resource::Principals) => {
                return Some(PropValue::Xml(PRINCIPAL_REPORTS.to_string()));
            }
            "supported-report-set" if matches!(self.resource, Resource::Calendar(_) | Resource::Book(_)) => {}
            "supported-report-set" => return Some(PropValue::Empty),
            "getctag" => return self.sync.as_ref().map(|(tag, _)| PropValue::Text(tag.clone())),
            "sync-token" => return self.sync.as_ref().map(|(_, token)| PropValue::Text(token.clone())),
            _ => {}
        }
        match self.resource {
            Resource::Context | Resource::Principal(_) => self.principal_value(name),
            Resource::Folder(..) | Resource::File(..) => self.row_value(local),
            Resource::Calendar(calendar) if local == "owner" && name.ns == crate::xml::names::NS_DAV => {
                text_of(&calendar.row, &calendar.entry.parent.owner).map(|owner| PropValue::Href(self.principal_href(owner)))
            }
            Resource::Calendar(calendar) => crate::caldav::props::CalendarContext {
                calendar,
                member_color: self.member_color.clone(),
                timezone: self.timezone.clone(),
                max_object_bytes: self.limits.0,
                max_instances: self.limits.1,
            }
            .value(name),
            Resource::FileHome => home(local, "Files"),
            Resource::CalHome if local == "schedule-default-calendar-URL" => self.default_calendar.clone().map(PropValue::Href),
            Resource::CalHome => home(local, "Calendars"),
            Resource::Inbox if local == "resourcetype" => {
                Some(PropValue::ResourceType(vec![PropName::dav("collection"), PropName::new(NS_CALDAV, "schedule-inbox")]))
            }
            Resource::Inbox => home(local, "Inbox"),
            Resource::Outbox if local == "resourcetype" => {
                Some(PropValue::ResourceType(vec![PropName::dav("collection"), PropName::new(NS_CALDAV, "schedule-outbox")]))
            }
            Resource::Outbox => home(local, "Outbox"),
            Resource::CardHome => home(local, "Contacts"),
            Resource::Principals => home(local, "Principals"),
            Resource::FileEntryRoot(entry) => home(local, &entry.name),
            Resource::CalObject(calendar, row) => self.object_value(&crate::object::ObjectEntry::of_calendar(&calendar.entry), row, local),
            Resource::Book(book) if local == "owner" && name.ns == crate::xml::names::NS_DAV => {
                text_of(&book.row, &book.entry.parent.owner).map(|owner| PropValue::Href(self.principal_href(owner)))
            }
            Resource::Book(book) => crate::carddav::props::book_value(book, name, self.limits.0),
            Resource::Card(book, row) => self.object_value(&crate::object::ObjectEntry::of_book(&book.entry), row, local),
            Resource::Missing { .. } => None,
        }
    }
}

impl Live<'_> {
    /// The value of a property of the object `row` of `entry` (a calendar object or a card). `getetag` and
    /// `getcontentlength` are of the text that GET answers (spec 16.4), absent when it could not be made (a card: until
    /// the codec of dav-4 Task 3).
    fn object_value(&self, entry: &crate::object::ObjectEntry, row: &ferrobase_data::Row, local: &str) -> Option<PropValue> {
        let modified = entry.map.modified.as_ref().and_then(|column| match row.get(column) {
            Some(Value::Int(ms)) => Some(*ms),
            _ => None,
        });
        let created = text_of(row, "id").and_then(ulid_ms);
        match local {
            "resourcetype" => Some(PropValue::ResourceType(Vec::new())),
            "getetag" => self.object.as_ref().map(|(etag, _)| PropValue::Text(etag.clone())),
            "getcontentlength" => self.object.as_ref().map(|(_, length)| PropValue::Text(length.to_string())),
            "getcontenttype" => Some(PropValue::Text(format!("{}; charset=utf-8", entry.codec.content_type()))),
            "getlastmodified" => modified.or(created).and_then(http_date).map(PropValue::Text),
            "creationdate" => created.and_then(iso_date).map(PropValue::Text),
            _ => None,
        }
    }
}

/// True when `error` is about the text of one object only: a failed or refusing hook, a row that is gone (404) or too
/// large (507). Each other error (a stopped read, a fault) is of the whole request.
pub(crate) fn no_text_of_one(error: &DavError) -> bool {
    matches!(error, DavError::HookFailed { .. } | DavError::HookRefused { .. } | DavError::Status { status: 404 | 507, .. })
}

/// The value of a property of a home or of the root folder of an entry, whose display name is `display`.
fn home(local: &str, display: &str) -> Option<PropValue> {
    match local {
        "resourcetype" => Some(PropValue::ResourceType(vec![PropName::dav("collection")])),
        "displayname" => Some(PropValue::Text(display.to_string())),
        _ => None,
    }
}

/// The names that `request` asks for by name: `prop`, or the `include` of `allprop`.
fn named(request: &PropRequest) -> &[PropName] {
    match request {
        PropRequest::Prop(names) => names,
        PropRequest::AllProp { include } => include,
        PropRequest::PropName => &[],
    }
}

/// The propstats of `resource` for `request`, as `user`: the live properties of its kind and the dead properties of the
/// user, 200 for each that the resource has and 404 for each other named one. The privileges are checked only when the
/// request names `current-user-privilege-set`; the dead properties are read only when the request can need them.
///
/// `lockdiscovery` holds each live lock that covers `resource` at `path` (spec 13.4). Its folder chain is read through
/// `walker`, the memo of the request, and only when the answer holds `lockdiscovery` (`allprop`, or a `prop` that names
/// it).
///
/// # Errors
/// 503 for a stopped read or past `maxTreeItems` folder reads of the request (`dav_lock_walk_too_large`); 500 for a
/// fault of the storage or a context with no data parts.
///
/// `target` gives the state, the user, the root and the mapping of the request (S24: the default calendar of a home is
/// read with the mapping that the request parsed its path with); `path` and `resource` are the target or one of its
/// members.
pub async fn prop_values(
    target: &Target<'_>,
    path: &DavPath,
    resource: &Resource,
    request: &PropRequest,
    walker: &mut Walker,
) -> Result<Vec<PropStat>, DavError> {
    prop_values_with(target, path, resource, request, walker, Text::Unknown).await
}

/// What the caller of [`prop_values_with`] knows of the text of a calendar object.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Text {
    /// Nothing: the text is made when `getetag` or `getcontentlength` is asked.
    Unknown,
    /// The ETag and the length of the text.
    Known(String, usize),
    /// The text cannot be made (a failed `read` hook): it is not made again, and the two properties are left out.
    Failed,
}

/// [`prop_values`], with what the caller knows of the text of a calendar object (`known`): a REPORT that has the text of
/// each object does not make it again for `getetag` and `getcontentlength`.
///
/// # Errors
/// As [`prop_values`].
pub(crate) async fn prop_values_with(
    target: &Target<'_>,
    path: &DavPath,
    resource: &Resource,
    request: &PropRequest,
    walker: &mut Walker,
    known: Text,
) -> Result<Vec<PropStat>, DavError> {
    let Target { state, user, mapping, root, .. } = *target;
    let view = match resource {
        Resource::Principal(view) => Some(view.clone()),
        Resource::Context => Some(user_view(state, user).await?),
        _ => None,
    };
    let privilege_name = PropName::dav("current-user-privilege-set");
    let privileges = if named(request).contains(&privilege_name) { Some(privileges_of(state, user, resource).await?) } else { None };
    let wants_locks = match request {
        PropRequest::AllProp { .. } => true,
        PropRequest::Prop(names) => names.contains(&PropName::dav("lockdiscovery")),
        PropRequest::PropName => false,
    };
    let locks = if wants_locks { lock_xml(state, user.id.as_str(), root, path, resource, walker).await? } else { String::new() };
    let wants_sync = named(request).iter().any(|name| FOLDER_NAMES.iter().any(|(ns, local)| name.ns == *ns && name.local == *local));
    let sync = match resource {
        Resource::Folder(entry, row) if wants_sync => match text_of(row, "id") {
            Some(id) => Some(crate::sync::folder_values(target, entry, id).await?),
            None => None,
        },
        Resource::Calendar(calendar) if wants_sync => Some(crate::sync::calendar_values(target, calendar).await?),
        Resource::Book(book) if wants_sync => Some(crate::sync::book_values(target, book).await?),
        _ => None,
    };
    let names_it = |ns: &str, local: &str| named(request).iter().any(|name| name.ns == ns && name.local == local);
    let member_color = match resource {
        Resource::Calendar(calendar) if names_it(crate::xml::names::NS_APPLE, "calendar-color") => {
            crate::caldav::props::member_color(state, user, calendar).await?
        }
        _ => None,
    };
    // The VTIMEZONE is built only when it is asked, in `resolve::blocking` (spec 7.3, S35).
    let timezone = match resource {
        Resource::Calendar(calendar) if names_it(NS_CALDAV, "calendar-timezone") => {
            crate::caldav::props::calendar_timezone(calendar).await?
        }
        _ => None,
    };
    let default_calendar = match resource {
        Resource::CalHome if names_it(NS_CALDAV, "schedule-default-calendar-URL") => {
            let calendars = crate::caldav::home::calendars_in(state, user, mapping).await?;
            crate::caldav::home::default_calendar(&calendars, user.id.as_str()).map(|calendar| {
                let path = DavPath::Calendar {
                    user: user.id.as_str().to_string(),
                    entry: calendar.entry.name.clone(),
                    parent: calendar.parent_id.clone(),
                };
                Href::collection(root, &path)
            })
        }
        _ => None,
    };
    let dav = crate::xml::names::NS_DAV;
    let wants_text = matches!(request, PropRequest::AllProp { .. }) || names_it(dav, "getetag") || names_it(dav, "getcontentlength");
    let object = match (resource, known) {
        (Resource::CalObject(..) | Resource::Card(..), Text::Known(etag, length)) if wants_text => Some((etag, length)),
        (Resource::CalObject(..) | Resource::Card(..), Text::Failed) => None,
        (Resource::Card(book, row), Text::Unknown) if wants_text => match crate::object::get::book_text(target, book, row).await {
            Ok(text) => Some((text.etag, text.bytes.len())),
            Err(error) if no_text_of_one(&error) => None,
            Err(error) => return Err(error),
        },
        // A text that this one object cannot give (a failed or refusing `read` hook, S33; a row that went away or is
        // too large since the listing) leaves the two properties out (404), not the answer of the other members; each
        // of these has its own log line. A stopped read or a fault of the storage (503, 500) fails the request.
        (Resource::CalObject(calendar, row), Text::Unknown) if wants_text => {
            match crate::object::get::calendar_text(target, calendar, row).await {
                Ok(text) => Some((text.etag, text.bytes.len())),
                Err(error) if no_text_of_one(&error) => None,
                Err(error) => return Err(error),
            }
        }
        _ => None,
    };
    let limits = (state.settings.max_object_bytes, state.settings.max_series_instances);
    let live = Live {
        root,
        resource,
        user: user.id.as_str(),
        view,
        privileges,
        locks,
        sync,
        member_color,
        timezone,
        default_calendar,
        limits,
        object,
    };
    let live_names = live.names();
    let needs_dead = !matches!(request, PropRequest::Prop(names) if names.iter().all(|name| live_names.contains(name)));
    let dead = match resource_key(resource) {
        Some(key) if needs_dead => {
            let (db, id) = (state.cx.db().clone(), user.id.as_str().to_string());
            blocking(move || DeadProps::get(&db, &id, &key)).await?
        }
        _ => Vec::new(),
    };
    let dead_value = |name: &PropName| dead.iter().find(|(dead, _)| dead == name).map(|(_, value)| PropValue::Dead(value.clone()));
    let mut found: Vec<(PropName, PropValue)> = Vec::new();
    let mut missing: Vec<(PropName, PropValue)> = Vec::new();
    match request {
        PropRequest::PropName => {
            found.extend(live_names.iter().map(|name| (name.clone(), PropValue::Empty)));
            found.extend(dead.iter().map(|(name, _)| (name.clone(), PropValue::Empty)));
        }
        PropRequest::AllProp { include } => {
            for name in live_names.iter().filter(|name| live.in_allprop(name)) {
                found.extend(live.value(name).map(|value| (name.clone(), value)));
            }
            found.extend(dead.iter().map(|(name, value)| (name.clone(), PropValue::Dead(value.clone()))));
            for name in include.iter().filter(|name| !live.in_allprop(name) && !dead.iter().any(|(dead, _)| dead == *name)) {
                match live.value(name) {
                    Some(value) => found.push((name.clone(), value)),
                    None => missing.push((name.clone(), PropValue::Empty)),
                }
            }
        }
        PropRequest::Prop(names) => {
            for name in names {
                match live.value(name).or_else(|| dead_value(name)) {
                    Some(value) => found.push((name.clone(), value)),
                    None => missing.push((name.clone(), PropValue::Empty)),
                }
            }
        }
    }
    let mut propstats = Vec::new();
    if !found.is_empty() {
        propstats.push(PropStat { status: 200, props: found, error: None });
    }
    if !missing.is_empty() {
        propstats.push(PropStat { status: 404, props: missing, error: None });
    }
    Ok(propstats)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Fix round 1 (6): only a failure of the text of one object leaves `getetag` out; a stopped read and a fault fail
    /// the request.
    #[test]
    fn only_an_error_of_one_object_leaves_its_text_out() {
        let status = |status| DavError::Status { status, precondition: None, code: "x" };
        assert!(no_text_of_one(&DavError::HookFailed { error_id: "id".into() }));
        assert!(no_text_of_one(&DavError::HookRefused { status: 403, reason: String::new() }));
        assert!(no_text_of_one(&status(404)) && no_text_of_one(&status(507)));
        assert!(!no_text_of_one(&status(503)) && !no_text_of_one(&status(500)));
        assert!(!no_text_of_one(&crate::auth::server_error()));
    }

    #[test]
    fn the_time_of_a_ulid() {
        assert_eq!(ulid_ms("0000000001ZZZZZZZZZZZZZZZZ"), Some(1));
        assert_eq!(ulid_ms("00000000100000000000000000"), Some(32));
        assert_eq!(ulid_ms("short"), None);
        assert_eq!(http_date(1000).as_deref(), Some("Thu, 01 Jan 1970 00:00:01 GMT"));
        assert_eq!(iso_date(1000).as_deref(), Some("1970-01-01T00:00:01Z"));
    }

    #[test]
    fn the_live_names_are_protected() {
        assert!(is_live_name(&PropName::dav("getetag")));
        assert!(is_live_name(&PropName::new(NS_CALDAV, "calendar-home-set")));
        assert!(!is_live_name(&PropName::new("urn:x", "getetag")));
        assert!(!is_live_name(&PropName::dav("unknown")));
    }
}
