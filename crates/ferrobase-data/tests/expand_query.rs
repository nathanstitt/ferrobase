//! The rows of an expansion (spec section 6.4): `Database::query_expanded` and `Database::query_children`
//! on fixed data. Each node's rows pass the read rule of their own collection and lose the fields that
//! the user may not read; a back node keeps the first `cap` readable children of each parent by id and
//! marks a parent with more; everything comes from one read transaction.
use std::sync::atomic::{AtomicBool, Ordering};

use ferrobase_data::{
    Children, Database, Direction, ExpandError, ExpandPlan, ExpandedSnapshot, Expr, Extent, MAX_BACK_RELATION_ROWS, MAX_EXPANDED_BYTES,
    MAX_SNAPSHOT_ROWS, NodeRows, Nulls, Op, OrderTerm, QueryError, Row, RowId, Scalar, User, Value, WindowEnd,
};

#[path = "support/expand_fixture.rs"]
mod expand_fixture;
mod support;

use expand_fixture::{id, name, name_of, open, put, text, user};
use ferrobase_data::test_id;

/// Teams `t1` and `t2`; alice is a member of `t1`, nobody of `t2`.
/// Authors: `a1` (alice's, public, team `t1`), `a2` (bob's, private, team `t2`), `a3` (bob's, public, no team).
/// Notes (title, owner, author, parent): `n1` ("b", alice, a1, none), `n2` ("a", alice, a2, n1),
/// `n3` ("d", bob, a1, n2), `n4` ("c", bob, none, n3), `n5` ("e", bob, private, a3, n1).
/// Comments: on `n1` the private `c0` of bob and the public `c1`, `c2`, `c3`; on `n2` `c4` and `c5`;
/// on `n4` `c6` (author `a2`); `c7` has no note.
fn fixture(db: &Database) {
    put(db, "teams", vec![vec![("id", id(Some("t1")))], vec![("id", id(Some("t2")))]]);
    put(db, "members", vec![vec![("id", id(Some("m1"))), ("team", id(Some("t1"))), ("user", id(Some("alice")))]]);
    let author = |key: &str, owner: &str, private: bool, team: Option<&str>| {
        vec![
            ("id", id(Some(key))),
            ("name", text(Some(&format!("name of {key}")))),
            ("owner", id(Some(owner))),
            ("private", Scalar::Bool(private)),
            ("secret", text(Some(&format!("secret of {key}")))),
            ("team", id(team)),
        ]
    };
    put(
        db,
        "authors",
        vec![author("a1", "alice", false, Some("t1")), author("a2", "bob", true, Some("t2")), author("a3", "bob", false, None)],
    );
    let note = |key: &str, title: &str, owner: &str, private: bool, author: Option<&str>, parent: Option<&str>| {
        vec![
            ("id", id(Some(key))),
            ("title", text(Some(title))),
            ("owner", id(Some(owner))),
            ("private", Scalar::Bool(private)),
            ("secret", text(Some(&format!("secret of {key}")))),
            ("author", id(author)),
            ("parent", id(parent)),
            ("secret_author", id(author)),
        ]
    };
    // One call for each note: a parent is in the table before its children.
    for row in [
        note("n1", "b", "alice", false, Some("a1"), None),
        note("n2", "a", "alice", false, Some("a2"), Some("n1")),
        note("n3", "d", "bob", false, Some("a1"), Some("n2")),
        note("n4", "c", "bob", false, None, Some("n3")),
        note("n5", "e", "bob", true, Some("a3"), Some("n1")),
    ] {
        put(db, "notes", vec![row]);
    }
    let comment = |key: &str, note: Option<&str>, private: bool, author: Option<&str>| {
        vec![
            ("id", id(Some(key))),
            ("note", id(note)),
            ("author", id(author)),
            ("owner", id(Some("bob"))),
            ("private", Scalar::Bool(private)),
            ("body", text(Some(key))),
            ("secret", text(Some(&format!("secret of {key}")))),
        ]
    };
    put(
        db,
        "comments",
        vec![
            comment("c0", Some("n1"), true, None),
            comment("c1", Some("n1"), false, None),
            comment("c2", Some("n1"), false, None),
            comment("c3", Some("n1"), false, None),
            comment("c4", Some("n2"), false, None),
            comment("c5", Some("n2"), false, None),
            comment("c6", Some("n4"), false, Some("a2")),
            comment("c7", None, false, None),
        ],
    );
}

fn plan(paths: &[&str]) -> ExpandPlan {
    let paths: Vec<String> = paths.iter().map(|path| (*path).to_string()).collect();
    expand_fixture::schema().expand_plan(&name("notes"), &paths).unwrap()
}

fn ids(rows: &[Row]) -> Vec<String> {
    rows.iter()
        .map(|row| match row.get("id") {
            Some(Value::Text(id)) => name_of(id),
            other => panic!("a row without a text id: {other:?}"),
        })
        .collect()
}

fn row_ids(list: &[&str]) -> Vec<RowId> {
    list.iter().map(|name| RowId::from(test_id(name).as_str())).collect()
}

/// The readable rows of `short` for `who`, as `Database::query` gives them, whose id is in `wanted`.
fn readable(db: &Database, who: &User, short: &str, wanted: &[&str]) -> Vec<Row> {
    let rows = db.query(who, &name(short), None).unwrap().rows;
    rows.into_iter().filter(|row| ids(std::slice::from_ref(row)).iter().any(|id| wanted.contains(&id.as_str()))).collect()
}

fn expand(db: &Database, who: &str, paths: &[&str], cap: usize) -> ExpandedSnapshot {
    db.query_expanded(&user(who), &name("notes"), None, None, &plan(paths), cap).unwrap()
}

fn id_filter(id: &str) -> Expr {
    ferrobase_data::condition_from_str(&serde_json::json!({ "id": { "_eq": test_id(id) } }).to_string()).unwrap()
}

#[test]
fn a_forward_node_holds_the_readable_targets_once_and_hides_a_target_that_its_rule_hides() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(dir.path());
    fixture(&db);
    let answer = expand(&db, "alice", &["author"], 2);
    let root = db.query(&user("alice"), &name("notes"), None).unwrap();
    assert_eq!(answer.rows, root.rows, "the root is the rows of query");
    assert_eq!(answer.seq, root.seq);
    assert_eq!(answer.end, None);
    // Keys: a1 (of n1 and n3, once), a2 (of n2: bob's private author, absent), none of n4 (null).
    assert_eq!(answer.nodes, vec![NodeRows { rows: readable(&db, &user("alice"), "authors", &["a1"]), capped: vec![] }]);
    assert_eq!(ids(&answer.nodes[0].rows), ["a1"]);
    assert!(answer.nodes[0].rows[0].contains_key("secret"), "alice owns a1 and reads its secret");
}

#[test]
fn a_field_that_a_field_rule_hides_is_absent_from_a_node_row() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(dir.path());
    fixture(&db);
    let answer = expand(&db, "bob", &["author"], 2);
    assert_eq!(ids(&answer.nodes[0].rows), ["a1", "a2", "a3"]);
    let a1 = &answer.nodes[0].rows[0];
    assert!(!a1.contains_key("secret"), "bob does not read the secret of alice's a1: {a1:?}");
    assert_eq!(a1.get("name"), Some(&Value::Text("name of a1".into())));
    assert!(answer.nodes[0].rows[1].contains_key("secret"), "bob reads the secret of his a2");
    assert_eq!(answer.nodes[0].rows, readable(&db, &user("bob"), "authors", &["a1", "a2", "a3"]));
}

#[test]
fn a_dependent_target_passes_its_exists_rule() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(dir.path());
    fixture(&db);
    let alice = expand(&db, "alice", &["author.team"], 2);
    assert_eq!(ids(&alice.nodes[0].rows), ["a1"]);
    assert_eq!(ids(&alice.nodes[1].rows), ["t1"], "alice is a member of t1");
    // Bob reads a1, a2 and a3, whose teams are t1 and t2; he is a member of neither.
    let bob = expand(&db, "bob", &["author.team"], 2);
    assert_eq!(ids(&bob.nodes[0].rows), ["a1", "a2", "a3"]);
    assert_eq!(bob.nodes[1], NodeRows { rows: vec![], capped: vec![] });
}

#[test]
fn a_back_node_keeps_the_first_cap_readable_children_by_id_and_marks_a_parent_with_more() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(dir.path());
    fixture(&db);
    let answer = expand(&db, "alice", &["comments_via_note"], 2);
    // n1: c1, c2 of its readable c1, c2, c3 (bob's private c0 does not count): capped. n2: c4 and c5,
    // exactly the cap: not capped. n3: none. n4: c6. c7 has no note.
    assert_eq!(ids(&answer.nodes[0].rows), ["c1", "c2", "c4", "c5", "c6"]);
    assert_eq!(answer.nodes[0].capped, row_ids(&["n1"]));
    assert_eq!(answer.nodes[0].rows, readable(&db, &user("alice"), "comments", &["c1", "c2", "c4", "c5", "c6"]));
    assert!(!answer.nodes[0].rows[0].contains_key("secret"), "alice does not read the secret of bob's comment");
    // With a cap of 3, n1 holds all its readable children and is complete.
    let three = expand(&db, "alice", &["comments_via_note"], 3);
    assert_eq!(ids(&three.nodes[0].rows), ["c1", "c2", "c3", "c4", "c5", "c6"]);
    assert_eq!(three.nodes[0].capped, Vec::<RowId>::new());
    // Bob reads c0 too: n1 has 4 readable children.
    let bob = expand(&db, "bob", &["comments_via_note"], 3);
    assert_eq!(ids(&bob.nodes[0].rows), ["c0", "c1", "c2", "c4", "c5", "c6"]);
    assert_eq!(bob.nodes[0].capped, row_ids(&["n1"]));
}

#[test]
fn nodes_nest_to_depth_3_and_a_row_can_be_in_two_nodes() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(dir.path());
    fixture(&db);
    let answer = expand(&db, "alice", &["parent.parent.parent", "comments_via_note.author"], 2);
    let nested = plan(&["parent.parent.parent", "comments_via_note.author"]);
    let paths: Vec<&str> = nested.nodes().iter().map(|node| node.path.as_str()).collect();
    assert_eq!(paths, ["parent", "comments_via_note", "parent.parent", "comments_via_note.author", "parent.parent.parent"]);
    // Root n1..n4. Parents: of n2 n1, of n3 n2, of n4 n3; theirs: n1 (of n2), n2 (of n3); theirs: n1 (of n2).
    assert_eq!(ids(&answer.nodes[0].rows), ["n1", "n2", "n3"]);
    assert_eq!(ids(&answer.nodes[2].rows), ["n1", "n2"]);
    assert_eq!(ids(&answer.nodes[4].rows), ["n1"]);
    // The authors of c1, c2, c4, c5 (none) and c6 (a2, hidden from alice): no row.
    assert_eq!(ids(&answer.nodes[1].rows), ["c1", "c2", "c4", "c5", "c6"]);
    assert_eq!(answer.nodes[3], NodeRows { rows: vec![], capped: vec![] });
    // For bob, a2 is readable through the comment c6.
    let bob = expand(&db, "bob", &["comments_via_note.author"], 2);
    assert_eq!(ids(&bob.nodes[1].rows), ["a2"]);
    // A self back-relation: the children of each note.
    let children = expand(&db, "alice", &["notes_via_parent.notes_via_parent"], 2);
    assert_eq!(ids(&children.nodes[0].rows), ["n2", "n3", "n4"], "bob's private n5 is not a child for alice");
    assert_eq!(ids(&children.nodes[1].rows), ["n3", "n4"]);
}

#[test]
fn a_null_link_gives_no_key_and_two_parents_with_one_target_give_one_row() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(dir.path());
    fixture(&db);
    let alice = user("alice");
    let only_n4 = db.query_expanded(&alice, &name("notes"), Some(&id_filter("n4")), None, &plan(&["author"]), 2).unwrap();
    assert_eq!(ids(&only_n4.rows), ["n4"]);
    assert_eq!(only_n4.nodes, vec![NodeRows { rows: vec![], capped: vec![] }]);
    let bob = expand(&db, "bob", &["author"], 2);
    // n1 and n3 both point to a1: one row.
    assert_eq!(ids(&bob.nodes[0].rows), ["a1", "a2", "a3"]);
}

#[test]
fn an_ordered_root_expands_the_rows_of_its_window() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(dir.path());
    fixture(&db);
    let alice = user("alice");
    let order = [OrderTerm { field: "title".into(), direction: Direction::Asc, nulls: Nulls::Last }];
    let extent = Extent::Limit(2);
    let window = db.query_ordered(&alice, &name("notes"), None, &order, &extent).unwrap();
    let answer =
        db.query_expanded(&alice, &name("notes"), None, Some((&order, &extent)), &plan(&["author", "comments_via_note"]), 2).unwrap();
    assert_eq!(answer.rows, window.rows);
    assert_eq!(ids(&answer.rows), ["n2", "n1"], "the window is ordered by title");
    assert_eq!(answer.end, Some(WindowEnd::Until(Scalar::Text("b".into()))));
    assert_eq!(answer.seq, window.seq);
    // n2's a2 is hidden from alice; n1's a1 is not. n3 and n4, outside the window, add nothing.
    assert_eq!(ids(&answer.nodes[0].rows), ["a1"]);
    assert_eq!(ids(&answer.nodes[1].rows), ["c1", "c2", "c4", "c5"]);
    assert_eq!(answer.nodes[1].capped, row_ids(&["n1"]));
}

#[test]
fn query_children_reads_the_children_of_given_parents_with_the_cap() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(dir.path());
    fixture(&db);
    let alice = user("alice");
    // n5 (bob's private note, hidden from alice) has no children, and "nx" does not exist: neither gives a row.
    let parents = row_ids(&["n4", "n1", "nx", "n2", "n5", "n1"]);
    let children = db.query_children(&alice, &name("comments"), "note", &parents, 2).unwrap();
    let expanded = expand(&db, "alice", &["comments_via_note"], 2);
    assert_eq!(children, Children { rows: expanded.nodes[0].rows.clone(), capped: row_ids(&["n1"]), seq: expanded.seq });
    let one = db.query_children(&alice, &name("comments"), "note", &row_ids(&["n2"]), 1).unwrap();
    assert_eq!((ids(&one.rows), one.capped), (vec!["c4".to_string()], row_ids(&["n2"])));
    let none = db.query_children(&alice, &name("comments"), "note", &[], 1).unwrap();
    assert_eq!((none.rows, none.capped), (vec![], vec![]));
}

#[test]
fn a_plan_or_a_field_that_does_not_fit_the_schema_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(dir.path());
    fixture(&db);
    let alice = user("alice");
    // A plan of another root: `comments` has no field `parent`.
    let other_root = plan(&["parent"]);
    let refused = db.query_expanded(&alice, &name("comments"), None, None, &other_root, 2).unwrap_err();
    assert_eq!(refused.code(), "invalid_expand", "{refused:?}");
    // A back field with a read rule, a field that is not a relation, a field that does not exist.
    for field in ["secret_author", "title", "nothing"] {
        let refused = db.query_children(&alice, &name("notes"), field, &row_ids(&["a1"]), 2).unwrap_err();
        assert_eq!(refused.code(), "invalid_expand", "{field}: {refused:?}");
    }
    // A relation field that is the first column of no index: the read would scan the child table.
    let unindexed = db.query_children(&alice, &name("comments"), "author", &row_ids(&["a1"]), 2).unwrap_err();
    assert!(matches!(unindexed, QueryError::InvalidExpand(ExpandError::UnindexedLink { .. })), "{unindexed:?}");
    let unknown = db.query_children(&alice, &name("nothing"), "note", &row_ids(&["n1"]), 2).unwrap_err();
    assert_eq!(unknown.code(), "unknown_collection");
}

#[test]
fn a_node_of_more_than_max_snapshot_rows_is_too_many_rows() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(dir.path());
    let notes = 11;
    let note = |index: usize| {
        vec![
            ("id", Scalar::Text(test_id(&format!("n{index:02}")))),
            ("owner", id(Some("alice"))),
            ("private", Scalar::Bool(false)),
            ("author", Scalar::Null),
            ("parent", Scalar::Null),
        ]
    };
    put(&db, "notes", (0..notes).map(note).collect());
    let comment = |index: usize| {
        vec![
            ("id", Scalar::Text(test_id(&format!("c{index:05}")))),
            ("note", Scalar::Text(test_id(&format!("n{:02}", index % notes)))),
            ("owner", id(Some("alice"))),
            ("private", Scalar::Bool(false)),
        ]
    };
    // 11 notes of 1000 children each: 11 000 rows with the default cap.
    put(&db, "comments", (0..notes * MAX_BACK_RELATION_ROWS).map(comment).collect());
    let refused = db.query_expanded(&user("alice"), &name("notes"), None, None, &plan(&["comments_via_note"]), MAX_BACK_RELATION_ROWS);
    assert_eq!(refused.unwrap_err(), QueryError::TooManyRows { limit: MAX_SNAPSHOT_ROWS });
    // The first 10 notes give exactly 10 000 rows: not refused.
    let ten = ferrobase_data::condition_from_str(&serde_json::json!({ "id": { "_neq": test_id("n10") } }).to_string()).unwrap();
    let answer =
        db.query_expanded(&user("alice"), &name("notes"), Some(&ten), None, &plan(&["comments_via_note"]), MAX_BACK_RELATION_ROWS).unwrap();
    assert_eq!(answer.nodes[0].rows.len(), MAX_SNAPSHOT_ROWS);
    assert_eq!(answer.nodes[0].capped, Vec::<RowId>::new());
}

/// The real cap: a parent with exactly `MAX_BACK_RELATION_ROWS` readable children is complete; one more
/// child makes it capped, and the node keeps the first 1000 by id.
#[test]
fn at_the_real_cap_1000_children_are_complete_and_1001_are_capped() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(dir.path());
    let note = |key: &str| vec![("id", id(Some(key))), ("owner", id(Some("alice"))), ("private", Scalar::Bool(false))];
    put(&db, "notes", vec![note("full"), note("over")]);
    let comment = |note: &str, index: usize| {
        vec![
            ("id", Scalar::Text(test_id(&format!("{note}{index:04}")))),
            ("note", id(Some(note))),
            ("owner", id(Some("alice"))),
            ("private", Scalar::Bool(false)),
        ]
    };
    let mut rows: Vec<_> = (0..MAX_BACK_RELATION_ROWS).map(|index| comment("full", index)).collect();
    rows.extend((0..=MAX_BACK_RELATION_ROWS).map(|index| comment("over", index)));
    put(&db, "comments", rows);
    let answer = expand(&db, "alice", &["comments_via_note"], MAX_BACK_RELATION_ROWS);
    assert_eq!(answer.nodes[0].capped, row_ids(&["over"]));
    let kept = ids(&answer.nodes[0].rows);
    assert_eq!(kept.len(), 2 * MAX_BACK_RELATION_ROWS);
    assert_eq!(kept.iter().filter(|id| id.starts_with("full")).count(), MAX_BACK_RELATION_ROWS);
    assert!(!kept.contains(&format!("over{MAX_BACK_RELATION_ROWS:04}")), "the 1001st child by id is not kept");
    let children =
        db.query_children(&user("alice"), &name("comments"), "note", &row_ids(&["full", "over"]), MAX_BACK_RELATION_ROWS).unwrap();
    assert_eq!((children.rows, children.capped), (answer.nodes[0].rows.clone(), row_ids(&["over"])));
}

/// `query_children` is bounded per call as a node of a snapshot is: more than `MAX_SNAPSHOT_ROWS` kept rows
/// is `TooManyRows`, and more than `MAX_EXPANDED_BYTES` of rows is `ExpandTooLarge`; never a cut answer.
#[test]
fn query_children_refuses_more_than_max_snapshot_rows_or_max_expanded_bytes() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(dir.path());
    let notes = 11;
    let note = |index: usize| {
        vec![("id", Scalar::Text(test_id(&format!("n{index:02}")))), ("owner", id(Some("alice"))), ("private", Scalar::Bool(false))]
    };
    put(&db, "notes", (0..notes).map(note).collect());
    let comment = |index: usize| {
        vec![
            ("id", Scalar::Text(test_id(&format!("c{index:05}")))),
            ("note", Scalar::Text(test_id(&format!("n{:02}", index % notes)))),
            ("owner", id(Some("alice"))),
            ("private", Scalar::Bool(false)),
        ]
    };
    put(&db, "comments", (0..notes * MAX_BACK_RELATION_ROWS).map(comment).collect());
    let all: Vec<RowId> = (0..notes).map(|index| RowId::from(test_id(&format!("n{index:02}")).as_str())).collect();
    let refused = db.query_children(&user("alice"), &name("comments"), "note", &all, MAX_BACK_RELATION_ROWS).unwrap_err();
    assert_eq!(refused, QueryError::TooManyRows { limit: MAX_SNAPSHOT_ROWS });
    let ten = db.query_children(&user("alice"), &name("comments"), "note", &all[..10], MAX_BACK_RELATION_ROWS).unwrap();
    assert_eq!(ten.rows.len(), MAX_SNAPSHOT_ROWS);

    let big = tempfile::tempdir().unwrap();
    let db = open(big.path());
    put(&db, "notes", vec![note(0)]);
    let body = "x".repeat(4 * 1_048_576 - 4096);
    let children = MAX_EXPANDED_BYTES / (4 * 1_048_576) + 1;
    let large = |index: usize| {
        vec![
            ("id", Scalar::Text(test_id(&format!("c{index:02}")))),
            ("note", id(Some("n00"))),
            ("owner", id(Some("alice"))),
            ("private", Scalar::Bool(false)),
            ("body", Scalar::Text(body.clone())),
        ]
    };
    put(&db, "comments", (0..children).map(large).collect());
    let refused = db.query_children(&user("alice"), &name("comments"), "note", &row_ids(&["n00"]), 100).unwrap_err();
    assert_eq!(refused, QueryError::ExpandTooLarge { limit: MAX_EXPANDED_BYTES });
    let fits = db.query_children(&user("alice"), &name("comments"), "note", &row_ids(&["n00"]), children - 1).unwrap();
    assert_eq!(fits.rows.len(), children - 1);
}

/// A root of `MAX_SNAPSHOT_ROWS` notes, each with its own author: the forward node binds 10 000 distinct
/// keys and the back node 10 000 parents, each in chunks, and both stay in id order across the chunks.
#[test]
fn a_root_of_max_snapshot_rows_with_distinct_links_reads_its_nodes_in_chunks() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(dir.path());
    let count = MAX_SNAPSHOT_ROWS;
    // Every 7th author is bob's and private: alice does not read it.
    let author = |index: usize| {
        vec![
            ("id", Scalar::Text(test_id(&format!("a{index:05}")))),
            ("owner", id(Some("bob"))),
            ("private", Scalar::Bool(index.is_multiple_of(7))),
        ]
    };
    put(&db, "authors", (0..count).map(author).collect());
    let note = |index: usize| {
        vec![
            ("id", Scalar::Text(test_id(&format!("n{index:05}")))),
            ("owner", id(Some("alice"))),
            ("private", Scalar::Bool(false)),
            ("author", Scalar::Text(test_id(&format!("a{index:05}")))),
        ]
    };
    put(&db, "notes", (0..count).map(note).collect());
    // Every 3rd note has 2 comments; with a cap of 1 it is capped.
    let comment = |index: usize| {
        vec![
            ("id", Scalar::Text(test_id(&format!("c{index:05}")))),
            ("note", Scalar::Text(test_id(&format!("n{:05}", (index / 2) * 3)))),
            ("owner", id(Some("alice"))),
            ("private", Scalar::Bool(false)),
        ]
    };
    let comments = (count / 3 + 1) * 2;
    put(&db, "comments", (0..comments).map(comment).collect());
    let answer = db.query_expanded(&user("alice"), &name("notes"), None, None, &plan(&["author", "comments_via_note"]), 1).unwrap();
    assert_eq!(answer.rows.len(), count);
    let authors: Vec<String> = (0..count).filter(|index| !index.is_multiple_of(7)).map(|index| format!("a{index:05}")).collect();
    assert_eq!(ids(&answer.nodes[0].rows), authors);
    let first: Vec<String> = (0..comments).step_by(2).map(|index| format!("c{index:05}")).collect();
    assert_eq!(ids(&answer.nodes[1].rows), first);
    let capped: Vec<RowId> = (0..count).step_by(3).map(|index| RowId::from(test_id(&format!("n{index:05}")).as_str())).collect();
    assert_eq!(answer.nodes[1].capped, capped);
    let parents: Vec<RowId> = (0..count).map(|index| RowId::from(test_id(&format!("n{index:05}")).as_str())).collect();
    let children = db.query_children(&user("alice"), &name("comments"), "note", &parents, 1).unwrap();
    assert_eq!((children.rows, children.capped), (answer.nodes[1].rows.clone(), capped));
}

/// An expanded answer is built in memory and sent as one frame: 16 MiB is the most for one answer.
#[test]
fn the_byte_cap_of_an_expanded_answer_is_16_mib() {
    assert_eq!(MAX_EXPANDED_BYTES, 16 * 1_048_576);
}

#[test]
fn an_answer_of_more_than_max_expanded_bytes_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(dir.path());
    put(&db, "notes", vec![vec![("id", id(Some("n1"))), ("owner", id(Some("alice"))), ("private", Scalar::Bool(false))]]);
    // Bodies of 4 KiB less than 4 MiB: `MAX_EXPANDED_BYTES / 4 MiB` children and the root fit in the cap, one more passes it.
    let body = "x".repeat(4 * 1_048_576 - 4096);
    let children = MAX_EXPANDED_BYTES / (4 * 1_048_576) + 1;
    let comment = |index: usize| {
        vec![
            ("id", Scalar::Text(test_id(&format!("c{index:02}")))),
            ("note", id(Some("n1"))),
            ("owner", id(Some("alice"))),
            ("private", Scalar::Bool(false)),
            ("body", Scalar::Text(body.clone())),
        ]
    };
    put(&db, "comments", (0..children).map(comment).collect());
    let refused = db.query_expanded(&user("alice"), &name("notes"), None, None, &plan(&["comments_via_note"]), 100).unwrap_err();
    assert_eq!(refused, QueryError::ExpandTooLarge { limit: MAX_EXPANDED_BYTES });
    assert_eq!(refused.code(), "too_many_rows");
    // One child fewer fits.
    let fits = db.query_expanded(&user("alice"), &name("notes"), None, None, &plan(&["comments_via_note"]), children - 1).unwrap();
    assert_eq!(fits.nodes[0].rows.len(), children - 1);
    assert_eq!(fits.nodes[0].capped, row_ids(&["n1"]));
}

/// The id of a short name (`test_id`), as a value.
fn tv(name: &str) -> Value {
    Value::Text(test_id(name))
}

fn row(cells: &[(&str, Value)]) -> Row {
    cells.iter().map(|(key, value)| ((*key).to_string(), value.clone())).collect()
}

/// Commit base + k adds the author `a{k}`, points the note `w` to it and adds the comment `c{k}` to `w`. So
/// an answer at seq base + s has the root `w` with the author `a{s}`, the node `author` = [`a{s}`], and the
/// node `comments_via_note` = `c1` to `c{s}`. A read that mixed two states would break one of these.
#[test]
fn the_root_and_every_node_are_the_state_at_their_seq_while_a_writer_commits() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(dir.path());
    let alice = user("alice");
    let author = |id: &str| row(&[("id", tv(id)), ("owner", tv("alice")), ("private", Value::Bool(false))]);
    db.write(
        &alice,
        vec![
            Op::Insert { collection: name("authors"), row: author("a00000") },
            Op::Insert {
                collection: name("notes"),
                row: row(&[("id", tv("w")), ("owner", tv("alice")), ("private", Value::Bool(false)), ("author", tv("a00000"))]),
            },
        ],
    )
    .unwrap();
    let base = db.seq().unwrap();
    let stop = AtomicBool::new(false);
    let plan = plan(&["author", "comments_via_note"]);
    std::thread::scope(|scope| {
        let writer = scope.spawn(|| {
            let mut k = 0_u64;
            while !stop.load(Ordering::Relaxed) && k < 3_000 {
                k += 1;
                let id = format!("a{k:05}");
                let ops = vec![
                    Op::Insert { collection: name("authors"), row: author(&id) },
                    Op::Update { collection: name("notes"), id: test_id("w").as_str().into(), set: row(&[("author", tv(&id))]) },
                    Op::Insert {
                        collection: name("comments"),
                        row: row(&[
                            ("id", tv(&format!("c{k:05}"))),
                            ("note", tv("w")),
                            ("owner", tv("bob")),
                            ("private", Value::Bool(false)),
                        ]),
                    },
                ];
                assert_eq!(db.write(&alice, ops).unwrap(), base + k);
            }
            k
        });
        let mut seen = std::collections::BTreeSet::new();
        for _ in 0..200 {
            let answer = db.query_expanded(&alice, &name("notes"), None, None, &plan, 10_000).unwrap();
            let s = answer.seq - base;
            let author = format!("a{s:05}");
            assert_eq!(answer.rows.len(), 1, "seq {}", answer.seq);
            assert_eq!(answer.rows[0].get("author"), Some(&tv(&author)), "seq {}", answer.seq);
            assert_eq!(ids(&answer.nodes[0].rows), std::slice::from_ref(&author), "seq {}", answer.seq);
            let comments: Vec<String> = (1..=s).map(|k| format!("c{k:05}")).collect();
            assert_eq!(ids(&answer.nodes[1].rows), comments, "seq {}", answer.seq);
            seen.insert(answer.seq);
        }
        stop.store(true, Ordering::Relaxed);
        let commits = writer.join().unwrap();
        println!("consistency: 200 expanded reads saw {} seqs during {commits} commits", seen.len());
    });
}
