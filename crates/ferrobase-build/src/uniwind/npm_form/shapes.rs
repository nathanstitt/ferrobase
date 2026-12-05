//! The shapes of Lightning CSS 1.0.0-alpha.72 that 1.30.1 (uniwind's npm package, the crate 1.0.0-alpha.67) does not
//! have, in its form.
//!
//! The list is the difference of the two npm packages' `node/ast.d.ts` (npm 1.33.0 is the crate 1.0.0-alpha.72),
//! each shape checked against what 1.30.1 gives (`tests/fixture-css-ast/shapes.css`, `skipped.json` and `errors.json`):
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
//! | the `container` shorthand with `scroll-state` | an unparsed property (the names, `/`, `scroll-state`) | converted |
//! | the rule `@position-try` | an unknown rule; its block is source tokens that the AST no longer holds | converted, with an empty block (uniwind's native processor never reads it) |
//! | `@container` without a condition, `scroll-state()` queries | a parse error | refused |
//! | `@property` with the syntax `<string>` (and its `string` initial value) | a parse error | refused |
//! | the `unknown` media and container condition (only with error recovery, which the form does not use) | none | refused |
//!
//! The d.ts also adds pseudo-element kinds that 1.30.1 already gives in the same form (`::picker()`, `::picker-icon`,
//! `::checkmark`) or as custom ones in both (`:target-current`, `::target-before`, `::target-after`); `shapes.css`
//! shows them equal.
//!
//! A refusal names the shape and the style rule around it (its selectors), so that the app's author finds the rule.
//! 1.30.1 rejects each refused shape, so uniwind's native processor fails on it with Metro too.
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
    convert_in(value, None)
}

/// [`to_1_30`] inside the style rule `rule` (its selectors as CSS text), which a refusal names.
fn convert_in(value: &mut Value, rule: Option<&str>) -> Result<(), NpmFormError> {
    match value {
        Value::Array(items) => {
            for item in items {
                convert_in(item, rule)?;
            }
        }
        Value::Object(object) => {
            match convert(object) {
                Ok(Some(replacement)) => *value = replacement,
                Ok(None) => {}
                Err(NpmFormError::Unsupported(node)) => {
                    let place = rule.map(|rule| format!(" (in the rule {rule})")).unwrap_or_default();
                    return Err(NpmFormError::Unsupported(format!("{node}{place}")));
                }
                Err(other) => return Err(other),
            }
            if let Value::Object(object) = value {
                let label = style_rule_label(object);
                let rule = label.as_deref().or(rule);
                for child in object.values_mut() {
                    convert_in(child, rule)?;
                }
            }
        }
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => {}
    }
    Ok(())
}

/// The selectors of a style rule as CSS text (`.card .title, .x:hover`), or `None` for any other node.
pub(super) fn style_rule_label(object: &Map<String, Value>) -> Option<String> {
    if object.get("type").and_then(Value::as_str) != Some("style") {
        return None;
    }
    let selectors = object.get("value")?.get("selectors")?.as_array()?;
    let text: Vec<String> = selectors.iter().filter_map(Value::as_array).map(|components| selector_text(components)).collect();
    Some(text.join(", "))
}

/// A selector's components as CSS text; a component of a kind that is not written here is `…`.
fn selector_text(components: &[Value]) -> String {
    let mut out = String::new();
    for component in components {
        let field = |key: &str| component.get(key).and_then(Value::as_str).unwrap_or_default();
        match field("type") {
            "class" => out.push_str(&format!(".{}", field("name"))),
            "id" => out.push_str(&format!("#{}", field("name"))),
            "type" => out.push_str(field("name")),
            "universal" => out.push('*'),
            "nesting" => out.push('&'),
            "combinator" => out.push_str(match field("value") {
                "descendant" => " ",
                "child" => " > ",
                "next-sibling" => " + ",
                "later-sibling" => " ~ ",
                _ => " … ",
            }),
            "pseudo-class" => out.push_str(&format!(":{}", field("kind"))),
            "pseudo-element" => out.push_str(&format!("::{}", field("kind"))),
            _ => out.push('…'),
        }
    }
    out
}

/// The 1.30.1 form of one node, `None` when it has the same form in both versions.
fn convert(object: &Map<String, Value>) -> Result<Option<Value>, NpmFormError> {
    let text = |key: &str| object.get(key).and_then(Value::as_str);
    let inner = object.get("value");
    let unsupported = |node: String| Err(NpmFormError::Unsupported(node));
    match (text("type"), text("kind")) {
        (Some("position-try"), _) => return Ok(Some(position_try_1_30(inner))),
        (Some("container"), _) if inner.is_some_and(|v| v.get("rules").is_some() && v.get("condition").is_none_or(Value::is_null)) => {
            return unsupported("a @container rule without a condition".into());
        }
        (Some("scroll-state"), _) => return unsupported("a scroll-state() container query".into()),
        (Some("unknown"), _) if inner.is_some_and(Value::is_array) => {
            return unsupported("a media or container condition that does not parse".into());
        }
        (Some("property"), _) if inner.and_then(|v| v.get("syntax")).is_some_and(has_string_component) => {
            let name = inner.and_then(|v| v.get("name")).and_then(Value::as_str).unwrap_or_default();
            return unsupported(format!("the rule @property {name}, whose syntax is <string>"));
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
            Some(container_1_30(inner.and_then(|v| v.get("name")))?)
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

/// The 1.30.1 form of `container: <names> / scroll-state`: an unparsed property whose tokens are the names with one
/// white space between them, then `/` and `scroll-state`. alpha.67's white-space rule leaves no white space around the
/// delimiter and makes each run of white space one `" "`, so the source's spacing does not change the tokens.
fn container_1_30(name: Option<&Value>) -> Result<Value, NpmFormError> {
    let names: Vec<&str> = match (name.and_then(|n| n.get("type")).and_then(Value::as_str), name.and_then(|n| n.get("value"))) {
        (Some("none"), _) => vec!["none"],
        (Some("names"), Some(Value::Array(names))) => names.iter().filter_map(Value::as_str).collect(),
        _ => return Err(NpmFormError::Unknown(format!("the container name {}", name.cloned().unwrap_or(Value::Null)))),
    };
    let mut tokens = Vec::new();
    for (index, name) in names.iter().enumerate() {
        if index > 0 {
            tokens.push(json!({ "type": "token", "value": { "type": "white-space", "value": " " } }));
        }
        tokens.push(ident(name));
    }
    tokens.push(json!({ "type": "token", "value": { "type": "delim", "value": "/" } }));
    tokens.push(ident("scroll-state"));
    Ok(json!({ "property": "unparsed", "value": { "propertyId": { "property": "container" }, "value": tokens } }))
}

/// The 1.30.1 form of a `@position-try` rule: an unknown rule with its name as the prelude and an empty block.
///
/// 1.30.1 gives the block as source tokens, which the crate's AST no longer holds (it parsed the declarations), so the
/// block is left empty. uniwind's native processor never reads inside the rule (uniwind 1.14.0,
/// `src/bundler/css-processor/processor.ts`):
/// - the `StyleSheet` visitor of `transform` (lines 37-48) gives each top-level rule to `parseRuleRec`, and a nested
///   rule reaches `parseRuleRec` through `parseNestedRule` (lines 265-271), which reads only its `type`;
/// - `parseRuleRec` (lines 245-380) reads nothing of the rule before line 257 (lines 246-255 change its own state),
///   then reads further only a rule whose `type` is `style`, `supports`, `media`, `layer-statement`, `layer-block`,
///   `nested-declarations` or `property` (lines 257, 329, 335, 356, 362, 370, 377); for `unknown` it reads nothing
///   more and returns;
/// - the visitor returns nothing, so Lightning CSS writes no CSS from the AST either.
fn position_try_1_30(inner: Option<&Value>) -> Value {
    let field = |key: &str| inner.and_then(|v| v.get(key)).cloned().unwrap_or(Value::Null);
    json!({
        "type": "unknown",
        "value": {
            "name": "position-try",
            "prelude": [{ "type": "dashed-ident", "value": field("name") }],
            "block": [],
            "loc": field("loc"),
        },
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

    #[test]
    fn a_refusal_names_the_selectors_of_the_style_rule_around_it() {
        let mut rule = json!({ "type": "style", "value": {
            "selectors": [[{ "type": "class", "name": "card" }, { "type": "combinator", "value": "child" }, { "type": "type", "name": "p" }],
                          [{ "type": "id", "name": "x" }, { "type": "pseudo-class", "kind": "hover" }]],
            "rules": [{ "type": "scroll-state", "value": {} }],
        } });
        let error = to_1_30(&mut rule).unwrap_err().to_string();
        assert!(error.contains("scroll-state() container query (in the rule .card > p, #x:hover)"), "{error}");
    }
}
