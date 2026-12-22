//! `record list` and `record get` (spec 2c): the record reads of the v1 data API. The server reads as the user of the
//! credential, with the rules of the sync socket. `record list` gives one page and its `nextCursor`; `--all` reads each
//! page and writes a stream. Pages are not one snapshot: a row whose order value changes between two pages can come two
//! times or not at all.

use reqwest::{Method, header::HeaderMap};
use serde_json::{Map, Value, json};

use super::{Done, Form, Run, signed_in};
use crate::{
    cli::ListArgs,
    error::RemoteError,
    exit::Exit,
    http::{Client, Origin, RequestKind},
    io::Io,
    output::Ndjson,
    wire::{self, QueryAnswer, QueryRequest, V1},
};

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
async fn signed_in_client(run: &Run<'_>) -> Result<Client, RemoteError> {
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
        Some(text) => Some(serde_json::from_str::<Value>(text).map_err(|_| RemoteError::usage("--where is not JSON text"))?),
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
fn escape(text: &str) -> String {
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
