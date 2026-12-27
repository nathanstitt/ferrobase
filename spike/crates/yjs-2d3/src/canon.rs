//! The canonical reads of a root that the checks compare between the engines and JavaScript (the same form as
//! `js/canon.cjs`): JSON text with sorted object keys and numbers as JavaScript writes them.
use serde_json::Value;

/// JSON text with sorted keys. A number is written as JavaScript's `JSON.stringify` writes it (an integral value
/// with no fraction, else the shortest form), so that `12`, `12.0` and the `arbitrary_precision` text of either
/// compare equal. A value that is not a number (for example the private map of `arbitrary_precision`) stays as it is
/// and does not compare equal to a number.
pub fn canonical(value: &Value) -> String {
    match value {
        Value::Null => "null".to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => match n.as_f64() {
            Some(x) if x.is_finite() && x.fract() == 0.0 && x.abs() < 9.007_199_254_740_992e15 => format!("{x:.0}"),
            Some(x) if x.is_finite() => format!("{x}"),
            _ => format!("\"not-a-js-number:{n}\""),
        },
        Value::String(_) => value.to_string(),
        Value::Array(items) => format!("[{}]", items.iter().map(canonical).collect::<Vec<_>>().join(",")),
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let parts: Vec<String> = keys.into_iter().map(|k| format!("{}:{}", Value::String(k.clone()), canonical(&map[k]))).collect();
            format!("{{{}}}", parts.join(","))
        }
    }
}
