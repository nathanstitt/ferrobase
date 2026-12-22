//! The sanitized HTML of a message (spec 10.5, ruling 18) and the text of an HTML body (ruling 20).
//!
//! `GET /api/mailproto/messages/{id}/html`: the bearer, then the row as the caller reads it, then the verdict. A row with
//! `html_version == SANITIZER_VERSION` serves its cache file. Else the HTML body is sanitized, put in a file, and the row
//! gets the file with `system()`; one build at a time for each message (security T10: two first reads leave one attached
//! cache file). Each answer, also an error, has the CSP [`HTML_CSP`] and `nosniff`.

use std::borrow::Cow;
use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;

use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use ferrobase_data::files::{FileRecord, PutError};
use ferrobase_data::{Row, Value};
use ferrobase_packages::package_auth::BearerCaller;
use ferrobase_packages::package_data::{DataError, PackageFiles};
use tokio::sync::mpsc;

use crate::http::decode::{TextDecoder, TransferDecoder};
use crate::http::parts::{PartBody, error, not_blocked, open_blob, raw_record, read_message, read_row, secure};
use crate::instance::MailInstance;
use crate::rows::{MESSAGES, int, text};
use crate::store::parse::{ParseLimits, PartEntry, parse_message};

/// The version of the sanitizer policy. A cache file of another version is made again at its next read (spec 10.5).
pub const SANITIZER_VERSION: i64 = 1;

/// The CSP of an HTML answer (spec 10.5): no script, no load from another origin; images from this server and `data:`.
pub const HTML_CSP: &str = "sandbox; default-src 'none'; img-src 'self' data:; style-src 'unsafe-inline'";

/// The tags that the policy adds to the default set of `ammonia` (ruling 18).
const EXTRA_TAGS: [&str; 14] =
    ["table", "thead", "tbody", "tfoot", "tr", "td", "th", "colgroup", "col", "center", "font", "span", "div", "img"];

/// The table tags, which get [`TABLE_ATTRIBUTES`].
const TABLE_TAGS: [&str; 9] = ["table", "thead", "tbody", "tfoot", "tr", "td", "th", "colgroup", "col"];

/// The attributes of the table tags (ruling 18).
const TABLE_ATTRIBUTES: [&str; 11] =
    ["align", "valign", "width", "height", "bgcolor", "color", "border", "cellpadding", "cellspacing", "colspan", "rowspan"];

/// The URL schemes that the policy keeps (ruling 18). `data:` stays only on `img src` (the attribute filter).
const URL_SCHEMES: [&str; 5] = ["http", "https", "mailto", "cid", "data"];

/// The `rel` of each kept link.
const LINK_REL: &str = "noopener noreferrer";

/// The start of the path of a part of a message.
const PARTS_PATH: &str = "/api/mailproto/messages/";

/// The name of the `_files` row of a cache file.
const CACHE_NAME: &str = "message.html";

/// The type of a cache file.
const CACHE_TYPE: &str = "text/html";

/// The type of an HTML answer.
const HTML_TYPE: &str = "text/html; charset=utf-8";

/// True for an attribute whose value is a URL: the list of `ammonia` 4.2.6 (`is_url_attr`).
fn is_url_attribute(element: &str, attribute: &str) -> bool {
    matches!(attribute, "href" | "xlink:href" | "src" | "srcset")
        || matches!(
            (element, attribute),
            ("form", "action")
                | ("object", "data")
                | ("button" | "input", "formaction")
                | ("a", "ping")
                | ("video", "poster")
                | ("blockquote" | "q" | "ins" | "del", "cite")
        )
}

/// The scheme of a URL, lower case, as a browser reads it: the C0 controls and spaces at the ends do not count, nor a tab
/// or a line end inside. `None` for a URL with no scheme (a relative URL).
fn scheme_of(url: &str) -> Option<String> {
    let url: String = url.trim_matches(|c: char| c <= ' ').chars().filter(|c| !matches!(c, '\t' | '\n' | '\r')).collect();
    let (scheme, _) = url.split_once(':')?;
    let mut chars = scheme.chars();
    let first = chars.next()?;
    (first.is_ascii_alphabetic() && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.')))
        .then(|| scheme.to_ascii_lowercase())
}

/// The `Content-ID` that a `cid:` URL names (RFC 2392): the text after the scheme, with its `%XX` escapes decoded.
fn cid_of(url: &str) -> String {
    let rest = url.trim().get(4..).unwrap_or_default().trim_start_matches('<').trim_end_matches('>');
    let bytes = rest.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while let Some(byte) = bytes.get(at) {
        let hex = bytes.get(at.saturating_add(1)..at.saturating_add(3)).and_then(|pair| std::str::from_utf8(pair).ok());
        match (byte, hex.and_then(|pair| u8::from_str_radix(pair, 16).ok())) {
            (b'%', Some(value)) => {
                out.push(value);
                at = at.saturating_add(3);
            }
            _ => {
                out.push(*byte);
                at = at.saturating_add(1);
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The words of a `style` value that can load a URL or run code (`url(`, `image-set(`, `expression(`, `@import`, `src(`),
/// and the CSS escape `\`, which can hide them.
const STYLE_BANNED: [&str; 6] = ["url", "image", "expression", "@", "\\", "src"];

/// True when a `style` value, case folded, holds no word of [`STYLE_BANNED`]. The CSS is not parsed: a value that holds
/// one of them goes whole, because a client can render the HTML without the CSP of the answer (fix round 1).
fn style_is_plain(value: &str) -> bool {
    let folded = value.to_lowercase();
    !STYLE_BANNED.iter().any(|banned| folded.contains(banned))
}

/// A new random marker for one call of [`sanitize`]; `None` when the system gives no random bytes (each remote image is
/// then removed).
fn new_marker() -> Option<String> {
    let mut random = [0_u8; 16];
    getrandom::fill(&mut random).ok()?;
    let hex: String = random.iter().map(|byte| format!("{byte:02x}")).collect();
    Some(format!("mailproto-{hex}-"))
}

/// What the attribute filter of one call knows.
struct FilterContext {
    /// The part id of each `Content-ID` of the message (the first part with the id).
    cids: BTreeMap<String, String>,
    /// The path of the parts of the message, with its last `/`.
    parts_path: String,
    /// The marker of the call.
    marker: Option<String>,
}

impl FilterContext {
    /// The attribute filter of ruling 18. `ammonia` has already removed each URL whose scheme is not in [`URL_SCHEMES`].
    fn filter<'u>(&self, element: &str, attribute: &str, value: &'u str) -> Option<Cow<'u, str>> {
        if attribute == "style" {
            return style_is_plain(value).then_some(Cow::Borrowed(value));
        }
        if !is_url_attribute(element, attribute) {
            return Some(Cow::Borrowed(value));
        }
        let image = element == "img" && attribute == "src";
        match scheme_of(value).as_deref() {
            // A relative URL of the mail would load from this server (CSP `img-src 'self'`): it goes. The only relative
            // URLs of the output are the part links of this filter.
            None => None,
            // A part of this message only: a `cid` of another message, or one that no part has, goes.
            Some("cid") => self.cids.get(&cid_of(value)).map(|part| Cow::Owned(format!("{}{part}", self.parts_path))),
            // `ammonia` has one scheme list for all tags: `data:` stays only for an image.
            Some("data") => image.then_some(Cow::Borrowed(value)),
            // A remote image is not loaded (B9): the marker step makes `src` a `data-src`.
            Some("http" | "https") if image => self.marker.as_ref().map(|marker| Cow::Owned(format!("{marker}{value}"))),
            Some(_) => Some(Cow::Borrowed(value)),
        }
    }
}

/// The builder of the policy of ruling 18 for one call.
fn policy(context: FilterContext) -> ammonia::Builder<'static> {
    let mut builder = ammonia::Builder::default();
    builder.add_tags(EXTRA_TAGS).add_generic_attributes(["style"]);
    for tag in TABLE_TAGS {
        builder.add_tag_attributes(tag, TABLE_ATTRIBUTES);
    }
    builder
        .url_schemes(URL_SCHEMES.into_iter().collect::<HashSet<_>>())
        .link_rel(Some(LINK_REL))
        .url_relative(ammonia::UrlRelative::PassThrough)
        .attribute_filter(move |element, attribute, value| context.filter(element, attribute, value));
    builder
}

/// The sanitized HTML of `html`, a body of the message `message` with the part list `parts` (ruling 18): the tags and the
/// attributes of the policy stay, a `cid:` URL becomes the path of the part of this message, and the URL of a remote
/// image moves from `src` to `data-src`. At most `maxIndexedTextBytes * 4` bytes of HTML come in (the caller cuts the
/// rest); the call is CPU work, so the caller runs it on `spawn_blocking`.
#[must_use]
pub fn sanitize(html: &str, message: &str, parts: &[PartEntry]) -> String {
    let mut cids = BTreeMap::new();
    for part in parts {
        if let Some(cid) = &part.cid {
            cids.entry(cid.clone()).or_insert_with(|| part.id.clone());
        }
    }
    let marker = new_marker();
    let context = FilterContext { cids, parts_path: format!("{PARTS_PATH}{message}/parts/"), marker: marker.clone() };
    let cleaned = policy(context).clean(html).to_string();
    let Some(marker) = marker else {
        return cleaned;
    };
    // The marker is new for each call, so no text of the mail holds it: only a `src` value that the filter wrote starts
    // with it. The serializer writes each attribute as ` name="value"`.
    let renamed = cleaned.replace(&format!(" src=\"{marker}"), " data-src=\"");
    if renamed.contains(&marker) {
        // Fail closed: a marked value that the step did not rename would load nothing, but must not stay. Remove each
        // remote image.
        tracing::warn!(event = "mail_html_marker_left", code = "marker_left", "a remote image was not renamed");
        let context = FilterContext { cids: BTreeMap::new(), parts_path: format!("{PARTS_PATH}{message}/parts/"), marker: None };
        return policy(context).clean(html).to_string();
    }
    renamed
}

/// The text of an HTML body (ruling 20): the HTML parser of the sanitizer reads it, the content of `script` and `style`
/// and each comment go, each tag is a space between the texts of the nodes, the character references are decoded, and
/// the white space is folded. A control character becomes a space.
#[must_use]
pub fn html_text(html: &str) -> String {
    let mut builder = ammonia::Builder::default();
    builder
        .add_tags(EXTRA_TAGS)
        .generic_attributes(HashSet::new())
        .tag_attributes(std::collections::HashMap::new())
        .link_rel(None)
        .clean_content_tags(["script", "style"].into_iter().collect::<HashSet<_>>())
        .strip_comments(true);
    let cleaned = builder.clean(html).to_string();
    // The serializer escapes each `<` of a text, and a kept tag has no attribute: each `<` starts a tag that ends at the
    // next `>`. A text holds only the references `&amp;`, `&lt;`, `&gt;` and `&nbsp;`.
    let mut out = String::with_capacity(cleaned.len());
    let mut rest = cleaned.as_str();
    while let Some(at) = rest.find(['<', '&']) {
        out.push_str(rest.get(..at).unwrap_or_default());
        let from = rest.get(at..).unwrap_or_default();
        rest = if from.starts_with('<') {
            out.push(' ');
            from.find('>').and_then(|end| from.get(end.saturating_add(1)..)).unwrap_or_default()
        } else {
            let (c, after) = reference(from);
            out.push(c);
            after
        };
    }
    out.push_str(rest);
    out.split(|c: char| c.is_whitespace() || c.is_control()).filter(|word| !word.is_empty()).collect::<Vec<_>>().join(" ")
}

/// The character of the reference that starts `from` (at its `&`), and the text after it.
fn reference(from: &str) -> (char, &str) {
    const NAMED: [(&str, char); 5] = [("&amp;", '&'), ("&lt;", '<'), ("&gt;", '>'), ("&nbsp;", ' '), ("&quot;", '"')];
    for (name, c) in NAMED {
        if let Some(after) = from.strip_prefix(name) {
            return (c, after);
        }
    }
    ('&', from.get(1..).unwrap_or_default())
}

/// The decoded text of the part `entry` of `raw`, cut at `cap` bytes at a character boundary; `None` when its range is
/// not inside `raw`.
fn part_text(raw: &[u8], entry: &PartEntry, cap: usize) -> Option<String> {
    let start = usize::try_from(entry.body[0]).ok()?;
    let end = start.checked_add(usize::try_from(entry.body[1]).ok()?)?;
    let encoded = raw.get(start..end)?;
    let mut bytes = Vec::new();
    let mut transfer = TransferDecoder::new(entry.encoding.as_deref());
    transfer.push(encoded, &mut bytes);
    transfer.finish(&mut bytes);
    bytes.truncate(cap);
    let mut text = String::new();
    let mut charset = TextDecoder::new(entry.charset.as_deref());
    charset.push(&bytes, &mut text);
    charset.finish(&mut text);
    let mut end = cap.min(text.len());
    while !text.is_char_boundary(end) {
        end = end.saturating_sub(1);
    }
    text.truncate(end);
    Some(text)
}

/// The sanitized HTML of the message `message` from its raw bytes: the HTML body of ruling 19, cut at `cap` bytes before
/// the sanitizer. `None` when the message has no HTML body.
fn build_html(raw: &[u8], message: &str, limits: &ParseLimits, cap: usize) -> Option<String> {
    let parsed = parse_message(raw, limits);
    let html_id = parsed.html_part.as_deref()?;
    let entry = parsed.parts.iter().find(|part| part.id == html_id)?;
    let html = part_text(raw, entry, cap)?;
    Some(sanitize(&html, message, &parsed.parts))
}

/// Stores `html` as a new unattached cache file.
async fn put_html(files: &PackageFiles, html: Bytes) -> Result<FileRecord, PutError> {
    let (sender, chunks) = mpsc::channel(1);
    let send = async move {
        // The files service closes the channel when it refuses the body: its answer is the error.
        let _refused = sender.send(Ok(html)).await;
    };
    let (stored, ()) = tokio::join!(files.put(None, CACHE_NAME, Some(CACHE_TYPE), chunks, None), send);
    stored
}

/// `GET /api/mailproto/messages/{id}/html` (spec 10.5): see the module text.
pub(crate) async fn html_route(State(inst): State<Arc<MailInstance>>, Path(id): Path<String>, headers: HeaderMap) -> Response {
    secure(html_answer(&inst, &headers, &id).await, HTML_CSP)
}

async fn html_answer(inst: &Arc<MailInstance>, headers: &HeaderMap, id: &str) -> Response {
    let (caller, row) = match read_message(inst, headers, id).await {
        Ok(read) => read,
        Err(answer) => return *answer,
    };
    if let Err(answer) = not_blocked(&row) {
        return *answer;
    }
    if let Some(answer) = cached(inst, &row).await {
        return answer;
    }
    inst.http_step(crate::http::HtmlStep::Miss);
    // The handle is made before the lock and dropped after it, also when this future is dropped in the wait or the
    // build: its drop removes the entry of the map.
    let gate = inst.html_gate(id);
    let _held = gate.gate.lock().await;
    build_once(inst, &caller, id).await
}

/// The build of the cache under the gate of the message: another read can have made the cache while this one waited, so
/// the row is read again, as the caller.
async fn build_once(inst: &Arc<MailInstance>, caller: &BearerCaller, id: &str) -> Response {
    let row = match read_row(inst, caller, id).await {
        Ok(row) => row,
        Err(answer) => return *answer,
    };
    if let Err(answer) = not_blocked(&row) {
        return *answer;
    }
    if let Some(answer) = cached(inst, &row).await {
        return answer;
    }
    build(inst, &row, id).await
}

/// The answer of the cache file of `row`; `None` when the row has no cache of [`SANITIZER_VERSION`] (or its file is gone).
async fn cached(inst: &Arc<MailInstance>, row: &Row) -> Option<Response> {
    if int(row, "html_version") != Some(SANITIZER_VERSION) {
        return None;
    }
    let file = text(row, "html").filter(|file| !file.is_empty())?.to_string();
    let files = inst.cx.files()?;
    let lookup = files.clone();
    let record = ferrobase_spawn::spawn_blocking(move || lookup.get(&file)).await.ok()?.ok()??;
    let blob = match open_blob(inst, &files, &record, None).await {
        Ok(blob) => blob,
        Err(fault) => {
            tracing::warn!(event = "mail_html_open_failed", code = %fault.kind(), "the cache file could not be opened");
            return Some(error(StatusCode::INTERNAL_SERVER_ERROR, "mail_read_failed"));
        }
    };
    let body = Body::new(PartBody::new(blob, crate::http::decode::PartDecoder::identity()));
    let mut answer = (StatusCode::OK, body).into_response();
    answer.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static(HTML_TYPE));
    answer.headers_mut().insert(header::CONTENT_LENGTH, HeaderValue::from(record.size));
    Some(answer)
}

/// Makes the cache of `row` and serves it.
async fn build(inst: &Arc<MailInstance>, row: &Row, id: &str) -> Response {
    let Some(files) = inst.cx.files() else {
        return error(StatusCode::INTERNAL_SERVER_ERROR, "mail_no_files");
    };
    let raw = match raw_record(&files, row).await {
        Ok(raw) => raw,
        Err(answer) => return *answer,
    };
    let settings = &inst.settings;
    // A larger message was never parsed at receipt (spec 10.4): it has no HTML body.
    if raw.size > settings.max_message_bytes {
        return error(StatusCode::NOT_FOUND, "mail_no_html");
    }
    let bytes = match read_whole(inst, &files, &raw).await {
        Ok(bytes) => bytes,
        Err(fault) => {
            tracing::warn!(event = "mail_html_read_failed", code = %fault.kind(), id = id, "the raw blob could not be read");
            return error(StatusCode::INTERNAL_SERVER_ERROR, "mail_read_failed");
        }
    };
    let limits = ParseLimits {
        max_parts: usize::try_from(settings.max_indexed_parts).unwrap_or(usize::MAX),
        max_text_bytes: usize::try_from(settings.max_indexed_text_bytes).unwrap_or(usize::MAX),
        max_message_bytes: settings.max_message_bytes,
    };
    let cap = usize::try_from(settings.max_indexed_text_bytes.saturating_mul(4)).unwrap_or(usize::MAX);
    let message = id.to_string();
    let step = inst.build_step();
    let built = ferrobase_spawn::spawn_blocking(move || {
        step();
        build_html(&bytes, &message, &limits, cap)
    })
    .await;
    let html = match built {
        Ok(Some(html)) => Bytes::from(html),
        Ok(None) => return error(StatusCode::NOT_FOUND, "mail_no_html"),
        Err(_) => return error(StatusCode::SERVICE_UNAVAILABLE, "server_busy"),
    };
    attach_cache(inst, &files, row, id, html.clone()).await;
    let mut answer = (StatusCode::OK, Body::from(html)).into_response();
    answer.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static(HTML_TYPE));
    answer
}

/// Puts `html` in a file and names it in the row `id`. A failure is logged: the answer is served all the same, and the
/// next read makes the cache again. A file that no row names is removed by the files trim.
async fn attach_cache(inst: &Arc<MailInstance>, files: &PackageFiles, row: &Row, id: &str, html: Bytes) {
    let file = match put_html(files, html).await {
        Ok(file) => file,
        Err(fault) => {
            tracing::warn!(event = "mail_html_cache_failed", code = put_code(&fault), id = id, "the cache file could not be put");
            return;
        }
    };
    // A system() handle: the update writes the derived fields `html` and `html_version` (spec 10.5, 15.1), and a user may
    // not write them. The caller read this row with its own rule in `build_once` just before (an unreadable row is a 404
    // there), and the bytes come from the row's own raw blob. `_version` makes the update fail when the row changed
    // after that read.
    let Some(system) = inst.cx.system() else {
        return;
    };
    let version = int(row, "_version");
    let set: Row =
        [("html".to_string(), Value::Text(file.id)), ("html_version".to_string(), Value::Int(SANITIZER_VERSION))].into_iter().collect();
    let message = id.to_string();
    let written = ferrobase_spawn::spawn_blocking(move || system.update(MESSAGES, &message, set, version)).await;
    match written {
        Ok(Ok(_)) => {}
        Ok(Err(DataError::Stale)) => {
            tracing::debug!(event = "mail_html_cache_stale", code = "stale", id = id, "the row changed; the next read makes the cache");
        }
        Ok(Err(fault)) => {
            tracing::warn!(event = "mail_html_cache_failed", code = fault.code(), id = id, "the cache could not be attached");
        }
        Err(_) => {
            tracing::warn!(event = "mail_html_cache_failed", code = "stopped", id = id, "the cache could not be attached");
        }
    }
}

/// The code of a refusal of the files service, for a log line.
fn put_code(fault: &PutError) -> &'static str {
    match fault {
        PutError::TooLarge { .. } => "too_large",
        _ => "put_failed",
    }
}

/// The bytes of the blob `record`, at most its size.
async fn read_whole(inst: &Arc<MailInstance>, files: &PackageFiles, record: &FileRecord) -> std::io::Result<Vec<u8>> {
    let mut blob = open_blob(inst, files, record, None).await?;
    let mut bytes = Vec::with_capacity(usize::try_from(record.size).unwrap_or(0));
    while let Some(chunk) = blob.next_chunk().await? {
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}
