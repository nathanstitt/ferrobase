//! The snapshot differential of expand (spec section 12): `Database::query_expanded` equals a model in
//! this file, with a cap of 3.
//!
//! The model does not use the expand code of the database. It reads the rows that the user may read
//! only with `Database::query` (and the root with `query` or `query_ordered`: the paths that parts 1a,
//! 1b and 2a proved), and walks the plan level by level in plain Rust (spec section 6.4):
//! - a forward node: the readable rows of the target whose id is a non-null value of the link field
//!   in the parent node's rows, in id order;
//! - a back node: for each parent row, the readable rows of the child whose link field is the parent's
//!   id, in id order, the first `cap` of them; the parent is capped when it has more;
//! - the left-out rule (spec section 10.4): a node of a dependent collection (`teams`) has no entry, and
//!   neither has any node under it. (The rows of a case are far below the row and byte limits; those are
//!   in `expand_query.rs`.)
//!
//! Random rows of `teams` (dependent: `exists` over `members`), `members`, `authors`, `notes` (a tree)
//! and `comments`, with private rows that the read rule hides from other users, a field read rule on a
//! field that is not a link (`secret`), null links, links to rows that the user may not read, and parents
//! with 0 to 6 children; random users; root filters (also on the hidden field) and ordered windows; 1 to
//! 3 paths of depth 1 to 3 (forward, back, self and nested). For each user:
//!
//! 1. `query_expanded` equals the model: the root rows, the end of a window, `seq`, and each node's rows
//!    and capped parents.
//! 2. For each back node, `query_children` of the parent node's ids equals the model's node.
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::atomic::{AtomicUsize, Ordering as Atomic},
};

use ferrobase_data::{
    CollectionName, Database, Direction, ExpandPlan, Expr, Extent, Link, NodeRows, Nulls, OrderTerm, Row, RowId, Scalar, User, Value,
    WindowEnd,
};
use proptest::{
    prelude::*,
    test_runner::{Config, TestCaseError, TestRunner},
};

#[path = "support/expand_fixture.rs"]
mod expand_fixture;
mod support;

use expand_fixture::{capped_at, id, name, name_of, open, put, text, user};
use ferrobase_data::test_id;

/// The cap of the back nodes: small, so that parents with 0, 1, cap - 1, cap and cap + 1 readable
/// children are common.
const CAP: usize = 3;

const CASES: u32 = 1000;

const USERS: [&str; 3] = ["alice", "bob", "carol"];

/// The owners of rows: carol owns nothing, so she reads only public rows.
const OWNERS: [&str; 2] = ["alice", "bob"];

const TEAMS: [&str; 3] = ["t1", "t2", "T"];

/// Names with case, a composed and a decomposed é, and a character above U+FFFF. A row's id is `test_id` of
/// its name, and test ids sort as the bytes of their names do, so id order is byte order of the names.
const AUTHOR_IDS: [&str; 6] = ["a", "B", "b", "é", "e\u{301}", "\u{1F600}"];

const NOTE_IDS: [&str; 8] = ["n0", "N1", "n2", "é", "e\u{301}", "\u{1F600}", "z", "n9"];

const COMMENT_IDS: [&str; 26] = [
    "c00",
    "c01",
    "c02",
    "c03",
    "c04",
    "c05",
    "c06",
    "c07",
    "c08",
    "c09",
    "c10",
    "c11",
    "c12",
    "c13",
    "c14",
    "c15",
    "c16",
    "c17",
    "c18",
    "c19",
    "C",
    "c",
    "é",
    "e\u{301}",
    "\u{1F600}",
    "z",
];

const TITLES: [&str; 4] = ["a", "B", "b", "é"];

/// The paths that a case picks from: forward, back, self (`parent`, `notes_via_parent`), nested to depth
/// 3, back then forward then back (`comments_via_note.author.notes_via_author`), and through the dependent `teams`.
const PATHS: [&str; 16] = [
    "author",
    "author.team",
    "author.team.authors_via_team",
    "author.team.members_via_team",
    "author.notes_via_author",
    "parent",
    "parent.parent",
    "parent.parent.parent",
    "parent.author",
    "comments_via_note",
    "comments_via_note.author",
    "comments_via_note.author.team",
    "comments_via_note.author.notes_via_author",
    "notes_via_parent",
    "notes_via_parent.comments_via_note",
    "notes_via_parent.notes_via_parent.notes_via_parent",
];

#[derive(Debug, Clone)]
struct Author {
    owner: usize,
    private: bool,
    team: Option<usize>,
}

#[derive(Debug, Clone)]
struct Note {
    owner: usize,
    private: bool,
    title: Option<usize>,
    /// An index into the authors, taken modulo their count; `None` is a null link.
    author: Option<usize>,
    /// An index into the notes before this one, taken modulo their count; `None` is a null link.
    parent: Option<usize>,
}

#[derive(Debug, Clone)]
struct Comment {
    note: Option<usize>,
    author: Option<usize>,
    owner: usize,
    private: bool,
}

/// The rows of one case. The ids of the comments are shuffled, so that the first children by id are
/// any of them.
#[derive(Debug, Clone)]
struct Data {
    members: Vec<(usize, usize)>,
    authors: Vec<Author>,
    notes: Vec<Note>,
    comments: Vec<Comment>,
    comment_ids: Vec<&'static str>,
}

fn data() -> impl Strategy<Value = Data> {
    let pairs: Vec<(usize, usize)> = (0..TEAMS.len()).flat_map(|team| (0..USERS.len()).map(move |user| (team, user))).collect();
    let link = |weight: f64| proptest::option::weighted(weight, 0usize..64);
    let author = (0..OWNERS.len(), proptest::bool::weighted(0.3), proptest::option::weighted(0.7, 0..TEAMS.len()))
        .prop_map(|(owner, private, team)| Author { owner, private, team });
    let note = (0..OWNERS.len(), proptest::bool::weighted(0.3), proptest::option::of(0..TITLES.len()), link(0.8), link(0.7))
        .prop_map(|(owner, private, title, author, parent)| Note { owner, private, title, author, parent });
    let comment = (link(0.9), link(0.6), 0..OWNERS.len(), proptest::bool::weighted(0.3))
        .prop_map(|(note, author, owner, private)| Comment { note, author, owner, private });
    (
        proptest::sample::subsequence(pairs.clone(), 0..=pairs.len()),
        proptest::collection::vec(author, 0..=AUTHOR_IDS.len()),
        proptest::collection::vec(note, 0..=NOTE_IDS.len()),
        proptest::collection::vec(comment, 0..=COMMENT_IDS.len()),
        Just(COMMENT_IDS.to_vec()).prop_shuffle(),
    )
        .prop_map(|(members, authors, notes, comments, comment_ids)| Data { members, authors, notes, comments, comment_ids })
}

/// The root of a case: a filter or none, and an order with an extent or none.
#[derive(Debug, Clone)]
struct Root {
    filter: Option<Expr>,
    order: Option<(Vec<OrderTerm>, Extent)>,
}

fn root() -> impl Strategy<Value = Root> {
    let json = |text: &str| -> Option<Expr> { Some(ferrobase_data::condition_from_str(text).unwrap()) };
    let filter = proptest::sample::select(vec![
        None,
        json(r#"{"title": {"_neq": "a"}}"#),
        json(r#"{"private": {"_eq": false}}"#),
        json(r#"{"secret": {"_is_null": true}}"#),
        json(r#"{"title": {"_in": ["B", "é", null]}}"#),
    ]);
    let term = |field: &str, direction: Direction, nulls: Nulls| OrderTerm { field: field.into(), direction, nulls };
    let order = proptest::option::weighted(
        0.4,
        (
            proptest::sample::select(vec![
                vec![term("title", Direction::Asc, Nulls::Last)],
                vec![term("title", Direction::Desc, Nulls::First), term("owner", Direction::Asc, Nulls::Last)],
                vec![term("secret", Direction::Asc, Nulls::First)],
            ]),
            prop_oneof![(1usize..=5).prop_map(Extent::Limit), Just(Extent::All), Just(Extent::Until(Scalar::Text("b".into())))],
        ),
    );
    (filter, order).prop_map(|(filter, order)| Root { filter, order })
}

#[derive(Debug, Clone)]
struct Case {
    data: Data,
    root: Root,
    paths: Vec<String>,
}

fn case() -> impl Strategy<Value = Case> {
    let paths = proptest::collection::vec(proptest::sample::select(PATHS.to_vec()), 1..=3)
        .prop_map(|paths| paths.into_iter().map(str::to_string).collect::<Vec<_>>());
    (data(), root(), paths).prop_map(|(data, root, paths)| Case { data, root, paths })
}

/// Replaces every row of every table with `data`, with raw SQL on the writer (no commit, no seq).
fn store(db: &Database, data: &Data) {
    db.with_writer(|conn| {
        conn.execute_batch(
            "DELETE FROM notes_comments; UPDATE notes_notes SET parent = NULL; DELETE FROM notes_notes; DELETE FROM notes_authors;
             DELETE FROM notes_members; DELETE FROM notes_teams;",
        )
    })
    .unwrap()
    .unwrap();
    put(db, "teams", TEAMS.iter().map(|team| vec![("id", id(Some(team)))]).collect());
    let members = data.members.iter().enumerate();
    put(
        db,
        "members",
        members
            .map(|(index, (team, user))| {
                vec![("id", id(Some(&format!("m{index}")))), ("team", id(Some(TEAMS[*team]))), ("user", id(Some(USERS[*user])))]
            })
            .collect(),
    );
    let authors = data.authors.iter().enumerate();
    put(
        db,
        "authors",
        authors
            .map(|(index, author)| {
                vec![
                    ("id", id(Some(AUTHOR_IDS[index]))),
                    ("name", Scalar::Text(format!("name {index}"))),
                    ("owner", id(Some(OWNERS[author.owner]))),
                    ("private", Scalar::Bool(author.private)),
                    ("secret", Scalar::Text(format!("secret {index}"))),
                    ("team", id(author.team.map(|team| TEAMS[team]))),
                ]
            })
            .collect(),
    );
    let author_of = |link: Option<usize>| id(link.filter(|_| !data.authors.is_empty()).map(|link| AUTHOR_IDS[link % data.authors.len()]));
    let notes = data.notes.iter().enumerate();
    // In index order: a parent is always an earlier note, so it is in the table first.
    put(
        db,
        "notes",
        notes
            .map(|(index, note)| {
                let parent = note.parent.filter(|_| index > 0).map(|link| NOTE_IDS[link % index]);
                vec![
                    ("id", id(Some(NOTE_IDS[index]))),
                    ("title", text(note.title.map(|title| TITLES[title]))),
                    ("owner", id(Some(OWNERS[note.owner]))),
                    ("private", Scalar::Bool(note.private)),
                    ("secret", Scalar::Text(format!("secret {index}"))),
                    ("author", author_of(note.author)),
                    ("parent", id(parent)),
                ]
            })
            .collect(),
    );
    let comments = data.comments.iter().enumerate();
    put(
        db,
        "comments",
        comments
            .map(|(index, comment)| {
                let note = comment.note.filter(|_| !data.notes.is_empty()).map(|link| NOTE_IDS[link % data.notes.len()]);
                vec![
                    ("id", id(Some(data.comment_ids[index]))),
                    ("note", id(note)),
                    ("author", author_of(comment.author)),
                    ("owner", id(Some(OWNERS[comment.owner]))),
                    ("private", Scalar::Bool(comment.private)),
                    ("body", Scalar::Text(format!("body {index}"))),
                    ("secret", Scalar::Text(format!("secret {index}"))),
                ]
            })
            .collect(),
    );
}

fn row_id(row: &Row) -> Option<&str> {
    match row.get("id") {
        Some(Value::Text(id)) => Some(id),
        _ => None,
    }
}

fn link(row: &Row, field: &str) -> Option<String> {
    match row.get(field) {
        Some(Value::Text(id)) => Some(id.clone()),
        _ => None,
    }
}

/// The model's node `index`, or `None` when it is left out.
fn kept(nodes: &[NodeRows], index: usize) -> Option<&NodeRows> {
    nodes.iter().find(|node| node.node == index)
}

/// What a node of the model saw, for the coverage counts.
#[derive(Default)]
struct Seen {
    /// Forward keys whose row exists but the user may not read.
    hidden_targets: usize,
    /// Parent rows of a forward node with a null link.
    null_links: usize,
    /// Back parents by their count of readable children: 0, 1, cap - 1, cap, more.
    children: [usize; 5],
    /// Back parents with exactly `cap` readable children and more children in all (hidden ones).
    hidden_over_cap: usize,
    /// Node rows that lack a field of their collection (a field rule hides it).
    hidden_fields: usize,
    /// Nodes of `teams` (dependent) that are left out with parent rows that link to a team, and non-empty nodes of depth 3.
    dependent_left_out: usize,
    deep_rows: usize,
    /// Non-empty nodes of a path back, then forward, then back.
    back_forward_back_rows: usize,
}

/// The model of spec sections 6.4 and 10.4: `Database::query` for the readable rows of each collection, then
/// the plan walked level by level in plain Rust, with no entry for a dependent node and the nodes under it.
fn model(db: &Database, who: &User, root_rows: &[Row], plan: &ExpandPlan, cap: usize, seen: &mut Seen) -> Vec<NodeRows> {
    let mut readable: BTreeMap<CollectionName, Vec<Row>> = BTreeMap::new();
    let mut all_ids: BTreeMap<CollectionName, Vec<Row>> = BTreeMap::new();
    let mut nodes: Vec<NodeRows> = Vec::new();
    for (index, node) in plan.nodes().iter().enumerate() {
        let parent_rows: &[Row] = match node.parent {
            None => root_rows,
            Some(parent) => match kept(&nodes, parent) {
                Some(parent) => &parent.rows,
                None => continue,
            },
        };
        if node.collection == name("teams") {
            if let Link::Forward { field } = &node.link
                && parent_rows.iter().any(|row| link(row, field).is_some())
            {
                seen.dependent_left_out += 1;
            }
            continue;
        }
        let rows = readable.entry(node.collection.clone()).or_insert_with(|| db.query(who, &node.collection, None).unwrap().rows).clone();
        // Every row of the collection, read as alice and bob together, to tell a hidden row from a missing one.
        let every = all_ids
            .entry(node.collection.clone())
            .or_insert_with(|| {
                let mut every: BTreeMap<String, Row> = BTreeMap::new();
                for owner in OWNERS {
                    for row in db.query(&user(owner), &node.collection, None).unwrap().rows {
                        every.insert(row_id(&row).unwrap().to_string(), row);
                    }
                }
                every.into_values().collect()
            })
            .clone();
        let result = match &node.link {
            Link::Forward { field } => {
                seen.null_links += parent_rows.iter().filter(|row| link(row, field).is_none()).count();
                let keys: BTreeSet<String> = parent_rows.iter().filter_map(|row| link(row, field)).collect();
                let rows: Vec<Row> = rows.into_iter().filter(|row| keys.contains(row_id(row).unwrap())).collect();
                seen.hidden_targets += keys.len() - rows.len();
                NodeRows { node: index, rows, capped: vec![] }
            }
            Link::Back { field } => {
                let parents: BTreeSet<String> = parent_rows.iter().filter_map(|row| link(row, "id")).collect();
                let mut by_parent: BTreeMap<String, Vec<Row>> = BTreeMap::new();
                for row in rows {
                    if let Some(parent) = link(&row, field).filter(|parent| parents.contains(parent)) {
                        by_parent.entry(parent).or_default().push(row);
                    }
                }
                let (mut kept, mut capped) = (Vec::new(), Vec::new());
                for parent in &parents {
                    let children = by_parent.remove(parent).unwrap_or_default();
                    let slot = match children.len() {
                        0 => 0,
                        1 => 1,
                        n if n == cap - 1 => 2,
                        n if n == cap => 3,
                        _ => 4,
                    };
                    seen.children[slot] += 1;
                    let total = every.iter().filter(|row| link(row, field).as_deref() == Some(parent.as_str())).count();
                    if children.len() == cap && total > cap {
                        seen.hidden_over_cap += 1;
                    }
                    if children.len() > cap {
                        capped.push(RowId::from(parent.as_str()));
                    }
                    kept.extend(children.into_iter().take(cap));
                }
                kept.sort_by(|a, b| row_id(a).cmp(&row_id(b)));
                NodeRows { node: index, rows: kept, capped }
            }
        };
        let fields = db.schema().collections[&node.collection].fields.len() + 1;
        seen.hidden_fields += result.rows.iter().filter(|row| row.len() < fields).count();
        if !result.rows.is_empty() && node.path.split('.').count() == 3 {
            seen.deep_rows += 1;
        }
        if !result.rows.is_empty() && node.path == "comments_via_note.author.notes_via_author" {
            seen.back_forward_back_rows += 1;
        }
        nodes.push(result);
    }
    nodes
}

/// What the cases covered, so that the test shows that each shape occurs.
#[derive(Default)]
struct Coverage {
    hidden_targets: AtomicUsize,
    null_links: AtomicUsize,
    children: [AtomicUsize; 5],
    hidden_over_cap: AtomicUsize,
    hidden_fields: AtomicUsize,
    dependent_left_out: AtomicUsize,
    deep_rows: AtomicUsize,
    back_forward_back_rows: AtomicUsize,
    windows: AtomicUsize,
    differing_users: AtomicUsize,
}

impl Coverage {
    fn add(&self, seen: &Seen) {
        let add = |count: &AtomicUsize, value: usize| count.fetch_add(value, Atomic::Relaxed);
        add(&self.hidden_targets, seen.hidden_targets);
        add(&self.null_links, seen.null_links);
        for (count, value) in self.children.iter().zip(seen.children) {
            add(count, value);
        }
        add(&self.hidden_over_cap, seen.hidden_over_cap);
        add(&self.hidden_fields, seen.hidden_fields);
        add(&self.dependent_left_out, seen.dependent_left_out);
        add(&self.deep_rows, seen.deep_rows);
        add(&self.back_forward_back_rows, seen.back_forward_back_rows);
    }
}

fn check(db: &Database, case: &Case, coverage: &Coverage) -> Result<(), TestCaseError> {
    store(db, &case.data);
    let plan = expand_fixture::schema().expand_plan(&name("notes"), &case.paths).unwrap();
    let filter = case.root.filter.as_ref();
    let order = case.root.order.as_ref().map(|(terms, extent)| (terms.as_slice(), extent));
    let mut answers = Vec::new();
    for who in USERS.map(user) {
        let (root_rows, end, seq) = match order {
            None => {
                let snapshot = db.query(&who, &name("notes"), filter).unwrap();
                (snapshot.rows, None, snapshot.seq)
            }
            Some((terms, extent)) => {
                let snapshot = db.query_ordered(&who, &name("notes"), filter, terms, extent).unwrap();
                (snapshot.rows, Some(snapshot.end), snapshot.seq)
            }
        };
        let mut seen = Seen::default();
        let nodes = model(db, &who, &root_rows, &plan, CAP, &mut seen);
        let answer = db.query_expanded(&who, &name("notes"), filter, order, &plan, capped_at(CAP)).unwrap();
        prop_assert_eq!(&answer.rows, &root_rows, "user {}: the root", who.id.as_str());
        prop_assert_eq!(&answer.end, &end, "user {}: the end", who.id.as_str());
        prop_assert_eq!(answer.seq, seq);
        let kept_nodes = |nodes: &[NodeRows]| nodes.iter().map(|node| plan.nodes()[node.node].path.clone()).collect::<Vec<_>>();
        prop_assert_eq!(kept_nodes(&answer.nodes), kept_nodes(&nodes), "user {}: the nodes that are not left out", who.id.as_str());
        for (actual, expected) in answer.nodes.iter().zip(&nodes) {
            let node = &plan.nodes()[expected.node];
            prop_assert_eq!(actual, expected, "user {}, node {}", who.id.as_str(), node.path.as_str());
            if let Link::Back { field } = &node.link {
                let parent_rows = match node.parent {
                    None => &root_rows,
                    Some(parent) => &kept(&nodes, parent).expect("the parent of a kept node is kept").rows,
                };
                let parents: Vec<RowId> = parent_rows.iter().filter_map(|row| row_id(row)).map(RowId::from).collect();
                let children = db.query_children(&who, &node.collection, field, &parents, CAP).unwrap();
                prop_assert_eq!(&children.rows, &expected.rows, "user {}, children of {}", who.id.as_str(), node.path.as_str());
                prop_assert_eq!(&children.capped, &expected.capped, "user {}, capped of {}", who.id.as_str(), node.path.as_str());
            }
        }
        coverage.add(&seen);
        if matches!(end, Some(WindowEnd::Until(_))) {
            coverage.windows.fetch_add(1, Atomic::Relaxed);
        }
        answers.push(answer.nodes);
    }
    if answers.windows(2).any(|pair| pair[0] != pair[1]) {
        coverage.differing_users.fetch_add(1, Atomic::Relaxed);
    }
    Ok(())
}

/// Runs the cases with the given runner and returns what they covered.
fn run_cases(mut runner: TestRunner) -> Coverage {
    let dir = tempfile::tempdir().unwrap();
    let db = open(dir.path());
    let coverage = Coverage::default();
    runner.run(&case(), |case| check(&db, &case, &coverage)).unwrap();
    coverage
}

#[test]
fn the_expanded_snapshot_equals_the_in_memory_model() {
    // A random seed: the test asserts the property only. Coverage is asserted on the fixed seed below.
    run_cases(TestRunner::new(Config { cases: CASES, source_file: Some(file!()), ..Config::default() }));
}

/// Each shape occurs in the generated cases: a target that the user may not read, a null link, parents
/// with 0, 1, cap - 1, cap and more readable children, a parent at the cap with hidden children beyond
/// it, a hidden field, a dependent node left out where its parent rows link to a team, a non-empty node of depth 3, a non-empty node of a path
/// back, then forward, then back, a window with an end,
/// users with different nodes. A fixed seed, so that a count of zero is a defect of the strategy and
/// never a chance of one run.
#[test]
fn the_strategy_reaches_every_shape_on_a_fixed_seed() {
    let config = Config { cases: CASES, failure_persistence: None, max_shrink_iters: 0, ..Config::default() };
    let runner =
        TestRunner::new_with_rng(config, proptest::test_runner::TestRng::deterministic_rng(proptest::test_runner::RngAlgorithm::ChaCha));
    let coverage = run_cases(runner);
    let load = |count: &AtomicUsize| count.load(Atomic::Relaxed);
    let counts = [
        ("hidden targets", load(&coverage.hidden_targets)),
        ("null links", load(&coverage.null_links)),
        ("parents with 0 children", load(&coverage.children[0])),
        ("parents with 1 child", load(&coverage.children[1])),
        ("parents with cap - 1 children", load(&coverage.children[2])),
        ("parents with cap children", load(&coverage.children[3])),
        ("parents with more than cap children", load(&coverage.children[4])),
        ("parents at the cap with hidden children beyond it", load(&coverage.hidden_over_cap)),
        ("rows with a hidden field", load(&coverage.hidden_fields)),
        ("dependent nodes left out with links", load(&coverage.dependent_left_out)),
        ("depth-3 nodes with rows", load(&coverage.deep_rows)),
        ("back-forward-back nodes with rows", load(&coverage.back_forward_back_rows)),
        ("windows with an end", load(&coverage.windows)),
        ("cases where users differ", load(&coverage.differing_users)),
    ];
    println!("coverage: {counts:?}");
    assert!(counts.iter().all(|(_, count)| *count > 0), "a shape never occurred: {counts:?}");
}

/// Every path of the strategy plans; the model itself on fixed rows, so that a defect of the model shows
/// apart from the server.
#[test]
fn the_model_walks_the_plan_of_section_6_4() {
    for path in PATHS {
        expand_fixture::schema().expand_plan(&name("notes"), &[path.to_string()]).unwrap();
    }
    let dir = tempfile::tempdir().unwrap();
    let db = open(dir.path());
    let data = Data {
        members: vec![(0, 0)],
        authors: vec![Author { owner: 0, private: false, team: Some(0) }, Author { owner: 1, private: true, team: None }],
        notes: vec![
            Note { owner: 0, private: false, title: Some(0), author: Some(0), parent: None },
            Note { owner: 1, private: false, title: None, author: Some(1), parent: Some(0) },
        ],
        comments: (0..5).map(|index| Comment { note: Some(0), author: None, owner: 1, private: index == 0 }).collect(),
        comment_ids: COMMENT_IDS.to_vec(),
    };
    store(&db, &data);
    let alice = user("alice");
    let plan = expand_fixture::schema().expand_plan(&name("notes"), &["author.team".into(), "comments_via_note".into()]).unwrap();
    let root = db.query(&alice, &name("notes"), None).unwrap().rows;
    let nodes = model(&db, &alice, &root, &plan, CAP, &mut Seen::default());
    let ids = |node: &NodeRows| node.rows.iter().map(|row| name_of(row_id(row).unwrap())).collect::<Vec<_>>();
    // n0's author "a" is alice's; N1's "B" is bob's and private. "a" is in team t1, but `teams` is
    // dependent: the node `author.team` (node 2) is left out.
    assert_eq!(nodes.iter().map(|node| node.node).collect::<Vec<_>>(), [0, 1]);
    assert_eq!(ids(&nodes[0]), ["a"]);
    // n0 has the comments c00 (private, bob's) and c01 to c04: alice reads 4, the cap keeps 3.
    assert_eq!(ids(&nodes[1]), ["c01", "c02", "c03"]);
    assert_eq!(nodes[1].capped, vec![RowId::from(test_id("n0").as_str())]);
}
