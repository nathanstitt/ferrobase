//! `GET` and `HEAD` (spec 13.2, 16.4; plan ruling 16). A file: its bytes streamed from the files service, or one range of
//! them, with `ETag`, `Content-Length`, `Content-Type`, `Last-Modified` and `Accept-Ranges`. A calendar object: its text
//! ([`crate::object::get`]: raw, built or merged) with its `ETag`, as `text/calendar; charset=utf-8`. A card: the same,
//! as `text/vcard; charset=utf-8`, in the vCard version that `Accept` asks for (dav-4 ruling 5). A collection: a
//! short HTML list of its members for a browser (RFC 4918 section 9.4 leaves a GET of a collection to the server).
//!
//! The bytes of a file and of an object are a user's: a browser that opens them on the origin of the app must not run
//! them. Each answer has `X-Content-Type-Options: nosniff` and a `Content-Security-Policy` that runs no script (S13).

use std::fmt::Write as _;

use axum::body::Body;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::Response;
use ferrobase_data::files::{ByteRange, FileRecord};

use crate::auth::server_error;
use crate::carddav::convert::{asked_version, in_version};
use crate::error::DavError;
use crate::files::etag_of;
use crate::methods::Target;
use crate::object::ObjectEntry;
use crate::object::get::{ObjectText, book_text, calendar_text};
use crate::path::{DavPath, Href};
use crate::props::last_modified;
use crate::resolve::{Resource, blocking, members};
use crate::xml::text::esc;

/// The policy of each answer: no script, no plugin, no form, no load of another resource.
const POLICY: &str = "sandbox; default-src 'none'";

/// What a `Range` header asks for (plan ruling 16).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Wanted {
    /// No range, more than one, or one that does not parse: the whole body.
    Whole,
    /// One range inside the body.
    Part(ByteRange),
    /// One range that starts past the end.
    Past,
}

/// The digits of a range bound; `None` for an empty text or one with another character.
fn bound(text: &str) -> Option<u64> {
    (!text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit())).then(|| text.parse().ok()).flatten()
}

/// The range of `header` in a body of `size` bytes: `bytes=a-b`, `bytes=a-` or `bytes=-n` (RFC 9110 section 14.1.2).
fn wanted(header: Option<&str>, size: u64) -> Wanted {
    let Some(spec) = header.and_then(|text| text.trim().strip_prefix("bytes=")) else { return Wanted::Whole };
    if spec.contains(',') {
        return Wanted::Whole;
    }
    let Some((first, last)) = spec.trim().split_once('-') else { return Wanted::Whole };
    let (first, last) = (first.trim(), last.trim());
    let (start, end) = match (first.is_empty(), last.is_empty()) {
        (true, false) => {
            let Some(suffix) = bound(last) else { return Wanted::Whole };
            if suffix == 0 || size == 0 {
                return Wanted::Past;
            }
            (size - suffix.min(size), size - 1)
        }
        (false, true) => {
            let Some(start) = bound(first) else { return Wanted::Whole };
            (start, size.saturating_sub(1))
        }
        (false, false) => {
            let (Some(start), Some(end)) = (bound(first), bound(last)) else { return Wanted::Whole };
            if end < start {
                return Wanted::Whole;
            }
            (start, end.min(size.saturating_sub(1)))
        }
        (true, true) => return Wanted::Whole,
    };
    if start >= size {
        return Wanted::Past;
    }
    Wanted::Part(ByteRange { start, len: end - start + 1 })
}

/// A header value of `text`; a text that a header cannot carry is left out.
fn value(text: &str) -> Option<HeaderValue> {
    HeaderValue::from_str(text).ok()
}

/// The answer of a `GET` (or, with `head`, a `HEAD`) of the resource of `target`.
///
/// # Errors
/// 404 for a resource with no body; 416 for a range past the end; 503 and 500 for the reads.
pub async fn get(target: &Target<'_>, headers: &HeaderMap, head: bool) -> Result<Response, DavError> {
    match target.resource {
        Resource::File(entry, row, record) => {
            let modified = last_modified(entry, row, record.as_deref());
            file(target, record.as_deref(), modified, headers, head).await
        }
        Resource::CalObject(calendar, row) => {
            let text = calendar_text(target, calendar, row).await?;
            Ok(object(ObjectEntry::of_calendar(&calendar.entry).codec.content_type(), text, head))
        }
        Resource::Card(book, row) => {
            let mut text = book_text(target, book, row).await?;
            // Ruling 5 and O1: a client can ask for another version; the ETag stays the ETag of the text of GET in the
            // stored version, so a later If-Match compares against the stored text.
            if let Some(version) = asked_version(headers, None) {
                let bytes = std::mem::take(&mut text.bytes);
                text.bytes = blocking(move || Ok(in_version(bytes, version))).await?;
            }
            Ok(object(ObjectEntry::of_book(&book.entry).codec.content_type(), text, head))
        }
        resource if resource.is_collection() => listing(target, head).await,
        _ => Err(crate::resolve::not_found()),
    }
}

/// The answer of a file: its bytes, or one range of them.
async fn file(
    target: &Target<'_>,
    record: Option<&FileRecord>,
    modified: Option<String>,
    headers: &HeaderMap,
    head: bool,
) -> Result<Response, DavError> {
    let mut response = Response::new(Body::empty());
    let out = response.headers_mut();
    out.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    out.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    out.insert(header::CONTENT_SECURITY_POLICY, HeaderValue::from_static(POLICY));
    if let Some(modified) = modified.as_deref().and_then(value) {
        out.insert(header::LAST_MODIFIED, modified);
    }
    // A row with no file (an empty row of a lock) has an empty body.
    let Some(record) = record else {
        out.insert(header::CONTENT_LENGTH, HeaderValue::from(0));
        return Ok(response);
    };
    if let Some(etag) = value(&etag_of(record)) {
        out.insert(header::ETAG, etag);
    }
    out.insert(header::CONTENT_TYPE, value(&record.file_type).unwrap_or_else(|| HeaderValue::from_static("application/octet-stream")));
    let size = record.size;
    let range = match wanted(headers.get(header::RANGE).and_then(|range| range.to_str().ok()), size) {
        Wanted::Whole => None,
        Wanted::Part(range) => Some(range),
        Wanted::Past => {
            let mut refused = crate::files::refusal(416, "range_not_satisfiable").into_response();
            if let Some(range) = value(&format!("bytes */{size}")) {
                refused.headers_mut().insert(header::CONTENT_RANGE, range);
            }
            return Ok(refused);
        }
    };
    let length = range.map_or(size, |range| range.len);
    out.insert(header::CONTENT_LENGTH, HeaderValue::from(length));
    if let Some(range) = range {
        *response.status_mut() = StatusCode::PARTIAL_CONTENT;
        let text = format!("bytes {}-{}/{size}", range.start, range.start + range.len - 1);
        if let Some(text) = value(&text) {
            response.headers_mut().insert(header::CONTENT_RANGE, text);
        }
    }
    if head {
        return Ok(response);
    }
    let Some(files) = target.state.cx.files() else {
        tracing::error!(event = "dav_no_data", "the binary gave the package no files service");
        return Err(server_error());
    };
    let stream = files.open(record, range).await.map_err(|_| {
        tracing::error!(event = "dav_blob_unreadable", "the blob of a file cannot be opened");
        server_error()
    })?;
    // The stream ends at the first error: the client sees a cut body, as with a broken connection.
    let chunks = futures_util::stream::unfold(Some(stream), |stream| async move {
        let mut stream = stream?;
        match stream.next_chunk().await {
            Ok(Some(chunk)) => Some((Ok(chunk), Some(stream))),
            Ok(None) => None,
            Err(error) => Some((Err(error), None)),
        }
    });
    *response.body_mut() = Body::from_stream(chunks);
    Ok(response)
}

/// The answer of a calendar object or a contact (spec 16.2, 16.4; S13): its text with `ETag`, the type `content_type` in
/// UTF-8, `Content-Length`, and the `nosniff` and CSP headers of a file. HEAD has no body.
fn object(content_type: &str, text: ObjectText, head: bool) -> Response {
    let mut response = Response::new(Body::empty());
    let out = response.headers_mut();
    out.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    out.insert(header::CONTENT_SECURITY_POLICY, HeaderValue::from_static(POLICY));
    if let Some(kind) = value(&format!("{content_type}; charset=utf-8")) {
        out.insert(header::CONTENT_TYPE, kind);
    }
    if let Some(etag) = value(&text.etag) {
        out.insert(header::ETAG, etag);
    }
    out.insert(header::CONTENT_LENGTH, HeaderValue::from(text.bytes.len()));
    if !head {
        *response.body_mut() = Body::from(text.bytes);
    }
    response
}

/// The HTML list of the members of a collection, each a link with the name that a client sees.
async fn listing(target: &Target<'_>, head: bool) -> Result<Response, DavError> {
    let Target { state, user, mapping, root, path, resource } = *target;
    let rows = members(state, user, mapping, path, resource).await?;
    let mut page = String::from("<!DOCTYPE html><html><head><meta charset=\"utf-8\"><title>");
    let _ = write!(page, "{}</title></head><body><ul>", esc(&Href::collection(root, path)));
    for (member, resource) in &rows {
        let href = if resource.is_collection() { Href::collection(root, member) } else { Href::of(root, member) };
        let name = match member {
            DavPath::Files { names, entry, .. } => names.last().unwrap_or(entry).clone(),
            _ => href.clone(),
        };
        let _ = write!(page, "<li><a href=\"{}\">{}</a></li>", esc(&href), esc(&name));
    }
    page.push_str("</ul></body></html>");
    let mut response = Response::new(Body::empty());
    let out = response.headers_mut();
    out.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/html; charset=utf-8"));
    out.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    out.insert(header::CONTENT_SECURITY_POLICY, HeaderValue::from_static(POLICY));
    out.insert(header::CONTENT_LENGTH, HeaderValue::from(page.len()));
    if !head {
        *response.body_mut() = Body::from(page);
    }
    Ok(response)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn part(start: u64, len: u64) -> Wanted {
        Wanted::Part(ByteRange { start, len })
    }

    /// Plan ruling 16: one range is a part; more than one, or one that does not parse, is the whole body; past the end is
    /// `Past`.
    #[test]
    fn a_range_header_gives_one_part_or_the_whole() {
        assert_eq!(wanted(None, 5), Wanted::Whole);
        assert_eq!(wanted(Some("bytes=0-1"), 5), part(0, 2));
        assert_eq!(wanted(Some("bytes=-2"), 5), part(3, 2));
        assert_eq!(wanted(Some("bytes=-9"), 5), part(0, 5));
        assert_eq!(wanted(Some("bytes=2-"), 5), part(2, 3));
        assert_eq!(wanted(Some("bytes=3-9"), 5), part(3, 2));
        assert_eq!(wanted(Some("bytes=4-4"), 5), part(4, 1));
        for header in ["bytes=0-1,3-4", "bytes=x", "lines=0-1", "bytes=-", "bytes=+1-2", "bytes=3-1", "bytes=1"] {
            assert_eq!(wanted(Some(header), 5), Wanted::Whole, "{header}");
        }
        for header in ["bytes=5-", "bytes=9-10", "bytes=-0"] {
            assert_eq!(wanted(Some(header), 5), Wanted::Past, "{header}");
        }
        assert_eq!(wanted(Some("bytes=0-1"), 0), Wanted::Past, "an empty body has no range");
    }
}
