//! `OPTIONS` (spec 13.2): the classes of the server in `DAV`, and the methods of the resource in `Allow`.

use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};

use crate::resolve::Resource;

/// The compliance classes (spec 13.2).
pub const DAV_CLASSES: &str = "1, 2, 3, calendar-access, addressbook, calendar-auto-schedule, extended-mkcol";

/// The methods of a file.
const FILE: &str = "OPTIONS, GET, HEAD, PUT, DELETE, PROPFIND, PROPPATCH, COPY, MOVE, LOCK, UNLOCK";

/// The methods of a folder and of the root folder of an entry.
const FOLDER: &str = "OPTIONS, GET, HEAD, PUT, DELETE, PROPFIND, PROPPATCH, COPY, MOVE, LOCK, UNLOCK, MKCOL, REPORT";

/// The methods of a resource with no row: the context root, the principal and a home.
const READ_ONLY: &str = "OPTIONS, PROPFIND, REPORT";

/// The methods of a calendar.
const CALENDAR: &str = "OPTIONS, PROPFIND, PROPPATCH, DELETE, REPORT, LOCK, UNLOCK";

/// The methods of a calendar object.
const CAL_OBJECT: &str = "OPTIONS, GET, HEAD, PUT, DELETE, COPY, MOVE, PROPFIND, LOCK, UNLOCK";

/// The methods of an address book (R-C10: LOCK and UNLOCK as on a calendar).
const BOOK: &str = "OPTIONS, PROPFIND, PROPPATCH, DELETE, REPORT, LOCK, UNLOCK";

/// The methods of a card.
const CARD: &str = "OPTIONS, GET, HEAD, PUT, DELETE, COPY, MOVE, PROPFIND, LOCK, UNLOCK";

/// The `Allow` value of `resource`.
#[must_use]
pub fn allow_of(resource: &Resource) -> &'static str {
    match resource {
        Resource::File(..) => FILE,
        Resource::Folder(..) | Resource::FileEntryRoot(_) => FOLDER,
        Resource::Calendar(_) => CALENDAR,
        Resource::CalObject(..) => CAL_OBJECT,
        Resource::Book(_) => BOOK,
        Resource::Card(..) => CARD,
        _ => READ_ONLY,
    }
}

/// The answer of `OPTIONS` on `resource`: 200 with `DAV` and `Allow`, and no body.
#[must_use]
pub fn options(resource: &Resource) -> Response {
    let headers = [
        (header::HeaderName::from_static("dav"), HeaderValue::from_static(DAV_CLASSES)),
        (header::ALLOW, HeaderValue::from_static(allow_of(resource))),
    ];
    (StatusCode::OK, headers).into_response()
}
