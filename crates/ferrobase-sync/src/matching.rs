//! Which events a commit gives one subscription. For a collection whose read rule has no `exists`,
//! `event_for` decides each change in memory. For a dependent collection the server queries the rows
//! again, and `diff` compares them with what the client holds.
use std::{
    collections::{BTreeMap, BTreeSet},
    hash::{DefaultHasher, Hasher},
};

use ferrobase_data::{Change, CollectionName, Commit, Expr, OldRow, Row, RowId, User, Value};

use crate::protocol::{Event, ServerMessage};

fn visible(read_rule: Option<&Expr>, filter: Option<&Expr>, user: &User, row: &Row) -> bool {
    // no read rule denies; a filter has no user values, so the user is passed for the rule only
    read_rule.is_some_and(|rule| rule.eval(row, user)) && filter.is_none_or(|f| f.eval(row, user))
}

/// The `id` of a row; an empty id for a row without a text `id`, which a stored row always has.
pub(crate) fn id_of(row: &Row) -> RowId {
    match row.get("id") {
        Some(Value::Text(id)) => RowId::from(id.as_str()),
        _ => RowId::default(),
    }
}

/// The event that `change` makes for a subscription with this read rule and filter, with the row
/// to send (for an insert or an update) and the row's `id`; `None` when the subscription does not see it.
#[must_use]
pub fn event_for(read_rule: Option<&Expr>, filter: Option<&Expr>, user: &User, change: &Change) -> Option<(Event, Option<Row>, RowId)> {
    let after = change.new.as_ref().filter(|row| visible(read_rule, filter, user, row));
    let before = match &change.old {
        OldRow::Absent => false,
        OldRow::Row(old) => visible(read_rule, filter, user, old),
        OldRow::Unreadable { id } => {
            // The old row has a stored value that does not convert, so no rule can say who held it. A
            // collection with no read rule gives no rows, so nobody did. Otherwise each subscription gets
            // the new row when it can see it (a client handles an update of a row it does not hold as an
            // insert), else a delete (a client ignores a delete of a row it does not hold). This tells a
            // subscriber that cannot read the row only that a row with this id existed and is gone.
            read_rule?;
            return Some(match after {
                Some(row) => (Event::Update, Some(row.clone()), id_of(row)),
                None => (Event::Delete, None, id.clone()),
            });
        }
    };
    match (before, after) {
        (false, Some(row)) => Some((Event::Insert, Some(row.clone()), id_of(row))),
        (true, Some(row)) => Some((Event::Update, Some(row.clone()), id_of(row))),
        (true, None) => change.old.row().map(|row| (Event::Delete, None, id_of(row))),
        (false, None) => None,
    }
}

/// A database row as it goes to a client: every snapshot row, every row of a `diff` and every
/// fingerprint goes through this one function. Today it is the row as stored.
#[must_use]
pub fn row_as_sent(row: Row) -> Row {
    row
}

/// A 64-bit hash of a row as sent: of its JSON text, which has every key and value (`_version` too), in
/// key order (a `Row` is sorted). The hasher is `DefaultHasher::new()`: SipHash with fixed keys, so equal
/// rows give equal fingerprints for the life of the process, which is as long as a fingerprint lives.
/// Two different rows give the same fingerprint with a chance of about 2^-64; the update is then lost.
#[must_use]
pub fn fingerprint(row: &Row) -> u64 {
    struct HashWriter<'a>(&'a mut DefaultHasher);
    impl std::io::Write for HashWriter<'_> {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.write(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut hasher = DefaultHasher::new();
    // A row that does not serialize cannot be sent either (the connection then closes), so the hash
    // of what was written before the failure is enough.
    if serde_json::to_writer(HashWriter(&mut hasher), row).is_err() {
        hasher.write_u8(0xff);
    }
    hasher.finish()
}

/// The ids of the rows of `collection` that `commit` changed: inserted, updated or deleted, also a row
/// whose old values do not convert.
#[must_use]
pub fn changed_ids(commit: &Commit, collection: &CollectionName) -> Vec<RowId> {
    commit
        .changes
        .iter()
        .filter(|change| &change.collection == collection)
        .map(|change| match (&change.new, &change.old) {
            (Some(row), _) | (None, OldRow::Row(row)) => id_of(row),
            (None, OldRow::Unreadable { id }) => id.clone(),
            (None, OldRow::Absent) => RowId::default(),
        })
        .collect()
}

/// The numbers of frames that one `diff` made.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DiffCounts {
    /// Rows that the client did not hold.
    pub inserts: usize,
    /// Held rows whose fingerprint changed.
    pub updates: usize,
    /// Held rows that are gone from the result.
    pub deletes: usize,
}

/// Compares the result of a query with `sent` (the ids that the client holds, with the fingerprint of
/// each row as sent), pushes the `change` frames for subscription `sub` with sequence number `seq` to
/// `out`, and updates `sent`. An id of `rows` that `sent` lacks is an `insert`; one whose fingerprint
/// differs is an `update`. A held id that `rows` lacks is a `delete`: among all held ids when `scope` is
/// `None` (`rows` is the whole subscription), or among `scope` only (`rows` is the result of an id query
/// for those ids).
pub fn diff(
    sub: &str,
    seq: u64,
    sent: &mut BTreeMap<RowId, u64>,
    rows: Vec<Row>,
    scope: Option<&BTreeSet<RowId>>,
    out: &mut Vec<ServerMessage>,
) -> DiffCounts {
    let mut counts = DiffCounts::default();
    let mut found = BTreeSet::new();
    for row in rows {
        let row = row_as_sent(row);
        let id = id_of(&row);
        let print = fingerprint(&row);
        found.insert(id.clone());
        let (event, count) = match sent.insert(id, print) {
            None => (Event::Insert, &mut counts.inserts),
            Some(old) if old != print => (Event::Update, &mut counts.updates),
            Some(_) => continue,
        };
        *count += 1;
        out.push(ServerMessage::Change { sub: sub.to_string(), seq, event, row: Some(row), id: None });
    }
    let gone: Vec<RowId> = match scope {
        None => sent.keys().filter(|id| !found.contains(*id)).cloned().collect(),
        Some(ids) => ids.iter().filter(|id| !found.contains(*id) && sent.contains_key(*id)).cloned().collect(),
    };
    for id in gone {
        sent.remove(&id);
        counts.deletes += 1;
        out.push(ServerMessage::Change { sub: sub.to_string(), seq, event: Event::Delete, row: None, id: Some(id) });
    }
    counts
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::Event;

    fn note(private: bool, owner: &str, title: &str) -> Row {
        [
            ("id".to_string(), Value::Text("n1".into())),
            ("title".to_string(), Value::Text(title.into())),
            ("private".to_string(), Value::Bool(private)),
            ("owner".to_string(), Value::Text(owner.into())),
        ]
        .into()
    }

    fn read_rule() -> Expr {
        serde_json::from_str(r#"{"or":[{"eq":[{"field":"private"},{"value":false}]},{"eq":[{"field":"owner"},{"user":"id"}]}]}"#).unwrap()
    }

    fn change(old: Option<Row>, new: Option<Row>) -> Change {
        Change { collection: CollectionName::parse("notes/notes").unwrap(), old: old.map_or(OldRow::Absent, OldRow::Row), new }
    }

    fn bob() -> User {
        User { id: "bob".into(), role: "member".into() }
    }

    #[test]
    fn a_new_visible_row_is_an_insert_and_a_new_hidden_row_is_nothing() {
        let rule = read_rule();
        let visible = event_for(Some(&rule), None, &bob(), &change(None, Some(note(false, "alice", "a"))));
        assert!(matches!(visible, Some((Event::Insert, Some(_), id)) if id == "n1"));
        assert!(event_for(Some(&rule), None, &bob(), &change(None, Some(note(true, "alice", "a")))).is_none());
    }

    /// Review Focus 3.
    #[test]
    fn an_update_that_hides_a_row_is_a_delete_and_one_that_shows_it_is_an_insert() {
        let rule = read_rule();
        let hidden = event_for(Some(&rule), None, &bob(), &change(Some(note(false, "alice", "a")), Some(note(true, "alice", "a"))));
        assert!(matches!(hidden, Some((Event::Delete, None, id)) if id == "n1"));
        let shown = event_for(Some(&rule), None, &bob(), &change(Some(note(true, "alice", "a")), Some(note(false, "alice", "a"))));
        assert!(matches!(shown, Some((Event::Insert, Some(_), _))));
    }

    #[test]
    fn an_update_of_a_visible_row_is_an_update_and_of_a_hidden_row_is_nothing() {
        let rule = read_rule();
        let update = event_for(Some(&rule), None, &bob(), &change(Some(note(false, "alice", "a")), Some(note(false, "alice", "b"))));
        assert!(matches!(update, Some((Event::Update, Some(row), _)) if row["title"] == Value::Text("b".into())));
        assert!(event_for(Some(&rule), None, &bob(), &change(Some(note(true, "alice", "a")), Some(note(true, "alice", "b")))).is_none());
    }

    #[test]
    fn a_deleted_visible_row_is_a_delete() {
        let rule = read_rule();
        assert!(matches!(
            event_for(Some(&rule), None, &bob(), &change(Some(note(false, "alice", "a")), None)),
            Some((Event::Delete, None, _))
        ));
    }

    #[test]
    fn the_filter_and_the_rule_must_both_match() {
        let rule = read_rule();
        let filter: Expr = serde_json::from_str(r#"{"eq":[{"field":"title"},{"value":"a"}]}"#).unwrap();
        let leaves_filter =
            event_for(Some(&rule), Some(&filter), &bob(), &change(Some(note(false, "alice", "a")), Some(note(false, "alice", "b"))));
        assert!(matches!(leaves_filter, Some((Event::Delete, None, _))));
    }

    #[test]
    fn a_collection_with_no_read_rule_gives_no_event() {
        assert!(event_for(None, None, &bob(), &change(None, Some(note(false, "alice", "a")))).is_none());
    }

    fn unreadable(new: Option<Row>) -> Change {
        Change { collection: CollectionName::parse("notes/notes").unwrap(), old: OldRow::Unreadable { id: "n1".into() }, new }
    }

    /// The old row is unknown: whoever may have held the row must lose it, or keep the new row.
    #[test]
    fn an_unreadable_old_row_is_a_delete_for_every_subscriber_unless_the_new_row_is_visible() {
        let rule = read_rule();
        let deleted = event_for(Some(&rule), None, &bob(), &unreadable(None));
        assert!(matches!(&deleted, Some((Event::Delete, None, id)) if id == "n1"), "{deleted:?}");
        let hidden = event_for(Some(&rule), None, &bob(), &unreadable(Some(note(true, "alice", "a"))));
        assert!(matches!(&hidden, Some((Event::Delete, None, id)) if id == "n1"), "{hidden:?}");
        let shown = event_for(Some(&rule), None, &bob(), &unreadable(Some(note(false, "alice", "a"))));
        assert!(matches!(&shown, Some((Event::Update, Some(row), _)) if row["title"] == Value::Text("a".into())), "{shown:?}");
        assert!(event_for(None, None, &bob(), &unreadable(None)).is_none(), "no read rule: nobody held the row");
    }

    fn titled(id: &str, title: &str, version: i64) -> Row {
        [
            ("id".to_string(), Value::Text(id.into())),
            ("title".to_string(), Value::Text(title.into())),
            ("_version".to_string(), Value::Int(version)),
        ]
        .into()
    }

    /// The frames of a diff as (event, id), in order.
    fn frames(out: &[ServerMessage]) -> Vec<(Event, String)> {
        out.iter()
            .map(|frame| match frame {
                ServerMessage::Change { event, row, id, seq: 7, .. } => {
                    let id = id.clone().or_else(|| row.as_ref().map(id_of)).unwrap();
                    (*event, id.to_string())
                }
                other => panic!("unexpected {other:?}"),
            })
            .collect()
    }

    fn held(rows: &[Row]) -> BTreeMap<RowId, u64> {
        rows.iter().map(|row| (id_of(row), fingerprint(row))).collect()
    }

    #[test]
    fn a_full_diff_inserts_new_ids_updates_changed_rows_deletes_missing_ids_and_skips_equal_rows() {
        let mut sent = held(&[titled("a", "x", 1), titled("b", "x", 1), titled("c", "x", 1)]);
        let mut out = Vec::new();
        let rows = vec![titled("a", "x", 1), titled("b", "y", 2), titled("d", "x", 1)];
        let counts = diff("s", 7, &mut sent, rows.clone(), None, &mut out);
        assert_eq!(frames(&out), [(Event::Update, "b".into()), (Event::Insert, "d".into()), (Event::Delete, "c".into())]);
        assert_eq!(counts, DiffCounts { inserts: 1, updates: 1, deletes: 1 });
        assert_eq!(sent, held(&rows));
    }

    /// Visibility can change with no change of the row, and a row can change with the same `_version`:
    /// the fingerprint covers every key and value.
    #[test]
    fn the_fingerprint_changes_with_any_value_and_not_with_nothing() {
        assert_eq!(fingerprint(&titled("a", "x", 1)), fingerprint(&titled("a", "x", 1)));
        assert_ne!(fingerprint(&titled("a", "x", 1)), fingerprint(&titled("a", "y", 1)));
        assert_ne!(fingerprint(&titled("a", "x", 1)), fingerprint(&titled("a", "x", 2)));
        let mut extra = titled("a", "x", 1);
        extra.insert("more".into(), Value::Null);
        assert_ne!(fingerprint(&titled("a", "x", 1)), fingerprint(&extra), "a key more");
    }

    #[test]
    fn an_id_diff_deletes_only_held_ids_of_its_scope() {
        let mut sent = held(&[titled("a", "x", 1), titled("b", "x", 1)]);
        let mut out = Vec::new();
        let scope: BTreeSet<RowId> = ["a".into(), "c".into(), "e".into()].into();
        let counts = diff("s", 7, &mut sent, vec![titled("e", "x", 1)], Some(&scope), &mut out);
        assert_eq!(frames(&out), [(Event::Insert, "e".into()), (Event::Delete, "a".into())], "b is out of scope; c was not held");
        assert_eq!(counts, DiffCounts { inserts: 1, updates: 0, deletes: 1 });
        assert_eq!(sent.keys().map(ToString::to_string).collect::<Vec<_>>(), ["b", "e"]);
    }

    #[test]
    fn the_changed_ids_of_a_commit_are_those_of_its_collection_also_deletes_and_unreadable_rows() {
        let other = CollectionName::parse("notes/other").unwrap();
        let commit = Commit {
            seq: 1,
            changes: vec![
                change(None, Some(note(false, "a", "t"))),
                Change { collection: CollectionName::parse("notes/notes").unwrap(), old: OldRow::Row(titled("gone", "x", 1)), new: None },
                Change {
                    collection: CollectionName::parse("notes/notes").unwrap(),
                    old: OldRow::Unreadable { id: "bad".into() },
                    new: None,
                },
                Change { collection: other, old: OldRow::Absent, new: Some(titled("elsewhere", "x", 1)) },
            ],
        };
        let ids = changed_ids(&commit, &CollectionName::parse("notes/notes").unwrap());
        assert_eq!(ids.iter().map(ToString::to_string).collect::<Vec<_>>(), ["n1", "gone", "bad"]);
    }
}
