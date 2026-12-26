//! The JSON reader of a request body and of a line of the control socket: a key given two times in one object is an
//! error, at each depth (review 10, item 8). `serde_json` alone keeps the last value, so two readers of one text could
//! see two values.
use std::fmt;

use serde::{
    Deserialize, Deserializer,
    de::{self, MapAccess, SeqAccess, Visitor},
};
use serde_json::{Map, Number, Value};

/// The key of serde_json's own map for a number that it keeps as text (`arbitrary_precision`).
const NUMBER_TOKEN: &str = ferrobase_json::TOKEN_KEYS[1];

/// A JSON value with no key given two times in one object.
struct Unique(Value);

impl<'de> Deserialize<'de> for Unique {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Unique, D::Error> {
        deserializer.deserialize_any(UniqueVisitor).map(Unique)
    }
}

struct UniqueVisitor;

impl<'de> Visitor<'de> for UniqueVisitor {
    type Value = Value;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a JSON value")
    }

    fn visit_bool<E>(self, value: bool) -> Result<Value, E> {
        Ok(Value::Bool(value))
    }

    fn visit_i64<E>(self, value: i64) -> Result<Value, E> {
        Ok(Value::from(value))
    }

    fn visit_u64<E>(self, value: u64) -> Result<Value, E> {
        Ok(Value::from(value))
    }

    fn visit_f64<E: de::Error>(self, value: f64) -> Result<Value, E> {
        Number::from_f64(value).map(Value::Number).ok_or_else(|| E::custom("a number that JSON cannot hold"))
    }

    fn visit_str<E>(self, value: &str) -> Result<Value, E> {
        Ok(Value::String(value.to_string()))
    }

    fn visit_string<E>(self, value: String) -> Result<Value, E> {
        Ok(Value::String(value))
    }

    fn visit_unit<E>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }

    fn visit_none<E>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Value, A::Error> {
        let mut items = Vec::new();
        while let Some(Unique(item)) = seq.next_element()? {
            items.push(item);
        }
        Ok(Value::Array(items))
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Value, A::Error> {
        let mut object = Map::new();
        while let Some(key) = map.next_key::<String>()? {
            // With `arbitrary_precision`, serde_json gives a float or a big integer as a map of one key, the `Number`
            // token, whose value is the text of the number. `parse_unique` refuses input with that key before this
            // parse, so here the key comes only from serde_json: the map is a number, not an object.
            if object.is_empty() && key == NUMBER_TOKEN {
                let text: String = map.next_value()?;
                return ferrobase_json::from_str::<Number>(&text).map(Value::Number).map_err(de::Error::custom);
            }
            if object.contains_key(&key) {
                return Err(de::Error::custom(format!("the key {key:?} is given two times")));
            }
            let Unique(value) = map.next_value()?;
            object.insert(key, value);
        }
        Ok(Value::Object(object))
    }
}

/// The JSON value of `bytes`.
///
/// # Errors
///
/// The error of `serde_json` for text that is not JSON, also for a key given two times in one object, and the refusal of
/// `ferrobase_json` for a key that serde_json reads as its own token.
pub fn parse_unique(bytes: &[u8]) -> Result<Value, serde_json::Error> {
    ferrobase_json::check_text(bytes)?;
    serde_json::from_slice::<Unique>(bytes).map(|Unique(value)| value)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    /// A token key is refused, at any depth; a key that only looks like one, and a token as a value, are kept.
    #[test]
    fn a_token_key_is_refused() {
        for text in [
            r#"{"$serde_json::private::RawValue":"{\"a\":1}"}"#,
            r#"{"a":[{"$serde_json::private::Number":"12"}]}"#,
            r#"{"args":{"\u0024serde_json::private::RawValue" :"1"}}"#,
        ] {
            let refused = parse_unique(text.as_bytes()).map_err(|error| error.to_string());
            assert!(refused.as_ref().is_err_and(|error| error.contains("reserved")), "{text}: {refused:?}");
        }
        let similar = r#"{"$serde_json::private::RawValue ":"{\"a\":1}","b":"$serde_json::private::Number"}"#;
        let kept = json!({"$serde_json::private::RawValue ": "{\"a\":1}", "b": "$serde_json::private::Number"});
        assert_eq!(parse_unique(similar.as_bytes()).ok(), Some(kept));
    }

    /// A float and a big integer are numbers with their text, which `ferrobase_json::check_value` accepts; a key given
    /// two times is still refused.
    #[test]
    fn a_float_is_a_number_and_a_key_given_two_times_is_refused() {
        let text = r#"{"a":1.5,"b":[123456789012345678901234567890,-0.0,7]}"#;
        let value = parse_unique(text.as_bytes()).ok();
        assert_eq!(value, serde_json::from_str::<Value>(text).ok());
        assert_eq!(value.as_ref().map(|value| ferrobase_json::check_value(value).is_ok()), Some(true));
        assert_eq!(value.map(|value| value.to_string()).as_deref(), Some(text));
        assert!(parse_unique(br#"{"a":1,"a":2}"#).is_err());
    }
}
