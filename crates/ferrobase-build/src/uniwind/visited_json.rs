//! A serde deserializer for the rules that uniwind's web visitor gives back as JSON (`__uniwindVisit`).
//!
//! It reads the marks that `uniwind/entry.js` writes for the doubles that JSON has not (`"\u0000NaN"`,
//! `"\u0000Infinity"`, `"\u0000-Infinity"`) as those doubles, and gives every other number to the visitor of the
//! value (an integer text as an integer). Lightning CSS reads a rule and a property through `serde_content` with
//! `coerce_numbers`, as it reads them from JavaScript in the npm package: an `f32` that JavaScript writes as an integer
//! above 65535 is an error there too (Vite refuses `dark:rounded-full`, `tests/tailwind.rs`).
//!
//! `serde_json::Value` cannot be the deserializer: the workspace builds `serde_json` with `arbitrary_precision`, which
//! gives a number to an untagged enum (Lightning CSS's `CssColor`) as a map.
use serde::de::{
    self, Deserializer, IntoDeserializer, Visitor,
    value::{Error, MapAccessDeserializer, MapDeserializer, SeqDeserializer},
};
use serde_json::Value;

/// One JSON value of the visitor's rules, as a deserializer.
pub(super) struct VisitedJson(pub(super) Value);

/// The double that a mark of `uniwind/entry.js` stands for.
fn marked(text: &str) -> Option<f64> {
    match text {
        "\0NaN" => Some(f64::NAN),
        "\0Infinity" => Some(f64::INFINITY),
        "\0-Infinity" => Some(f64::NEG_INFINITY),
        _ => None,
    }
}

impl<'de> IntoDeserializer<'de, Error> for VisitedJson {
    type Deserializer = Self;

    fn into_deserializer(self) -> Self {
        self
    }
}

fn entries(map: serde_json::Map<String, Value>) -> MapDeserializer<'static, impl Iterator<Item = (String, VisitedJson)>, Error> {
    MapDeserializer::new(map.into_iter().map(|(key, value)| (key, VisitedJson(value))))
}

impl<'de> Deserializer<'de> for VisitedJson {
    type Error = Error;

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        match self.0 {
            Value::Null => visitor.visit_unit(),
            Value::Bool(b) => visitor.visit_bool(b),
            Value::Number(n) => match (n.as_u64(), n.as_i64(), n.as_f64()) {
                (Some(u), _, _) => visitor.visit_u64(u),
                (None, Some(i), _) => visitor.visit_i64(i),
                (None, None, Some(x)) => visitor.visit_f64(x),
                (None, None, None) => Err(de::Error::custom(format_args!("the number {n} is not a double"))),
            },
            Value::String(text) => match marked(&text) {
                Some(x) => visitor.visit_f64(x),
                None => visitor.visit_string(text),
            },
            Value::Array(items) => {
                let mut seq = SeqDeserializer::new(items.into_iter().map(VisitedJson));
                let value = visitor.visit_seq(&mut seq)?;
                seq.end()?;
                Ok(value)
            }
            Value::Object(map) => {
                let mut map = entries(map);
                let value = visitor.visit_map(&mut map)?;
                map.end()?;
                Ok(value)
            }
        }
    }

    fn deserialize_option<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        match self.0 {
            Value::Null => visitor.visit_none(),
            _ => visitor.visit_some(self),
        }
    }

    fn deserialize_newtype_struct<V: Visitor<'de>>(self, _name: &'static str, visitor: V) -> Result<V::Value, Error> {
        visitor.visit_newtype_struct(self)
    }

    fn deserialize_enum<V: Visitor<'de>>(
        self,
        _name: &'static str,
        _variants: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Error> {
        match self.0 {
            // A unit variant is its name; any other variant a map of one entry, its name to its value.
            Value::String(name) => visitor.visit_enum(name.into_deserializer()),
            Value::Object(map) if map.len() == 1 => visitor.visit_enum(MapAccessDeserializer::new(entries(map))),
            other => Err(de::Error::custom(format_args!("an enum as {other}"))),
        }
    }

    serde::forward_to_deserialize_any! {
        bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string bytes byte_buf unit unit_struct seq tuple
        tuple_struct map struct identifier ignored_any
    }
}

#[cfg(test)]
mod tests {
    use serde::Deserialize;
    use serde_json::json;

    use super::*;

    #[derive(Deserialize, Debug, PartialEq)]
    #[serde(rename_all = "camelCase")]
    struct Numbers {
        value: f32,
        column: u32,
        red: u8,
        nan: f32,
        infinite: f32,
        negative: f64,
        missing: Option<u32>,
    }

    #[test]
    fn a_double_of_javascript_reads_as_the_fields_type_and_the_marks_as_their_doubles() {
        let json = json!({ "value": 2_147_483_648_u64, "column": 4_000_000_u64, "red": 255, "nan": "\u{0}NaN", "infinite": "\u{0}Infinity", "negative": "\u{0}-Infinity" });
        let numbers = Numbers::deserialize(VisitedJson(json)).unwrap();
        assert_eq!(numbers.value.to_bits(), 2_147_483_648_f32.to_bits());
        assert_eq!((numbers.column, numbers.red, numbers.missing), (4_000_000, 255, None));
        assert!(numbers.nan.is_nan());
        assert_eq!((numbers.infinite, numbers.negative), (f32::INFINITY, f64::NEG_INFINITY));
    }

    #[test]
    fn a_number_that_the_field_cannot_hold_is_an_error() {
        let json = json!({ "value": 1, "column": 1.5, "red": 1, "nan": 1, "infinite": 1, "negative": 1 });
        assert!(Numbers::deserialize(VisitedJson(json)).is_err());
        let json = json!({ "value": 1, "column": 1, "red": 256, "nan": 1, "infinite": 1, "negative": 1 });
        assert!(Numbers::deserialize(VisitedJson(json)).is_err());
    }
}
