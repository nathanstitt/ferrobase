//! Which events a commit gives one subscription. For a collection whose read rule has no `exists`,
//! `event_for` decides each change in memory. For a dependent collection the server queries the rows
//! again, and `diff` compares them with what the client holds.
//!
//! A row goes to a user projected (`Collection::project`): without the fields that the user may not
//! read. Both paths compare rows by their VISIBLE CONTENT: for a collection with field read rules, the
//! projected row without `_version`, so that a write that changes only fields the user cannot read sends
//! that user nothing (its copy then keeps an older `_version`). For a collection without field read
//! rules, the whole row with `_version`, as before: every write of a visible row is an update. A `derived` field is
//! in no row that a user gets: no user reads it. A write of only it is an update too (spec 17: the text write is a
//! row change), so that the client has the new `_version`.
use std::{
    collections::{BTreeMap, BTreeSet},
    hash::{DefaultHasher, Hasher},
};

use ferrobase_data::{Change, Collection, CollectionName, Commit, Expr, OldRow, Row, RowId, RowRule, User, Value};

use crate::protocol::{Event, ServerMessage};

/// The `id` of a row; an empty id for a row without a text `id`, which a stored row always has.
pub(crate) fn id_of(row: &Row) -> RowId {
    match row.get("id") {
        Some(Value::Text(id)) => RowId::from(id.as_str()),
        _ => RowId::default(),
    }
}

/// The event that `change` makes for a subscription to `collection` (whose read rule must be pure) with
/// this filter, with the row to send (for an insert or an update, projected for `user` by `row_as_sent`)
/// and the row's `id`; `None` when the subscription does not see it, and when the row stays visible and
/// its visible content (see the module) does not change. `filter` must be the MASKED filter
/// (`Collection::masked_filter`): it is evaluated on the full rows and must not see a hidden value; the
/// read rule sees the real values.
#[must_use]
pub fn event_for(collection: &Collection, filter: Option<&Expr>, user: &User, change: &Change) -> Option<(Event, Option<Row>, RowId)> {
    // A filter has no user values, so the user is passed for the rule only.
    event_with(collection, user, change, |row| filter.is_none_or(|f| f.eval(row, user)))
}

/// `event_for` with the subscription's own test of a row (`member`), which is not asked for a row that
/// the user may not read.
pub(crate) fn event_with(
    collection: &Collection,
    user: &User,
    change: &Change,
    member: impl Fn(&Row) -> bool,
) -> Option<(Event, Option<Row>, RowId)> {
    let read_rule = collection.rules.read.as_ref().and_then(RowRule::pure);
    // No read rule denies.
    let visible = |row: &Row| read_rule.is_some_and(|rule| rule.eval(row, user)) && member(row);
    let sent = |row: &Row| Some(row_as_sent(collection, user, row));
    let after = change.new.as_ref().filter(|row| visible(row));
    let before = match &change.old {
        OldRow::Absent => false,
        OldRow::Row(old) => visible(old),
        OldRow::Unreadable { id } => {
            // The old row has a stored value that does not convert, so no rule can say who held it. A
            // collection with no read rule gives no rows, so nobody did. Otherwise each subscription gets
            // the new row when it can see it (a client handles an update of a row it does not hold as an
            // insert), else a delete (a client ignores a delete of a row it does not hold). This tells a
            // subscriber that cannot read the row only that a row with this id existed and is gone.
            read_rule?;
            return Some(match after {
                Some(row) => (Event::Update, sent(row), id_of(row)),
                None => (Event::Delete, None, id.clone()),
            });
        }
    };
    match (before, after) {
        (false, Some(row)) => Some((Event::Insert, sent(row), id_of(row))),
        (true, Some(row)) => {
            if !collection.hides_fields() {
                return Some((Event::Update, Some(row.clone()), id_of(row)));
            }
            let new = row_as_sent(collection, user, row);
            let old = change.old.row().map(|old| row_as_sent(collection, user, old));
            if old.is_some_and(|old| same_visible_content(&old, &new)) && !derived_changed(collection, change.old.row(), row) {
                return None;
            }
            Some((Event::Update, Some(new), id_of(row)))
        }
        (true, None) => change.old.row().map(|row| (Event::Delete, None, id_of(row))),
        (false, None) => None,
    }
}

/// True when a `derived` field of the full rows differs.
fn derived_changed(collection: &Collection, old: Option<&Row>, new: &Row) -> bool {
    old.is_some_and(|old| collection.fields.iter().any(|(name, field)| field.derived && old.get(name) != new.get(name)))
}

/// True when two projected rows are equal apart from `_version`.
fn same_visible_content(a: &Row, b: &Row) -> bool {
    fn content(row: &Row) -> impl Iterator<Item = (&String, &Value)> {
        row.iter().filter(|(key, _)| key.as_str() != "_version")
    }
    content(a).eq(content(b))
}

/// The row of a change as it goes to `user` in a `change` frame of the in-memory path: projected
/// (`Collection::project`). Give it the FULL row of the commit. A collection that hides no field
/// (`Collection::hides_fields`: no field read rule and no `derived` field) gives the row as it is. The rows
/// of `Database::query` and `Database::query_ids` (snapshots and the `diff` of a dependent collection) are
/// projected by the data layer and do not go through this.
#[must_use]
pub fn row_as_sent(collection: &Collection, user: &User, row: &Row) -> Row {
    if collection.hides_fields() { collection.project(row, user) } else { row.clone() }
}

/// A 64-bit hash of the visible content of a row as sent (see the module): of its JSON text, which has
/// every key and value in key order (a `Row` is sorted), and `_version` only when `collection` has no
/// field read rule. The hasher is `DefaultHasher::new()`: SipHash with fixed keys, so equal rows give
/// equal fingerprints for the life of the process, which is as long as a fingerprint lives. Two different
/// rows give the same fingerprint with a chance of about 2^-64; the update is then lost.
#[must_use]
pub fn fingerprint(collection: &Collection, row: &Row) -> u64 {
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
    let without_version;
    let ruled = collection.fields.values().any(|field| field.read.is_some());
    let content = if ruled && row.contains_key("_version") {
        without_version = row.iter().filter(|(key, _)| key.as_str() != "_version").map(|(k, v)| (k.clone(), v.clone())).collect::<Row>();
        &without_version
    } else {
        row
    };
    // A row that does not serialize cannot be sent either (the connection then closes), so the hash
    // of what was written before the failure is enough.
    if serde_json::to_writer(HashWriter(&mut hasher), content).is_err() {
        hasher.write_u8(0xff);
    }
    hasher.finish()
}

/// The id of the row of a change: of the new row, else of the old one.
pub(crate) fn change_id(change: &Change) -> RowId {
    match (&change.new, &change.old) {
        (Some(row), _) | (None, OldRow::Row(row)) => id_of(row),
        (None, OldRow::Unreadable { id }) => id.clone(),
        (None, OldRow::Absent) => RowId::default(),
    }
}

/// The ids of the rows of `collection` that `commit` changed: inserted, updated or deleted, also a row
/// whose old values do not convert.
#[must_use]
pub fn changed_ids(commit: &Commit, collection: &CollectionName) -> Vec<RowId> {
    commit.changes.iter().filter(|change| &change.collection == collection).map(change_id).collect()
}

/// Changes the held fingerprint of each row of `collection` (with the address `name`) whose `derived` field `commit`
/// changed, so that the next `diff` that reads the row sends it as an `update`: with a field read rule the fingerprint
/// has no `_version`, and no projected row holds a derived field (spec 17).
pub(crate) fn expire_derived(collection: &Collection, name: &CollectionName, commit: &Commit, sent: &mut BTreeMap<RowId, u64>) {
    let changed: BTreeSet<RowId> = commit
        .changes
        .iter()
        .filter(|change| &change.collection == name)
        .filter(|change| change.new.as_ref().is_some_and(|new| derived_changed(collection, change.old.row(), new)))
        .map(change_id)
        .collect();
    for id in changed {
        if let Some(print) = sent.get_mut(&id) {
            *print = !*print;
        }
    }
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

/// Compares the result of a query of `collection` (rows that the query projected already) with `sent`
/// (the ids that the client holds, with the `fingerprint` of each row as sent), pushes the `change` frames for subscription `sub` with sequence number `seq` to
/// `out`, and updates `sent`. An id of `rows` that `sent` lacks is an `insert`; one whose fingerprint
/// differs is an `update`. A held id that `rows` lacks is a `delete`: among all held ids when `scope` is
/// `None` (`rows` is the whole subscription), or among `scope` only (`rows` is the result of an id query
/// for those ids).
pub fn diff(
    collection: &Collection,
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
        let id = id_of(&row);
        let print = fingerprint(collection, &row);
        found.insert(id.clone());
        let (event, count) = match sent.insert(id, print) {
            None => (Event::Insert, &mut counts.inserts),
            Some(old) if old != print => (Event::Update, &mut counts.updates),
            Some(_) => continue,
        };
        *count += 1;
        out.push(ServerMessage::Change { sub: sub.to_string(), seq, event, row: Some(row), id: None, expanded: None });
    }
    let gone: Vec<RowId> = match scope {
        None => sent.keys().filter(|id| !found.contains(*id)).cloned().collect(),
        Some(ids) => ids.iter().filter(|id| !found.contains(*id) && sent.contains_key(*id)).cloned().collect(),
    };
    for id in gone {
        sent.remove(&id);
        counts.deletes += 1;
        out.push(ServerMessage::Change { sub: sub.to_string(), seq, event: Event::Delete, row: None, id: Some(id), expanded: None });
    }
    counts
}

#[cfg(test)]
mod tests {
    use ferrobase_data::test_id;

    use super::*;
    use crate::protocol::Event;

    fn note(private: bool, owner: &str, title: &str) -> Row {
        [
            ("id".to_string(), Value::Text(test_id("n1"))),
            ("title".to_string(), Value::Text(title.into())),
            ("private".to_string(), Value::Bool(private)),
            ("owner".to_string(), Value::Text(owner.into())),
        ]
        .into()
    }

    /// `notes/notes`: readable when not private or owned; with `salary_rule`, a `salary` field readable by the owner.
    fn notes(read: bool, salary_rule: bool) -> Collection {
        let rule = r#"{"_or":[{"private":{"_eq":false}},{"owner":{"_eq":{"_user":"id"}}}]}"#;
        let salary = if salary_rule { r#","read":{"owner":{"_eq":{"_user":"id"}}}"# } else { "" };
        let json = format!(
            r#"{{"formatVersion":7,"collections":{{"notes":{{"fields":{{"title":{{"type":"text","required":false}},"private":{{"type":"bool","required":false}},"owner":{{"type":"text","required":false}},"salary":{{"type":"int","required":false{salary}}}}},"indexes":[],"rules":{{"read":{},"create":null,"update":null,"delete":null}}}}}}}}"#,
            if read { rule } else { "null" }
        );
        let schema = ferrobase_data::Schema::from_compiled(&ferrobase_data::PackageName::parse("notes").unwrap(), &json).unwrap();
        schema.collections[&CollectionName::parse("notes/notes").unwrap()].clone()
    }

    fn plain() -> Collection {
        notes(true, false)
    }

    fn change(old: Option<Row>, new: Option<Row>) -> Change {
        Change {
            collection: CollectionName::parse("notes/notes").unwrap(),
            old: old.map_or(OldRow::Absent, OldRow::Row),
            new,
            by_record: true,
        }
    }

    fn bob() -> User {
        ferrobase_data::test_user(test_id("bob"), "member")
    }

    #[test]
    fn a_new_visible_row_is_an_insert_and_a_new_hidden_row_is_nothing() {
        let visible = event_for(&plain(), None, &bob(), &change(None, Some(note(false, &test_id("alice"), "a"))));
        assert!(matches!(visible, Some((Event::Insert, Some(_), id)) if id == test_id("n1").as_str()));
        assert!(event_for(&plain(), None, &bob(), &change(None, Some(note(true, &test_id("alice"), "a")))).is_none());
    }

    /// Review Focus 3.
    #[test]
    fn an_update_that_hides_a_row_is_a_delete_and_one_that_shows_it_is_an_insert() {
        let hidden =
            event_for(&plain(), None, &bob(), &change(Some(note(false, &test_id("alice"), "a")), Some(note(true, &test_id("alice"), "a"))));
        assert!(matches!(hidden, Some((Event::Delete, None, id)) if id == test_id("n1").as_str()));
        let shown =
            event_for(&plain(), None, &bob(), &change(Some(note(true, &test_id("alice"), "a")), Some(note(false, &test_id("alice"), "a"))));
        assert!(matches!(shown, Some((Event::Insert, Some(_), _))));
    }

    #[test]
    fn an_update_of_a_visible_row_is_an_update_and_of_a_hidden_row_is_nothing() {
        let update = event_for(
            &plain(),
            None,
            &bob(),
            &change(Some(note(false, &test_id("alice"), "a")), Some(note(false, &test_id("alice"), "b"))),
        );
        assert!(matches!(update, Some((Event::Update, Some(row), _)) if row["title"] == Value::Text("b".into())));
        assert!(
            event_for(&plain(), None, &bob(), &change(Some(note(true, &test_id("alice"), "a")), Some(note(true, &test_id("alice"), "b"))))
                .is_none()
        );
    }

    fn paid(owner: &str, salary: i64, version: i64) -> Row {
        let mut row = note(false, owner, "a");
        row.insert("salary".into(), Value::Int(salary));
        row.insert("_version".into(), Value::Int(version));
        row
    }

    #[test]
    fn with_a_field_read_rule_a_change_of_a_hidden_field_only_is_nothing_and_a_frame_carries_the_projected_row() {
        let ruled = notes(true, true);
        let hidden_change = change(Some(paid(&test_id("alice"), 1, 1)), Some(paid(&test_id("alice"), 2, 2)));
        assert!(event_for(&ruled, None, &bob(), &hidden_change).is_none());
        let alice = ferrobase_data::test_user(test_id("alice"), "member");
        let seen = event_for(&ruled, None, &alice, &hidden_change);
        assert!(
            matches!(&seen, Some((Event::Update, Some(row), _)) if row["salary"] == Value::Int(2) && row["_version"] == Value::Int(2)),
            "{seen:?}"
        );
        // the owner moves to bob: bob gains the key with no other visible change
        let moved = event_for(&ruled, None, &bob(), &change(Some(paid(&test_id("alice"), 1, 1)), Some(paid(&test_id("bob"), 1, 2))));
        assert!(matches!(&moved, Some((Event::Update, Some(row), _)) if row["salary"] == Value::Int(1)), "{moved:?}");
        let inserted = event_for(&ruled, None, &bob(), &change(None, Some(paid(&test_id("alice"), 1, 1))));
        assert!(matches!(&inserted, Some((Event::Insert, Some(row), _)) if !row.contains_key("salary")), "{inserted:?}");
        // without field read rules every write of a visible row is an update, as before
        assert!(matches!(event_for(&plain(), None, &bob(), &hidden_change), Some((Event::Update, Some(_), _))));
    }

    #[test]
    fn with_a_field_read_rule_the_fingerprint_leaves_out_the_version() {
        let ruled = notes(true, true);
        assert_eq!(fingerprint(&ruled, &titled(&test_id("a"), "x", 1)), fingerprint(&ruled, &titled(&test_id("a"), "x", 2)));
        assert_ne!(fingerprint(&ruled, &titled(&test_id("a"), "x", 1)), fingerprint(&ruled, &titled(&test_id("a"), "y", 1)));
        assert_ne!(fingerprint(&plain(), &titled(&test_id("a"), "x", 1)), fingerprint(&plain(), &titled(&test_id("a"), "x", 2)));
    }

    /// Spec 17: the path that queries rows again also sends a write of only a derived field.
    #[test]
    fn with_only_a_derived_field_the_fingerprint_has_the_version() {
        let json = r#"{"formatVersion":7,"collections":{"notes":{"fields":{"title":{"type":"text","required":false},"body_text":{"type":"text","required":false,"derived":true}},"indexes":[],"rules":{"read":{},"create":null,"update":null,"delete":null}}}}"#;
        let schema = ferrobase_data::Schema::from_compiled(&ferrobase_data::PackageName::parse("notes").unwrap(), json).unwrap();
        let derived = &schema.collections[&CollectionName::parse("notes/notes").unwrap()];
        assert_ne!(fingerprint(derived, &titled(&test_id("a"), "x", 1)), fingerprint(derived, &titled(&test_id("a"), "x", 2)));
    }

    #[test]
    fn a_deleted_visible_row_is_a_delete() {
        assert!(matches!(
            event_for(&plain(), None, &bob(), &change(Some(note(false, &test_id("alice"), "a")), None)),
            Some((Event::Delete, None, _))
        ));
    }

    #[test]
    fn the_filter_and_the_rule_must_both_match() {
        let filter: Expr = serde_json::from_str(r#"{"title":{"_eq":"a"}}"#).unwrap();
        let leaves_filter = event_for(
            &plain(),
            Some(&filter),
            &bob(),
            &change(Some(note(false, &test_id("alice"), "a")), Some(note(false, &test_id("alice"), "b"))),
        );
        assert!(matches!(leaves_filter, Some((Event::Delete, None, _))));
    }

    #[test]
    fn a_collection_with_no_read_rule_gives_no_event() {
        assert!(event_for(&notes(false, false), None, &bob(), &change(None, Some(note(false, &test_id("alice"), "a")))).is_none());
    }

    fn unreadable(new: Option<Row>) -> Change {
        Change {
            collection: CollectionName::parse("notes/notes").unwrap(),
            old: OldRow::Unreadable { id: test_id("n1").into() },
            new,
            by_record: true,
        }
    }

    /// The old row is unknown: whoever may have held the row must lose it, or keep the new row.
    #[test]
    fn an_unreadable_old_row_is_a_delete_for_every_subscriber_unless_the_new_row_is_visible() {
        let deleted = event_for(&plain(), None, &bob(), &unreadable(None));
        assert!(matches!(&deleted, Some((Event::Delete, None, id)) if id == test_id("n1").as_str()), "{deleted:?}");
        let hidden = event_for(&plain(), None, &bob(), &unreadable(Some(note(true, &test_id("alice"), "a"))));
        assert!(matches!(&hidden, Some((Event::Delete, None, id)) if id == test_id("n1").as_str()), "{hidden:?}");
        let shown = event_for(&plain(), None, &bob(), &unreadable(Some(note(false, &test_id("alice"), "a"))));
        assert!(matches!(&shown, Some((Event::Update, Some(row), _)) if row["title"] == Value::Text("a".into())), "{shown:?}");
        assert!(event_for(&notes(false, false), None, &bob(), &unreadable(None)).is_none(), "no read rule: nobody held the row");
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
        rows.iter().map(|row| (id_of(row), fingerprint(&plain(), row))).collect()
    }

    #[test]
    fn a_full_diff_inserts_new_ids_updates_changed_rows_deletes_missing_ids_and_skips_equal_rows() {
        let mut sent = held(&[titled(&test_id("a"), "x", 1), titled(&test_id("b"), "x", 1), titled(&test_id("c"), "x", 1)]);
        let mut out = Vec::new();
        let rows = vec![titled(&test_id("a"), "x", 1), titled(&test_id("b"), "y", 2), titled(&test_id("d"), "x", 1)];
        let counts = diff(&plain(), "s", 7, &mut sent, rows.clone(), None, &mut out);
        assert_eq!(frames(&out), [(Event::Update, test_id("b")), (Event::Insert, test_id("d")), (Event::Delete, test_id("c"))]);
        assert_eq!(counts, DiffCounts { inserts: 1, updates: 1, deletes: 1 });
        assert_eq!(sent, held(&rows));
    }

    /// Visibility can change with no change of the row, and a row can change with the same `_version`:
    /// the fingerprint covers every key and value.
    #[test]
    fn the_fingerprint_changes_with_any_value_and_not_with_nothing() {
        assert_eq!(fingerprint(&plain(), &titled(&test_id("a"), "x", 1)), fingerprint(&plain(), &titled(&test_id("a"), "x", 1)));
        assert_ne!(fingerprint(&plain(), &titled(&test_id("a"), "x", 1)), fingerprint(&plain(), &titled(&test_id("a"), "y", 1)));
        assert_ne!(fingerprint(&plain(), &titled(&test_id("a"), "x", 1)), fingerprint(&plain(), &titled(&test_id("a"), "x", 2)));
        let mut extra = titled(&test_id("a"), "x", 1);
        extra.insert("more".into(), Value::Null);
        assert_ne!(fingerprint(&plain(), &titled(&test_id("a"), "x", 1)), fingerprint(&plain(), &extra), "a key more");
    }

    #[test]
    fn an_id_diff_deletes_only_held_ids_of_its_scope() {
        let mut sent = held(&[titled(&test_id("a"), "x", 1), titled(&test_id("b"), "x", 1)]);
        let mut out = Vec::new();
        let scope: BTreeSet<RowId> = [test_id("a").into(), test_id("c").into(), test_id("e").into()].into();
        let counts = diff(&plain(), "s", 7, &mut sent, vec![titled(&test_id("e"), "x", 1)], Some(&scope), &mut out);
        assert_eq!(frames(&out), [(Event::Insert, test_id("e")), (Event::Delete, test_id("a"))], "b is out of scope; c was not held");
        assert_eq!(counts, DiffCounts { inserts: 1, updates: 0, deletes: 1 });
        assert_eq!(sent.keys().map(ToString::to_string).collect::<Vec<_>>(), [test_id("b"), test_id("e")]);
    }

    #[test]
    fn the_changed_ids_of_a_commit_are_those_of_its_collection_also_deletes_and_unreadable_rows() {
        let other = CollectionName::parse("notes/other").unwrap();
        let commit = Commit {
            seq: 1,
            changes: vec![
                change(None, Some(note(false, &test_id("a"), "t"))),
                Change {
                    collection: CollectionName::parse("notes/notes").unwrap(),
                    old: OldRow::Row(titled(&test_id("gone"), "x", 1)),
                    new: None,
                    by_record: true,
                },
                Change {
                    collection: CollectionName::parse("notes/notes").unwrap(),
                    old: OldRow::Unreadable { id: test_id("bad").into() },
                    new: None,
                    by_record: true,
                },
                Change { collection: other, old: OldRow::Absent, new: Some(titled(&test_id("elsewhere"), "x", 1)), by_record: true },
            ],
            origin: ferrobase_data::Origin::new(String::new(), None),
            authority: ferrobase_data::HookAuthority::Full,
        };
        let ids = changed_ids(&commit, &CollectionName::parse("notes/notes").unwrap());
        assert_eq!(ids.iter().map(ToString::to_string).collect::<Vec<_>>(), [test_id("n1"), test_id("gone"), test_id("bad")]);
    }
}
