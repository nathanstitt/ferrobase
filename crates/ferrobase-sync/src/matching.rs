//! Which event, if any, a change is for one subscription.
use ferrobase_data::{Change, Expr, Row, RowId, User, Value};

use crate::protocol::Event;

fn visible(read_rule: Option<&Expr>, filter: Option<&Expr>, user: &User, row: &Row) -> bool {
    // no read rule denies; a filter has no user values, so the user is passed for the rule only
    read_rule.is_some_and(|rule| rule.eval(row, user)) && filter.is_none_or(|f| f.eval(row, user))
}

fn id_of(row: &Row) -> RowId {
    match row.get("id") {
        Some(Value::Text(id)) => RowId::from(id.as_str()),
        _ => RowId::default(),
    }
}

/// The event that `change` makes for a subscription with this read rule and filter, with the row
/// to send (for an insert or an update) and the row's `id`; `None` when the subscription does not see it.
#[must_use]
pub fn event_for(read_rule: Option<&Expr>, filter: Option<&Expr>, user: &User, change: &Change) -> Option<(Event, Option<Row>, RowId)> {
    let before = change.old.as_ref().is_some_and(|row| visible(read_rule, filter, user, row));
    let after = change.new.as_ref().is_some_and(|row| visible(read_rule, filter, user, row));
    match (before, after) {
        (false, true) => change.new.clone().map(|row| (Event::Insert, Some(row.clone()), id_of(&row))),
        (true, true) => change.new.clone().map(|row| (Event::Update, Some(row.clone()), id_of(&row))),
        (true, false) => change.old.as_ref().map(|row| (Event::Delete, None, id_of(row))),
        (false, false) => None,
    }
}

#[cfg(test)]
mod tests {
    use ferrobase_data::{Change, CollectionName, Expr, Row, User, Value};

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
        Change { collection: CollectionName::parse("notes/notes").unwrap(), old, new }
    }

    fn bob() -> User {
        User { id: "bob".into() }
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
}
