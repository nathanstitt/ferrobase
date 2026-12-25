//! The record reads of the v1 data API (plan remote-cli-1, Task 13): `POST records/query`, `GET records/{address}/{id}`
//! and `POST records/aggregate`. Each one reads as the user with the functions of the socket (`query_page`,
//! `get_record`, `query_aggregate`), so the rules are the rules of the socket; no read here has a rule of its own.
//! Each function runs on a blocking thread.
use bytes::Bytes;
use ferrobase_data::{
    AggregateQuery, Authority, CollectionName, Database, Direction, Json, MAX_LIMIT, Measure, Nulls, OrderTerm, PageAfter, Row, RowId,
    Scalar, User, read_condition,
};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use super::cursor;
use super::errors::{ApiError, of_query};

/// The number of records of a page when the request gives no `limit` (ruling 22).
pub const DEFAULT_LIMIT: usize = 100;

/// The keys of a record that are not fields of the schema and that `fields` can name: the id and the version.
const ROW_KEYS: [&str; 2] = ["id", "_version"];

/// The result of a read: the answer document, or the error answer.
pub type Read = Result<Value, ApiError>;

/// The body of `records/query`.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct QueryBody {
    collection: String,
    /// Read as the socket reads a `where`: an object with one key twice is refused.
    #[serde(rename = "where", default)]
    filter: Option<Json>,
    #[serde(default)]
    order_by: Option<Value>,
    #[serde(default)]
    limit: Option<u64>,
    #[serde(default)]
    cursor: Option<String>,
    #[serde(default)]
    fields: Option<Vec<String>>,
}

/// The body of `records/aggregate`: the socket's `agg` frame without `t` and `id`.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct AggregateBody {
    collection: String,
    #[serde(rename = "where", default)]
    filter: Option<Json>,
    #[serde(default)]
    group_by: Option<Vec<String>>,
    measures: Vec<Measure>,
}

/// The collection of a body, for the log line: only a name that [`CollectionName::parse`] accepts. `None` when the body
/// has no such name. The router logs it only when the schema has the collection.
#[must_use]
pub fn collection_of(body: &Bytes) -> Option<CollectionName> {
    #[derive(Deserialize)]
    struct Named {
        collection: String,
    }
    ferrobase_json::from_slice::<Named>(body).ok().and_then(|named| address_name(&named.collection))
}

/// The collection of `address` for the log line, when [`CollectionName::parse`] accepts it; `None` else.
#[must_use]
pub fn address_name(address: &str) -> Option<CollectionName> {
    CollectionName::parse(address).ok()
}

/// The collection of `address`; an address that does not parse is `unknown_collection`, as on the socket.
fn collection(address: &str) -> Result<CollectionName, ApiError> {
    CollectionName::parse(address).map_err(|_| ApiError::unknown_collection(address))
}

/// The filter of a `where` value, read as the socket reads it.
fn filter(value: Option<&Json>) -> Result<Option<ferrobase_data::Expr>, ApiError> {
    value.map(read_condition).transpose().map_err(|failure| ApiError::new(400, "invalid_expression", &format!("invalid filter: {failure}")))
}

/// `POST records/query`: a page of the rows that `user` reads, as `{records, nextCursor, seq}`.
///
/// # Errors
///
/// `invalid_request` for a body of another form or an unknown name in `fields`, `unknown_collection`,
/// `invalid_expression`, `invalid_order` (also for a limit out of 1..1000), `invalid_cursor`, and the errors of the read.
pub fn query(database: &Database, user: &User, bytes: &Bytes) -> Read {
    let body: QueryBody =
        ferrobase_json::from_slice(bytes).map_err(|error| ApiError::invalid_request(&format!("the query is not of the form: {error}")))?;
    let name = collection(&body.collection)?;
    let filter = filter(body.filter.as_ref())?;
    // A page needs an order: with none, the rows come in the order of their ids (the server adds `id` last in any case).
    let order: Vec<OrderTerm> = match &body.order_by {
        None => vec![OrderTerm { field: "id".to_owned(), direction: Direction::Asc, nulls: Nulls::First }],
        Some(value) => ferrobase_json::from_value(value.clone())
            .map_err(|error| ApiError::new(400, "invalid_order", &format!("orderBy is not a list of order terms: {error}")))?,
    };
    let limit = match body.limit {
        None => DEFAULT_LIMIT,
        Some(limit) => usize::try_from(limit).unwrap_or(MAX_LIMIT + 1),
    };
    // The hash reads the request as plain JSON: the body is of the form, so this parse does not fail.
    let whole: Value = ferrobase_json::from_slice(bytes).unwrap_or(Value::Null);
    let part = |key: &str| whole.get(key).cloned().unwrap_or(Value::Null);
    let hash = cursor::query_hash(&body.collection, &part("where"), &part("orderBy"));
    let after = body.cursor.as_deref().map(|text| cursor::decode(text, hash)).transpose()?;
    let schema = database.schema();
    let definition = schema.collections.get(&name).ok_or_else(|| of_query(&ferrobase_data::QueryError::UnknownCollection(name.clone())))?;
    if let Some(fields) = &body.fields
        && let Some(unknown) =
            fields.iter().find(|field| !ROW_KEYS.contains(&field.as_str()) && !definition.fields.contains_key(field.as_str()))
    {
        return Err(ApiError::invalid_request(&format!("the collection has no field \"{unknown}\"")));
    }
    let page = database.query_page(user, &name, filter.as_ref(), &order, after.as_ref(), limit).map_err(|error| of_query(&error))?;
    let next = match (page.more, page.rows.last()) {
        (true, Some(last)) => Some(cursor::encode(&after_of(last, &order), hash)),
        _ => None,
    };
    let records: Vec<Value> = page.rows.iter().map(|row| record_of(row, body.fields.as_deref())).collect();
    Ok(json!({"records": records, "nextCursor": next, "seq": page.seq}))
}

/// The start of the next page: the value of each order term in the projected row `row` (a missing field, which the
/// user cannot read, is null), and its id.
fn after_of(row: &Row, order: &[OrderTerm]) -> PageAfter {
    let scalar = |field: &str| {
        row.get(field)
            .and_then(|value| serde_json::to_value(value).ok())
            .and_then(|value| ferrobase_json::from_value(value).ok())
            .unwrap_or(Scalar::Null)
    };
    let id = match scalar("id") {
        Scalar::Text(id) => id,
        _ => String::new(),
    };
    PageAfter { values: order.iter().map(|term| scalar(&term.field)).collect(), id: RowId::from(id) }
}

/// The JSON of `row`, with `id` and the fields of `fields` only when it is given.
fn record_of(row: &Row, fields: Option<&[String]>) -> Value {
    let mut record = Map::new();
    for (name, value) in row {
        if fields.is_some_and(|fields| name != "id" && !fields.iter().any(|field| field == name)) {
            continue;
        }
        record.insert(name.clone(), serde_json::to_value(value).unwrap_or(Value::Null));
    }
    Value::Object(record)
}

/// `GET records/{address}/{id}`: the record as the user reads it, as `{record}`; a row that the user cannot read is
/// `not_found`, as a row that does not exist.
///
/// # Errors
///
/// `unknown_collection`, `not_found`, and the errors of the read.
pub fn get(database: &Database, user: &User, address: &str, id: &str) -> Read {
    let name = collection(address)?;
    let authority = Authority::User(user.clone());
    match database.get_record(&authority, &name, &RowId::from(id)).map_err(|error| of_query(&error))? {
        Some(row) => Ok(json!({"record": record_of(&row, None)})),
        None => Err(ApiError::not_found("no record with this id")),
    }
}

/// `POST records/aggregate`: the groups that the rows that `user` reads give, as `{groups, seq}`.
///
/// # Errors
///
/// `invalid_request` for a body of another form, `unknown_collection`, `invalid_expression`, and the errors of the
/// aggregate (such as `invalid_aggregate` and `too_many_groups`).
pub fn aggregate(database: &Database, user: &User, body: &Bytes) -> Read {
    let body: AggregateBody = ferrobase_json::from_slice(body)
        .map_err(|error| ApiError::invalid_request(&format!("the aggregate is not of the form: {error}")))?;
    let name = collection(&body.collection)?;
    let filter = filter(body.filter.as_ref())?;
    let query = AggregateQuery { group_by: body.group_by.unwrap_or_default(), measures: body.measures };
    let snapshot = database.query_aggregate(user, &name, filter.as_ref(), &query).map_err(|error| of_query(&error))?;
    Ok(json!({"groups": snapshot.groups, "seq": snapshot.seq}))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// I2: the log line gets only a name that `CollectionName::parse` accepts; other text of a body gives `None`.
    #[test]
    fn the_log_gets_only_a_checked_collection() {
        let bad = format!(r#"{{"collection": "{}", "where": {{"title": {{"_eq": "x"}}}}}}"#, "zq-text ".repeat(1000));
        assert_eq!(collection_of(&Bytes::from(bad)), None);
        assert_eq!(collection_of(&Bytes::from_static(b"not json")), None);
        let named = collection_of(&Bytes::from_static(br#"{"collection": "rmt/boards"}"#)).map(|name| name.to_string());
        assert_eq!(named.as_deref(), Some("rmt/boards"));
        assert_eq!(address_name("users").map(|name| name.to_string()).as_deref(), Some("users"));
        assert_eq!(address_name("a b/c"), None);
    }

    /// The code of the answer of `records/query` with `body`, on a database of no collections.
    fn query_code(body: &str) -> Option<String> {
        let dir = ferrobase_testlog::private_tempdir();
        let schema = ferrobase_data::Schema::from_compiled(
            &ferrobase_data::PackageName::parse("demo").unwrap(),
            r#"{"formatVersion":6,"collections":{}}"#,
        )
        .unwrap();
        let database = Database::open(dir.path(), schema, ferrobase_data::Options::default()).unwrap();
        let kind = ferrobase_sync::auth::SessionKind::ApiToken;
        let user = ferrobase_sync::auth::session_user(ferrobase_data::test_id("ann").into(), "member".to_owned(), kind, false, None, None);
        query(&database, &user, &Bytes::from(body.to_owned())).err().map(|error| error.code)
    }

    /// An `orderBy` that is the `RawValue` token object is `400 invalid_request` from the parse of the body: the parse
    /// must not put the JSON of its string in its place. A key that only looks like the token passes the parse, and the
    /// order check refuses an object.
    #[test]
    fn a_query_order_with_the_raw_value_token_key_is_invalid_request() {
        let token = r#"{"collection":"users","orderBy":{"$serde_json::private::RawValue":"{\"a\":1}"}}"#;
        assert_eq!(query_code(token).as_deref(), Some("invalid_request"), "the token key");
        let similar = r#"{"collection":"users","orderBy":{"$serde_json::private::RawValue ":"{\"a\":1}"}}"#;
        assert_eq!(query_code(similar).as_deref(), Some("invalid_order"), "a key that only looks like the token");
    }
}
