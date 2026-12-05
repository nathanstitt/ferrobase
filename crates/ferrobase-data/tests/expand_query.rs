//! The rows of an expansion (spec section 6.4): `Database::query_expanded` and `Database::query_children`
//! on fixed data. Each node's rows pass the read rule of their own collection and lose the fields that
//! the user may not read; a back node keeps the first `cap` readable children of each parent by id and
//! marks a parent with more; everything comes from one read transaction.
use std::{
    collections::BTreeSet,
    sync::atomic::{AtomicBool, Ordering},
};

use ferrobase_data::{
    Children, Database, Direction, ExpandError, ExpandLimits, ExpandPlan, ExpandedSnapshot, Expr, Extent, MAX_BACK_RELATION_ROWS,
    MAX_EXPANDED_BYTES, MAX_SNAPSHOT_ROWS, NodeRows, Nulls, Op, OrderTerm, QueryError, Resume, ResumeRefusal, Row, RowId, Scalar, User,
    Value, Window, WindowEnd,
};

#[path = "support/expand_fixture.rs"]
mod expand_fixture;
mod support;

use expand_fixture::{capped_at, id, name, name_of, open, put, text, user};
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
    db.query_expanded(&user(who), &name("notes"), None, None, &plan(paths), capped_at(cap)).unwrap()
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
    assert_eq!(answer.nodes, vec![NodeRows { node: 0, rows: readable(&db, &user("alice"), "authors", &["a1"]), capped: vec![] }]);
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

/// The left-out rule (spec section 10.4): a node of a dependent collection (`teams`, whose read rule has
/// `exists`) is left out with every node under it; the other nodes are read. Before Part B the node was
/// read with its `exists` rule.
#[test]
fn a_dependent_node_is_left_out_with_every_node_under_it() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(dir.path());
    fixture(&db);
    let paths = ["author.team.members_via_team", "comments_via_note"];
    let nested = plan(&paths);
    let nodes: Vec<&str> = nested.nodes().iter().map(|node| node.path.as_str()).collect();
    assert_eq!(nodes, ["author", "comments_via_note", "author.team", "author.team.members_via_team"]);
    let alice = expand(&db, "alice", &paths, 2);
    let kept: Vec<usize> = alice.nodes.iter().map(|node| node.node).collect();
    assert_eq!(kept, [0, 1], "author.team and the members under it have no entry");
    assert_eq!(ids(&alice.nodes[0].rows), ["a1"]);
    assert_eq!(ids(&alice.nodes[1].rows), ["c1", "c2", "c4", "c5", "c6"]);
    let bob = expand(&db, "bob", &["author.team"], 2);
    assert_eq!(bob.nodes.len(), 1);
    assert_eq!(ids(&bob.nodes[0].rows), ["a1", "a2", "a3"]);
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
    assert_eq!(answer.nodes[3], NodeRows { node: 3, rows: vec![], capped: vec![] });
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
    let only_n4 = db.query_expanded(&alice, &name("notes"), Some(&id_filter("n4")), None, &plan(&["author"]), capped_at(2)).unwrap();
    assert_eq!(ids(&only_n4.rows), ["n4"]);
    assert_eq!(only_n4.nodes, vec![NodeRows { node: 0, rows: vec![], capped: vec![] }]);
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
    let answer = db
        .query_expanded(&alice, &name("notes"), None, Some((&order, &extent)), &plan(&["author", "comments_via_note"]), capped_at(2))
        .unwrap();
    assert_eq!(answer.rows, window.rows);
    assert_eq!(ids(&answer.rows), ["n2", "n1"], "the window is ordered by title");
    assert_eq!(answer.end, Some(WindowEnd::Until(Scalar::Text("b".into()))));
    assert_eq!(answer.seq, window.seq);
    // n2's a2 is hidden from alice; n1's a1 is not. n3 and n4, outside the window, add nothing.
    assert_eq!(ids(&answer.nodes[0].rows), ["a1"]);
    assert_eq!(ids(&answer.nodes[1].rows), ["c1", "c2", "c4", "c5"]);
    assert_eq!(answer.nodes[1].capped, row_ids(&["n1"]));
}

/// `expand_rows` (spec section 10.3): the nodes of given rows, as `query_expanded` reads them for the same
/// root rows; `only` keeps the nodes under the named forward fields of the root (a `change` with `update`).
#[test]
fn expand_rows_reads_the_nodes_of_given_rows_and_only_keeps_the_nodes_under_the_named_forward_fields() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(dir.path());
    fixture(&db);
    let alice = user("alice");
    let paths = plan(&["author", "parent.author", "comments_via_note"]);
    let order: Vec<&str> = paths.nodes().iter().map(|node| node.path.as_str()).collect();
    assert_eq!(order, ["author", "parent", "comments_via_note", "parent.author"]);
    let n3 = db.query(&alice, &name("notes"), Some(&id_filter("n3"))).unwrap().rows;
    let all = db.expand_rows(&alice, &name("notes"), &n3, &paths, None, ExpandLimits::default()).unwrap();
    let expanded =
        db.query_expanded(&alice, &name("notes"), Some(&id_filter("n3")), None, &paths, capped_at(MAX_BACK_RELATION_ROWS)).unwrap();
    assert_eq!(all, expanded.nodes);
    // n3: author a1, parent n2 (whose author a2 alice does not read), no comments.
    assert_eq!(ids(&all[0].rows), ["a1"]);
    assert_eq!(ids(&all[1].rows), ["n2"]);
    let kept = |only: &[&str]| -> Vec<usize> {
        let only: BTreeSet<String> = only.iter().map(|field| (*field).to_string()).collect();
        let nodes = db.expand_rows(&alice, &name("notes"), &n3, &paths, Some(&only), ExpandLimits::default()).unwrap();
        nodes.iter().map(|node| node.node).collect()
    };
    assert_eq!(kept(&["parent"]), [1, 3]);
    assert_eq!(kept(&["author"]), [0]);
    assert_eq!(kept(&["author", "parent"]), [0, 1, 3]);
    // A back segment is not a forward field: `only` never keeps it.
    assert_eq!(kept(&["comments_via_note"]), Vec::<usize>::new());
    assert_eq!(kept(&[]), Vec::<usize>::new());
    let refused = db.expand_rows(&alice, &name("comments"), &n3, &paths, None, ExpandLimits::default()).unwrap_err();
    assert_eq!(refused.code(), "invalid_expand");
}

/// The limits of `expand_rows`: a node above `node_rows` rows or past `bytes` is left out with the nodes under
/// it, and a back node keeps `back_relation_rows` children of each parent.
#[test]
fn expand_rows_leaves_out_a_node_above_its_limits() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(dir.path());
    fixture(&db);
    let alice = user("alice");
    let paths = plan(&["comments_via_note.author", "author"]);
    let roots = db.query(&alice, &name("notes"), None).unwrap().rows;
    let read = |limits: ExpandLimits| -> Vec<(usize, Vec<String>)> {
        let nodes = db.expand_rows(&alice, &name("notes"), &roots, &paths, None, limits).unwrap();
        nodes.iter().map(|node| (node.node, ids(&node.rows))).collect()
    };
    let comments = vec!["c1".to_string(), "c2".into(), "c3".into(), "c4".into(), "c5".into(), "c6".into()];
    let defaults = ExpandLimits::default();
    assert_eq!(read(defaults), [(0, comments.clone()), (1, vec!["a1".to_string()]), (2, vec![])]);
    // 6 comments: above a node limit of 5 the node and its `author` are left out.
    assert_eq!(read(ExpandLimits { node_rows: 5, ..defaults }), [(1, vec!["a1".to_string()])]);
    assert_eq!(read(ExpandLimits { node_rows: 6, ..defaults }).len(), 3);
    // A budget of a few bytes: no node fits, and no node is an error.
    assert_eq!(read(ExpandLimits { bytes: 10, ..defaults }), []);
    let capped = db.expand_rows(&alice, &name("notes"), &roots, &paths, None, ExpandLimits { back_relation_rows: 2, ..defaults }).unwrap();
    assert_eq!(ids(&capped[0].rows), ["c1", "c2", "c4", "c5", "c6"]);
    assert_eq!(capped[0].capped, row_ids(&["n1"]));
}

/// The byte budget is shared by the nodes of one expansion: each node gets what the nodes before it left. Two
/// nodes that each fit alone but not together: the first is kept, the second is left out with the node under
/// it, and a smaller node after them is read with what remains.
#[test]
fn the_byte_budget_is_shared_by_the_nodes_and_a_later_smaller_node_uses_what_remains() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(dir.path());
    fixture(&db);
    let alice = user("alice");
    let paths = plan(&["comments_via_note", "parent.author", "author"]);
    let order: Vec<&str> = paths.nodes().iter().map(|node| node.path.as_str()).collect();
    assert_eq!(order, ["comments_via_note", "parent", "author", "parent.author"]);
    let roots = db.query(&alice, &name("notes"), None).unwrap().rows;
    let full = db.expand_rows(&alice, &name("notes"), &roots, &paths, None, ExpandLimits::default()).unwrap();
    assert_eq!(full.iter().map(|node| node.node).collect::<Vec<_>>(), [0, 1, 2, 3]);
    // The bytes that a node counts: each row as JSON and a comma. A row passes when its JSON fits in what is
    // left; its comma is added after the check, so a node of `n` counted bytes needs `n - 1` bytes left.
    let size = |node: &NodeRows| node.rows.iter().map(|row| serde_json::to_string(row).unwrap().len() + 1).sum::<usize>();
    let (first, second, third) = (size(&full[0]), size(&full[1]), size(&full[2]));
    let bytes = first + second - 2;
    assert!(first <= bytes && second <= bytes, "each of the first two nodes fits alone: {first}, {second}, limit {bytes}");
    assert!(first + third <= bytes, "the third node fits in what the first leaves: {first} + {third}, limit {bytes}");
    let limits = ExpandLimits { bytes, ..ExpandLimits::default() };
    let shared = db.expand_rows(&alice, &name("notes"), &roots, &paths, None, limits).unwrap();
    let kept: Vec<usize> = shared.iter().map(|node| node.node).collect();
    assert_eq!(kept, [0, 2], "`parent` passes what `comments_via_note` left, and `parent.author` under it is left out");
    assert_eq!(shared[0], full[0]);
    assert_eq!(shared[1], full[2]);
}

fn comments_plan(paths: &[&str]) -> ExpandPlan {
    let paths: Vec<String> = paths.iter().map(|path| (*path).to_string()).collect();
    expand_fixture::schema().expand_plan(&name("comments"), &paths).unwrap()
}

/// A key read and a delta with a plan (spec section 10.3): the rows and the nodes of those rows, from one read
/// transaction, equal to `query_keys` (or the delta) and `expand_rows` of its rows.
#[test]
fn a_key_read_and_a_delta_with_a_plan_expand_their_rows() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(dir.path());
    fixture(&db);
    let alice = user("alice");
    let key = db.schema().key_field(&name("comments"), "note").unwrap();
    let paths = comments_plan(&["note.author", "author"]);
    let limits = ExpandLimits::default();
    let values = row_ids(&["n1", "n4"]);
    let keyed = db.query_keys_expanded(&alice, &key, &values, &paths, limits).unwrap();
    let plain = db.query_keys(&alice, &key, &values).unwrap();
    assert_eq!((&keyed.rows, keyed.seq, &keyed.end), (&plain.rows, plain.seq, &None));
    assert_eq!(ids(&keyed.rows), ["c1", "c2", "c3", "c6"]);
    assert_eq!(keyed.nodes, db.expand_rows(&alice, &name("comments"), &keyed.rows, &paths, None, limits).unwrap());
    // Nodes: `note` (n1, n4), `author` (a2 of c6: hidden from alice), `note.author` (a1 of n1).
    let nodes: Vec<(usize, Vec<String>)> = keyed.nodes.iter().map(|node| (node.node, ids(&node.rows))).collect();
    assert_eq!(nodes, [(0, vec!["n1".to_string(), "n4".into()]), (1, vec![]), (2, vec!["a1".to_string()])]);

    let since = db.seq().unwrap();
    let comment = |key: &str, note: &str| {
        let cells = [
            ("id", Value::Text(test_id(key))),
            ("note", Value::Text(test_id(note))),
            ("author", Value::Text(test_id("a1"))),
            ("owner", Value::Text(test_id("alice"))),
            ("private", Value::Bool(false)),
        ];
        Op::Insert { collection: name("comments"), row: cells.into_iter().map(|(field, value)| (field.to_string(), value)).collect() }
    };
    db.write(&alice, vec![comment("c8", "n1"), comment("c9", "n2")]).unwrap();
    let Resume::Delta(delta) = db.query_keys_delta_expanded(&alice, &key, &values, since, &paths, limits).unwrap() else {
        panic!("refused");
    };
    assert_eq!(ids(&delta.rows), ["c8"]);
    assert_eq!(delta.deletes, row_ids(&["c9"]), "c9 changed outside the set");
    assert_eq!(delta.nodes, db.expand_rows(&alice, &name("comments"), &delta.rows, &paths, None, limits).unwrap());
    assert_eq!(ids(&delta.nodes[1].rows), ["a1"]);
    let Resume::Delta(plain) = db.query_keys_delta(&alice, &key, &values, since).unwrap() else { panic!("refused") };
    assert_eq!((&plain.rows, &plain.deletes, plain.seq, plain.nodes.len()), (&delta.rows, &delta.deletes, delta.seq, 0));

    let Resume::Delta(delta) = db.query_delta_expanded(&alice, &name("comments"), None, None, since, (&paths, limits)).unwrap() else {
        panic!("refused");
    };
    assert_eq!(ids(&delta.rows), ["c8", "c9"]);
    assert_eq!(delta.nodes, db.expand_rows(&alice, &name("comments"), &delta.rows, &paths, None, limits).unwrap());
    let window =
        Window { order: vec![OrderTerm { field: "body".into(), direction: Direction::Asc, nulls: Nulls::Last }], end: WindowEnd::Open };
    let Resume::Delta(windowed) = db.query_delta_expanded(&alice, &name("comments"), None, Some(&window), since, (&paths, limits)).unwrap()
    else {
        panic!("refused");
    };
    assert_eq!(windowed, delta);
    // A refused delta reads no node; a plan of another root is refused before the read.
    let refused = db.query_delta_expanded(&alice, &name("comments"), None, None, since + 10, (&paths, limits)).unwrap();
    assert_eq!(refused, Resume::Refused(ResumeRefusal::AboveSeq));
    let other = db.query_keys_expanded(&alice, &key, &values, &plan(&["parent"]), limits).unwrap_err();
    assert_eq!(other.code(), "invalid_expand");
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
    let refused = db.query_expanded(&alice, &name("comments"), None, None, &other_root, capped_at(2)).unwrap_err();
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

/// The left-out rule (spec section 10.4): a node of more than `MAX_SNAPSHOT_ROWS` rows is left out with every
/// node under it; it is not an error. Before Part B it was `TooManyRows`.
#[test]
fn a_node_of_more_than_max_snapshot_rows_is_left_out_with_every_node_under_it() {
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
    let paths = plan(&["comments_via_note.author", "author"]);
    let answer = db.query_expanded(&user("alice"), &name("notes"), None, None, &paths, capped_at(MAX_BACK_RELATION_ROWS)).unwrap();
    assert_eq!(answer.rows.len(), notes);
    // Node 0 `comments_via_note` and node 2 its `author` are left out; node 1 `author` has no link, so no row.
    assert_eq!(answer.nodes, vec![NodeRows { node: 1, rows: vec![], capped: vec![] }]);
    // The first 10 notes give exactly 10 000 rows: not left out.
    let ten = ferrobase_data::condition_from_str(&serde_json::json!({ "id": { "_neq": test_id("n10") } }).to_string()).unwrap();
    let answer = db.query_expanded(&user("alice"), &name("notes"), Some(&ten), None, &paths, capped_at(MAX_BACK_RELATION_ROWS)).unwrap();
    let kept: Vec<usize> = answer.nodes.iter().map(|node| node.node).collect();
    assert_eq!(kept, [0, 1, 2]);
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
    let answer =
        db.query_expanded(&user("alice"), &name("notes"), None, None, &plan(&["author", "comments_via_note"]), capped_at(1)).unwrap();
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

/// The left-out rule (spec section 10.4): a node that would make the node rows pass `MAX_EXPANDED_BYTES` is left
/// out with every node under it, and a later node that fits is read; it is not an error. The root's rows do
/// not count. Before Part B the answer was `ExpandTooLarge`, and the root counted.
#[test]
fn a_node_that_would_pass_max_expanded_bytes_is_left_out_and_the_root_does_not_count() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(dir.path());
    // Bodies of 4 KiB less than 4 MiB: `MAX_EXPANDED_BYTES / 4 MiB` children fit in the cap, one more passes it.
    let body = "x".repeat(4 * 1_048_576 - 4096);
    put(&db, "authors", vec![vec![("id", id(Some("a1"))), ("owner", id(Some("alice"))), ("private", Scalar::Bool(false))]]);
    // The root row is as large as one child: with the root counted, the children that fit would not.
    put(
        &db,
        "notes",
        vec![vec![
            ("id", id(Some("n1"))),
            ("owner", id(Some("alice"))),
            ("private", Scalar::Bool(false)),
            ("title", Scalar::Text(body.clone())),
            ("author", id(Some("a1"))),
        ]],
    );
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
    // Node 0 `comments_via_note` passes the cap, node 1 `author` is small, node 2 `comments_via_note.author` is under node 0.
    let paths = plan(&["comments_via_note.author", "author"]);
    let left_out = db.query_expanded(&user("alice"), &name("notes"), None, None, &paths, capped_at(100)).unwrap();
    assert_eq!(ids(&left_out.rows), ["n1"]);
    let kept: Vec<usize> = left_out.nodes.iter().map(|node| node.node).collect();
    assert_eq!(kept, [1], "the large node and the node under it have no entry; the small node is read");
    assert_eq!(ids(&left_out.nodes[0].rows), ["a1"]);
    // One child fewer fits, also with a root row of 4 MiB.
    let fits = db.query_expanded(&user("alice"), &name("notes"), None, None, &paths, capped_at(children - 1)).unwrap();
    let kept: Vec<usize> = fits.nodes.iter().map(|node| node.node).collect();
    assert_eq!(kept, [0, 1, 2]);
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
            let answer = db.query_expanded(&alice, &name("notes"), None, None, &plan, capped_at(10_000)).unwrap();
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
