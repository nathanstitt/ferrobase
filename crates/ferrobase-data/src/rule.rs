//! Row rules: the read, create, update and delete rules of a collection. A row rule is a pure `Expr`, or
//! a tree that also holds `_exists` on another collection.
//!
//! The two have two types, so that a rule with `_exists` cannot reach the in-memory evaluator: `Expr::eval`
//! takes an `Expr`, and the only way to get one from a `RowRule` is `RowRule::pure`, which gives `None`
//! for a rule with `_exists`. A field rule and a client filter are `Expr`s: they cannot hold `_exists`.
use std::collections::{BTreeMap, BTreeSet};

use crate::{
    expr::{Expr, ExprError, Folded, MAX_NODES, Truth, is_nan},
    names::CollectionName,
    scalar::{Scalar, User},
    schema::{Field, FieldType},
    wire::{self, Json},
};

/// The most `exists` nodes that one rule can have, as `RuleTree::exists_count` counts them: an `exists` with a join step
/// (`_through`) counts 2. The limit bounds the tables that one rule reads for each row (ruling 49 of plan mail-2).
pub const MAX_EXISTS: usize = 8;

/// The most pairs that one `exists` can have in `_on`, and in `_through._on`.
pub const MAX_PAIRS: usize = 8;

/// The refusal of a null literal in a pair of `_on`, by the reader of the JSON form and by `RowRule::check`.
pub(crate) const NULL_PAIR: &str = r#"a pair of "_on" cannot hold a null literal: compare with a field of the row or a user value"#;

/// The refusal of a join step with no pair that names a field of the `exists` collection: the join would be a cross
/// product. By the reader of the JSON form and by `RowRule::check`.
pub(crate) const NO_OTHER_PAIR: &str = r#"a "_through" needs a pair whose value is {"_other": name}, a field of the "_exists" collection"#;

/// The refusal of a join step on the rule's own collection.
pub(crate) const OWN_JOIN: &str = r#"the collection of "_through" is the rule's own collection; a join step cannot read it"#;

/// The alias that a query must give the rule's own table for `RowRule::to_sql`: `FROM "<table>" AS r`.
pub const ROW_ALIAS: &str = "r";

/// A value of the calling user that an `_exists` pair can compare.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UserValue {
    /// `{"_user": "id"}`.
    Id,
    /// `{"_user": "role"}`.
    Role,
}

/// The side of an `_exists` pair that is not a field of the other collection: in the JSON form, the value
/// of a key of `_on` (`{"_field": name}`, `{"_user": "id" | "role"}` or a literal).
#[derive(Debug, Clone, PartialEq)]
pub enum Operand {
    /// A field of the row that the rule is evaluated on.
    Field(String),
    /// A value of the calling user.
    User(UserValue),
    /// A literal.
    Value(Scalar),
}

/// At least one row of `collection` has, for each pair, the field (the first part) equal to the
/// operand (the second part). The other collection's read rule is not applied. An exists is true or false,
/// never unknown. A pair is null-safe: a null matches a null, and a null does not match a value. A pair does
/// not mean the same as `_eq`; a null literal in a pair is refused. Two values that are not null compare as
/// in `Expr::Eq`.
#[derive(Debug, Clone, PartialEq)]
pub struct Exists {
    /// The other collection.
    pub collection: CollectionName,
    /// The pairs: a field of the other collection, and what it must equal. 1 to `MAX_PAIRS` of them.
    pub pairs: Vec<(String, Operand)>,
    /// The join step, or `None`: with it, the row of `collection` must also have a row of the join collection that
    /// matches the pairs of the step.
    pub through: Option<Through>,
}

/// One join step of an `exists` (`_through` in the JSON form): at least one row of `collection` has, for each pair, the
/// field (the first part) equal to the operand (the second part). An operand can be a field of the `exists` collection
/// ([`ThroughOperand::Other`]); at least one pair has one, so that the join is never a cross product. The pairs are
/// null-safe, as the pairs of [`Exists`]. The join collection is not the rule's own collection.
#[derive(Debug, Clone, PartialEq)]
pub struct Through {
    /// The join collection.
    pub collection: CollectionName,
    /// The pairs: a field of the join collection, and what it must equal. 1 to `MAX_PAIRS` of them.
    pub pairs: Vec<(String, ThroughOperand)>,
}

/// The second part of a pair of a join step.
#[derive(Debug, Clone, PartialEq)]
pub enum ThroughOperand {
    /// A field of the `exists` collection (`{"_other": name}`).
    Other(String),
    /// A field of the row, a value of the user or a literal, as in a pair of `_on`.
    Operand(Operand),
}

impl Exists {
    /// The collections that the node reads: its collection, and the join collection of its step.
    fn collections(&self) -> impl Iterator<Item = &CollectionName> {
        std::iter::once(&self.collection).chain(self.through.iter().map(|through| &through.collection))
    }

    /// What the node counts against [`MAX_EXISTS`]: 2 with a join step, else 1.
    pub(crate) fn weight(&self) -> usize {
        if self.through.is_some() { 2 } else { 1 }
    }

    /// The operands of the pairs that are not a field of the `exists` collection: those of `_on` and of `_through._on`.
    pub(crate) fn operands(&self) -> impl Iterator<Item = &Operand> {
        let through = self.through.iter().flat_map(|through| through.pairs.iter()).filter_map(|(_, operand)| match operand {
            ThroughOperand::Operand(operand) => Some(operand),
            ThroughOperand::Other(_) => None,
        });
        self.pairs.iter().map(|(_, operand)| operand).chain(through)
    }
}

/// A row rule that holds at least one `exists` (or the `_auditTarget` node): and/or/not over pure conditions and `exists`
/// nodes. It has no in-memory evaluation.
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
    /// `{"_auditTarget": {}}`: the read rule of the built-in collection `audit` (design of the audit log, section 5.1). The
    /// row is readable when the user is a superuser, or when the user reads the record that the row is about, under the
    /// read rule of its collection now (for a deleted record with a registered parent: the parent row, under the read rule
    /// of the parent's collection). The SQL compile reads the registered collections from the schema's audit set
    /// (`Schema::audit`). The schema check refuses it everywhere but in the read rule of `audit`.
    AuditTarget,
}

/// The refusal of `_auditTarget` in any rule but the read rule of the built-in collection `audit`.
pub(crate) const AUDIT_TARGET_PLACE: &str = r#""_auditTarget" is allowed only in the read rule of the built-in collection audit"#;

/// A read, create, update or delete rule.
#[derive(Debug, Clone, PartialEq)]
pub enum RowRule {
    /// A rule with no `exists`: it evaluates in memory and in SQL.
    Pure(Expr),
    /// A rule with at least one `exists` or `_auditTarget`. `RowRule::new` gives this variant only for such a tree.
    WithExists(RuleTree),
}

impl RuleTree {
    /// The `exists` nodes, in tree order.
    pub(crate) fn exists_nodes(&self) -> Vec<&Exists> {
        match self {
            RuleTree::Condition(_) | RuleTree::AuditTarget => Vec::new(),
            RuleTree::Exists(exists) => vec![exists],
            RuleTree::And(items) | RuleTree::Or(items) => items.iter().flat_map(RuleTree::exists_nodes).collect(),
            RuleTree::Not(inner) => inner.exists_nodes(),
        }
    }

    /// True when the tree holds an `_auditTarget` node.
    pub(crate) fn holds_audit_target(&self) -> bool {
        match self {
            RuleTree::AuditTarget => true,
            RuleTree::Condition(_) | RuleTree::Exists(_) => false,
            RuleTree::And(items) | RuleTree::Or(items) => items.iter().any(RuleTree::holds_audit_target),
            RuleTree::Not(inner) => inner.holds_audit_target(),
        }
    }

    /// The count of the `exists` nodes against [`MAX_EXISTS`]: a node with a join step counts 2.
    pub(crate) fn exists_count(&self) -> usize {
        self.exists_nodes().into_iter().map(Exists::weight).sum()
    }

    /// The nodes, as `Expr` counts them; an `exists` is 1 node and 3 for each pair (an `eq` of two operands), and its
    /// join step 1 node more and 3 for each of its pairs.
    pub(crate) fn node_count(&self) -> usize {
        match self {
            RuleTree::Condition(expr) => expr.node_count(),
            RuleTree::Exists(exists) => {
                1 + 3 * exists.pairs.len() + exists.through.as_ref().map_or(0, |through| 1 + 3 * through.pairs.len())
            }
            RuleTree::And(items) | RuleTree::Or(items) => 1 + items.iter().map(RuleTree::node_count).sum::<usize>(),
            RuleTree::Not(inner) => 1 + inner.node_count(),
            RuleTree::AuditTarget => 1,
        }
    }

    /// The same tree as an `Expr`; `None` when it holds an `exists` or an `_auditTarget` (both read other tables, so the
    /// rule is dependent).
    pub(crate) fn to_expr(&self) -> Option<Expr> {
        Some(match self {
            RuleTree::Condition(expr) => expr.clone(),
            RuleTree::Exists(_) | RuleTree::AuditTarget => return None,
            RuleTree::And(items) => Expr::And(items.iter().map(RuleTree::to_expr).collect::<Option<_>>()?),
            RuleTree::Or(items) => Expr::Or(items.iter().map(RuleTree::to_expr).collect::<Option<_>>()?),
            RuleTree::Not(inner) => Expr::Not(Box::new(inner.to_expr()?)),
        })
    }

    /// Each pure condition of the tree.
    pub(crate) fn conditions(&self) -> Vec<&Expr> {
        match self {
            RuleTree::Condition(expr) => vec![expr],
            RuleTree::Exists(_) | RuleTree::AuditTarget => Vec::new(),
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

    /// False when the rule reads no row field and is not true for `user`: then no row passes it. Also false for a pure
    /// rule that the shape check refuses (fail closed, as `Expr::to_sql`). A rule that reads a row field, or that has an
    /// `exists` or an `_auditTarget`, gives true: its answer depends on rows.
    #[must_use]
    pub fn can_pass(&self, user: &User) -> bool {
        self.pure().is_none_or(|expr| match expr.fold_user(user) {
            Folded::Known(truth) => truth == Truth::True,
            // `fold_user` also gives this for a tree that fails the check.
            Folded::Row => expr.check_shape().is_ok(),
        })
    }

    /// The rule as an `Expr`, for the in-memory evaluator; `None` for a rule with `exists`.
    #[must_use]
    pub fn pure(&self) -> Option<&Expr> {
        match self {
            RowRule::Pure(expr) => Some(expr),
            RowRule::WithExists(_) => None,
        }
    }

    /// The collections that the rule's `exists` nodes name, with the join collection of each join step; empty for a pure
    /// rule. A change of a row of one of them can change which rows the rule allows: a sync server queries the rule's
    /// collection again at that commit, so a user that the change revokes loses the rows then.
    ///
    /// The tables of an `_auditTarget` come from the audit set of a schema, so they are not here: use
    /// `Schema::read_dependencies`, which adds them.
    #[must_use]
    pub fn dependencies(&self) -> BTreeSet<CollectionName> {
        self.exists_nodes().into_iter().flat_map(Exists::collections).cloned().collect()
    }

    /// True when the rule holds an `_auditTarget` node: its rows follow the audit set of the schema.
    #[must_use]
    pub fn holds_audit_target(&self) -> bool {
        match self {
            RowRule::Pure(_) => false,
            RowRule::WithExists(tree) => tree.holds_audit_target(),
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
    /// pairs, each pure condition (as `Expr::check`), each field of the row in a pair, and no null literal in a pair.
    pub(crate) fn check(&self, fields: &BTreeMap<String, Field>) -> Result<(), String> {
        let tree = match self {
            RowRule::Pure(expr) => return expr.check(fields, true).map_err(|e| e.to_string()),
            RowRule::WithExists(tree) => tree,
        };
        if tree.node_count() > MAX_NODES {
            return Err(ExprError::TooLarge.to_string());
        }
        let count = tree.exists_count();
        if count > MAX_EXISTS {
            return Err(format!("the rule has {count} \"_exists\" (one with \"_through\" counts 2); at most {MAX_EXISTS}"));
        }
        let nodes = tree.exists_nodes();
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
            if let Some(through) = &exists.through {
                if through.pairs.is_empty() || through.pairs.len() > MAX_PAIRS {
                    return Err(format!(
                        "an \"_exists\" on \"{}\" has {} pairs in \"_through\"; it needs 1 to {MAX_PAIRS}",
                        exists.collection,
                        through.pairs.len()
                    ));
                }
                if !through.pairs.iter().any(|(_, operand)| matches!(operand, ThroughOperand::Other(_))) {
                    return Err(NO_OTHER_PAIR.into());
                }
            }
            for operand in exists.operands() {
                match operand {
                    Operand::Field(name) => check_field(fields, name, None)?,
                    // A row field that is null at run time is not refused: it matches a null of the other table.
                    Operand::Value(Scalar::Null) => return Err(NULL_PAIR.into()),
                    Operand::Value(value) if is_nan(value) => return Err(ExprError::NanLiteral.to_string()),
                    Operand::User(_) | Operand::Value(_) => {}
                }
            }
        }
        Ok(())
    }

    /// The checks of each `exists` against its collection: it exists, and each field of it in a pair
    /// exists and is not a `json` field. For a join step: the join collection is not `own` (the rule's own collection),
    /// it exists, each field of it in a pair exists and is not a `json` field, and so is each field of the `exists`
    /// collection that a pair names (`_other`). `only` limits the check to the collections that it accepts.
    pub(crate) fn check_targets<'a>(
        &self,
        own: &CollectionName,
        collection_fields: impl Fn(&CollectionName) -> Option<&'a BTreeMap<String, Field>>,
        only: impl Fn(&CollectionName) -> bool,
    ) -> Result<(), String> {
        let fields_of = |collection: &CollectionName, key: &str| {
            collection_fields(collection).ok_or_else(|| format!("\"{key}\" names the collection \"{collection}\", which does not exist"))
        };
        for exists in self.exists_nodes() {
            if let Some(through) = &exists.through {
                if through.collection == *own {
                    return Err(OWN_JOIN.into());
                }
                if only(&through.collection) {
                    let fields = fields_of(&through.collection, "_through")?;
                    for (name, _) in &through.pairs {
                        check_field(fields, name, Some(&through.collection))?;
                    }
                }
            }
            if !only(&exists.collection) {
                continue;
            }
            let fields = fields_of(&exists.collection, "_exists")?;
            for (name, _) in &exists.pairs {
                check_field(fields, name, Some(&exists.collection))?;
            }
            let others = exists.through.iter().flat_map(|through| &through.pairs).filter_map(|(_, operand)| match operand {
                ThroughOperand::Other(name) => Some(name),
                ThroughOperand::Operand(_) => None,
            });
            for name in others {
                check_field(fields, name, Some(&exists.collection))?;
            }
            let Some(through) = exists.through.as_ref().filter(|through| only(&through.collection)) else { continue };
            let join_fields = fields_of(&through.collection, "_through")?;
            for (join, operand) in &through.pairs {
                let ThroughOperand::Other(other) = operand else { continue };
                if !cannot_be_null(join_fields, join) && !cannot_be_null(fields, other) {
                    return Err(format!(
                        "a pair of \"_through\" compares the field \"{join}\" of collection \"{}\" with the field \"{other}\" of collection \"{}\", and neither is required; one side must be required, so that null never matches null",
                        through.collection, exists.collection
                    ));
                }
            }
        }
        Ok(())
    }
}

/// True when the field cannot hold null: `id`, or a `required` field. A pair of a join step with `_other` needs one
/// such side: the pairs are null-safe, so two null columns would match (`NULL IS NULL`) and allow the row.
pub(crate) fn cannot_be_null(fields: &BTreeMap<String, Field>, name: &str) -> bool {
    name == "id" || fields.get(name).is_some_and(|field| field.required)
}

/// A field in an `exists` pair must exist and must not be a `json` field. `other` is the other
/// collection, for a field of it; `None` for a field of the rule's own row.
fn check_field(fields: &BTreeMap<String, Field>, name: &str, other: Option<&CollectionName>) -> Result<(), String> {
    let whose = other.map_or_default(|collection| format!(" of collection \"{collection}\""));
    match fields.get(name) {
        None => Err(format!("\"_exists\" names the field \"{name}\"{whose}, which does not exist")),
        Some(Field { field_type: FieldType::Json, .. }) => {
            Err(format!("\"_exists\" compares the field \"{name}\"{whose}, a json field; a rule cannot compare it"))
        }
        Some(_) => Ok(()),
    }
}

/// Turns the name in `_collection` of the compiled schema into a collection name; `None` for a rule that
/// cannot hold `_exists` (a field rule, a filter).
pub(crate) type Resolve<'a> = Option<&'a dyn Fn(&str) -> Result<CollectionName, String>>;

/// Reads a row rule of the compiled schema (see `wire::read_rule`).
pub(crate) fn parse_row_rule(json: &Json, resolve: &dyn Fn(&str) -> Result<CollectionName, String>) -> Result<RowRule, String> {
    wire::read_rule(json, resolve).map(RowRule::new)
}

/// Reads a field rule of the compiled schema: a pure condition, so `_exists` is refused (`a filter or a
/// field rule cannot use "_exists"`).
pub(crate) fn parse_field_rule(json: &Json) -> Result<Expr, String> {
    wire::read_condition(json)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A compiled schema holds no tree that the shape check refuses; `can_pass` still fails closed on one.
    #[test]
    fn can_pass_is_false_for_a_rule_that_fails_the_shape_check() {
        let user = crate::test_user("u1", "member");
        let one = || Box::new(Expr::Value(Scalar::Int(1)));
        // A condition where an operand must be.
        let bad = Expr::Eq(Box::new(Expr::And(vec![])), one());
        assert!(!RowRule::Pure(bad).can_pass(&user));
        // The twin: the same shape with operands passes.
        assert!(RowRule::Pure(Expr::Eq(one(), one())).can_pass(&user));
    }

    fn members() -> CollectionName {
        CollectionName::parse("demo/members").unwrap()
    }

    fn exists(pairs: Vec<(&str, Operand)>) -> RuleTree {
        RuleTree::Exists(Exists {
            collection: members(),
            pairs: pairs.into_iter().map(|(name, operand)| (name.to_string(), operand)).collect(),
            through: None,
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
        assert_eq!(message(RuleTree::Or(vec![literals(1); 9])), r#"the rule has 9 "_exists" (one with "_through" counts 2); at most 8"#);
        assert_eq!(message(literals(9)), r#"an "_exists" on "demo/members" has 9 pairs in "_on"; it needs 1 to 8"#);
        assert_eq!(message(literals(0)), r#"an "_exists" on "demo/members" has 0 pairs in "_on"; it needs 1 to 8"#);
        let own = exists(vec![("user", Operand::Field("nope".into()))]);
        assert_eq!(message(own), r#""_exists" names the field "nope", which does not exist"#);
        let rule = RowRule::new(literals(1));
        let notes = CollectionName::parse("demo/notes").unwrap();
        assert_eq!(
            rule.check_targets(&notes, |_| None, |_| true).unwrap_err(),
            r#""_exists" names the collection "demo/members", which does not exist"#
        );
        let json =
            Field { field_type: FieldType::Json, required: false, default: None, read: None, write: None, derived: false, max_bytes: None };
        let json_fields = BTreeMap::from([("f0".to_string(), json)]);
        assert_eq!(
            rule.check_targets(&notes, |_| Some(&json_fields), |_| true).unwrap_err(),
            r#""_exists" compares the field "f0" of collection "demo/members", a json field; a rule cannot compare it"#
        );
    }

    /// A join step built in code: `check` counts it as 2, needs 1 to `MAX_PAIRS` pairs and a pair with `_other`; the
    /// tree has one more `exists` weight for each step.
    #[test]
    fn check_guards_a_join_step_built_in_code() {
        let fields = BTreeMap::new();
        let step = |pairs: Vec<(&str, ThroughOperand)>| {
            let RuleTree::Exists(mut exists) = literals(1) else { panic!("an exists") };
            let pairs = pairs.into_iter().map(|(name, operand)| (name.to_string(), operand)).collect();
            exists.through = Some(Through { collection: CollectionName::parse("demo/groups").unwrap(), pairs });
            RuleTree::Exists(exists)
        };
        let other = || ThroughOperand::Other("f0".into());
        let literal = || ThroughOperand::Operand(Operand::Value(Scalar::Int(1)));
        let message = |tree: RuleTree| RowRule::new(tree).check(&fields).err();
        assert_eq!(message(step(vec![("g", other())])), None);
        let nine: Vec<_> =
            ["a", "b", "c", "d", "e", "f", "g", "h"].into_iter().map(|name| (name, literal())).chain([("i", other())]).collect();
        let too_many = r#"an "_exists" on "demo/members" has 9 pairs in "_through"; it needs 1 to 8"#;
        assert_eq!(message(step(nine)).as_deref(), Some(too_many));
        let none = r#"an "_exists" on "demo/members" has 0 pairs in "_through"; it needs 1 to 8"#;
        assert_eq!(message(step(vec![])).as_deref(), Some(none));
        assert_eq!(message(step(vec![("g", literal())])).as_deref(), Some(NO_OTHER_PAIR));
        let null = ThroughOperand::Operand(Operand::Value(Scalar::Null));
        assert_eq!(message(step(vec![("g", other()), ("h", null)])).as_deref(), Some(NULL_PAIR));
        assert_eq!(message(RuleTree::Or(vec![step(vec![("g", other())]); 4])), None);
        let five = RuleTree::Or(vec![step(vec![("g", other())]); 5]);
        assert_eq!(message(five).as_deref(), Some(r#"the rule has 10 "_exists" (one with "_through" counts 2); at most 8"#));
        let own = RowRule::new(step(vec![("g", other())]));
        let groups = CollectionName::parse("demo/groups").unwrap();
        assert_eq!(own.check_targets(&groups, |_| None, |_| true).unwrap_err(), OWN_JOIN);
        let missing = own.check_targets(&CollectionName::parse("demo/notes").unwrap(), |_| None, |_| true).unwrap_err();
        assert_eq!(missing, r#""_through" names the collection "demo/groups", which does not exist"#);
    }
}
