//! Row rules: the read, create, update and delete rules of a collection. A row rule is a pure `Expr`, or
//! a tree that also holds `exists` on another collection.
//!
//! The two have two types, so that a rule with `exists` cannot reach the in-memory evaluator: `Expr::eval`
//! takes an `Expr`, and the only way to get one from a `RowRule` is `RowRule::pure`, which gives `None`
//! for a rule with `exists`. A field rule and a client filter are `Expr`s: they cannot hold `exists`.
use std::collections::{BTreeMap, BTreeSet};

use serde::Deserialize;

use crate::{
    expr::{Expr, ExprError, MAX_NODES},
    names::CollectionName,
    scalar::Scalar,
    schema::{Field, FieldType},
};

/// The most `exists` nodes that one rule can have.
pub const MAX_EXISTS: usize = 4;

/// The most pairs that one `exists` can have.
pub const MAX_PAIRS: usize = 8;

/// The alias that a query must give the rule's own table for `RowRule::to_sql`: `FROM "<table>" AS r`.
pub const ROW_ALIAS: &str = "r";

/// A value of the calling user that an `exists` pair can compare.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UserValue {
    /// `{"user": "id"}`.
    Id,
    /// `{"user": "role"}`.
    Role,
}

/// The side of an `exists` pair that is not a field of the other collection.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Operand {
    /// A field of the row that the rule is evaluated on.
    Field(String),
    /// A value of the calling user.
    User(UserValue),
    /// A literal.
    Value(Scalar),
}

/// At least one row of `collection` has, for each pair, the field (the first part) equal to the
/// operand (the second part), by the rule of `Expr::Eq`. The other collection's read rule is not applied.
#[derive(Debug, Clone, PartialEq)]
pub struct Exists {
    /// The other collection.
    pub collection: CollectionName,
    /// The pairs: a field of the other collection, and what it must equal. 1 to `MAX_PAIRS` of them.
    pub pairs: Vec<(String, Operand)>,
}

/// A row rule that holds at least one `exists`: and/or/not over pure conditions and `exists` nodes.
/// It has no in-memory evaluation.
#[derive(Debug, Clone, PartialEq)]
pub enum RuleTree {
    /// A pure condition.
    Condition(Expr),
    /// An `exists` on another collection.
    Exists(Exists),
    /// All parts; true when empty.
    And(Vec<RuleTree>),
    /// Any part; false when empty.
    Or(Vec<RuleTree>),
    /// The negation of a part.
    Not(Box<RuleTree>),
}

/// A read, create, update or delete rule.
#[derive(Debug, Clone, PartialEq)]
pub enum RowRule {
    /// A rule with no `exists`: it evaluates in memory and in SQL.
    Pure(Expr),
    /// A rule with at least one `exists`. `RowRule::new` gives this variant only for such a tree.
    WithExists(RuleTree),
}

impl RuleTree {
    /// The `exists` nodes, in tree order.
    pub(crate) fn exists_nodes(&self) -> Vec<&Exists> {
        match self {
            RuleTree::Condition(_) => Vec::new(),
            RuleTree::Exists(exists) => vec![exists],
            RuleTree::And(items) | RuleTree::Or(items) => items.iter().flat_map(RuleTree::exists_nodes).collect(),
            RuleTree::Not(inner) => inner.exists_nodes(),
        }
    }

    /// The nodes, as `Expr` counts them; an `exists` is 1 node and 3 for each pair (an `eq` of two operands).
    pub(crate) fn node_count(&self) -> usize {
        match self {
            RuleTree::Condition(expr) => expr.node_count(),
            RuleTree::Exists(exists) => 1 + 3 * exists.pairs.len(),
            RuleTree::And(items) | RuleTree::Or(items) => 1 + items.iter().map(RuleTree::node_count).sum::<usize>(),
            RuleTree::Not(inner) => 1 + inner.node_count(),
        }
    }

    /// The same tree as an `Expr`; `None` when it holds an `exists`.
    pub(crate) fn to_expr(&self) -> Option<Expr> {
        Some(match self {
            RuleTree::Condition(expr) => expr.clone(),
            RuleTree::Exists(_) => return None,
            RuleTree::And(items) => Expr::And(items.iter().map(RuleTree::to_expr).collect::<Option<_>>()?),
            RuleTree::Or(items) => Expr::Or(items.iter().map(RuleTree::to_expr).collect::<Option<_>>()?),
            RuleTree::Not(inner) => Expr::Not(Box::new(inner.to_expr()?)),
        })
    }

    /// Each pure condition of the tree.
    pub(crate) fn conditions(&self) -> Vec<&Expr> {
        match self {
            RuleTree::Condition(expr) => vec![expr],
            RuleTree::Exists(_) => Vec::new(),
            RuleTree::And(items) | RuleTree::Or(items) => items.iter().flat_map(RuleTree::conditions).collect(),
            RuleTree::Not(inner) => inner.conditions(),
        }
    }
}

impl RowRule {
    /// The rule of a tree: `Pure` when the tree has no `exists`, else `WithExists`.
    #[must_use]
    pub fn new(tree: RuleTree) -> RowRule {
        match tree.to_expr() {
            Some(expr) => RowRule::Pure(expr),
            None => RowRule::WithExists(tree),
        }
    }

    /// The rule as an `Expr`, for the in-memory evaluator; `None` for a rule with `exists`.
    #[must_use]
    pub fn pure(&self) -> Option<&Expr> {
        match self {
            RowRule::Pure(expr) => Some(expr),
            RowRule::WithExists(_) => None,
        }
    }

    /// The collections that the rule's `exists` nodes name; empty for a pure rule.
    #[must_use]
    pub fn dependencies(&self) -> BTreeSet<CollectionName> {
        match self {
            RowRule::Pure(_) => BTreeSet::new(),
            RowRule::WithExists(tree) => tree.exists_nodes().into_iter().map(|exists| exists.collection.clone()).collect(),
        }
    }

    /// The `exists` nodes; empty for a pure rule.
    fn exists_nodes(&self) -> Vec<&Exists> {
        match self {
            RowRule::Pure(_) => Vec::new(),
            RowRule::WithExists(tree) => tree.exists_nodes(),
        }
    }

    /// The checks that need only the rule's own collection: the size, the number of `exists` and of
    /// pairs, each pure condition (as `Expr::check`), and each field of the row in a pair.
    pub(crate) fn check(&self, fields: &BTreeMap<String, Field>) -> Result<(), String> {
        let tree = match self {
            RowRule::Pure(expr) => return expr.check(fields, true).map_err(|e| e.to_string()),
            RowRule::WithExists(tree) => tree,
        };
        if tree.node_count() > MAX_NODES {
            return Err(ExprError::TooLarge.to_string());
        }
        let nodes = tree.exists_nodes();
        if nodes.len() > MAX_EXISTS {
            return Err(format!("the rule has {} \"_exists\"; at most {MAX_EXISTS}", nodes.len()));
        }
        for condition in tree.conditions() {
            condition.check(fields, true).map_err(|e| e.to_string())?;
        }
        for exists in nodes {
            // The reader of the JSON form refuses such an `_on` first; this is the guard for a tree built in code.
            if exists.pairs.is_empty() || exists.pairs.len() > MAX_PAIRS {
                return Err(format!(
                    "an \"_exists\" on \"{}\" has {} pairs in \"_on\"; it needs 1 to {MAX_PAIRS}",
                    exists.collection,
                    exists.pairs.len()
                ));
            }
            for (_, operand) in &exists.pairs {
                if let Operand::Field(name) = operand {
                    check_field(fields, name, None)?;
                }
            }
        }
        Ok(())
    }

    /// The checks of each `exists` against its collection: it exists, and each field of it in a pair
    /// exists and is not a `json` field. `only` limits the check to the collections that it accepts.
    pub(crate) fn check_targets<'a>(
        &self,
        collection_fields: impl Fn(&CollectionName) -> Option<&'a BTreeMap<String, Field>>,
        only: impl Fn(&CollectionName) -> bool,
    ) -> Result<(), String> {
        for exists in self.exists_nodes() {
            if !only(&exists.collection) {
                continue;
            }
            let Some(fields) = collection_fields(&exists.collection) else {
                return Err(format!("\"_exists\" names the collection \"{}\", which does not exist", exists.collection));
            };
            for (name, _) in &exists.pairs {
                check_field(fields, name, Some(&exists.collection))?;
            }
        }
        Ok(())
    }
}

/// A field in an `exists` pair must exist and must not be a `json` field. `other` is the other
/// collection, for a field of it; `None` for a field of the rule's own row.
fn check_field(fields: &BTreeMap<String, Field>, name: &str, other: Option<&CollectionName>) -> Result<(), String> {
    let whose = other.map(|collection| format!(" of collection \"{collection}\"")).unwrap_or_default();
    match fields.get(name) {
        None => Err(format!("\"_exists\" names the field \"{name}\"{whose}, which does not exist")),
        Some(Field { field_type: FieldType::Json, .. }) => {
            Err(format!("\"_exists\" compares the field \"{name}\"{whose}, a json field; a rule cannot compare it"))
        }
        Some(_) => Ok(()),
    }
}

/// The JSON form of an `exists`: `{"collection": "members", "where": [[{"other": "user"}, {"user": "id"}], ...]}`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CompiledExists {
    collection: String,
    #[serde(rename = "where")]
    pairs: Vec<(OtherField, Operand)>,
}

/// `{"other": name}`: a field of the other collection of an `exists`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OtherField {
    other: String,
}

/// Turns the name of an `exists` collection in the compiled schema into a collection name; `None` for
/// a rule that cannot hold `exists` (a field rule).
pub(crate) type Resolve<'a> = Option<&'a dyn Fn(&str) -> Result<CollectionName, String>>;

/// Reads a rule tree of the compiled schema. `and`, `or`, `not` and `exists` are read here; any other
/// node is read as an `Expr`. With no `resolve`, an `exists` is refused.
pub(crate) fn parse_tree(json: &serde_json::Value, resolve: Resolve<'_>) -> Result<RuleTree, String> {
    let single = json.as_object().filter(|object| object.len() == 1).and_then(|object| object.iter().next());
    match single {
        Some((key, serde_json::Value::Array(items))) if key == "and" || key == "or" => {
            let items = items.iter().map(|item| parse_tree(item, resolve)).collect::<Result<Vec<_>, _>>()?;
            Ok(if key == "and" { RuleTree::And(items) } else { RuleTree::Or(items) })
        }
        Some((key, inner)) if key == "not" => Ok(RuleTree::Not(Box::new(parse_tree(inner, resolve)?))),
        Some((key, body)) if key == "exists" => {
            let Some(resolve) = resolve else { return Err("a field rule cannot use exists".into()) };
            let compiled = CompiledExists::deserialize(body).map_err(|e| format!("exists is not valid: {e}"))?;
            let collection = resolve(&compiled.collection)?;
            Ok(RuleTree::Exists(Exists {
                collection,
                pairs: compiled.pairs.into_iter().map(|(other, operand)| (other.other, operand)).collect(),
            }))
        }
        _ => Expr::deserialize(json).map(RuleTree::Condition).map_err(|e| e.to_string()),
    }
}

/// Reads a row rule of the compiled schema.
pub(crate) fn parse_row_rule(
    json: &serde_json::Value,
    resolve: &dyn Fn(&str) -> Result<CollectionName, String>,
) -> Result<RowRule, String> {
    parse_tree(json, Some(resolve)).map(RowRule::new)
}

/// Reads a field rule of the compiled schema: a pure condition.
pub(crate) fn parse_field_rule(json: &serde_json::Value) -> Result<Expr, String> {
    let tree = parse_tree(json, None)?;
    tree.to_expr().ok_or_else(|| "a field rule cannot use exists".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn members() -> CollectionName {
        CollectionName::parse("app/members").unwrap()
    }

    fn exists(pairs: Vec<(&str, Operand)>) -> RuleTree {
        RuleTree::Exists(Exists {
            collection: members(),
            pairs: pairs.into_iter().map(|(name, operand)| (name.to_string(), operand)).collect(),
        })
    }

    fn literals(count: usize) -> RuleTree {
        let names = ["f0", "f1", "f2", "f3", "f4", "f5", "f6", "f7", "f8"];
        exists(names[..count].iter().map(|name| (*name, Operand::Value(Scalar::Int(1)))).collect())
    }

    /// A message of `check` and `check_targets` names `_exists` and `_on` as the JSON form spells them.
    #[test]
    fn check_messages_use_the_names_of_the_json_form() {
        let fields = BTreeMap::new();
        let message = |tree: RuleTree| RowRule::new(tree).check(&fields).unwrap_err();
        assert_eq!(message(RuleTree::Or(vec![literals(1); 5])), r#"the rule has 5 "_exists"; at most 4"#);
        assert_eq!(message(literals(9)), r#"an "_exists" on "app/members" has 9 pairs in "_on"; it needs 1 to 8"#);
        assert_eq!(message(literals(0)), r#"an "_exists" on "app/members" has 0 pairs in "_on"; it needs 1 to 8"#);
        let own = exists(vec![("user", Operand::Field("nope".into()))]);
        assert_eq!(message(own), r#""_exists" names the field "nope", which does not exist"#);
        let rule = RowRule::new(literals(1));
        assert_eq!(
            rule.check_targets(|_| None, |_| true).unwrap_err(),
            r#""_exists" names the collection "app/members", which does not exist"#
        );
        let json = Field { field_type: FieldType::Json, required: false, default: None, read: None, write: None };
        let json_fields = BTreeMap::from([("f0".to_string(), json)]);
        assert_eq!(
            rule.check_targets(|_| Some(&json_fields), |_| true).unwrap_err(),
            r#""_exists" compares the field "f0" of collection "app/members", a json field; a rule cannot compare it"#
        );
    }
}
