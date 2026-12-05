//! The set of values of a key subscription (spec section 9): a `sub` whose filter is "`<field>` is one of
//! `<values>`", whose set the client changes with `keys`.
//!
//! The state of one key subscription is its set: each value with the sequence number of the answer that added
//! it (a commit at or below that number gives no insert or update for the value: the answer holds its rows
//! as they were then), and the byte count of the values' text. No row, no count of rows.
use std::collections::HashMap;

use ferrobase_data::{KeyField, Row, RowId, Value, is_ulid};

use crate::matching::Membership;

/// The longest key field name, in bytes: the longest name that the data crate takes for a measure
/// (`ferrobase_data::MAX_MEASURE_NAME_BYTES`). A longer name is refused before the schema is asked, so that
/// no error message repeats a long text of the client.
const MAX_KEY_FIELD_BYTES: usize = ferrobase_data::MAX_MEASURE_NAME_BYTES;

/// The message of a key field that is not a field name.
pub(crate) const FIELD_NAME_MESSAGE: &str = "the key field must be a field name: ^[a-z][a-z0-9_]*$ and at most 64 bytes";

/// True when `field` can be a field name: `^[a-z][a-z0-9_]*$`, at most `MAX_KEY_FIELD_BYTES` bytes.
pub(crate) fn field_name_ok(field: &str) -> bool {
    let mut chars = field.chars();
    field.len() <= MAX_KEY_FIELD_BYTES && matches!(chars.next(), Some('a'..='z')) && chars.all(|c| matches!(c, 'a'..='z' | '0'..='9' | '_'))
}

/// Why a list of values or a change of a set is refused: the text of an `invalid_keys` error. It names the
/// field or the limit, never a value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Refused(pub(crate) String);

/// The values of a list, each once, in the order of their first place, as row ids.
///
/// # Errors
///
/// A value that is not a ULID.
pub(crate) fn parse_values(field: &str, values: &[String]) -> Result<Vec<RowId>, Refused> {
    let mut seen = std::collections::HashSet::new();
    let mut parsed = Vec::new();
    for value in values {
        if !is_ulid(value) {
            return Err(Refused(format!("each value of the key field \"{field}\" must be a ULID")));
        }
        if seen.insert(value.as_str()) {
            parsed.push(RowId::from(value.as_str()));
        }
    }
    Ok(parsed)
}

/// The limits of one set.
#[derive(Debug, Clone, Copy)]
pub(crate) struct SetLimits {
    /// The most values (`Limits::key_values`).
    pub(crate) values: usize,
    /// The most bytes of value text (`Limits::key_set_bytes`).
    pub(crate) bytes: usize,
}

/// The set of a key subscription.
pub(crate) struct KeySet {
    /// The key field, checked against the schema.
    key: KeyField,
    /// Each value, with the sequence number from which it is live: a commit above it.
    values: HashMap<RowId, u64>,
    /// The bytes of the text of the values.
    bytes: usize,
    /// The `n` of the last `keys` that the server took; `None` before the first.
    last_n: Option<u64>,
}

impl KeySet {
    /// A set of `values`, live after `seq`.
    pub(crate) fn new(key: KeyField, values: &[RowId], seq: u64) -> KeySet {
        let mut set = KeySet { key, values: HashMap::new(), bytes: 0, last_n: None };
        set.join(values, seq);
        set
    }

    /// The key field.
    pub(crate) fn key(&self) -> &KeyField {
        &self.key
    }

    /// The values, in no order.
    pub(crate) fn values(&self) -> Vec<RowId> {
        self.values.keys().cloned().collect()
    }

    /// True when `value` is in the set.
    pub(crate) fn contains(&self, value: &str) -> bool {
        self.values.contains_key(value)
    }

    /// Checks that a set of `values` (each once) fits the limits.
    ///
    /// # Errors
    ///
    /// The limit that the set passes.
    pub(crate) fn check_new(values: &[RowId], limits: SetLimits) -> Result<(), Refused> {
        let bytes = values.iter().map(|value| value.as_str().len()).sum();
        check(values.len(), bytes, limits)
    }

    /// The `n` of the last `keys` that the server took.
    pub(crate) fn last_n(&self) -> Option<u64> {
        self.last_n
    }

    /// The values of `add` that are not in the set after `remove` (each once, in order), when the set after
    /// both fits the limits. Changes nothing.
    ///
    /// # Errors
    ///
    /// The limit that the set would pass.
    pub(crate) fn plan(&self, remove: &[RowId], add: &[RowId], limits: SetLimits) -> Result<Vec<RowId>, Refused> {
        let removed: Vec<&RowId> = remove.iter().filter(|value| self.values.contains_key(value.as_str())).collect();
        let fresh: Vec<RowId> =
            add.iter().filter(|value| !self.values.contains_key(value.as_str()) || remove.contains(value)).cloned().collect();
        let count = self.values.len() - removed.len() + fresh.len();
        let bytes = self.bytes - removed.iter().map(|value| value.as_str().len()).sum::<usize>()
            + fresh.iter().map(|value| value.as_str().len()).sum::<usize>();
        check(count, bytes, limits)?;
        Ok(fresh)
    }

    /// Takes a `keys` with this `n` and removes `remove` at once.
    pub(crate) fn take(&mut self, n: u64, remove: &[RowId]) {
        self.last_n = Some(n);
        for value in remove {
            if self.values.remove(value.as_str()).is_some() {
                self.bytes -= value.as_str().len();
            }
        }
    }

    /// Adds `values` (not in the set), live after `seq`.
    pub(crate) fn join(&mut self, values: &[RowId], seq: u64) {
        for value in values {
            if self.values.insert(value.clone(), seq).is_none() {
                self.bytes += value.as_str().len();
            }
        }
    }

    /// The value of the key field of `row`, when it is text.
    pub(crate) fn value_of<'a>(&self, row: &'a Row) -> Option<&'a str> {
        match row.get(self.key.field()) {
            Some(Value::Text(value)) => Some(value.as_str()),
            _ => None,
        }
    }

    /// Where a row stands for a commit of number `seq`: `In` when its value is live for the commit,
    /// `Pending` when its value joined with an answer at or after the commit, `Out` when its value is not in
    /// the set.
    pub(crate) fn membership(&self, row: &Row, seq: u64) -> Membership {
        match self.value_of(row).and_then(|value| self.values.get(value)) {
            Some(live_after) if seq > *live_after => Membership::In,
            Some(_) => Membership::Pending,
            None => Membership::Out,
        }
    }
}

fn check(count: usize, bytes: usize, limits: SetLimits) -> Result<(), Refused> {
    if count > limits.values {
        return Err(Refused(format!("a key subscription holds at most {} values", limits.values)));
    }
    if bytes > limits.bytes {
        return Err(Refused(format!("a key subscription holds at most {} bytes of values", limits.bytes)));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use ferrobase_data::{CollectionName, PackageName, Schema, test_id};

    use super::*;

    fn key() -> KeyField {
        let schema = Schema::from_compiled(
            &PackageName::parse("app").unwrap(),
            r#"{"formatVersion":3,"collections":{"items":{"fields":{"team":{"type":"text","required":false}},"indexes":[],"rules":{"read":{}}}}}"#,
        )
        .unwrap();
        schema.key_field(&CollectionName::parse("app/items").unwrap(), "id").unwrap()
    }

    fn ids(names: &[&str]) -> Vec<RowId> {
        names.iter().map(|name| RowId::from(test_id(name).as_str())).collect()
    }

    const LIMITS: SetLimits = SetLimits { values: 3, bytes: 1000 };

    #[test]
    fn a_plan_counts_the_set_after_the_remove_and_a_value_removed_and_added_is_new() {
        let set = KeySet::new(key(), &ids(&["a", "b", "c"]), 5);
        assert_eq!(set.plan(&[], &ids(&["a", "d"]), LIMITS), Err(Refused("a key subscription holds at most 3 values".into())));
        assert_eq!(set.plan(&ids(&["c"]), &ids(&["a", "d"]), LIMITS), Ok(ids(&["d"])));
        assert_eq!(set.plan(&ids(&["a"]), &ids(&["a"]), LIMITS), Ok(ids(&["a"])));
        assert_eq!(set.plan(&ids(&["x"]), &[], LIMITS), Ok(Vec::new()));
        assert_eq!(set.bytes, 78);
    }

    #[test]
    fn a_value_is_live_after_the_seq_that_added_it() {
        let mut set = KeySet::new(key(), &ids(&["a"]), 5);
        set.join(&ids(&["b"]), 9);
        let row = |name: &str| Row::from([("id".to_string(), Value::Text(test_id(name)))]);
        assert_eq!([5, 6].map(|seq| set.membership(&row("a"), seq)), [Membership::Pending, Membership::In]);
        assert_eq!([9, 10].map(|seq| set.membership(&row("b"), seq)), [Membership::Pending, Membership::In]);
        assert_eq!(set.membership(&row("c"), 10), Membership::Out);
        set.take(1, &ids(&["a", "z"]));
        assert_eq!((set.membership(&row("a"), 10), set.bytes, set.last_n()), (Membership::Out, 26, Some(1)));
    }

    #[test]
    fn a_field_name_is_checked_without_the_schema() {
        assert!(field_name_ok("team_2") && field_name_ok(&"a".repeat(64)));
        assert!(!field_name_ok("Team") && !field_name_ok("") && !field_name_ok("2a") && !field_name_ok(&"a".repeat(65)));
        assert_eq!(parse_values("team", &[test_id("a"), test_id("a")]), Ok(ids(&["a"])));
        assert_eq!(parse_values("team", &["x".into()]), Err(Refused("each value of the key field \"team\" must be a ULID".into())));
    }
}
