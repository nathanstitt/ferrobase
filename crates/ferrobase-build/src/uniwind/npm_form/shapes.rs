//! The shapes of Lightning CSS 1.0.0-alpha.72 that 1.30.1 (uniwind's npm package, the crate 1.0.0-alpha.67) does not
//! have, in its form.
//!
//! The list is the difference of the two npm packages' `node/ast.d.ts` (npm 1.33.0 is the crate 1.0.0-alpha.72),
//! each shape checked against what 1.30.1 gives (`tests/fixture-css-ast/shapes.css` and `errors.json`):
//!
//! | alpha.72 | 1.30.1 | here |
//! |---|---|---|
//! | `rotate: none` is `"none"` | `{x: 0, y: 0, z: 1, angle: 0deg}` | converted |
//! | `mix-blend-mode`, `print-color-adjust` are parsed properties | custom properties (`-webkit-` in the name) | converted |
//! | the same two unparsed (`var()`) | custom properties | converted |
//! | a property id `print-color-adjust` with `vendor_prefix` | a custom property id (`-webkit-` in the name) | converted |
//! | `container-type: scroll-state` is parsed | an unparsed property | converted |
//! | `:state(x)`, `::highlight(x)` have their own kinds | `custom-function` pseudo-classes and pseudo-elements | converted |
//! | `::search-text`, `::grammar-error`, `::spelling-error` have their own kinds | `custom` pseudo-elements | converted |
//! | the `container` shorthand with `scroll-state` | an unparsed property whose tokens the AST no longer holds | refused |
//! | the rule `@position-try` | an unknown rule whose tokens the AST no longer holds | refused |
//! | `@container` without a condition, `scroll-state()` queries | a parse error | refused |
//! | `@property` with the syntax `<string>` (and its `string` initial value) | a parse error | refused |
//! | the `unknown` media and container condition (only with error recovery, which the form does not use) | none | refused |
//!
//! The d.ts also adds pseudo-element kinds that 1.30.1 already gives in the same form (`::picker()`, `::picker-icon`,
//! `::checkmark`) or as custom ones in both (`:target-current`, `::target-before`, `::target-after`); `shapes.css`
//! shows them equal.
use serde_json::{Map, Value, json};

use super::NpmFormError;

/// The properties that 1.30.1 does not know: it gives them as custom properties, with any vendor prefix in the name.
const CUSTOM_IN_1_30: &[&str] = &["mix-blend-mode", "print-color-adjust"];

/// An ident token of a token list.
fn ident(text: &str) -> Value {
    json!({ "type": "token", "value": { "type": "ident", "value": text } })
}

/// `name` with its vendor prefix (`["webkit"]` gives `-webkit-<name>`), as 1.30.1 names a custom property.
fn prefixed(name: &str, prefixes: Option<&Value>) -> Result<String, NpmFormError> {
    match prefixes.and_then(Value::as_array).map(Vec::as_slice) {
        None | Some([]) => Ok(name.to_string()),
        Some([Value::String(prefix)]) => Ok(format!("-{prefix}-{name}")),
        Some(other) => Err(NpmFormError::Unsupported(format!("the property {name} with the vendor prefixes {other:?}"))),
    }
}

fn custom_property(name: String, tokens: Value) -> Value {
    json!({ "property": "custom", "value": { "name": name, "value": tokens } })
}

/// Converts each shape of the module's list in `value` (the AST as JSON) to the 1.30.1 form, or refuses it.
pub(super) fn to_1_30(value: &mut Value) -> Result<(), NpmFormError> {
    match value {
        Value::Array(items) => {
            for item in items {
                to_1_30(item)?;
            }
        }
        Value::Object(object) => {
            if let Some(replacement) = convert(object)? {
                *value = replacement;
            }
            if let Value::Object(object) = value {
                for child in object.values_mut() {
                    to_1_30(child)?;
                }
            }
        }
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => {}
    }
    Ok(())
}

/// The 1.30.1 form of one node, `None` when it has the same form in both versions.
fn convert(object: &Map<String, Value>) -> Result<Option<Value>, NpmFormError> {
    let text = |key: &str| object.get(key).and_then(Value::as_str);
    let inner = object.get("value");
    let unsupported = |node: &str| Err(NpmFormError::Unsupported(node.to_string()));
    match (text("type"), text("kind")) {
        (Some("position-try"), _) => return unsupported("a @position-try rule"),
        (Some("container"), _) if inner.is_some_and(|v| v.get("rules").is_some() && v.get("condition").is_none_or(Value::is_null)) => {
            return unsupported("a @container rule without a condition");
        }
        (Some("scroll-state"), _) => return unsupported("a scroll-state() container query"),
        (Some("unknown"), _) if inner.is_some_and(Value::is_array) => {
            return unsupported("a media or container condition that does not parse");
        }
        (Some("property"), _) if inner.and_then(|v| v.get("syntax")).is_some_and(has_string_component) => {
            return unsupported("a @property rule with the syntax <string>");
        }
        (Some(kind @ ("pseudo-class" | "pseudo-element")), Some(pseudo)) => return Ok(pseudo_1_30(kind, pseudo, object)),
        _ => {}
    }
    let Some(property) = text("property") else { return Ok(None) };
    Ok(match property {
        "rotate" if inner.and_then(Value::as_str) == Some("none") => {
            Some(json!({ "property": "rotate", "value": { "x": 0, "y": 0, "z": 1, "angle": { "type": "deg", "value": 0 } } }))
        }
        "container-type" if inner.and_then(Value::as_str) == Some("scroll-state") => Some(json!({
            "property": "unparsed",
            "value": { "propertyId": { "property": "container-type" }, "value": [ident("scroll-state")] },
        })),
        "container" if inner.and_then(|v| v.get("containerType")).and_then(Value::as_str) == Some("scroll-state") => {
            return unsupported("the container shorthand with scroll-state");
        }
        "unparsed" => {
            let id = inner.and_then(|v| v.get("propertyId"));
            match id.and_then(|id| id.get("property")).and_then(Value::as_str) {
                Some(name) if CUSTOM_IN_1_30.contains(&name) => {
                    let name = prefixed(name, id.and_then(|id| id.get("vendor_prefix")))?;
                    Some(custom_property(name, inner.and_then(|v| v.get("value")).cloned().unwrap_or(Value::Array(Vec::new()))))
                }
                _ => None,
            }
        }
        name if CUSTOM_IN_1_30.contains(&name) => match inner {
            // A declaration: its value is one keyword.
            Some(Value::String(keyword)) => Some(custom_property(prefixed(name, object.get("vendorPrefix"))?, json!([ident(keyword)]))),
            // A property id (in `transition-property`, `transition`, `@supports`).
            None => Some(json!({ "property": prefixed(name, object.get("vendor_prefix"))? })),
            Some(other) => return Err(NpmFormError::Unknown(format!("the property {name} with the value {other}"))),
        },
        _ => None,
    })
}

/// Whether a `@property` syntax has a `<string>` component.
fn has_string_component(syntax: &Value) -> bool {
    match syntax {
        Value::Object(object) => {
            object.get("kind").and_then(|kind| kind.get("type")).and_then(Value::as_str) == Some("string")
                || object.values().any(has_string_component)
        }
        Value::Array(items) => items.iter().any(has_string_component),
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => false,
    }
}

/// The 1.30.1 form of a pseudo-class or pseudo-element of a kind that alpha.72 added.
fn pseudo_1_30(kind: &str, pseudo: &str, object: &Map<String, Value>) -> Option<Value> {
    let field = |key: &str| object.get(key).and_then(Value::as_str).unwrap_or_default();
    match (kind, pseudo) {
        ("pseudo-class", "state") => {
            Some(json!({ "type": kind, "kind": "custom-function", "name": "state", "arguments": [ident(field("state"))] }))
        }
        ("pseudo-element", "highlight-function") => {
            Some(json!({ "type": kind, "kind": "custom-function", "name": "highlight", "arguments": [ident(field("name"))] }))
        }
        ("pseudo-element", "search-text" | "grammar-error" | "spelling-error") => {
            Some(json!({ "type": kind, "kind": "custom", "name": pseudo }))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_unknown_condition_of_error_recovery_is_refused() {
        // The form parses without error recovery, so the crate never writes it; it is refused in case it does.
        let mut media =
            json!({ "type": "media", "value": { "query": { "mediaQueries": [{ "condition": { "type": "unknown", "value": [] } }] } } });
        let error = to_1_30(&mut media).unwrap_err();
        assert!(error.to_string().contains("condition that does not parse"), "{error}");
    }

    #[test]
    fn a_property_with_two_vendor_prefixes_is_refused() {
        let mut id = json!({ "property": "print-color-adjust", "vendor_prefix": ["webkit", "moz"] });
        assert!(to_1_30(&mut id).unwrap_err().to_string().contains("print-color-adjust"));
    }
}
