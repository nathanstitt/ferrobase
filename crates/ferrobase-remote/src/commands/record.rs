//! `record list` and `record get` (spec 2c): the record reads of the v1 data API. The server reads as the user of the
//! credential, with the rules of the sync socket. `record list` gives one page and its `nextCursor`; `--all` reads each
//! page and writes a stream. Pages are not one snapshot: a row whose order value changes between two pages can come two
//! times or not at all.
//!
//! `record create`, `update`, `delete` and `batch` (Task 14) send `POST records/write`. A real write has an idempotency
//! key (`--idempotency-key`, or a new one), so the client sends it again after a cut; a dry run has no key and is a
//! read. The records of the answer are read after the commit; with a token that has no scope `read`, the answer has no
//! records, and the document has no `record` or `records` key.

use std::io::Read as _;

use reqwest::{
    Method,
    header::{HeaderMap, HeaderValue},
};
use serde_json::{Map, Value, json};

use super::{Done, Form, Run, blocking, signed_in};
use crate::{
    body::BodySource,
    cli::{ListArgs, WriteArgs},
    error::RemoteError,
    exit::Exit,
    http::{Client, MAX_TEXT_BODY, Origin, RequestKind},
    ids,
    io::Io,
    output::Ndjson,
    wire::{self, QueryAnswer, QueryRequest, V1, WriteAnswer, WriteRequest},
};

/// The note on stderr when a write answer has no records.
pub const NO_READ_NOTE: &str = "the token has no read scope: the answer has no records";

/// Runs `record list` without `--all`: one page, as `{records, nextCursor}`.
///
/// # Errors
///
/// `usage` for a `--where` that is not JSON or an `--order` with no field; the errors of the choice of the context and
/// of the request.
pub async fn list(run: &mut Run<'_>, args: ListArgs) -> Result<Done, RemoteError> {
    let request = query_request(args)?;
    let client = signed_in_client(run).await?;
    let answer = page(&client, &request).await?;
    let mut doc = Map::new();
    doc.insert("records".to_owned(), Value::Array(answer.records));
    doc.insert("nextCursor".to_owned(), answer.next_cursor.map_or(Value::Null, Value::String));
    Ok((doc, Form::Json))
}

/// Runs `record list --all`: each page, one line `{"record": …}` for each record, then `{"end": {"format": 1, "count":
/// n}}`. A failure, also in the middle, writes the line `{"error": …}` and gives its exit code (8 for a cut).
pub async fn list_all(run: &mut Run<'_>, args: ListArgs, io: &mut Io) -> Exit {
    let out = Ndjson::new(io);
    let prepared = match query_request(args) {
        Ok(request) => signed_in_client(run).await.map(|client| (client, request)),
        Err(error) => Err(error),
    };
    match prepared {
        Ok((client, request)) => stream_pages(&client, request, out).await,
        Err(error) => failed(out, &error),
    }
}

/// Reads each page of `request` with `client` and writes the stream on `out`, from the cursor of `request` on.
pub async fn stream_pages(client: &Client, mut request: QueryRequest, mut out: Ndjson<'_>) -> Exit {
    let mut count: u64 = 0;
    loop {
        let answer = match page(client, &request).await {
            Ok(answer) => answer,
            Err(error) => return failed(out, &error),
        };
        for record in &answer.records {
            if out.record(record).is_err() {
                return Exit::Failure;
            }
            count += 1;
        }
        match answer.next_cursor {
            Some(cursor) => request.cursor = Some(cursor),
            None => break,
        }
    }
    if out.end(json!({"count": count})).is_ok() { Exit::Success } else { Exit::Failure }
}

/// Writes the last line `{"error": …}` and gives the exit code of `error`.
fn failed(out: Ndjson<'_>, error: &RemoteError) -> Exit {
    if out.error(error).is_ok() { error.exit } else { Exit::Failure }
}

/// Runs `record get`: the record, as `{record}`.
///
/// # Errors
///
/// `usage` for an address that is not `<package>/<collection>` or `<collection>`; the errors of the choice of the
/// context and of the request (`not_found`, exit 6, for a record that the user cannot read).
pub async fn get(run: &mut Run<'_>, address: &str, id: &str) -> Result<Done, RemoteError> {
    let path = record_path(address, id)?;
    let client = signed_in_client(run).await?;
    let answer = client.json(Method::GET, &path, None, RequestKind::Read, HeaderMap::new()).await?;
    let record = answer
        .body
        .get("record")
        .cloned()
        .ok_or_else(|| RemoteError::new("invalid_answer", "the answer of GET records is not of the expected form", Exit::Failure))?;
    let mut doc = Map::new();
    doc.insert("record".to_owned(), record);
    Ok((doc, Form::Json))
}

/// The client of the chosen context.
pub(crate) async fn signed_in_client(run: &Run<'_>) -> Result<Client, RemoteError> {
    let resolved = signed_in(run).await?;
    let origin = Origin::parse(&resolved.origin)?;
    run.client(origin, Some(resolved.credential))
}

/// One page of `request`. A query is a read: the client sends it again after a cut.
async fn page(client: &Client, request: &QueryRequest) -> Result<QueryAnswer, RemoteError> {
    let body = serde_json::to_value(request).map_err(|_| RemoteError::usage("the query cannot be written as JSON"))?;
    let path = format!("{V1}/records/query");
    let answer = client.json(Method::POST, &path, Some(body), RequestKind::Read, HeaderMap::new()).await?;
    wire::parse(answer.body, "POST records/query")
}

/// The body of `records/query` from the arguments of `record list`.
///
/// # Errors
///
/// `usage` for a `--where` that is not JSON, and for an `--order` with no field.
pub fn query_request(args: ListArgs) -> Result<QueryRequest, RemoteError> {
    let filter = match &args.filter {
        Some(text) => Some(ferrobase_json::from_str::<Value>(text).map_err(|_| RemoteError::usage("--where is not JSON text"))?),
        None => None,
    };
    let order_by = args.order.iter().map(|term| order_term(term)).collect::<Result<Vec<_>, _>>()?;
    let fields = args.fields.iter().map(|field| field.trim().to_owned()).filter(|field| !field.is_empty()).collect();
    Ok(QueryRequest { collection: args.address, filter, order_by, limit: args.limit, cursor: args.cursor, fields })
}

/// One order term: `-field` is descending with null last; `field` or `+field` is ascending with null first.
fn order_term(text: &str) -> Result<Value, RemoteError> {
    let (field, direction, nulls) = match text.strip_prefix('-') {
        Some(field) => (field, "desc", "last"),
        None => (text.strip_prefix('+').unwrap_or(text), "asc", "first"),
    };
    if field.is_empty() {
        return Err(RemoteError::usage("an --order term needs a field, such as `title` or `-created_at`"));
    }
    Ok(json!({"field": field, "direction": direction, "nulls": nulls}))
}

/// The path of `GET records/<address>/<id>`. Each part is escaped, so a part cannot add a segment.
///
/// # Errors
///
/// `usage` for an address that is not `<package>/<collection>` or `<collection>`, and for an empty id.
pub fn record_path(address: &str, id: &str) -> Result<String, RemoteError> {
    // A URL reads `.` and `..` as dot segments, also when escaped: such a part would move the path.
    let dots = |part: &str| part.is_empty() || part == "." || part == "..";
    let parts: Vec<&str> = address.split('/').collect();
    if parts.len() > 2 || parts.iter().any(|part| dots(part)) {
        return Err(RemoteError::usage("an address is <package>/<collection>, or the name of a core collection"));
    }
    if dots(id) {
        return Err(RemoteError::usage("the id of the record is not valid"));
    }
    let escaped: Vec<String> = parts.iter().map(|part| escape(part)).collect();
    Ok(format!("{V1}/records/{}/{}", escaped.join("/"), escape(id)))
}

/// `text` with each byte outside the unreserved characters of a URL as `%XX`.
pub(crate) fn escape(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            escaped.push(char::from(byte));
        } else {
            escaped.push_str(&format!("%{byte:02X}"));
        }
    }
    escaped
}

/// Runs `record create`: one insert. The client makes the id (a ULID) when the data has none. The document is `{seq,
/// id, record}`, or `{dryRun: true, id, record}`.
///
/// # Errors
///
/// `usage` for data that is not a JSON object; the errors of the choice of the context and of the write.
pub async fn create(run: &mut Run<'_>, address: String, data: &str, write: WriteArgs) -> Result<Done, RemoteError> {
    let mut row = data_object(run, data).await?;
    if !row.contains_key("id") {
        row.insert("id".to_owned(), Value::String(ids::new_ulid()?));
    }
    let op = json!({"op": "insert", "collection": address, "row": row});
    let answer = send_write(run, vec![op], &write).await?;
    Ok((one_document(run, answer, true), Form::Json))
}

/// Runs `record update`: one update. The document is `{seq, id, record}`, or `{dryRun: true, id, record}`.
///
/// # Errors
///
/// `usage` for data that is not a JSON object; the errors of the choice of the context and of the write.
pub async fn update(run: &mut Run<'_>, address: String, id: String, data: &str, write: WriteArgs) -> Result<Done, RemoteError> {
    let set = data_object(run, data).await?;
    let op = json!({"op": "update", "collection": address, "id": id, "set": set});
    let answer = send_write(run, vec![op], &write).await?;
    Ok((one_document(run, answer, true), Form::Json))
}

/// Runs `record delete`: one delete, only with `--yes`. The document is `{seq, id}`, or `{dryRun: true, id}`.
///
/// # Errors
///
/// `decision_needed` (exit 3) with no `--yes`: nothing is sent. The errors of the choice of the context and of the
/// write.
pub async fn delete(run: &mut Run<'_>, address: String, id: String, yes: bool, write: WriteArgs) -> Result<Done, RemoteError> {
    if !yes {
        return Err(RemoteError::decision("a delete needs a decision", "add --yes to delete the record"));
    }
    let op = json!({"op": "delete", "collection": address, "id": id});
    let answer = send_write(run, vec![op], &write).await?;
    Ok((one_document(run, answer, false), Form::Json))
}

/// Runs `record batch`: the ops of `--data`, one JSON op on each line (an empty line is skipped), in one transaction.
/// The document is `{seq, ids, records}`, or `{dryRun: true, ids, records}`.
///
/// # Errors
///
/// `usage` for a line that is not a JSON object, and for no op; the errors of the choice of the context and of the
/// write.
pub async fn batch(run: &mut Run<'_>, data: &str, write: WriteArgs) -> Result<Done, RemoteError> {
    let text = data_text(run, data).await?;
    let ops = text
        .lines()
        .filter(|line| !line.trim().is_empty())
        .enumerate()
        .map(|(index, line)| match ferrobase_json::from_str::<Value>(line) {
            Ok(op @ Value::Object(_)) => Ok(op),
            _ => Err(RemoteError::usage(format!("line {} of --data is not a JSON op", index + 1))),
        })
        .collect::<Result<Vec<Value>, RemoteError>>()?;
    if ops.is_empty() {
        return Err(RemoteError::usage("--data has no op"));
    }
    let answer = send_write(run, ops, &write).await?;
    let mut doc = Map::new();
    start_document(&mut doc, &answer);
    doc.insert("ids".to_owned(), json!(answer.ids));
    match answer.records {
        Some(records) => {
            doc.insert("records".to_owned(), Value::Array(records));
        }
        None => run.note(NO_READ_NOTE),
    }
    Ok((doc, Form::Json))
}

/// The document of a write of one op: `seq` (or `dryRun`), `id`, and with `with_record` the `record` (absent when the
/// token has no scope `read`, with a note on stderr).
fn one_document(run: &Run<'_>, answer: WriteAnswer, with_record: bool) -> Map<String, Value> {
    let mut doc = Map::new();
    start_document(&mut doc, &answer);
    doc.insert("id".to_owned(), answer.ids.first().map_or(Value::Null, |id| Value::String(id.clone())));
    if with_record {
        match answer.records {
            Some(records) => {
                doc.insert("record".to_owned(), records.into_iter().next().unwrap_or(Value::Null));
            }
            None => run.note(NO_READ_NOTE),
        }
    }
    doc
}

/// The first key of a write document: `seq` of a real write, `dryRun: true` of a dry run.
fn start_document(doc: &mut Map<String, Value>, answer: &WriteAnswer) {
    if answer.dry_run {
        doc.insert("dryRun".to_owned(), Value::Bool(true));
    } else {
        doc.insert("seq".to_owned(), answer.seq.map_or(Value::Null, Value::from));
    }
}

/// Sends `ops` to `records/write`. A real write has the key of `--idempotency-key` or a new one and is
/// [`RequestKind::Keyed`]; a dry run has no key and is a read. The hint of an `unknown_outcome` error names the key and
/// the ids, so that the caller can send the write again with the same key, or read the records.
///
/// # Errors
///
/// `usage` with `--dry-run` and `--idempotency-key` together; the errors of the choice of the context and of the
/// request.
async fn send_write(run: &mut Run<'_>, ops: Vec<Value>, write: &WriteArgs) -> Result<WriteAnswer, RemoteError> {
    if write.dry_run && write.idempotency_key.is_some() {
        return Err(RemoteError::usage("a dry run has no idempotency key"));
    }
    let ids: Vec<String> = ops.iter().filter_map(op_id).collect();
    let request = WriteRequest { ops, dry_run: write.dry_run };
    let body = serde_json::to_value(&request).map_err(|_| RemoteError::usage("the write cannot be written as JSON"))?;
    let (kind, key, headers) = if write.dry_run {
        (RequestKind::Read, None, HeaderMap::new())
    } else {
        let key = match &write.idempotency_key {
            Some(key) => key.clone(),
            None => ids::new_write_key()?,
        };
        let value = HeaderValue::from_str(&key).map_err(|_| RemoteError::usage("the idempotency key is not a valid header value"))?;
        let mut headers = HeaderMap::new();
        headers.insert("idempotency-key", value);
        (RequestKind::Keyed, Some(key), headers)
    };
    let client = signed_in_client(run).await?;
    let path = format!("{V1}/records/write");
    let answer = match client.json(Method::POST, &path, Some(body), kind, headers).await {
        Ok(answer) => answer,
        Err(error) if error.code == "unknown_outcome" => return Err(with_write_hint(error, key.as_deref(), &ids)),
        Err(error) => return Err(error),
    };
    wire::parse(answer.body, "POST records/write")
}

/// `error` with a hint that names the key and the ids of the write.
fn with_write_hint(error: RemoteError, key: Option<&str>, ids: &[String]) -> RemoteError {
    let before = error.hint.clone().unwrap_or_else(|| "read the data again to see if the change is done".to_owned());
    let key = key.map_or_else(String::new, |key| format!("; send it again with --idempotency-key {key}"));
    let hint = format!("{before}; the ids: {}{key}", ids.join(", "));
    error.with_hint(hint)
}

/// The id of an op: `row.id` of an insert, `id` of an update and a delete.
fn op_id(op: &Value) -> Option<String> {
    let id = if op["op"] == "insert" { &op["row"]["id"] } else { &op["id"] };
    id.as_str().map(str::to_owned)
}

/// The JSON object of `--data`.
///
/// # Errors
///
/// `usage` when the data cannot be read or is not a JSON object.
async fn data_object(run: &mut Run<'_>, data: &str) -> Result<Map<String, Value>, RemoteError> {
    let text = data_text(run, data).await?;
    match ferrobase_json::from_str::<Value>(&text) {
        Ok(Value::Object(object)) => Ok(object),
        _ => Err(RemoteError::usage("--data is not a JSON object")),
    }
}

/// The text of `--data`: the argument, a file (`@<path>`) or stdin (`@-`), at most [`MAX_TEXT_BODY`] bytes.
///
/// # Errors
///
/// `usage` when the source cannot be read, holds more than the limit, or is not UTF-8.
pub(crate) async fn data_text(run: &mut Run<'_>, data: &str) -> Result<String, RemoteError> {
    let bytes = match BodySource::parse(data)? {
        BodySource::Text(text) => return Ok(text),
        BodySource::File(path) => {
            blocking(move || {
                let file = std::fs::File::open(&path).map_err(|_| RemoteError::usage(format!("cannot open {}", path.display())))?;
                read_limited(file)
            })
            .await?
        }
        BodySource::Stdin => {
            let stdin = run.stdin.take().ok_or_else(|| RemoteError::usage("stdin is read one time only"))?;
            blocking(move || read_limited(stdin)).await?
        }
    };
    if bytes.len() > MAX_TEXT_BODY {
        return Err(RemoteError::usage("--data holds more than 16 MiB"));
    }
    String::from_utf8(bytes).map_err(|_| RemoteError::usage("--data is not UTF-8 text"))
}

/// The bytes of `reader`, at most one byte more than [`MAX_TEXT_BODY`] (the byte more shows that it holds more).
fn read_limited(reader: impl std::io::Read) -> Result<Vec<u8>, RemoteError> {
    let mut bytes = Vec::new();
    let limit = u64::try_from(MAX_TEXT_BODY).map_or(u64::MAX, |limit| limit + 1);
    reader.take(limit).read_to_end(&mut bytes).map_err(|_| RemoteError::usage("--data cannot be read"))?;
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The hint of an `unknown_outcome` error of a write names the key and each id; a dry run has no key to name.
    #[test]
    fn the_hint_of_an_unknown_outcome_names_the_key_and_the_ids() {
        let ops = [
            json!({"op": "insert", "collection": "rmt/items", "row": {"id": "id-one", "title": "a"}}),
            json!({"op": "update", "collection": "rmt/items", "id": "id-two", "set": {}}),
            json!({"op": "delete", "collection": "rmt/items", "id": "id-three"}),
        ];
        let ids: Vec<String> = ops.iter().filter_map(op_id).collect();
        assert_eq!(ids, ["id-one", "id-two", "id-three"]);
        let error = with_write_hint(RemoteError::unknown_outcome("cut"), Some("key-0123456789abcdef"), &ids);
        let hint = error.hint.unwrap_or_default();
        for part in ["--idempotency-key key-0123456789abcdef", "id-one", "id-two", "id-three"] {
            assert!(hint.contains(part), "{part}: {hint}");
        }
        assert_eq!((error.code.as_str(), error.exit), ("unknown_outcome", Exit::Unknown));
        let dry = with_write_hint(RemoteError::unknown_outcome("cut"), None, &ids).hint.unwrap_or_default();
        assert!(!dry.contains("--idempotency-key") && dry.contains("id-one"), "{dry}");
    }
}
