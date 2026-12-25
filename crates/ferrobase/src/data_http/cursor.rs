//! The page cursor of `records/query` (plan remote-cli-1, ruling 22): base64url with no padding of the JSON
//! `{"v":1,"h":"<32 hex>","o":[<order values>],"id":"<row id>"}`, at most 4,096 characters. `h` is the first 16 bytes
//! of SHA-256 of the canonical JSON of `[collection, where, orderBy]`, so a cursor of another query is refused. The
//! cursor is not signed: it only moves the start inside the rows that the rules give.
use data_encoding::{BASE64URL_NOPAD, HEXLOWER};
use ferrobase_data::{PageAfter, RowId, Scalar};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use super::errors::ApiError;

/// The most characters of a cursor.
pub const MAX_CURSOR: usize = 4096;

/// The version of the cursor form.
const VERSION: u64 = 1;

/// The cursor of the page that starts after `after`, for the query of `hash`.
#[must_use]
pub fn encode(after: &PageAfter, hash: [u8; 16]) -> String {
    let document = json!({"v": VERSION, "h": HEXLOWER.encode(&hash), "o": after.values, "id": after.id.as_str()});
    BASE64URL_NOPAD.encode(document.to_string().as_bytes())
}

/// The start of a page from the cursor `text` of the query of `hash`.
///
/// # Errors
///
/// `invalid_cursor` (400): a text over [`MAX_CURSOR`] characters, not base64url, not of the form, of another version,
/// or of another query.
pub fn decode(text: &str, hash: [u8; 16]) -> Result<PageAfter, ApiError> {
    if text.len() > MAX_CURSOR {
        return Err(invalid("the cursor is too long"));
    }
    let bytes = BASE64URL_NOPAD.decode(text.as_bytes()).map_err(|_| invalid("the cursor is not of the form"))?;
    let document: Value = ferrobase_json::from_slice(&bytes).map_err(|_| invalid("the cursor is not of the form"))?;
    if document.get("v").and_then(Value::as_u64) != Some(VERSION) {
        return Err(invalid("the cursor is of another version"));
    }
    if document.get("h").and_then(Value::as_str) != Some(HEXLOWER.encode(&hash).as_str()) {
        return Err(invalid("the cursor is of another query: give the same collection, where and orderBy"));
    }
    let values: Vec<Scalar> = document
        .get("o")
        .and_then(|values| ferrobase_json::from_value(values.clone()).ok())
        .ok_or_else(|| invalid("the cursor is not of the form"))?;
    let id = document.get("id").and_then(Value::as_str).ok_or_else(|| invalid("the cursor is not of the form"))?;
    Ok(PageAfter { values, id: RowId::from(id) })
}

/// The hash of a query: the first 16 bytes of SHA-256 of the canonical JSON (keys sorted, no space) of
/// `[collection, where, orderBy]`. An absent `where` or `orderBy` is `null`.
#[must_use]
pub fn query_hash(collection: &str, where_json: &Value, order_json: &Value) -> [u8; 16] {
    let text = canonical(&json!([collection, where_json, order_json])).to_string();
    let digest = Sha256::digest(text.as_bytes());
    let mut hash = [0_u8; 16];
    hash.copy_from_slice(&digest[..16]);
    hash
}

/// `value` with the keys of each object in sorted order (the JSON values of this crate keep the order of insertion).
fn canonical(value: &Value) -> Value {
    match value {
        Value::Object(object) => {
            let mut keys: Vec<&String> = object.keys().collect();
            keys.sort();
            let mut sorted = Map::new();
            for key in keys {
                sorted.insert(key.clone(), canonical(&object[key]));
            }
            Value::Object(sorted)
        }
        Value::Array(items) => Value::Array(items.iter().map(canonical).collect()),
        other => other.clone(),
    }
}

fn invalid(message: &str) -> ApiError {
    ApiError::new(400, "invalid_cursor", message)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn after() -> PageAfter {
        PageAfter { values: vec![Scalar::Int(7), Scalar::Null], id: RowId::from("01JFAKE0000000000000000000") }
    }

    fn code_of(result: Result<PageAfter, ApiError>) -> Option<String> {
        result.err().map(|error| error.code)
    }

    /// Q6: a cursor of another query is `invalid_cursor`; its twin of the same query decodes to the same start.
    #[test]
    fn a_cursor_of_another_query_is_refused() {
        let order = json!([{"field": "rank", "direction": "asc", "nulls": "first"}]);
        let hash = query_hash("rmt/boards", &json!({"owner": {"_eq": "a"}}), &order);
        let cursor = encode(&after(), hash);
        assert_eq!(decode(&cursor, hash).ok(), Some(after()));
        let other = query_hash("rmt/boards", &json!({"owner": {"_eq": "b"}}), &order);
        assert_eq!(code_of(decode(&cursor, other)).as_deref(), Some("invalid_cursor"));
        // The order of the keys of an object does not change the hash.
        let reordered = json!([{"nulls": "first", "direction": "asc", "field": "rank"}]);
        assert_eq!(query_hash("rmt/boards", &json!({"owner": {"_eq": "a"}}), &reordered), hash);
    }

    /// Q6: a text over 4,096 characters, a text that is not base64url, and a cursor of version 2 are `invalid_cursor`.
    #[test]
    fn a_cursor_that_does_not_decode_is_refused() {
        let hash = query_hash("rmt/boards", &Value::Null, &Value::Null);
        let long = "A".repeat(MAX_CURSOR + 1);
        let version_two = BASE64URL_NOPAD.encode(json!({"v": 2, "h": HEXLOWER.encode(&hash), "o": [], "id": "x"}).to_string().as_bytes());
        let not_json = BASE64URL_NOPAD.encode(b"not json");
        for text in [long.as_str(), "not*base64", version_two.as_str(), not_json.as_str()] {
            assert_eq!(code_of(decode(text, hash)).as_deref(), Some("invalid_cursor"), "{:.40}", text);
        }
        let twin = BASE64URL_NOPAD.encode(json!({"v": 1, "h": HEXLOWER.encode(&hash), "o": [], "id": "x"}).to_string().as_bytes());
        assert_eq!(decode(&twin, hash).ok(), Some(PageAfter { values: Vec::new(), id: RowId::from("x") }));
    }

    /// A cursor that decodes to the `RawValue` token object around a cursor of the form is `invalid_cursor`: the parse
    /// must not put the JSON of its string in its place. A cursor of the form with an extra key that only looks like
    /// the token decodes.
    #[test]
    fn a_cursor_with_the_raw_value_token_key_is_refused() {
        let hash = query_hash("rmt/boards", &Value::Null, &Value::Null);
        let inner = json!({"v": 1, "h": HEXLOWER.encode(&hash), "o": [], "id": "x"}).to_string();
        let wrapped = BASE64URL_NOPAD.encode(json!({"$serde_json::private::RawValue": inner}).to_string().as_bytes());
        assert_eq!(code_of(decode(&wrapped, hash)).as_deref(), Some("invalid_cursor"), "the token key");
        let similar = json!({"v": 1, "h": HEXLOWER.encode(&hash), "o": [], "id": "x", "$serde_json::private::RawValue ": 1});
        let similar = BASE64URL_NOPAD.encode(similar.to_string().as_bytes());
        assert_eq!(decode(&similar, hash).ok(), Some(PageAfter { values: Vec::new(), id: RowId::from("x") }), "a similar key");
    }
}
