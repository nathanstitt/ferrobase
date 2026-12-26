//! The JSON form of a filter and a rule, in Hasura's spelling: `{"owner": {"_eq": {"_user": "id"}}}`.
//!
//! Only the spelling lives here: the reader builds the `Expr` and `RuleTree` that the rest of the crate
//! already checks, evaluates and compiles to SQL. The writer gives the one canonical form of a tree, and
//! reading the canonical form gives the same tree back.
//!
//! The reader refuses what has no meaning in the grammar (an unknown key, a wrong kind of value, `null`
//! as an operand of a comparison, in a list of `_in` or `_nin`, or in a pair of `_on`, a duplicate key).
//! An is-null test is `_is_null`, which reads as `Expr::IsNull`. The input is read from text into `Json`, never from a
//! `serde_json::Value`: a `Value` keeps only the last entry of a duplicate key, so the reader could not see it. The limits that need the schema or the whole tree
//! (`MAX_NODES`, the fields of the collection, `MAX_EXISTS`) stay with `Expr::check` and `RowRule::check`.
//! A message names a key (a field or an operator), never a literal of the input.
use std::fmt;

use serde::{
    Deserialize, Deserializer,
    de::{self, MapAccess, SeqAccess, Visitor},
};

use crate::{
    expr::{Expr, MAX_LITERALS, SessionField, USER_KEYS},
    names::{CollectionName, short_name_ok},
    rule::{Exists, MAX_PAIRS, NO_OTHER_PAIR, NULL_PAIR, Operand, Resolve, RuleTree, Through, ThroughOperand, UserValue},
    scalar::Scalar,
};

/// A JSON value that keeps the entries of an object in a list, a duplicate key too. The reader refuses
/// an object that has one key twice (`the key "<key>" appears twice`), so a filter in a frame or a rule
/// in a compiled schema is refused with its context, while the frame or the schema still parses. A
/// `serde_json::Value` cannot do this: its map keeps the last entry of a key, so
/// `{"a": {"_eq": 1}, "a": {"_eq": 2}}` would read as one entry.
#[derive(Debug, Clone, PartialEq)]
pub enum Json {
    /// Null, a boolean, a number or text, read by `Scalar`'s rules (an integer above 2^53 stays an integer).
    Literal(Scalar),
    /// A list.
    List(Vec<Json>),
    /// An object, its entries in the order of the text.
    Object(Vec<(String, Json)>),
}

/// The most characters of an input key that a message shows.
const KEY_SHOWN: usize = 64;

/// A key of the input as a message shows it: JSON text (quoted and escaped, so a newline or a NUL is never
/// raw), with at most `KEY_SHOWN` characters of the key and `…` when it is cut. Every message that names a
/// key of the input goes through this, so a refusal is short whatever the input holds.
pub(crate) fn shown_key(key: &str) -> String {
    let mut shown: String = key.chars().take(KEY_SHOWN).collect();
    if shown.len() < key.len() {
        shown.push('…');
    }
    serde_json::Value::String(shown).to_string()
}

/// The key under which serde_json's `arbitrary_precision` feature hands a number to `visit_map`.
const NUMBER_TOKEN: &str = "$serde_json::private::Number";

struct JsonVisitor;

impl JsonVisitor {
    /// A number through `Scalar`'s own rules, so that a filter's literal reads as a literal of the old form did.
    fn number<E: de::Error>(number: serde_json::Number) -> Result<Json, E> {
        Scalar::deserialize(serde_json::Value::Number(number)).map(Json::Literal).map_err(E::custom)
    }
}

impl<'de> Visitor<'de> for JsonVisitor {
    type Value = Json;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a JSON value")
    }

    fn visit_unit<E: de::Error>(self) -> Result<Json, E> {
        Ok(Json::Literal(Scalar::Null))
    }

    fn visit_bool<E: de::Error>(self, value: bool) -> Result<Json, E> {
        Ok(Json::Literal(Scalar::Bool(value)))
    }

    fn visit_i64<E: de::Error>(self, value: i64) -> Result<Json, E> {
        Self::number(value.into())
    }

    fn visit_u64<E: de::Error>(self, value: u64) -> Result<Json, E> {
        Self::number(value.into())
    }

    fn visit_f64<E: de::Error>(self, value: f64) -> Result<Json, E> {
        serde_json::Number::from_f64(value).map_or_else(|| Err(E::custom("a number must be finite")), Self::number)
    }

    fn visit_str<E: de::Error>(self, value: &str) -> Result<Json, E> {
        Ok(Json::Literal(Scalar::Text(value.to_owned())))
    }

    fn visit_string<E: de::Error>(self, value: String) -> Result<Json, E> {
        Ok(Json::Literal(Scalar::Text(value)))
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Json, A::Error> {
        let mut items = Vec::new();
        while let Some(item) = seq.next_element()? {
            items.push(item);
        }
        Ok(Json::List(items))
    }

    /// The entries one by one, a second entry of a key too: the reader refuses it.
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Json, A::Error> {
        let mut entries: Vec<(String, Json)> = Vec::new();
        while let Some(key) = map.next_key::<String>()? {
            if entries.is_empty() && key == NUMBER_TOKEN {
                let text: String = map.next_value()?;
                let number = text.parse::<serde_json::Number>().map_err(de::Error::custom)?;
                return Self::number(number);
            }
            let value = map.next_value()?;
            entries.push((key, value));
        }
        Ok(Json::Object(entries))
    }
}

impl<'de> Deserialize<'de> for Json {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Json, D::Error> {
        deserializer.deserialize_any(JsonVisitor)
    }
}

/// The names of spec section 5.6: Hasura has them, Ferrobase does not yet.
const NOT_SUPPORTED: [&str; 21] = [
    "_like",
    "_nlike",
    "_ilike",
    "_nilike",
    "_similar",
    "_nsimilar",
    "_regex",
    "_nregex",
    "_iregex",
    "_niregex",
    "_contains",
    "_contained_in",
    "_has_key",
    "_has_keys_any",
    "_has_keys_all",
    "_ceq",
    "_cne",
    "_cgt",
    "_clt",
    "_cgte",
    "_clte",
];

/// The tree node of a comparison, from its two operands.
type Comparison = fn(Box<Expr>, Box<Expr>) -> Expr;

/// The comparisons that take one operand, with the tree node of each.
const COMPARISONS: [(&str, Comparison); 6] =
    [("_eq", Expr::Eq), ("_neq", Expr::Ne), ("_gt", Expr::Gt), ("_gte", Expr::Gte), ("_lt", Expr::Lt), ("_lte", Expr::Lte)];

const OPERAND: &str = r#"an operand is a literal, {"_field": name} or {"_user": "id" or "role"}"#;

const USER_KEYS_MESSAGE: &str = r#""_user" takes "id" or "role""#;

const SESSION_KEYS_MESSAGE: &str = r#""_session" takes "mfa", "kind", "package" or "reason""#;

/// The entries of an object, sorted by key as text: the order of `And` does not depend on the text. A
/// key that appears twice is refused.
fn sorted(entries: &[(String, Json)]) -> Result<Vec<&(String, Json)>, String> {
    let mut sorted: Vec<_> = entries.iter().collect();
    sorted.sort_by(|a, b| a.0.cmp(&b.0));
    match sorted.windows(2).find(|pair| pair[0].0 == pair[1].0) {
        Some(pair) => Err(format!("the key {} appears twice", shown_key(&pair[0].0))),
        None => Ok(sorted),
    }
}

/// One part, or `And` of the parts.
fn all(mut parts: Vec<RuleTree>) -> RuleTree {
    if parts.len() == 1 { parts.remove(0) } else { RuleTree::And(parts) }
}

/// Reads a filter or a field rule: a condition with no `_exists`.
///
/// # Errors
///
/// A message that names the first key that does not fit the grammar.
pub fn read_condition(json: &Json) -> Result<Expr, String> {
    read_tree(json, None)?.to_expr().ok_or_else(|| r#"a filter or a field rule cannot use "_exists""#.to_string())
}

/// Reads a row rule. `resolve` turns the name in `_collection` into a collection name.
///
/// # Errors
///
/// A message that names the first key that does not fit the grammar, or the error of `resolve`.
pub(crate) fn read_rule(json: &Json, resolve: &dyn Fn(&str) -> Result<CollectionName, String>) -> Result<RuleTree, String> {
    read_tree(json, Some(resolve))
}

/// `ferrobase_json::from_str::<Json>` then `read_condition`.
///
/// # Errors
///
/// Text that is not JSON (also nesting deeper than serde_json's limit of 128), or a refusal of
/// `read_condition` (a duplicate key among them).
pub fn condition_from_str(text: &str) -> Result<Expr, String> {
    let json: Json = ferrobase_json::from_str(text).map_err(|e| e.to_string())?;
    read_condition(&json)
}

/// A condition: an object whose entries all hold. With no `resolve`, `_exists` is refused.
fn read_tree(json: &Json, resolve: Resolve<'_>) -> Result<RuleTree, String> {
    let Json::Object(entries) = json else { return Err("a condition is an object".into()) };
    let parts = sorted(entries)?.into_iter().map(|(key, value)| read_entry(key, value, resolve)).collect::<Result<Vec<_>, _>>()?;
    Ok(all(parts))
}

fn read_entry(key: &str, value: &Json, resolve: Resolve<'_>) -> Result<RuleTree, String> {
    let list = |value: &Json| match value {
        Json::List(items) => items.iter().map(|item| read_tree(item, resolve)).collect::<Result<Vec<_>, _>>(),
        _ => Err(format!("{} takes a list of conditions", shown_key(key))),
    };
    match key {
        "_and" => list(value).map(RuleTree::And),
        "_or" => list(value).map(RuleTree::Or),
        "_not" => match value {
            Json::Object(_) => Ok(RuleTree::Not(Box::new(read_tree(value, resolve)?))),
            _ => Err(r#""_not" takes a condition"#.into()),
        },
        "_user" => read_user(value).map(RuleTree::Condition),
        "_session" => read_session(value).map(RuleTree::Condition),
        "_exists" => match resolve {
            Some(resolve) => read_exists(value, resolve).map(RuleTree::Exists),
            None => Err(r#"a filter or a field rule cannot use "_exists""#.into()),
        },
        // The body is `{}`: the node takes no argument. Where it may stand is checked with the schema (`check_collection`).
        "_auditTarget" => match (resolve, value) {
            (Some(_), Json::Object(entries)) if entries.is_empty() => Ok(RuleTree::AuditTarget),
            (Some(_), _) => Err(r#""_auditTarget" takes {}"#.into()),
            (None, _) => Err(r#"a filter or a field rule cannot use "_auditTarget""#.into()),
        },
        _ if NOT_SUPPORTED.contains(&key) => Err(format!("{} is not supported", shown_key(key))),
        _ if key.starts_with('_') => Err(format!("{} is not a key of a condition", shown_key(key))),
        _ if !short_name_ok(key) => Err(format!("{} is not a field name", shown_key(key))),
        _ => read_operators(&Expr::Field(key.to_owned()), &format!("the field {}", shown_key(key)), value).map(RuleTree::Condition),
    }
}

/// `{"id": {operators}, "role": {operators}}`: the operators hold for that value of the calling user.
fn read_user(value: &Json) -> Result<Expr, String> {
    let entries = match value {
        Json::Object(entries) if !entries.is_empty() => entries,
        _ => return Err(USER_KEYS_MESSAGE.into()),
    };
    let mut parts = Vec::new();
    for (key, operators) in sorted(entries)? {
        if !USER_KEYS.contains(&key.as_str()) {
            return Err(USER_KEYS_MESSAGE.into());
        }
        parts.push(read_operators(&Expr::User(key.clone()), &format!("the user value {}", shown_key(key)), operators)?);
    }
    Ok(if parts.len() == 1 { parts.remove(0) } else { Expr::And(parts) })
}

/// `{"mfa": {operators}, "kind": {operators}}` (also `package` and `reason`): the operators hold for that value of the
/// session (1c spec section 22a).
fn read_session(value: &Json) -> Result<Expr, String> {
    let entries = match value {
        Json::Object(entries) if !entries.is_empty() => entries,
        _ => return Err(SESSION_KEYS_MESSAGE.into()),
    };
    let mut parts = Vec::new();
    for (key, operators) in sorted(entries)? {
        let Some(field) = SessionField::parse(key) else { return Err(SESSION_KEYS_MESSAGE.into()) };
        parts.push(read_operators(&Expr::Session(field), &format!("the session value {}", shown_key(key)), operators)?);
    }
    Ok(if parts.len() == 1 { parts.remove(0) } else { Expr::And(parts) })
}

/// The operators of one left side (a field or a user value), each a comparison; `And` of them when more than one.
/// `subject` names the left side in a message.
fn read_operators(left: &Expr, subject: &str, value: &Json) -> Result<Expr, String> {
    let Json::Object(operators) = value else { return Err(format!("{subject} takes an object of operators")) };
    if operators.is_empty() {
        return Err(format!("{subject} has no operator"));
    }
    let mut parts =
        sorted(operators)?.into_iter().map(|(operator, operand)| read_operator(left, operator, operand)).collect::<Result<Vec<_>, _>>()?;
    Ok(if parts.len() == 1 { parts.remove(0) } else { Expr::And(parts) })
}

fn read_operator(left: &Expr, operator: &str, value: &Json) -> Result<Expr, String> {
    let left_box = || Box::new(left.clone());
    if let Some((_, node)) = COMPARISONS.iter().find(|(name, _)| *name == operator) {
        if *value == Json::Literal(Scalar::Null) {
            return Err(format!("{} cannot take null; use \"_is_null\"", shown_key(operator)));
        }
        return Ok(node(left_box(), Box::new(read_operand(value)?)));
    }
    match operator {
        // The left side is a field or a user value (`read_user`); a filter refuses the user value later (`check`).
        "_in" | "_nin" => {
            let in_list = Expr::In(left_box(), read_literals(operator, value)?);
            Ok(if operator == "_in" { in_list } else { Expr::Not(Box::new(in_list)) })
        }
        "_is_null" => match value {
            Json::Literal(Scalar::Bool(true)) => Ok(Expr::IsNull(left_box())),
            Json::Literal(Scalar::Bool(false)) => Ok(Expr::Not(Box::new(Expr::IsNull(left_box())))),
            _ => Err(r#""_is_null" takes true or false"#.into()),
        },
        _ if NOT_SUPPORTED.contains(&operator) => Err(format!("{} is not supported", shown_key(operator))),
        _ => Err(format!("{} is not an operator", shown_key(operator))),
    }
}

/// The list of `_in` or `_nin`: literals, no `null`, at most `MAX_LITERALS`.
fn read_literals(operator: &str, value: &Json) -> Result<Vec<Scalar>, String> {
    let message = || format!("{} takes a list of literals", shown_key(operator));
    let Json::List(items) = value else { return Err(message()) };
    if items.len() > MAX_LITERALS {
        return Err(format!("{} takes at most {MAX_LITERALS} literals", shown_key(operator)));
    }
    items
        .iter()
        .map(|item| match item {
            Json::Literal(Scalar::Null) => Err(r#"a list cannot hold null: use "_is_null""#.to_string()),
            Json::Literal(literal) => Ok(literal.clone()),
            _ => Err(message()),
        })
        .collect()
}

/// A literal (`null` too: each caller decides about it), `{"_field": name}` or `{"_user": "id" | "role"}`.
fn read_operand(value: &Json) -> Result<Expr, String> {
    let entry = match value {
        Json::Literal(literal) => return Ok(Expr::Value(literal.clone())),
        Json::Object(entries) if sorted(entries)?.len() == 1 => &entries[0],
        _ => return Err(OPERAND.into()),
    };
    match entry {
        (key, Json::Literal(Scalar::Text(name))) if key == "_field" => {
            if short_name_ok(name) {
                Ok(Expr::Field(name.clone()))
            } else {
                Err(r#"the value of "_field" is not a field name"#.into())
            }
        }
        (key, Json::Literal(Scalar::Text(name))) if key == "_user" && USER_KEYS.contains(&name.as_str()) => Ok(Expr::User(name.clone())),
        (key, _) if key == "_user" => Err(USER_KEYS_MESSAGE.into()),
        (key, Json::Literal(Scalar::Text(name))) if key == "_session" => {
            SessionField::parse(name).map(Expr::Session).ok_or_else(|| SESSION_KEYS_MESSAGE.into())
        }
        (key, _) if key == "_session" => Err(SESSION_KEYS_MESSAGE.into()),
        _ => Err(OPERAND.into()),
    }
}

/// `{"_collection": c, "_on": {"<other field>": operand, ..}}`, and the optional join step `"_through": {"_collection": j,
/// "_on": {"<join field>": {"_other": "<field of c>"} | operand, ..}}`; the pairs in the order of the keys as text.
fn read_exists(value: &Json, resolve: &dyn Fn(&str) -> Result<CollectionName, String>) -> Result<Exists, String> {
    let Json::Object(entries) = value else { return Err(r#""_exists" takes an object with "_collection" and "_on""#.into()) };
    sorted(entries)?;
    if let Some((key, _)) = entries.iter().find(|(key, _)| !["_collection", "_on", "_through"].contains(&key.as_str())) {
        return Err(format!("{} is not a key of \"_exists\"", shown_key(key)));
    }
    let find = |name: &str| entries.iter().find(|(key, _)| key == name).map(|(_, value)| value);
    let (Some(collection), Some(on)) = (find("_collection"), find("_on")) else {
        return Err(r#""_exists" needs "_collection" and "_on""#.into());
    };
    let Json::Literal(Scalar::Text(collection)) = collection else { return Err(r#""_collection" takes a collection name"#.into()) };
    let mut pairs = Vec::new();
    for (key, operand) in pair_entries(on, "\"_on\"")? {
        pairs.push((key.clone(), read_pair_operand(operand)?));
    }
    let through = find("_through").map(|through| read_through(through, resolve)).transpose()?;
    Ok(Exists { collection: resolve(collection)?, pairs, through })
}

/// The entries of an `_on` object, sorted, each key a field name: 1 to `MAX_PAIRS` of them. `name` is how a message
/// names the object.
fn pair_entries<'a>(on: &'a Json, name: &str) -> Result<Vec<&'a (String, Json)>, String> {
    let Json::Object(on) = on else { return Err(format!("{name} takes an object of pairs")) };
    if on.is_empty() || on.len() > MAX_PAIRS {
        return Err(format!("{name} takes 1 to {MAX_PAIRS} pairs"));
    }
    let entries = sorted(on)?;
    if let Some((key, _)) = entries.iter().find(|(key, _)| !short_name_ok(key)) {
        return Err(format!("{} is not a field name", shown_key(key)));
    }
    Ok(entries)
}

/// The value of a pair of `_on`: a field of the row, a user value or a literal that is not null.
fn read_pair_operand(value: &Json) -> Result<Operand, String> {
    match read_operand(value)? {
        Expr::Field(name) => Ok(Operand::Field(name)),
        Expr::User(name) if name == "id" => Ok(Operand::User(UserValue::Id)),
        Expr::User(_) => Ok(Operand::User(UserValue::Role)),
        Expr::Value(Scalar::Null) => Err(NULL_PAIR.into()),
        Expr::Value(literal) => Ok(Operand::Value(literal)),
        _ => Err(OPERAND.into()),
    }
}

/// `{"_collection": j, "_on": {..}}` of a join step. A value of `_on` is `{"_other": name}` (a field of the `exists`
/// collection) or an operand of a pair of `_on`; at least one value is `{"_other": name}`.
fn read_through(value: &Json, resolve: &dyn Fn(&str) -> Result<CollectionName, String>) -> Result<Through, String> {
    let Json::Object(entries) = value else { return Err(r#""_through" takes an object with "_collection" and "_on""#.into()) };
    sorted(entries)?;
    if let Some((key, _)) = entries.iter().find(|(key, _)| key != "_collection" && key != "_on") {
        return Err(format!("{} is not a key of \"_through\"", shown_key(key)));
    }
    let find = |name: &str| entries.iter().find(|(key, _)| key == name).map(|(_, value)| value);
    let (Some(collection), Some(on)) = (find("_collection"), find("_on")) else {
        return Err(r#""_through" needs "_collection" and "_on""#.into());
    };
    let Json::Literal(Scalar::Text(collection)) = collection else { return Err(r#""_collection" takes a collection name"#.into()) };
    let mut pairs = Vec::new();
    for (key, operand) in pair_entries(on, "\"_on\" of \"_through\"")? {
        let operand = match operand {
            Json::Object(other) if other.len() == 1 && other[0].0 == "_other" => match &other[0].1 {
                Json::Literal(Scalar::Text(name)) if short_name_ok(name) => ThroughOperand::Other(name.clone()),
                _ => return Err(r#"the value of "_other" is not a field name"#.into()),
            },
            _ => ThroughOperand::Operand(read_pair_operand(operand)?),
        };
        pairs.push((key.clone(), operand));
    }
    if !pairs.iter().any(|(_, operand)| matches!(operand, ThroughOperand::Other(_))) {
        return Err(NO_OTHER_PAIR.into());
    }
    Ok(Through { collection: resolve(collection)?, pairs })
}

/// Writes the canonical form. An error for a tree that has no JSON form.
///
/// # Errors
///
/// A comparison of two literals, a comparison with a null literal, a list with null, a masked operand,
/// a real that is not finite, or a tree that
/// `Expr::check_shape` would refuse (an operand that is a condition, a condition that is an operand,
/// an `In` whose first part is not a field or a user value, an `IsNull` of a literal or a condition, a user value other
/// than `id` and `role`, a field name that does not match `^[a-z][a-z0-9_]*$`).
pub fn write_condition(expr: &Expr) -> Result<serde_json::Value, String> {
    let list = |items: &[Expr]| items.iter().map(write_condition).collect::<Result<Vec<_>, _>>();
    match expr {
        Expr::And(items) if items.is_empty() => Ok(serde_json::json!({})),
        Expr::And(items) => Ok(serde_json::json!({ "_and": list(items)? })),
        Expr::Or(items) => Ok(serde_json::json!({ "_or": list(items)? })),
        Expr::Not(inner) => match &**inner {
            Expr::In(left, literals) => write_in(left, literals, "_nin"),
            Expr::IsNull(operand) => write_is_null(operand, false),
            _ => Ok(serde_json::json!({ "_not": write_condition(inner)? })),
        },
        Expr::In(left, literals) => write_in(left, literals, "_in"),
        Expr::IsNull(operand) => write_is_null(operand, true),
        Expr::Eq(a, b) => write_comparison(a, b, "_eq", "_eq"),
        Expr::Ne(a, b) => write_comparison(a, b, "_neq", "_neq"),
        Expr::Lt(a, b) => write_comparison(a, b, "_lt", "_gt"),
        Expr::Lte(a, b) => write_comparison(a, b, "_lte", "_gte"),
        Expr::Gt(a, b) => write_comparison(a, b, "_gt", "_lt"),
        Expr::Gte(a, b) => write_comparison(a, b, "_gte", "_lte"),
        Expr::Field(_) | Expr::User(_) | Expr::Session(_) | Expr::Value(_) | Expr::Masked { .. } => Err(NOT_VALID.into()),
    }
}

const NOT_VALID: &str = "the tree is not valid";

const MASKED: &str = "a masked operand has no JSON form";

const NOT_FINITE: &str = "a number that is not finite has no JSON form";

/// The JSON of a literal; an error for a real that is not finite, which JSON cannot hold.
fn write_literal(literal: &Scalar) -> Result<serde_json::Value, String> {
    match literal {
        Scalar::Real(real) if !real.is_finite() => Err(NOT_FINITE.into()),
        _ => serde_json::to_value(literal).map_err(|_| NOT_VALID.to_string()),
    }
}

/// `{left: {operator: value}}` for a field, `{"_user": {key: {operator: value}}}` for a user value.
fn write_entry(left: &Expr, operator: &str, value: serde_json::Value) -> Result<serde_json::Value, String> {
    let operators = serde_json::json!({ operator: value });
    match left {
        Expr::Field(name) => Ok(serde_json::json!({ name: operators })),
        Expr::User(key) => Ok(serde_json::json!({ "_user": { key: operators } })),
        Expr::Session(field) => Ok(serde_json::json!({ "_session": { field.as_str(): operators } })),
        _ => Err(NOT_VALID.into()),
    }
}

/// `{left: {"_is_null": value}}`; the operand is a field or a user value.
fn write_is_null(operand: &Expr, value: bool) -> Result<serde_json::Value, String> {
    match operand {
        Expr::Masked { .. } => Err(MASKED.into()),
        Expr::Field(name) if !short_name_ok(name) => Err(NOT_VALID.into()),
        Expr::User(key) if !USER_KEYS.contains(&key.as_str()) => Err(NOT_VALID.into()),
        Expr::Field(_) | Expr::User(_) | Expr::Session(_) => write_entry(operand, "_is_null", serde_json::Value::Bool(value)),
        _ => Err(NOT_VALID.into()),
    }
}

fn write_in(left: &Expr, literals: &[Scalar], operator: &str) -> Result<serde_json::Value, String> {
    if literals.iter().any(|literal| matches!(literal, Scalar::Null)) {
        return Err("a list with null has no JSON form".into());
    }
    match left {
        Expr::Masked { .. } => Err(MASKED.into()),
        Expr::Field(name) if short_name_ok(name) => {
            write_entry(left, operator, serde_json::Value::Array(literals.iter().map(write_literal).collect::<Result<_, _>>()?))
        }
        Expr::User(key) if USER_KEYS.contains(&key.as_str()) => {
            write_entry(left, operator, serde_json::Value::Array(literals.iter().map(write_literal).collect::<Result<_, _>>()?))
        }
        Expr::Session(_) => {
            write_entry(left, operator, serde_json::Value::Array(literals.iter().map(write_literal).collect::<Result<_, _>>()?))
        }
        _ => Err(NOT_VALID.into()),
    }
}

/// The JSON of an operand on the right; an error for a node that is not an operand.
fn write_operand(operand: &Expr) -> Result<serde_json::Value, String> {
    match operand {
        Expr::Field(name) => Ok(serde_json::json!({ "_field": name })),
        Expr::User(key) => Ok(serde_json::json!({ "_user": key })),
        Expr::Session(field) => Ok(serde_json::json!({ "_session": field.as_str() })),
        Expr::Value(literal) => write_literal(literal),
        _ => Err(NOT_VALID.into()),
    }
}

/// The rank of an operand for the left side of a comparison: a field goes left, else a user value, else a session
/// value, else a literal.
fn left_rank(side: &Expr) -> u8 {
    match side {
        Expr::Field(_) => 0,
        Expr::User(_) => 1,
        Expr::Session(_) => 2,
        _ => 3,
    }
}

/// A comparison: the field goes left, else the user value, else the session value; `turned` is the operator when the
/// sides swap.
fn write_comparison(a: &Expr, b: &Expr, operator: &str, turned: &str) -> Result<serde_json::Value, String> {
    for side in [a, b] {
        match side {
            Expr::Masked { .. } => return Err(MASKED.into()),
            Expr::Field(name) if !short_name_ok(name) => return Err(NOT_VALID.into()),
            Expr::User(key) if !USER_KEYS.contains(&key.as_str()) => return Err(NOT_VALID.into()),
            Expr::Field(_) | Expr::User(_) | Expr::Session(_) | Expr::Value(_) => {}
            _ => return Err(NOT_VALID.into()),
        }
    }
    let (left, right, operator) = match (a, b) {
        (Expr::Value(_), Expr::Value(_)) => return Err("a comparison of two literals has no JSON form".into()),
        _ if left_rank(a) <= left_rank(b) => (a, b, operator),
        _ => (b, a, turned),
    };
    if matches!(right, Expr::Value(Scalar::Null)) {
        return Err("a comparison with null has no JSON form".into());
    }
    write_entry(left, operator, write_operand(right)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn json(text: &str) -> Json {
        serde_json::from_str(text).unwrap()
    }

    fn members() -> CollectionName {
        CollectionName::parse("demo/members").unwrap()
    }

    fn resolve(name: &str) -> Result<CollectionName, String> {
        if name == "members" { Ok(members()) } else { Err(format!("no collection \"{name}\"")) }
    }

    fn rule(text: &str) -> Result<RuleTree, String> {
        read_rule(&json(text), &resolve)
    }

    /// Question 2 of the plan: serde_json gives `visit_map` each entry of a duplicate key when it reads
    /// text (`from_str`, `from_slice`), so `Json` keeps both and the reader refuses the key. A
    /// `serde_json::Value` already keeps only the last entry, so `from_value` cannot see the duplicate:
    /// filters and rules must be read from text.
    #[test]
    fn a_duplicate_key_is_seen_in_text_and_lost_in_a_value() {
        let text = r#"{"a":{"_eq":1},"a":{"_eq":2}}"#;
        let two = |n: i64| ("a".to_string(), Json::Object(vec![("_eq".into(), Json::Literal(Scalar::Int(n)))]));
        assert_eq!(serde_json::from_str::<Json>(text).unwrap(), Json::Object(vec![two(1), two(2)]));
        let from_slice = serde_json::from_slice::<Json>(text.as_bytes()).unwrap();
        let error = read_condition(&from_slice).unwrap_err();
        assert_eq!(error, r#"the key "a" appears twice"#);
        let value: serde_json::Value = serde_json::from_str(text).unwrap();
        let from_value = serde_json::from_value::<Json>(value).unwrap();
        assert_eq!(from_value, json(r#"{"a":{"_eq":2}}"#), "the value kept only the last entry");
    }

    #[test]
    fn a_value_reads_with_its_numbers() {
        let value = serde_json::json!({"a": {"_in": [1, 1.5, 9_007_199_254_740_993_i64, true, null, "x"]}});
        let expected = Json::Object(vec![(
            "a".into(),
            Json::Object(vec![(
                "_in".into(),
                Json::List(vec![
                    Json::Literal(Scalar::Int(1)),
                    Json::Literal(Scalar::Real(1.5)),
                    Json::Literal(Scalar::Int(9_007_199_254_740_993)),
                    Json::Literal(Scalar::Bool(true)),
                    Json::Literal(Scalar::Null),
                    Json::Literal(Scalar::Text("x".into())),
                ]),
            )]),
        )]);
        assert_eq!(serde_json::from_value::<Json>(value.clone()).unwrap(), expected);
        assert_eq!(json(&value.to_string()), expected);
    }

    #[test]
    fn exists_is_read() {
        let exists = |pairs: Vec<(&str, Operand)>| {
            RuleTree::Exists(Exists {
                collection: members(),
                pairs: pairs.into_iter().map(|(k, v)| (k.to_string(), v)).collect(),
                through: None,
            })
        };
        let text = r#"{"_exists":{"_collection":"members","_on":{"user":{"_user":"id"},"project":{"_field":"project"}}}}"#;
        let expected = exists(vec![("project", Operand::Field("project".into())), ("user", Operand::User(UserValue::Id))]);
        assert_eq!(rule(text), Ok(expected.clone()));
        let null = rule(r#"{"_exists":{"_on":{"kind":null,"role":{"_user":"role"}},"_collection":"members"}}"#);
        assert_eq!(null, Err(r#"a pair of "_on" cannot hold a null literal: compare with a field of the row or a user value"#.to_string()));
        let kind = rule(r#"{"_exists":{"_on":{"kind":1,"role":{"_user":"role"}},"_collection":"members"}}"#);
        assert_eq!(kind, Ok(exists(vec![("kind", Operand::Value(Scalar::Int(1))), ("role", Operand::User(UserValue::Role))])));
        let either = format!(r#"{{"_or":[{{"owner":{{"_eq":{{"_user":"id"}}}}}},{text}]}}"#);
        let owner = Expr::Eq(Box::new(Expr::Field("owner".into())), Box::new(Expr::User("id".into())));
        assert_eq!(rule(&either), Ok(RuleTree::Or(vec![RuleTree::Condition(owner.clone()), expected.clone()])));
        let beside = format!(r#"{{"owner":{{"_eq":{{"_user":"id"}}}},"_exists":{}}}"#, &text[11..text.len() - 1]);
        assert_eq!(rule(&beside), Ok(RuleTree::And(vec![expected, RuleTree::Condition(owner)])));
    }

    #[test]
    fn exists_refuses_what_does_not_fit() {
        let refused = |text: &str, message: &str| {
            let error = rule(text).unwrap_err();
            assert!(error.contains(message), "{text}: {error}");
        };
        refused(r#"{"_exists":{"_collection":"members"}}"#, r#""_exists" needs "_collection" and "_on""#);
        refused(r#"{"_exists":{"_on":{"a":1}}}"#, r#""_exists" needs "_collection" and "_on""#);
        refused(r#"{"_exists":{"_collection":"members","_on":{}}}"#, r#""_on" takes 1 to 8 pairs"#);
        let nine = (0..9).map(|n| format!(r#""f{n}":1"#)).collect::<Vec<_>>().join(",");
        refused(&format!(r#"{{"_exists":{{"_collection":"members","_on":{{{nine}}}}}}}"#), r#""_on" takes 1 to 8 pairs"#);
        refused(r#"{"_exists":{"_collection":"members","_on":{"a":1},"_where":{}}}"#, r#""_where" is not a key of "_exists""#);
        refused(r#"{"_exists":{"_collection":1,"_on":{"a":1}}}"#, r#""_collection" takes a collection name"#);
        refused(r#"{"_exists":{"_collection":"members","_on":[]}}"#, r#""_on" takes an object of pairs"#);
        refused(r#"{"_exists":{"_collection":"members","_on":{"A":1}}}"#, r#""A" is not a field name"#);
        refused(r#"{"_exists":{"_collection":"members","_on":{"a":[1]}}}"#, OPERAND);
        refused(r#"{"_exists":{"_collection":"members","_on":{"a":{"_user":"name"}}}}"#, USER_KEYS_MESSAGE);
        refused(r#"{"_exists":[]}"#, r#""_exists" takes an object with "_collection" and "_on""#);
        refused(r#"{"_exists":{"_collection":"nope","_on":{"a":1}}}"#, r#"no collection "nope""#);
        refused(r#"{"_exists":{"_collection":"members","_on":{"a":1,"a":2}}}"#, r#"the key "a" appears twice"#);
        refused(r#"{"_exists":{"_collection":"members","_on":{"a":1},"_on":{"b":1}}}"#, r#"the key "_on" appears twice"#);
        refused(r#"{"_exists":{"_collection":"members","_on":{"a":{"_field":"b","_field":"c"}}}}"#, r#"the key "_field" appears twice"#);
    }

    /// `_through` reads into a join step; `{"_other": name}` is a value only inside `_through._on`.
    #[test]
    fn a_join_step_is_read() {
        let text = r#"{"_exists":{"_collection":"members","_on":{"project":{"_field":"project"}},
            "_through":{"_collection":"members","_on":{"user":{"_user":"id"},"group":{"_other":"group"},"role":"owner"}}}}"#;
        let through = Through {
            collection: members(),
            pairs: vec![
                ("group".into(), ThroughOperand::Other("group".into())),
                ("role".into(), ThroughOperand::Operand(Operand::Value(Scalar::Text("owner".into())))),
                ("user".into(), ThroughOperand::Operand(Operand::User(UserValue::Id))),
            ],
        };
        let expected =
            Exists { collection: members(), pairs: vec![("project".into(), Operand::Field("project".into()))], through: Some(through) };
        assert_eq!(rule(text), Ok(RuleTree::Exists(expected)));
        let refused = |text: &str, message: &str| {
            let error = rule(text).unwrap_err();
            assert!(error.contains(message), "{text}: {error}");
        };
        let step = |body: &str| format!(r#"{{"_exists":{{"_collection":"members","_on":{{"a":1}},"_through":{body}}}}}"#);
        refused(&step(r#"{"_collection":"members","_on":{"a":1}}"#), NO_OTHER_PAIR);
        refused(&step(r#"{"_collection":"members"}"#), r#""_through" needs "_collection" and "_on""#);
        refused(&step(r#"{"_collection":"members","_on":{"a":{"_other":"b"}},"_where":1}"#), r#""_where" is not a key of "_through""#);
        refused(&step("[]"), r#""_through" takes an object with "_collection" and "_on""#);
        refused(&step(r#"{"_collection":"members","_on":{}}"#), r#""_on" of "_through" takes 1 to 8 pairs"#);
        refused(&step(r#"{"_collection":"members","_on":{"a":{"_other":1}}}"#), r#"the value of "_other" is not a field name"#);
        refused(&step(r#"{"_collection":"members","_on":{"a":{"_other":"b"},"c":null}}"#), NULL_PAIR);
        refused(&step(r#"{"_collection":"nope","_on":{"a":{"_other":"b"}}}"#), r#"no collection "nope""#);
        refused(r#"{"_exists":{"_collection":"members","_on":{"a":{"_other":"b"}}}}"#, OPERAND);
        refused(r#"{"a":{"_eq":{"_other":"b"}}}"#, OPERAND);
    }

    #[test]
    fn exists_echoes_a_key_escaped_and_cut() {
        let long = "x".repeat(10_000);
        let beside = format!(r#"{{"_exists":{{"_collection":"members","_on":{{"a":1}},"_{long}":1}}}}"#);
        let pair = format!(r#"{{"_exists":{{"_collection":"members","_on":{{"A{long}":1}}}}}}"#);
        for text in [beside, pair] {
            let error = rule(&text).unwrap_err();
            assert!(error.len() < 200 && error.contains("xxx…\""), "{} bytes: {error}", error.len());
        }
        let error = rule(r#"{"_exists":{"_collection":"members","_on":{"a\nb":1}}}"#).unwrap_err();
        assert!(!error.contains('\n') && error.contains(r#""a\nb" is not a field name"#), "{error:?}");
    }

    #[test]
    fn read_condition_keeps_the_shape_of_the_rule_tree() {
        let text = r#"{"_not":{"_or":[{"a":{"_eq":1}},{"_and":[{"b":{"_eq":2}}]}]},"c":{"_is_null":true}}"#;
        let tree = read_tree(&json(text), None).unwrap();
        let expr = read_condition(&json(text)).unwrap();
        let comparison = |name: &str, value: Scalar| Expr::Eq(Box::new(Expr::Field(name.into())), Box::new(Expr::Value(value)));
        let expected = Expr::And(vec![
            Expr::Not(Box::new(Expr::Or(vec![comparison("a", Scalar::Int(1)), Expr::And(vec![comparison("b", Scalar::Int(2))])]))),
            Expr::IsNull(Box::new(Expr::Field("c".into()))),
        ]);
        assert_eq!(expr, expected);
        assert_eq!(tree.to_expr(), Some(expected));
    }
}
