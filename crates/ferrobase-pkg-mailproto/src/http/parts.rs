//! The part and raw reads of a message (spec 10.3), and the steps that the HTML read (spec 10.5) shares with them.
//!
//! Each route checks the bearer first (ruling 48; a data answer needs the scope `read`), then reads the row as the caller
//! (the read rule of `messages`) before any open of a blob: a row that the caller cannot read and a row that does not
//! exist give the same 404. A row with the verdict `virus` gives 403 `mail_part_blocked`. Each answer, also an error, has
//! a sandbox CSP and `nosniff`.
//!
//! `GET /api/mailproto/messages/{id}/parts/{part}` opens only the `body` range of the part in the raw blob, decodes the
//! transfer encoding and, for text, the charset to UTF-8, one chunk at a time. Only `text/plain` (with no `attachment`
//! disposition) is inline; each other part, HTML and SVG too, is an attachment. `GET /api/mailproto/messages/{id}/raw`
//! serves the raw blob as an attachment.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use axum::Json;
use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use ferrobase_data::Row;
use ferrobase_data::files::{BlobStream, ByteRange, FileRecord};
use ferrobase_js::ScopeNeed;
use ferrobase_packages::package_auth::BearerCaller;
use ferrobase_packages::package_data::{DataError, PackageFiles};
use http_body::Frame;
use serde_json::json;

use crate::http::decode::PartDecoder;
use crate::http::refused;
use crate::instance::MailInstance;
use crate::rows::{MESSAGES, text};
use crate::store::parse::PartEntry;

/// The CSP of a part and of a raw blob: the sandbox CSP of a file download of the core (1e-2).
pub const SANDBOX_CSP: &str = "sandbox; default-src 'none'";

/// The type of a part whose type is not a good `type/subtype`.
const OCTET_STREAM: &str = "application/octet-stream";

/// The name of a raw blob in its `Content-Disposition`.
const RAW_NAME: &str = "message.eml";

/// A JSON error answer.
pub(crate) fn error(status: StatusCode, code: &str) -> Response {
    (status, Json(json!({ "error": { "code": code } }))).into_response()
}

/// `answer` with the CSP `csp` and `nosniff` (security T10: also on an error answer).
pub(crate) fn secure(mut answer: Response, csp: &'static str) -> Response {
    let headers = answer.headers_mut();
    headers.insert(header::CONTENT_SECURITY_POLICY, HeaderValue::from_static(csp));
    headers.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    answer
}

/// The answer of no row: the same for a row that does not exist and for a row that the caller cannot read.
fn not_found() -> Response {
    error(StatusCode::NOT_FOUND, "not_found")
}

/// The answer of a read that failed.
fn read_fault(fault: &DataError, id: &str) -> Response {
    match fault {
        DataError::NotFound | DataError::Validation { .. } => not_found(),
        DataError::Busy => error(StatusCode::SERVICE_UNAVAILABLE, "server_busy"),
        other => {
            tracing::warn!(event = "mail_message_read_failed", code = other.code(), id = id, "the message row could not be read");
            error(StatusCode::INTERNAL_SERVER_ERROR, "mail_read_failed")
        }
    }
}

/// The answer of a step that refused: the route sends it as it is.
pub(crate) type Refused = Box<Response>;

/// A refusal with a JSON error.
fn refuse(status: StatusCode, code: &str) -> Refused {
    Box::new(error(status, code))
}

/// The row `id` of `messages` as `caller` reads it (the read rule of the row).
///
/// # Errors
/// The answer: 404 for no row or no access, 503 or 500 for a fault.
pub(crate) async fn read_row(inst: &Arc<MailInstance>, caller: &BearerCaller, id: &str) -> Result<Row, Refused> {
    let Some(data) = inst.cx.as_caller(caller) else {
        return Err(refuse(StatusCode::INTERNAL_SERVER_ERROR, "mail_no_data"));
    };
    let message = id.to_string();
    let read = ferrobase_spawn::spawn_blocking(move || data.get(MESSAGES, &message)).await;
    match read {
        Ok(Ok(Some(row))) => Ok(row),
        Ok(Ok(None)) => Err(Box::new(not_found())),
        Ok(Err(fault)) => Err(Box::new(read_fault(&fault, id))),
        Err(_) => {
            tracing::warn!(event = "mail_message_read_failed", code = "mail_task_failed", id = id, "the message read did not end");
            Err(refuse(StatusCode::SERVICE_UNAVAILABLE, "server_busy"))
        }
    }
}

/// The verdict check of each read (spec 10.3): a message with the verdict `virus` gives no byte of its parts.
///
/// # Errors
/// 403 `mail_part_blocked`.
pub(crate) fn not_blocked(row: &Row) -> Result<(), Refused> {
    if text(row, "verdict") == Some("virus") {
        return Err(refuse(StatusCode::FORBIDDEN, "mail_part_blocked"));
    }
    Ok(())
}

/// The bearer check (ruling 48; the answer is data, so the need is `read`), then [`read_row`].
///
/// # Errors
/// The answer of a refusal of the bearer, or of [`read_row`].
pub(crate) async fn read_message(inst: &Arc<MailInstance>, headers: &HeaderMap, id: &str) -> Result<(BearerCaller, Row), Refused> {
    let Some(auth) = inst.cx.auth() else {
        return Err(refuse(StatusCode::INTERNAL_SERVER_ERROR, "mail_no_auth"));
    };
    let caller = auth.verify_bearer(headers, ScopeNeed::Read).await.map_err(|refusal| Box::new(refused(&refusal)))?;
    let row = read_row(inst, &caller, id).await?;
    Ok((caller, row))
}

/// The `_files` row of the raw blob of `row`.
///
/// # Errors
/// The answer: 500 when the row names no file that exists, 503 for a fault.
pub(crate) async fn raw_record(files: &PackageFiles, row: &Row) -> Result<FileRecord, Refused> {
    let Some(raw) = text(row, "raw").map(str::to_string) else {
        return Err(refuse(StatusCode::INTERNAL_SERVER_ERROR, "mail_no_blob"));
    };
    let lookup = files.clone();
    match ferrobase_spawn::spawn_blocking(move || lookup.get(&raw)).await {
        Ok(Ok(Some(record))) => Ok(record),
        Ok(Ok(None)) => Err(refuse(StatusCode::INTERNAL_SERVER_ERROR, "mail_no_blob")),
        Ok(Err(_)) | Err(_) => Err(refuse(StatusCode::SERVICE_UNAVAILABLE, "server_busy")),
    }
}

/// An open blob stream. With the feature `test-support` it tells the probe of the instance when it is dropped.
pub(crate) struct OpenedBlob {
    stream: BlobStream,
    #[cfg(feature = "test-support")]
    probe: Arc<crate::http::HttpProbe>,
}

impl OpenedBlob {
    /// The next chunk, or `None` at the end.
    ///
    /// # Errors
    /// The read failed.
    pub(crate) async fn next_chunk(&mut self) -> std::io::Result<Option<Bytes>> {
        self.stream.next_chunk().await
    }
}

#[cfg(feature = "test-support")]
impl Drop for OpenedBlob {
    fn drop(&mut self) {
        self.probe.dropped();
    }
}

/// Opens the blob of `record`, or the range `range` of it, through the files service of the context.
///
/// # Errors
/// The blob cannot be opened.
pub(crate) async fn open_blob(
    inst: &MailInstance,
    files: &PackageFiles,
    record: &FileRecord,
    range: Option<ByteRange>,
) -> std::io::Result<OpenedBlob> {
    #[cfg(feature = "test-support")]
    inst.http_probe().opened(range.map(|range| [range.start, range.len]));
    #[cfg(not(feature = "test-support"))]
    let _ = inst;
    let stream = files.open(record, range).await?;
    Ok(OpenedBlob {
        stream,
        #[cfg(feature = "test-support")]
        probe: Arc::clone(inst.http_probe()),
    })
}

/// The read of the next chunk; it owns the blob, so a drop of the body drops the blob stream.
type NextChunk = Pin<Box<dyn Future<Output = (Box<OpenedBlob>, std::io::Result<Option<Bytes>>)> + Send>>;

/// Where the body is in its read of the blob.
enum Read {
    /// No read waits.
    Idle(Box<OpenedBlob>),
    /// A read of the next chunk waits.
    Waiting(NextChunk),
    /// The blob ended (or failed) and is dropped.
    Ended,
}

/// An answer body: the chunks of a blob through a decoder, one frame for each chunk that gives bytes. The body owns the
/// blob stream: when the client goes away, the server drops the body and with it the stream (security T10).
pub(crate) struct PartBody {
    read: Read,
    decoder: PartDecoder,
}

impl PartBody {
    /// The body of `blob` through `decoder`.
    pub(crate) fn new(blob: OpenedBlob, decoder: PartDecoder) -> PartBody {
        PartBody { read: Read::Idle(Box::new(blob)), decoder }
    }
}

impl http_body::Body for PartBody {
    type Data = Bytes;
    type Error = std::io::Error;

    fn poll_frame(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Result<Frame<Bytes>, std::io::Error>>> {
        let this = self.get_mut();
        loop {
            match std::mem::replace(&mut this.read, Read::Ended) {
                Read::Ended => return Poll::Ready(None),
                Read::Idle(mut blob) => {
                    this.read = Read::Waiting(Box::pin(async move {
                        let next = blob.next_chunk().await;
                        (blob, next)
                    }));
                }
                Read::Waiting(mut next) => match next.as_mut().poll(cx) {
                    Poll::Pending => {
                        this.read = Read::Waiting(next);
                        return Poll::Pending;
                    }
                    Poll::Ready((blob, Ok(Some(chunk)))) => {
                        this.read = Read::Idle(blob);
                        let out = this.decoder.push(&chunk);
                        if !out.is_empty() {
                            return Poll::Ready(Some(Ok(Frame::data(Bytes::from(out)))));
                        }
                    }
                    Poll::Ready((blob, Ok(None))) => {
                        drop(blob);
                        let out = this.decoder.finish();
                        return Poll::Ready((!out.is_empty()).then(|| Ok(Frame::data(Bytes::from(out)))));
                    }
                    Poll::Ready((_, Err(fault))) => {
                        tracing::warn!(event = "mail_blob_read_failed", code = %fault.kind(), "a blob read failed in an answer");
                        return Poll::Ready(Some(Err(fault)));
                    }
                },
            }
        }
    }
}

/// True for a byte of a restricted name of a media type (RFC 6838, section 4.2).
fn is_type_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || b"!#$&^_.+-".contains(&byte)
}

/// The media type of `part` when it is a good `type/subtype` of a restricted name, lower case; else
/// `application/octet-stream`. A type from a mail never puts another byte in a header.
fn media_type(part: &PartEntry) -> String {
    let declared = part.part_type.trim().to_ascii_lowercase();
    let good = declared.split_once('/').is_some_and(|(kind, subtype)| {
        !kind.is_empty()
            && !subtype.is_empty()
            && kind.len() <= 127
            && subtype.len() <= 127
            && (kind.bytes().chain(subtype.bytes())).all(is_type_byte)
    });
    if good { declared } else { OCTET_STREAM.to_string() }
}

/// True for a byte that `filename*` keeps (`attr-char` of RFC 8187).
fn is_attr_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || b"!#$&+-.^_`|~".contains(&byte)
}

/// `attachment`, with `filename*=UTF-8''<name>` when the part has a name: each control character of the name goes, a
/// path separator becomes `_`, and each byte that is not an `attr-char` is percent-encoded. No CR, LF or NUL reaches the
/// header (security T10).
pub(crate) fn attachment(name: Option<&str>) -> HeaderValue {
    let clean: String =
        name.unwrap_or_default().chars().filter(|c| !c.is_control()).map(|c| if matches!(c, '/' | '\\') { '_' } else { c }).collect();
    let clean = clean.trim();
    if clean.is_empty() {
        return HeaderValue::from_static("attachment");
    }
    let mut value = String::from("attachment; filename*=UTF-8''");
    for byte in clean.bytes() {
        if is_attr_byte(byte) {
            value.push(char::from(byte));
        } else {
            value.push_str(&format!("%{byte:02X}"));
        }
    }
    HeaderValue::from_str(&value).unwrap_or_else(|_| HeaderValue::from_static("attachment"))
}

/// `GET /api/mailproto/messages/{id}/parts/{part}` (spec 10.3): see the module text.
pub(crate) async fn part_route(
    State(inst): State<Arc<MailInstance>>,
    Path((id, part)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    secure(part_answer(&inst, &headers, &id, &part).await, SANDBOX_CSP)
}

async fn part_answer(inst: &Arc<MailInstance>, headers: &HeaderMap, id: &str, part_id: &str) -> Response {
    let row = match read_message(inst, headers, id).await {
        Ok((_, row)) => row,
        Err(answer) => return *answer,
    };
    if let Err(answer) = not_blocked(&row) {
        return *answer;
    }
    let parts: Vec<PartEntry> = match row.get("parts") {
        Some(ferrobase_data::Value::Json(parts)) => ferrobase_json::from_value(parts.clone()).unwrap_or_default(),
        // A row read from the database holds the stored text.
        Some(ferrobase_data::Value::StoredJson(parts)) => ferrobase_json::from_str(parts.text()).unwrap_or_default(),
        _ => Vec::new(),
    };
    let Some(part) = parts.into_iter().find(|part| part.id == part_id) else {
        return not_found();
    };
    let Some(files) = inst.cx.files() else {
        return error(StatusCode::INTERNAL_SERVER_ERROR, "mail_no_files");
    };
    let record = match raw_record(&files, &row).await {
        Ok(record) => record,
        Err(answer) => return *answer,
    };
    let range = ByteRange { start: part.body[0], len: part.body[1] };
    let blob = match open_blob(inst, &files, &record, Some(range)).await {
        Ok(blob) => blob,
        Err(fault) => {
            tracing::warn!(event = "mail_part_open_failed", code = %fault.kind(), id = id, "the part could not be opened");
            return error(StatusCode::INTERNAL_SERVER_ERROR, "mail_read_failed");
        }
    };
    let kind = media_type(&part);
    let is_text = kind.starts_with("text/");
    let charset = is_text.then_some(part.charset.as_deref());
    let body = Body::new(PartBody::new(blob, PartDecoder::new(part.encoding.as_deref(), charset)));
    let mut answer = (StatusCode::OK, body).into_response();
    let content_type = if is_text { format!("{kind}; charset=utf-8") } else { kind.clone() };
    let out = answer.headers_mut();
    out.insert(header::CONTENT_TYPE, HeaderValue::from_str(&content_type).unwrap_or_else(|_| HeaderValue::from_static(OCTET_STREAM)));
    // An allow list: only plain text is inline. HTML, SVG and each type that is not known are attachments.
    let inline = kind == "text/plain" && part.disposition.as_deref() != Some("attachment");
    if !inline {
        out.insert(header::CONTENT_DISPOSITION, attachment(part.name.as_deref()));
    }
    answer
}

/// `GET /api/mailproto/messages/{id}/raw` (spec 10.3): see the module text.
pub(crate) async fn raw_route(State(inst): State<Arc<MailInstance>>, Path(id): Path<String>, headers: HeaderMap) -> Response {
    secure(raw_answer(&inst, &headers, &id).await, SANDBOX_CSP)
}

async fn raw_answer(inst: &Arc<MailInstance>, headers: &HeaderMap, id: &str) -> Response {
    let row = match read_message(inst, headers, id).await {
        Ok((_, row)) => row,
        Err(answer) => return *answer,
    };
    if let Err(answer) = not_blocked(&row) {
        return *answer;
    }
    let Some(files) = inst.cx.files() else {
        return error(StatusCode::INTERNAL_SERVER_ERROR, "mail_no_files");
    };
    let record = match raw_record(&files, &row).await {
        Ok(record) => record,
        Err(answer) => return *answer,
    };
    let blob = match open_blob(inst, &files, &record, None).await {
        Ok(blob) => blob,
        Err(fault) => {
            tracing::warn!(event = "mail_raw_open_failed", code = %fault.kind(), id = id, "the raw blob could not be opened");
            return error(StatusCode::INTERNAL_SERVER_ERROR, "mail_read_failed");
        }
    };
    let mut answer = (StatusCode::OK, Body::new(PartBody::new(blob, PartDecoder::identity()))).into_response();
    let out = answer.headers_mut();
    out.insert(header::CONTENT_TYPE, HeaderValue::from_static("message/rfc822"));
    out.insert(header::CONTENT_LENGTH, HeaderValue::from(record.size));
    out.insert(header::CONTENT_DISPOSITION, attachment(Some(RAW_NAME)));
    answer
}
