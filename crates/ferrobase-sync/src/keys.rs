//! The set of values of a key subscription (spec section 9): a `sub` whose filter is "`<field>` is one of
//! `<values>`", whose set the client changes with `keys`.
//!
//! The state of one key subscription is its set: each value with the sequence number of the answer that added
//! it and the count of the rows of that answer that have the value, and the byte count of the values' text.
//! The row counts free the connection's count of rows when a value leaves the set.
//!
//! A `keyed` answer reads the state at its `seq` S, and the commits that came while its query ran are
//! handled after it. For such a commit at or below S, a row that the `keyed` holds gets no frame (the `keyed`
//! gave the row as it was at S, which includes the commit), and the new values are outside the set for
//! every other row: the client holds such a row only when it had it before the `keyed`. So the set keeps the
//! ids of the rows of each `keyed` until the connection has handled the commit S.
use std::collections::{HashMap, HashSet};

use ferrobase_data::{KeyField, Row, RowId, Value, is_ulid};

use crate::{matching::id_of, protocol::Limit};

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

/// Why a list of values or a change of a set is refused: the content of an `invalid_keys` error. The
/// message names the field or the limit, never a value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Refused {
    pub(crate) message: String,
    /// The limit that refused it; none for a bad field or value.
    pub(crate) limit: Option<Limit>,
}

impl Refused {
    /// A refusal of a bad field or value: it names no limit.
    pub(crate) fn invalid(message: impl Into<String>) -> Self {
        Refused { message: message.into(), limit: None }
    }

    /// A refusal by `limit`.
    pub(crate) fn by(limit: Limit, message: impl Into<String>) -> Self {
        Refused { message: message.into(), limit: Some(limit) }
    }
}

/// The values of a list, each once, in the order of their first place, as row ids.
///
/// # Errors
///
/// A value that is not a ULID.
pub(crate) fn parse_values(field: &str, values: &[String]) -> Result<Vec<RowId>, Refused> {
    let mut seen = HashSet::new();
    let mut parsed = Vec::new();
    for value in values {
        if !is_ulid(value) {
            return Err(Refused::invalid(format!("each value of the key field \"{field}\" must be a ULID")));
        }
        if seen.insert(value.as_str()) {
            parsed.push(RowId::from(value.as_str()));
        }
    }
    Ok(parsed)
}

/// The limits of one set, and of the key values of its connection.
#[derive(Debug, Clone, Copy)]
pub(crate) struct SetLimits {
    /// The most values (`Limits::key_values`). Also the most entries of each list of a `keys` frame.
    pub(crate) values: usize,
    /// The most bytes of value text (`Limits::key_set_bytes`).
    pub(crate) bytes: usize,
    /// The most values of all key subscriptions of the connection (`Limits::connection_key_values`).
    pub(crate) connection: usize,
    /// The values that the other key subscriptions of the connection hold now.
    pub(crate) others: usize,
}

/// Checks the length of each list of a `keys` frame before any other work: each has at most
/// `limits.values` entries (a value given twice counts twice). So the work of one frame is bounded by the
/// limits, not by the size of the frame.
///
/// # Errors
///
/// The bound, when a list passes it.
pub(crate) fn check_lists(add: &[String], remove: &[String], limits: SetLimits) -> Result<(), Refused> {
    if add.len() > limits.values || remove.len() > limits.values {
        return Err(Refused::by(
            Limit::Set,
            format!("a keys frame lists at most {} values in add and at most {} in remove", limits.values, limits.values),
        ));
    }
    Ok(())
}

/// The set of a key subscription.
pub(crate) struct KeySet {
    /// The key field, checked against the schema.
    key: KeyField,
    /// Each value, with the sequence number from which it is live (a commit above it), and the count of
    /// the rows of the answer that added it which have the value.
    values: HashMap<RowId, (u64, usize)>,
    /// The bytes of the text of the values.
    bytes: usize,
    /// The `n` of the last `keys` that the server took; `None` before the first.
    last_n: Option<u64>,
    /// The `seq` of each `keyed` whose commit the connection has not handled yet, with the ids of its rows.
    unsettled: Vec<(u64, HashSet<RowId>)>,
}

impl KeySet {
    /// A set of `values` from the answer `rows` of a `sub`, live after `seq`. The commits at or below `seq`
    /// do not reach the subscription.
    pub(crate) fn new(key: KeyField, values: &[RowId], seq: u64, rows: &[Row]) -> KeySet {
        let mut set = KeySet { key, values: HashMap::new(), bytes: 0, last_n: None, unsettled: Vec::new() };
        set.add(values, seq, rows);
        set
    }

    /// The key field.
    pub(crate) fn key(&self) -> &KeyField {
        &self.key
    }

    /// The count of the values: what the set counts against `Limits::connection_key_values`.
    pub(crate) fn len(&self) -> usize {
        self.values.len()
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

    /// The rows of the answers of the values, summed: what the subscription counts against
    /// `MAX_CONNECTION_ROWS` (`Session::rows_hold`).
    pub(crate) fn rows(&self) -> usize {
        self.values.values().map(|(_, rows)| rows).sum()
    }

    /// The `n` of the last `keys` that the server took.
    pub(crate) fn last_n(&self) -> Option<u64> {
        self.last_n
    }

    /// The values of `add` that are not in the set after `remove` (each once, in order), when the set after
    /// both fits the limits. Changes nothing. The work is linear in the lengths of `remove` and `add`: each
    /// value is looked up once in a hash set or map.
    ///
    /// # Errors
    ///
    /// The limit that the set would pass.
    pub(crate) fn plan(&self, remove: &[RowId], add: &[RowId], limits: SetLimits) -> Result<Vec<RowId>, Refused> {
        let removing: HashSet<&str> = remove.iter().map(RowId::as_str).collect();
        let removed: Vec<&RowId> = remove.iter().filter(|value| self.values.contains_key(value.as_str())).collect();
        let fresh: Vec<RowId> =
            add.iter().filter(|value| !self.values.contains_key(value.as_str()) || removing.contains(value.as_str())).cloned().collect();
        let count = self.values.len() - removed.len() + fresh.len();
        let bytes = self.bytes - removed.iter().map(|value| value.as_str().len()).sum::<usize>()
            + fresh.iter().map(|value| value.as_str().len()).sum::<usize>();
        check(count, bytes, limits)?;
        Ok(fresh)
    }

    /// Takes a `keys` with this `n` and removes `remove` at once. Returns the count of the rows of the
    /// answers that added the removed values, which the subscription and the connection no longer hold.
    pub(crate) fn take(&mut self, n: u64, remove: &[RowId]) -> usize {
        self.last_n = Some(n);
        let mut freed = 0;
        for value in remove {
            if let Some((_, rows)) = self.values.remove(value.as_str()) {
                self.bytes -= value.as_str().len();
                freed += rows;
            }
        }
        freed
    }

    /// Adds `values` (not in the set) with the `rows` of their `keyed`, live after `seq`, and keeps the
    /// ids of the rows until the connection has handled the commit `seq` (see `settle`).
    pub(crate) fn join(&mut self, values: &[RowId], seq: u64, rows: &[Row]) {
        self.add(values, seq, rows);
        self.unsettled.push((seq, rows.iter().map(id_of).collect()));
    }

    fn add(&mut self, values: &[RowId], seq: u64, rows: &[Row]) {
        // Every row of an answer has a value of the answer.
        let mut counts: HashMap<&str, usize> = HashMap::new();
        for row in rows {
            if let Some(value) = self.value_of(row) {
                *counts.entry(value).or_default() += 1;
            }
        }
        for value in values {
            let rows = counts.get(value.as_str()).copied().unwrap_or_default();
            if self.values.insert(value.clone(), (seq, rows)).is_none() {
                self.bytes += value.as_str().len();
            }
        }
    }

    /// Drops the row ids of each `keyed` whose `seq` is at or below `seq`: the connection has handled the
    /// commits up to `seq`.
    pub(crate) fn settle(&mut self, seq: u64) {
        self.unsettled.retain(|(answer, _)| *answer > seq);
    }

    /// True when a `keyed` at or above the commit `seq` holds the row `id`: the commit gives no frame for it.
    pub(crate) fn skips(&self, id: &str, seq: u64) -> bool {
        self.unsettled.iter().any(|(answer, ids)| *answer >= seq && ids.contains(id))
    }

    /// The value of the key field of `row`, when it is text.
    pub(crate) fn value_of<'a>(&self, row: &'a Row) -> Option<&'a str> {
        match row.get(self.key.field()) {
            Some(Value::Text(value)) => Some(value.as_str()),
            _ => None,
        }
    }

    /// True when the value of `row` is live for the commit `seq`. A value whose answer was read at or after
    /// the commit is outside the set for it.
    pub(crate) fn member(&self, row: &Row, seq: u64) -> bool {
        self.value_of(row).and_then(|value| self.values.get(value)).is_some_and(|(live_after, _)| seq > *live_after)
    }
}

fn check(count: usize, bytes: usize, limits: SetLimits) -> Result<(), Refused> {
    if count > limits.values {
        return Err(Refused::by(Limit::Set, format!("a key subscription holds at most {} values", limits.values)));
    }
    if bytes > limits.bytes {
        return Err(Refused::by(Limit::Set, format!("a key subscription holds at most {} bytes of values", limits.bytes)));
    }
    if limits.others.saturating_add(count) > limits.connection {
        return Err(Refused::by(
            Limit::Connection,
            format!("the key subscriptions of a connection hold at most {} values; send unsub or remove values first", limits.connection),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use ferrobase_data::{CollectionName, PackageName, Schema, test_id};

    use super::*;

    fn key() -> KeyField {
        let schema = Schema::from_compiled(
            &PackageName::parse("demo").unwrap(),
            r#"{"formatVersion":7,"collections":{"items":{"fields":{"team":{"type":"text","required":false}},"indexes":[],"rules":{"read":{}}}}}"#,
        )
        .unwrap();
        schema.key_field(&CollectionName::parse("demo/items").unwrap(), "id").unwrap()
    }

    fn ids(names: &[&str]) -> Vec<RowId> {
        names.iter().map(|name| RowId::from(test_id(name).as_str())).collect()
    }

    const LIMITS: SetLimits = SetLimits { values: 3, bytes: 1000, connection: 100, others: 0 };

    #[test]
    fn a_plan_counts_the_set_after_the_remove_and_a_value_removed_and_added_is_new() {
        let set = KeySet::new(key(), &ids(&["a", "b", "c"]), 5, &[]);
        assert_eq!(set.plan(&[], &ids(&["a", "d"]), LIMITS), Err(Refused::by(Limit::Set, "a key subscription holds at most 3 values")));
        assert_eq!(set.plan(&ids(&["c"]), &ids(&["a", "d"]), LIMITS), Ok(ids(&["d"])));
        assert_eq!(set.plan(&ids(&["a"]), &ids(&["a"]), LIMITS), Ok(ids(&["a"])));
        assert_eq!(set.plan(&ids(&["x"]), &[], LIMITS), Ok(Vec::new()));
        assert_eq!(set.bytes, 78);
    }

    fn row(name: &str) -> Row {
        Row::from([("id".to_string(), Value::Text(test_id(name)))])
    }

    #[test]
    fn a_value_is_live_after_the_seq_that_added_it() {
        let mut set = KeySet::new(key(), &ids(&["a"]), 5, &[]);
        set.join(&ids(&["b"]), 9, &[]);
        assert_eq!([5, 6].map(|seq| set.member(&row("a"), seq)), [false, true]);
        assert_eq!([9, 10].map(|seq| set.member(&row("b"), seq)), [false, true]);
        assert!(!set.member(&row("c"), 10));
        set.take(1, &ids(&["a", "z"]));
        assert_eq!((set.member(&row("a"), 10), set.bytes, set.last_n()), (false, 26, Some(1)));
    }

    #[test]
    fn a_removed_value_frees_the_rows_of_the_answer_that_added_it() {
        // The key field is `id`: each row has its own value.
        let mut set = KeySet::new(key(), &ids(&["a", "b"]), 5, &[row("a"), row("b")]);
        set.join(&ids(&["c", "d"]), 9, &[row("c"), row("x")]);
        assert_eq!(set.take(1, &ids(&["a", "z"])), 1);
        assert_eq!(set.take(2, &ids(&["c", "d"])), 1, "x has no value of the answer, and d has no row");
        set.join(&ids(&["c"]), 11, &[row("c")]);
        assert_eq!(set.take(3, &ids(&["b", "c"])), 2);
    }

    #[test]
    fn the_rows_of_a_keyed_are_skipped_up_to_its_seq_until_it_settles() {
        let mut set = KeySet::new(key(), &ids(&["a"]), 5, &[row("a")]);
        assert!(!set.skips(&test_id("a"), 5), "a sub keeps no ids: its commits never reach the set");
        set.join(&ids(&["b"]), 9, &[row("b")]);
        set.join(&ids(&["c"]), 12, &[row("c")]);
        assert_eq!([8, 9, 10].map(|seq| set.skips(&test_id("b"), seq)), [true, true, false]);
        assert!(set.skips(&test_id("c"), 10) && !set.skips(&test_id("a"), 6));
        set.settle(9);
        assert_eq!((set.skips(&test_id("b"), 8), set.skips(&test_id("c"), 10)), (false, true));
        set.settle(12);
        assert!(!set.skips(&test_id("c"), 10));
    }

    #[test]
    fn a_field_name_is_checked_without_the_schema() {
        assert!(field_name_ok("team_2") && field_name_ok(&"a".repeat(64)));
        assert!(!field_name_ok("Team") && !field_name_ok("") && !field_name_ok("2a") && !field_name_ok(&"a".repeat(65)));
        assert_eq!(parse_values("team", &[test_id("a"), test_id("a")]), Ok(ids(&["a"])));
        assert_eq!(parse_values("team", &["x".into()]), Err(Refused::invalid("each value of the key field \"team\" must be a ULID")));
    }
}
