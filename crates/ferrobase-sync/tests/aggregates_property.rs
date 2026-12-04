//! The property test of live aggregates (spec section 12, "Aggregate property test"): model clients on the
//! real server, random aggregates of several users, random histories of commits, and random disconnects,
//! reconnects and server restarts, with `aggregate_interval` 0.
//!
//! The collections: `items` is plain, with a read rule that hides the private items of other users, a field
//! read rule (`h`, readable by the row's owner), a `cascade` relation (`project`) and a `setNull` relation
//! (`origin`) to `projects`; `tasks` is dependent (`exists` over `members`). An aggregate is on `items` or on
//! `tasks`, with a filter (also on the hidden field), 0 to 2 group fields and 1 to 4 measures. A connection
//! can also hold a plain subscription of `items`.
//!
//! The writes: inserts, updates that move rows between groups and across the filter, deletes, project
//! deletes that cascade and set null, changes of rows that the user cannot read, changes of the hidden field,
//! and writes to `members` (the dependency of the `exists` rule of `tasks`). Some cases insert 1001 rows in
//! one commit (`too_many_groups` for an aggregate grouped by `id`), and some ints are `MAX_INT` (a `sum` of
//! two is `aggregate_overflow`): an aggregate that ends with such an error is legal when the model refuses
//! with the same code at a state that the aggregate could read.
//!
//! What is asserted:
//! 1. After each `aggSnapshot` and `aggChange` of seq S, the groups that the model client holds equal the
//!    in-memory model (`aggregate_model.rs`, shared with the data layer's differential) over the rows that
//!    the user may read at S: exactly, except a real `sum` or `avg` (the tolerance of spec section 8.4,
//!    relative to the sum of the magnitudes of the terms). So no frame holds a group built from rows that
//!    the user may not read.
//! 2. When the system is settled (the `commit` frame of the last write on each connected client, then
//!    `Hub::aggregates_settled`, then a `ping` and its `pong`), each live aggregate's groups equal a fresh
//!    `Database::query_aggregate` for its user exactly, and the model.
//! 3. On every frame: the `seq` of the `aggChange` frames of one aggregate rises on a connection; no
//!    `aggChange` comes between the `change` frames of a commit and its `commit` frame; nothing comes for an
//!    aggregate after its `error`, whose code the model also gives at a state after the aggregate's last frame.
//!
//! Each case runs on a current-thread runtime: `TestServer::write_as` blocks the thread until the commit, so
//! the connection tasks run only while the test reads frames or waits for the hub. Every wait is on a frame
//! or on the hub's settled seam, never on a time.
use std::{
    cmp::Ordering as Order,
    collections::{BTreeMap, BTreeSet},
    sync::atomic::{AtomicUsize, Ordering},
    time::Duration,
};

use ferrobase_data::{
    AggregateFn, AggregateQuery, CollectionName, Expr, Group, Hooks, HooksFactory, MAX_INT, Measure, NoHooks, Scalar, User,
};
use ferrobase_sync::test_support::{
    Client, Deletes, Held, HeldAggregates, TEST_SCHEMA_VERSION, TestServer, start_with_aggregate_interval, test_id,
};
use futures_util::FutureExt;
use proptest::{
    prelude::*,
    test_runner::{Config, FileFailurePersistence, TestCaseError, TestError, TestRunner},
};
use serde_json::{Value, json};

#[path = "../../ferrobase-data/tests/support/aggregate_model.rs"]
mod aggregate_model;

use aggregate_model::{ModelGroup, compare_values, model, same};

const SCHEMA: &str = r#"{
    "formatVersion": 2,
    "collections": {
        "projects": {
            "fields": { "name": { "type": "text", "required": false } },
            "indexes": [],
            "rules": { "read": { "and": [] }, "create": { "and": [] }, "update": { "and": [] }, "delete": { "and": [] } }
        },
        "items": {
            "fields": {
                "owner": { "type": "text", "required": true },
                "cat": { "type": "enum", "values": ["a", "B", "é"], "required": false },
                "n": { "type": "int", "required": false },
                "r": { "type": "real", "required": false },
                "b": { "type": "bool", "required": false },
                "private": { "type": "bool", "required": true },
                "h": { "type": "int", "required": false, "read": { "eq": [{ "field": "owner" }, { "user": "id" }] } },
                "project": { "type": "relation", "target": "projects", "onDelete": "cascade", "required": false },
                "origin": { "type": "relation", "target": "projects", "onDelete": "setNull", "required": false }
            },
            "indexes": [],
            "rules": {
                "read": { "or": [{ "eq": [{ "field": "private" }, { "value": false }] }, { "eq": [{ "field": "owner" }, { "user": "id" }] }] },
                "create": { "and": [] }, "update": { "and": [] }, "delete": { "and": [] }
            }
        },
        "members": {
            "fields": { "project": { "type": "text", "required": true }, "user": { "type": "text", "required": true } },
            "indexes": [],
            "rules": { "read": { "eq": [{ "field": "user" }, { "user": "id" }] }, "create": { "and": [] }, "update": { "and": [] }, "delete": { "and": [] } }
        },
        "tasks": {
            "fields": {
                "project": { "type": "text", "required": true },
                "tag": { "type": "text", "required": false },
                "size": { "type": "int", "required": false }
            },
            "indexes": [],
            "rules": {
                "read": { "exists": { "collection": "members", "where": [[{ "other": "project" }, { "field": "project" }], [{ "other": "user" }, { "user": "id" }]] } },
                "create": { "and": [] }, "update": { "and": [] }, "delete": { "and": [] }
            }
        }
    }
}"#;

const ITEMS: &str = "notes/items";
const PROJECTS: &str = "notes/projects";
const MEMBERS: &str = "notes/members";
const TASKS: &str = "notes/tasks";

/// The names of the users; their ids are `test_id` of the names (`user_id`).
const USERS: [&str; 3] = ["alice", "bob", "carol"];
const CATS: [&str; 3] = ["a", "B", "é"];
const TAGS: [&str; 3] = ["x", "Y", "é"];
const REALS: [f64; 8] = [-3.5, -0.25, 0.0, 0.5, 2.0, 1e6, 0.1, 1.0 / 3.0];
const PROJECT_IDS: usize = 3;
const ITEM_IDS: usize = 8;
const TASK_IDS: usize = 5;
/// The rows of a flood: one more than `MAX_GROUPS`.
const FLOOD_ROWS: usize = 1001;
/// The proptest cases (the task brief).
const CASES: u32 = 300;
/// The text that every failure of the property itself holds: the meta-test asserts it.
const DIFFERS: &str = "the held groups differ";

// ---- The writes ----

#[derive(Debug, Clone)]
enum ItemSet {
    Owner(usize),
    Cat(Option<usize>),
    N(Option<i64>),
    R(Option<usize>),
    B(Option<bool>),
    Private(bool),
    /// The field that only the owner reads.
    H(Option<i64>),
    Project(Option<usize>),
    Origin(Option<usize>),
}

#[derive(Debug, Clone)]
struct ItemRow {
    owner: usize,
    cat: Option<usize>,
    n: Option<i64>,
    r: Option<usize>,
    b: Option<bool>,
    private: bool,
    h: Option<i64>,
    project: Option<usize>,
    origin: Option<usize>,
}

#[derive(Debug, Clone)]
enum Op {
    ItemInsert {
        item: usize,
        row: ItemRow,
    },
    ItemSet {
        item: usize,
        set: ItemSet,
    },
    ItemDelete {
        item: usize,
    },
    ProjectInsert {
        project: usize,
    },
    /// Cascades to the items of the project and sets their `origin` to null.
    ProjectDelete {
        project: usize,
    },
    MemberInsert {
        project: usize,
        user: usize,
    },
    MemberDelete {
        project: usize,
        user: usize,
    },
    TaskInsert {
        task: usize,
        project: usize,
        tag: Option<usize>,
        size: Option<i64>,
    },
    TaskSet {
        task: usize,
        project: usize,
        tag: Option<usize>,
        size: Option<i64>,
    },
    TaskDelete {
        task: usize,
    },
}

fn int() -> impl Strategy<Value = Option<i64>> {
    prop::option::weighted(0.8, prop_oneof![3 => -3i64..=3, 1 => Just(MAX_INT)])
}

fn op() -> impl Strategy<Value = Op> {
    let user = 0..USERS.len();
    let cat = prop::option::of(0..CATS.len());
    let real = prop::option::of(0..REALS.len());
    let bool_or_null = prop::option::of(any::<bool>());
    let hidden = prop::option::of(-1i64..=1);
    let project = prop::option::of(0..PROJECT_IDS);
    let row = (
        user.clone(),
        cat.clone(),
        int(),
        real.clone(),
        bool_or_null.clone(),
        prop::bool::weighted(0.3),
        hidden.clone(),
        project.clone(),
        project.clone(),
    )
        .prop_map(|(owner, cat, n, r, b, private, h, project, origin)| ItemRow { owner, cat, n, r, b, private, h, project, origin });
    let set = prop_oneof![
        2 => user.clone().prop_map(ItemSet::Owner),
        3 => cat.prop_map(ItemSet::Cat),
        3 => int().prop_map(ItemSet::N),
        // The largest exact int: two of them in one group make a `sum` of `n` overflow.
        2 => Just(ItemSet::N(Some(MAX_INT))),
        2 => real.prop_map(ItemSet::R),
        1 => bool_or_null.prop_map(ItemSet::B),
        2 => any::<bool>().prop_map(ItemSet::Private),
        2 => hidden.prop_map(ItemSet::H),
        1 => project.clone().prop_map(ItemSet::Project),
        1 => project.prop_map(ItemSet::Origin),
    ];
    let tag = prop::option::of(0..TAGS.len());
    let size = prop::option::of(-2i64..=2);
    prop_oneof![
        4 => (0..ITEM_IDS, row).prop_map(|(item, row)| Op::ItemInsert { item, row }),
        6 => (0..ITEM_IDS, set).prop_map(|(item, set)| Op::ItemSet { item, set }),
        2 => (0..ITEM_IDS).prop_map(|item| Op::ItemDelete { item }),
        1 => (0..PROJECT_IDS).prop_map(|project| Op::ProjectInsert { project }),
        1 => (0..PROJECT_IDS).prop_map(|project| Op::ProjectDelete { project }),
        2 => (0..PROJECT_IDS, user.clone()).prop_map(|(project, user)| Op::MemberInsert { project, user }),
        1 => (0..PROJECT_IDS, user).prop_map(|(project, user)| Op::MemberDelete { project, user }),
        2 => (0..TASK_IDS, 0..PROJECT_IDS, tag.clone(), size.clone()).prop_map(|(task, project, tag, size)| Op::TaskInsert { task, project, tag, size }),
        2 => (0..TASK_IDS, 0..PROJECT_IDS, tag, size).prop_map(|(task, project, tag, size)| Op::TaskSet { task, project, tag, size }),
        1 => (0..TASK_IDS).prop_map(|task| Op::TaskDelete { task }),
    ]
}

fn ops() -> impl Strategy<Value = Vec<Op>> {
    prop_oneof![3 => prop::collection::vec(op(), 1..=1), 1 => prop::collection::vec(op(), 2..=3)]
}

// ---- The aggregates ----

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Target {
    Items,
    Tasks,
}

impl Target {
    fn address(self) -> &'static str {
        match self {
            Target::Items => ITEMS,
            Target::Tasks => TASKS,
        }
    }

    fn groupable(self) -> &'static [&'static str] {
        match self {
            Target::Items => &["id", "owner", "cat", "b", "n", "project", "origin"],
            Target::Tasks => &["id", "project", "tag", "size"],
        }
    }

    /// The fields that `count`, `min` and `max` can name.
    fn ordered(self) -> &'static [&'static str] {
        match self {
            Target::Items => &["id", "owner", "cat", "n", "r", "b", "project", "origin"],
            Target::Tasks => &["id", "project", "tag", "size"],
        }
    }

    fn numbers(self) -> &'static [&'static str] {
        match self {
            Target::Items => &["n", "r"],
            Target::Tasks => &["size"],
        }
    }

    /// The filters: none, on plain fields, and (for items) on the hidden field.
    fn filters(self) -> Vec<Value> {
        match self {
            Target::Items => vec![
                Value::Null,
                json!({"eq": [{"field": "private"}, {"value": false}]}),
                json!({"in": [{"field": "cat"}, [{"value": "a"}, {"value": null}]]}),
                json!({"gte": [{"field": "n"}, {"value": 0}]}),
                json!({"eq": [{"field": "h"}, {"value": null}]}),
                json!({"gte": [{"field": "h"}, {"value": 0}]}),
                json!({"or": [{"eq": [{"field": "b"}, {"value": true}]}, {"lt": [{"field": "h"}, {"value": 1}]}]}),
                json!({"eq": [{"field": "owner"}, {"value": test_id("bob")}]}),
            ],
            Target::Tasks => {
                vec![Value::Null, json!({"gte": [{"field": "size"}, {"value": 0}]}), json!({"ne": [{"field": "tag"}, {"value": "x"}]})]
            }
        }
    }
}

#[derive(Debug, Clone)]
struct AggKind {
    target: Target,
    filter: usize,
    group_by: Vec<usize>,
    reversed: bool,
    measures: Vec<(u8, usize)>,
}

fn agg_kind() -> impl Strategy<Value = AggKind> {
    (
        prop_oneof![3 => Just(Target::Items), 1 => Just(Target::Tasks)],
        0..8usize,
        prop::collection::vec(0..7usize, 0..=2),
        any::<bool>(),
        prop::collection::vec((0..6u8, 0..8usize), 1..=4),
    )
        .prop_map(|(target, filter, group_by, reversed, measures)| AggKind { target, filter, group_by, reversed, measures })
}

/// One aggregate of a connection: its wire id, its address, its filter as JSON and parsed, and its request.
#[derive(Debug, Clone)]
struct Agg {
    id: String,
    address: &'static str,
    filter: Value,
    parsed: Option<Expr>,
    query: AggregateQuery,
}

fn agg_of(index: usize, kind: &AggKind) -> Agg {
    let target = kind.target;
    let pick = |list: &'static [&'static str], seed: usize| list[seed % list.len()].to_string();
    let mut group_by: Vec<String> = Vec::new();
    for seed in &kind.group_by {
        let field = pick(target.groupable(), *seed);
        if !group_by.contains(&field) {
            group_by.push(field);
        }
    }
    if kind.reversed {
        group_by.reverse();
    }
    let measures = kind
        .measures
        .iter()
        .enumerate()
        .map(|(position, (function, seed))| {
            let (function, field) = match function {
                0 => (AggregateFn::Count, None),
                1 => (AggregateFn::Count, Some(pick(target.ordered(), *seed))),
                2 => (AggregateFn::Sum, Some(pick(target.numbers(), *seed))),
                3 => (AggregateFn::Avg, Some(pick(target.numbers(), *seed))),
                4 => (AggregateFn::Min, Some(pick(target.ordered(), *seed))),
                _ => (AggregateFn::Max, Some(pick(target.ordered(), *seed))),
            };
            Measure { function, field, name: format!("m{position}") }
        })
        .collect();
    let filters = target.filters();
    let filter = filters[kind.filter % filters.len()].clone();
    let parsed = serde_json::from_value(filter.clone()).unwrap();
    Agg { id: format!("a{index}"), address: target.address(), filter, parsed, query: AggregateQuery { group_by, measures } }
}

fn agg_frame(agg: &Agg) -> Value {
    json!({"t": "agg", "id": agg.id, "collection": agg.address, "where": agg.filter, "groupBy": agg.query.group_by, "measures": agg.query.measures})
}

// ---- The steps ----

#[derive(Debug, Clone)]
enum Step {
    /// A batch of writes by one user.
    Write { user: usize, ops: Vec<Op> },
    /// Every connected client reads up to the last commit, the hub settles, and each client is checked.
    Sync,
    /// The client reads at most `frames` frames, and its socket is cut.
    Cut { conn: usize, frames: usize },
    /// A batch, then the client reads at most `frames` frames and its socket is cut: often between the
    /// `change` frames and the `commit` frame of the batch, or while an aggregate is dirty.
    WriteThenCut { user: usize, ops: Vec<Op>, conn: usize, frames: usize },
    /// A client that is away connects again and sends its `agg` and `sub` frames. With `race`, a batch is
    /// written after them and before it reads; with `cut_after`, its socket is cut again after that many
    /// frames. Else it reads everything.
    Reconnect { conn: usize, cut_after: Option<usize>, race: Option<(usize, Vec<Op>)> },
    /// Every socket is cut and the server starts again on the same data directory.
    Restart,
}

fn step(connections: usize) -> impl Strategy<Value = Step> {
    let conn = 0..connections;
    prop_oneof![
        12 => (0..USERS.len(), ops()).prop_map(|(user, ops)| Step::Write { user, ops }),
        2 => Just(Step::Sync),
        3 => (conn.clone(), 0..6usize).prop_map(|(conn, frames)| Step::Cut { conn, frames }),
        4 => (0..USERS.len(), prop::collection::vec(op(), 1..=4), conn.clone(), 0..4usize)
            .prop_map(|(user, ops, conn, frames)| Step::WriteThenCut { user, ops, conn, frames }),
        4 => (conn, prop::option::weighted(0.3, 0..6usize), prop::option::weighted(0.3, (0..USERS.len(), ops())))
            .prop_map(|(conn, cut_after, race)| Step::Reconnect { conn, cut_after, race }),
        1 => Just(Step::Restart),
    ]
}

#[derive(Debug, Clone)]
struct ConnKind {
    aggs: Vec<AggKind>,
    /// A plain subscription of `items` (filtered on `private` when true), or none.
    sub: Option<bool>,
}

#[derive(Debug, Clone)]
struct Case {
    /// The connections, one for each user in the order of `USERS`.
    connections: Vec<ConnKind>,
    /// The first rows, each written as its own commit by alice.
    initial: Vec<Op>,
    steps: Vec<Step>,
    /// The step before which 1001 rows are inserted in one commit (as an index into `steps`, modulo their count).
    flood: Option<usize>,
}

fn case() -> impl Strategy<Value = Case> {
    (1..=3usize).prop_flat_map(|count| {
        let conn = (prop::collection::vec(agg_kind(), 1..=3), prop::option::weighted(0.5, any::<bool>()))
            .prop_map(|(aggs, sub)| ConnKind { aggs, sub });
        (
            prop::collection::vec(conn, count..=count),
            prop::collection::vec(op(), 3..=10),
            prop::collection::vec(step(count), 4..=20),
            prop::option::weighted(0.25, 0..20usize),
        )
            .prop_map(|(connections, initial, steps, flood)| Case { connections, initial, steps, flood })
    })
}

// ---- The ids and the JSON of the writes ----

fn project_id(project: usize) -> String {
    test_id(&format!("p{project}"))
}

fn item_id(item: usize) -> String {
    test_id(&format!("i{item}"))
}

fn member_id(project: usize, user: usize) -> String {
    test_id(&format!("m{project}{user}"))
}

fn task_id(task: usize) -> String {
    test_id(&format!("t{task}"))
}

/// The id of the user of index `user` in `USERS`.
fn user_id(user: usize) -> String {
    test_id(USERS[user])
}

/// The name that `test_id` made `id` of: the bytes of the hex digits after the first `0`, up to the padding.
fn name_of(id: &str) -> String {
    let bytes: Vec<u8> =
        (1..id.len() - 1).step_by(2).map(|at| u8::from_str_radix(&id[at..at + 2], 16).unwrap()).take_while(|byte| *byte != 0).collect();
    String::from_utf8(bytes).unwrap()
}

fn optional<T>(value: Option<T>, map: impl FnOnce(T) -> Value) -> Value {
    value.map_or(Value::Null, map)
}

fn op_json(op: &Op) -> Value {
    match op {
        Op::ItemInsert { item, row } => json!({"op": "insert", "collection": ITEMS, "row": {
            "id": item_id(*item), "owner": user_id(row.owner), "cat": optional(row.cat, |c| json!(CATS[c])), "n": row.n,
            "r": optional(row.r, |r| json!(REALS[r])), "b": row.b, "private": row.private, "h": row.h,
            "project": optional(row.project, |p| json!(project_id(p))), "origin": optional(row.origin, |p| json!(project_id(p)))
        }}),
        Op::ItemSet { item, set } => {
            let set = match set {
                ItemSet::Owner(owner) => json!({"owner": user_id(*owner)}),
                ItemSet::Cat(cat) => json!({"cat": optional(*cat, |c| json!(CATS[c]))}),
                ItemSet::N(n) => json!({"n": n}),
                ItemSet::R(r) => json!({"r": optional(*r, |r| json!(REALS[r]))}),
                ItemSet::B(b) => json!({"b": b}),
                ItemSet::Private(private) => json!({"private": private}),
                ItemSet::H(h) => json!({"h": h}),
                ItemSet::Project(project) => json!({"project": optional(*project, |p| json!(project_id(p)))}),
                ItemSet::Origin(project) => json!({"origin": optional(*project, |p| json!(project_id(p)))}),
            };
            json!({"op": "update", "collection": ITEMS, "id": item_id(*item), "set": set})
        }
        Op::ItemDelete { item } => json!({"op": "delete", "collection": ITEMS, "id": item_id(*item)}),
        Op::ProjectInsert { project } => json!({"op": "insert", "collection": PROJECTS, "row": {"id": project_id(*project), "name": "x"}}),
        Op::ProjectDelete { project } => json!({"op": "delete", "collection": PROJECTS, "id": project_id(*project)}),
        Op::MemberInsert { project, user } => json!({"op": "insert", "collection": MEMBERS, "row": {
            "id": member_id(*project, *user), "project": project_id(*project), "user": user_id(*user)
        }}),
        Op::MemberDelete { project, user } => json!({"op": "delete", "collection": MEMBERS, "id": member_id(*project, *user)}),
        Op::TaskInsert { task, project, tag, size } => json!({"op": "insert", "collection": TASKS, "row": {
            "id": task_id(*task), "project": project_id(*project), "tag": optional(*tag, |t| json!(TAGS[t])), "size": size
        }}),
        Op::TaskSet { task, project, tag, size } => json!({"op": "update", "collection": TASKS, "id": task_id(*task), "set": {
            "project": project_id(*project), "tag": optional(*tag, |t| json!(TAGS[t])), "size": size
        }}),
        Op::TaskDelete { task } => json!({"op": "delete", "collection": TASKS, "id": task_id(*task)}),
    }
}

// ---- What exists now ----

/// The ids that exist now, read with SQL, as the indexes of the ids (the rows of a flood are left out).
#[derive(Debug, Default)]
struct Stored {
    projects: Vec<usize>,
    items: Vec<usize>,
    members: Vec<(usize, usize)>,
    tasks: Vec<usize>,
}

impl Stored {
    /// The ids after `op`, so that the next op of the same batch fits too. A cascade is left out: an op that
    /// names an item of a deleted project fails its batch, which is a case too.
    fn after(&mut self, op: &Op) {
        let add = |list: &mut Vec<usize>, index: usize| {
            if !list.contains(&index) {
                list.push(index);
            }
        };
        match op {
            Op::ItemInsert { item, .. } => add(&mut self.items, *item),
            Op::ItemDelete { item } => self.items.retain(|index| index != item),
            Op::ProjectInsert { project } => add(&mut self.projects, *project),
            Op::ProjectDelete { project } => self.projects.retain(|index| index != project),
            Op::MemberInsert { project, user } => {
                if !self.members.contains(&(*project, *user)) {
                    self.members.push((*project, *user));
                }
            }
            Op::MemberDelete { project, user } => self.members.retain(|pair| *pair != (*project, *user)),
            Op::TaskInsert { task, .. } => add(&mut self.tasks, *task),
            Op::TaskDelete { task } => self.tasks.retain(|index| index != task),
            Op::ItemSet { .. } | Op::TaskSet { .. } => {}
        }
    }
}

fn stored(server: &TestServer) -> Stored {
    server
        .database
        .with_writer(|conn| {
            let ids = |sql: &str| -> Vec<String> {
                let mut statement = conn.prepare(sql).unwrap();
                statement.query_map([], |row| row.get::<_, String>(0)).unwrap().map(Result::unwrap).collect()
            };
            let index = |id: &String| name_of(id)[1..].parse::<usize>().unwrap();
            Stored {
                projects: ids("SELECT id FROM notes_projects ORDER BY id").iter().map(index).collect(),
                // The items of the ops, not those of a flood (`f0000` ...).
                items: ids("SELECT id FROM notes_items ORDER BY id").iter().filter(|id| name_of(id).starts_with('i')).map(index).collect(),
                members: ids("SELECT id FROM notes_members ORDER BY id")
                    .iter()
                    .map(|id| name_of(id))
                    .map(|name| (name[1..2].parse().unwrap(), name[2..3].parse().unwrap()))
                    .collect(),
                tasks: ids("SELECT id FROM notes_tasks ORDER BY id").iter().map(index).collect(),
            }
        })
        .unwrap()
}

/// `op` moved to ids that exist (an update, a delete) or do not (an insert), and to relation values that
/// exist, when there are such ids: without it most batches fail.
fn fit(op: &Op, now: &Stored) -> Op {
    let pick = |list: &[usize], seed: usize| (!list.is_empty()).then(|| list[seed % list.len()]);
    let free = |count: usize, used: &[usize]| -> Vec<usize> { (0..count).filter(|index| !used.contains(index)).collect() };
    let project = |wanted: Option<usize>| wanted.and_then(|seed| pick(&now.projects, seed));
    let mut fitted = op.clone();
    match &mut fitted {
        Op::ItemInsert { item, row } => {
            *item = pick(&free(ITEM_IDS, &now.items), *item).unwrap_or(*item);
            row.project = project(row.project);
            row.origin = project(row.origin);
        }
        Op::ItemSet { item, set } => {
            *item = pick(&now.items, *item).unwrap_or(*item);
            if let ItemSet::Project(value) | ItemSet::Origin(value) = set {
                *value = project(*value);
            }
        }
        Op::ItemDelete { item } => *item = pick(&now.items, *item).unwrap_or(*item),
        Op::ProjectInsert { project: index } => *index = pick(&free(PROJECT_IDS, &now.projects), *index).unwrap_or(*index),
        Op::ProjectDelete { project: index } => *index = pick(&now.projects, *index).unwrap_or(*index),
        Op::MemberInsert { project: p, user } => {
            let absent: Vec<(usize, usize)> =
                (0..PROJECT_IDS).flat_map(|p| (0..USERS.len()).map(move |u| (p, u))).filter(|pair| !now.members.contains(pair)).collect();
            if !absent.is_empty() {
                (*p, *user) = absent[(*p * USERS.len() + *user) % absent.len()];
            }
        }
        Op::MemberDelete { project: p, user } => {
            if !now.members.is_empty() {
                (*p, *user) = now.members[(*p * USERS.len() + *user) % now.members.len()];
            }
        }
        Op::TaskInsert { task, .. } => *task = pick(&free(TASK_IDS, &now.tasks), *task).unwrap_or(*task),
        Op::TaskSet { task, .. } | Op::TaskDelete { task } => *task = pick(&now.tasks, *task).unwrap_or(*task),
    }
    fitted
}

// ---- What the run counts ----

#[derive(Default)]
struct Counts {
    commits: AtomicUsize,
    agg_changes: AtomicUsize,
    /// `aggChange` frames with deletes.
    agg_deletes: AtomicUsize,
    /// `aggSnapshot` frames after a reconnect (not the first socket of the connection).
    reconnect_snapshots: AtomicUsize,
    /// Cuts between the `change` frames and the `commit` frame of one commit.
    cuts_in_a_commit: AtomicUsize,
    /// Cuts while an aggregate of the hub was dirty or running.
    cuts_while_dirty: AtomicUsize,
    restarts: AtomicUsize,
    races: AtomicUsize,
    cascades: AtomicUsize,
    member_writes: AtomicUsize,
    task_writes: AtomicUsize,
    hidden_changes: AtomicUsize,
    floods: AtomicUsize,
    too_many_groups: AtomicUsize,
    overflows: AtomicUsize,
    /// Frames of an aggregate checked against the model at their seq.
    frame_checks: AtomicUsize,
    /// Live aggregates checked against a fresh query and the model when settled.
    settled_checks: AtomicUsize,
    /// Settled checks of aggregates with two group fields and more than one group.
    grouped_checks: AtomicUsize,
    /// Settled checks of a real `sum` or `avg` that is not null (compared with the tolerance).
    real_checks: AtomicUsize,
    /// Settled checks of a grouped aggregate of the dependent collection with at least one group.
    dependent_checks: AtomicUsize,
}

fn add(counter: &AtomicUsize) {
    counter.fetch_add(1, Ordering::Relaxed);
}

// ---- The model clients ----

/// A defect of the client model that the meta-test seeds, to show that the property finds it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Defect {
    None,
    /// The model client drops the `deletes` of each `aggChange`.
    IgnoreDeletes,
}

/// The model's answer for one aggregate at one state: the groups, or the code of the refusal.
type ModelAnswer = Result<Vec<ModelGroup>, &'static str>;

struct Conn {
    user: User,
    client: Option<Client>,
    aggs: Vec<Agg>,
    held: HeldAggregates,
    sub: Option<(String, Value)>,
    rows: Held,
    sockets: usize,
    ready_seq: u64,
    last_commit: u64,
    /// The `agg` and `sub` frames of this socket without an answer.
    unanswered: BTreeSet<String>,
    /// The last frame was a `change`: its commit's `commit` frame has not come.
    in_commit: bool,
}

struct Run<'a> {
    server: Option<TestServer>,
    conns: Vec<Conn>,
    /// The model's answer for each aggregate of each connection at each state (by seq).
    states: BTreeMap<u64, Vec<Vec<ModelAnswer>>>,
    /// The last seq at which a row of each id was deleted: a delete and an insert of one id in one batch
    /// reach a subscription as an update to `_version` 1 (`Held` accepts it then).
    deletes: Deletes,
    counts: &'a Counts,
    defect: Defect,
}

/// The model's answer for `agg` of `user` at the current state of the database.
fn model_answer(server: &TestServer, user: &User, agg: &Agg) -> ModelAnswer {
    let collection = CollectionName::parse(agg.address).unwrap();
    let rows = server.database.query(user, &collection, agg.parsed.as_ref()).unwrap();
    model(&rows.rows, &agg.query).map_err(|failure| failure.code())
}

/// Groups in the model's order (by key, null first, text by bytes).
fn sorted(mut groups: Vec<Group>) -> Vec<Group> {
    groups.sort_by(|a, b| a.key.iter().zip(&b.key).map(|(x, y)| compare_values(x, y)).find(|o| o.is_ne()).unwrap_or(Order::Equal));
    groups
}

impl Run<'_> {
    fn server(&self) -> &TestServer {
        self.server.as_ref().expect("a run has a server")
    }

    fn latest(&self) -> u64 {
        self.server().database.seq().unwrap()
    }

    /// Records the model's answer of every aggregate at the current state, and the tombstones.
    fn record_state(&mut self) {
        let tombstones: Vec<(String, u64)> = self
            .server()
            .database
            .with_writer(|conn| {
                let mut statement = conn.prepare("SELECT id, seq FROM _tombstones").unwrap();
                statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?))).unwrap().map(Result::unwrap).collect()
            })
            .unwrap();
        let mut deletes = self.deletes.lock().unwrap();
        for (id, seq) in tombstones {
            let entry = deletes.entry(id).or_insert(seq);
            *entry = (*entry).max(seq);
        }
        drop(deletes);
        let seq = self.latest();
        let server = self.server();
        let answers = self.conns.iter().map(|conn| conn.aggs.iter().map(|agg| model_answer(server, &conn.user, agg)).collect()).collect();
        self.states.insert(seq, answers);
    }

    fn write(&mut self, user: usize, ops: &[Op]) {
        let mut now = stored(self.server());
        let fitted: Vec<Op> = ops
            .iter()
            .map(|op| {
                let fitted = fit(op, &now);
                now.after(&fitted);
                fitted
            })
            .collect();
        let frames: Vec<Value> = fitted.iter().map(op_json).collect();
        let writer = User { id: user_id(user).into(), role: "member".into() };
        if self.server().write_as(&writer, Value::Array(frames)).is_ok() {
            add(&self.counts.commits);
            for op in &fitted {
                match op {
                    Op::ProjectDelete { .. } => add(&self.counts.cascades),
                    Op::MemberInsert { .. } | Op::MemberDelete { .. } => add(&self.counts.member_writes),
                    Op::TaskInsert { .. } | Op::TaskSet { .. } | Op::TaskDelete { .. } => add(&self.counts.task_writes),
                    Op::ItemSet { set: ItemSet::H(_), .. } => add(&self.counts.hidden_changes),
                    _ => {}
                }
            }
            self.record_state();
        }
    }

    /// 1001 public items in one commit: an aggregate grouped by `id` has too many groups from then on.
    fn flood(&mut self) {
        let rows: Vec<Value> = (0..FLOOD_ROWS)
            .map(|index| json!({"op": "insert", "collection": ITEMS, "row": {"id": test_id(&format!("f{index:04}")), "owner": test_id("alice"), "cat": "a", "n": 1, "private": false}}))
            .collect();
        let alice = User { id: test_id("alice").into(), role: "member".into() };
        if self.server().write_as(&alice, Value::Array(rows)).is_ok() {
            add(&self.counts.floods);
            add(&self.counts.commits);
            self.record_state();
        }
    }

    /// Opens the socket of `conn` and sends its live aggregates and its subscription.
    async fn connect(&mut self, index: usize) {
        let port = self.server().port;
        let conn = &mut self.conns[index];
        assert!(conn.client.is_none(), "connect a client that is away");
        let (mut client, ready) = Client::connect_resuming(port, conn.user.id.as_str(), None).await;
        conn.sockets += 1;
        conn.ready_seq = ready["seq"].as_u64().unwrap();
        conn.last_commit = conn.ready_seq;
        conn.in_commit = false;
        conn.unanswered.clear();
        conn.held.reconnect();
        conn.rows.reconnect();
        for agg in &conn.aggs {
            // An aggregate that ended is not asked for again, as the client does not ask for it.
            if conn.held.ended.contains_key(&agg.id) {
                continue;
            }
            conn.held.sent(&agg.id);
            client.send(agg_frame(agg)).await;
            conn.unanswered.insert(agg.id.clone());
        }
        if let Some((id, filter)) = &conn.sub {
            client.send(json!({"t": "sub", "id": id, "collection": ITEMS, "where": filter})).await;
            conn.unanswered.insert(id.clone());
        }
        conn.client = Some(client);
    }

    /// True when `conn` has every answer and every commit up to the latest.
    fn caught_up(&self, index: usize) -> bool {
        let conn = &self.conns[index];
        conn.unanswered.is_empty() && self.latest() <= conn.last_commit.max(conn.ready_seq)
    }

    /// Reads one frame of `conn`, checks it, and applies it to the model client. True for a `pong`.
    async fn read_frame(&mut self, index: usize) -> bool {
        let mut frame = self.conns[index].client.as_mut().expect("a connected client").next().await;
        let conn = &mut self.conns[index];
        let user = conn.user.id.as_str().to_string();
        match frame["t"].as_str() {
            Some("pong") => return true,
            Some("change") => conn.in_commit = true,
            Some("commit") => {
                conn.in_commit = false;
                conn.last_commit = frame["seq"].as_u64().unwrap();
            }
            Some("snapshot") => {
                conn.unanswered.remove(frame["sub"].as_str().unwrap());
            }
            Some("aggSnapshot" | "aggChange") => {
                assert!(!conn.in_commit, "{user}: an aggregate frame between the change frames of a commit and its commit frame: {frame}");
                if frame["t"] == "aggChange" {
                    add(&self.counts.agg_changes);
                    if !frame["deletes"].as_array().unwrap().is_empty() {
                        add(&self.counts.agg_deletes);
                    }
                    if self.defect == Defect::IgnoreDeletes {
                        frame["deletes"] = json!([]);
                    }
                } else if conn.sockets > 1 {
                    add(&self.counts.reconnect_snapshots);
                }
            }
            Some("error") => {}
            _ => panic!("{user} got an unexpected frame: {frame}"),
        }
        conn.rows.apply(&frame);
        let base = frame["agg"].as_str().or_else(|| frame["id"].as_str()).and_then(|id| conn.held.seq(id)).unwrap_or(conn.ready_seq);
        let Some(id) = conn.held.apply(&frame) else {
            if frame["t"] == "error" {
                panic!("{user} got an error that is not an aggregate's: {frame}");
            }
            return false;
        };
        conn.unanswered.remove(&id);
        let position =
            conn.aggs.iter().position(|agg| agg.id == id).unwrap_or_else(|| panic!("{user}: a frame for an unknown aggregate: {frame}"));
        if frame["t"] == "error" {
            self.check_error(index, position, &frame, base);
        } else {
            self.check_frame(index, position, frame["seq"].as_u64().unwrap());
        }
        false
    }

    /// The groups of an aggregate frame of seq `seq` (after it is applied) equal the model at that state.
    fn check_frame(&self, index: usize, position: usize, seq: u64) {
        let conn = &self.conns[index];
        let agg = &conn.aggs[position];
        let answers = self
            .states
            .get(&seq)
            .unwrap_or_else(|| panic!("{} {}: a frame of seq {seq}, which is no state of the run", conn.user.id, agg.id));
        let expected = match &answers[index][position] {
            Ok(groups) => groups,
            Err(code) => panic!("{} {}: groups at seq {seq}, where the model refuses with {code}", conn.user.id, agg.id),
        };
        if let Err(failure) = same(&sorted(conn.held.groups_of(&agg.id)), expected) {
            panic!("{} {} ({agg:?}): {DIFFERS} from the model after the frame of seq {seq}: {failure}", conn.user.id, agg.id);
        }
        add(&self.counts.frame_checks);
    }

    /// An `error` that ends an aggregate is legal when the model refuses with the same code at a state that
    /// the aggregate's query could read: at or after its last frame (or the `ready` of the socket).
    fn check_error(&self, index: usize, position: usize, frame: &Value, base: u64) {
        let conn = &self.conns[index];
        let agg = &conn.aggs[position];
        let code = frame["code"].as_str().unwrap();
        assert!(
            matches!(code, "too_many_groups" | "aggregate_overflow"),
            "{} {}: an error that the model never gives: {frame}",
            conn.user.id,
            agg.id
        );
        let refused = self.states.range(base..).any(|(_, answers)| answers[index][position] == Err(code));
        assert!(
            refused,
            "{} {} ({agg:?}): {code} where the model does not refuse at any state from seq {base}: {frame}",
            conn.user.id, agg.id
        );
        add(if code == "too_many_groups" { &self.counts.too_many_groups } else { &self.counts.overflows });
    }

    /// Reads at most `limit` frames of `conn`, and fewer when it has caught up.
    async fn read_some(&mut self, index: usize, limit: usize) {
        for _ in 0..limit {
            if self.caught_up(index) {
                return;
            }
            self.read_frame(index).await;
        }
    }

    async fn catch_up(&mut self, index: usize) {
        while !self.caught_up(index) {
            self.read_frame(index).await;
        }
    }

    fn cut(&mut self, index: usize) {
        let dirty = self.server().hub.aggregates_settled().now_or_never().is_none();
        let conn = &mut self.conns[index];
        if conn.client.take().is_some() {
            if conn.in_commit {
                add(&self.counts.cuts_in_a_commit);
            }
            if dirty {
                add(&self.counts.cuts_while_dirty);
            }
        }
    }

    /// The wait of spec section 12: the `commit` frame of the last write (and every answer) on each connected
    /// client; then `Hub::aggregates_settled`; then a `ping` on each, whose `pong` comes after every frame that
    /// the server sent before it. Then each client is checked.
    async fn sync_all(&mut self, when: &str) {
        let connected: Vec<usize> = (0..self.conns.len()).filter(|index| self.conns[*index].client.is_some()).collect();
        for index in &connected {
            self.catch_up(*index).await;
        }
        // A guard against a hang only; the run never waits for a time.
        tokio::time::timeout(Duration::from_secs(30), self.server().hub.aggregates_settled()).await.expect("the aggregates did not settle");
        for index in &connected {
            self.conns[*index].client.as_mut().unwrap().send(json!({"t": "ping"})).await;
            while !self.read_frame(*index).await {}
            self.check(*index, when);
        }
    }

    /// Each live aggregate of `conn` equals a fresh query for its user exactly, and the model; the
    /// subscription equals a new snapshot (without `_version`: a write of the hidden field alone sends no
    /// frame to a user who cannot read it).
    fn check(&self, index: usize, when: &str) {
        let conn = &self.conns[index];
        let server = self.server();
        for agg in &conn.aggs {
            if conn.held.ended.contains_key(&agg.id) {
                continue;
            }
            let collection = CollectionName::parse(agg.address).unwrap();
            let fresh = match server.database.query_aggregate(&conn.user, &collection, agg.parsed.as_ref(), &agg.query) {
                Ok(fresh) => fresh,
                Err(failure) => panic!(
                    "{} {} ({agg:?}) {when}: {DIFFERS}: the aggregate is live, a fresh query refuses with {}",
                    conn.user.id,
                    agg.id,
                    failure.code()
                ),
            };
            let fresh_json: BTreeMap<String, Value> = fresh
                .groups
                .iter()
                .map(|group| (serde_json::to_string(&group.key).unwrap(), serde_json::to_value(&group.values).unwrap()))
                .collect();
            let held = conn.held.groups.get(&agg.id).cloned().unwrap_or_default();
            assert!(
                held == fresh_json,
                "{} {} ({agg:?}) {when}: {DIFFERS} from a fresh query: {held:?} against {fresh_json:?}",
                conn.user.id,
                agg.id
            );
            let expected = model_answer(server, &conn.user, agg).unwrap_or_else(|code| {
                panic!("{} {} {when}: {DIFFERS}: the aggregate is live, the model refuses with {code}", conn.user.id, agg.id)
            });
            if let Err(failure) = same(&sorted(conn.held.groups_of(&agg.id)), &expected) {
                panic!("{} {} ({agg:?}) {when}: {DIFFERS} from the model: {failure}", conn.user.id, agg.id);
            }
            add(&self.counts.settled_checks);
            if agg.query.group_by.len() == 2 && fresh.groups.len() > 1 {
                add(&self.counts.grouped_checks);
            }
            let real = |measure: &Measure| {
                matches!(measure.function, AggregateFn::Sum | AggregateFn::Avg) && measure.field.as_deref() == Some("r")
            };
            if agg
                .query
                .measures
                .iter()
                .any(|measure| real(measure) && fresh.groups.iter().any(|group| group.values[&measure.name] != Scalar::Null))
            {
                add(&self.counts.real_checks);
            }
            if agg.address == TASKS && !agg.query.group_by.is_empty() && !fresh.groups.is_empty() {
                add(&self.counts.dependent_checks);
            }
        }
        if let Some((id, filter)) = &conn.sub {
            let strip = |rows: &BTreeMap<String, Value>| -> BTreeMap<String, Value> {
                rows.iter()
                    .map(|(key, row)| {
                        let mut row = row.clone();
                        row.as_object_mut().unwrap().remove("_version");
                        (key.clone(), row)
                    })
                    .collect()
            };
            let expected = server.rows_of(&conn.user, ITEMS, filter).unwrap();
            assert_eq!(strip(&conn.rows.subs[id]), strip(&expected), "{} {id} {when}: the subscription and a new snapshot", conn.user.id);
        }
    }

    async fn restart(&mut self) {
        for index in 0..self.conns.len() {
            self.cut(index);
        }
        let server = self.server.take().expect("a run has a server");
        self.server = Some(server.restart(TEST_SCHEMA_VERSION, None).await);
        add(&self.counts.restarts);
    }

    async fn step(&mut self, step: &Step, number: usize) {
        match step {
            Step::Write { user, ops } => self.write(*user, ops),
            Step::Sync => self.sync_all(&format!("at the sync of step {number}")).await,
            Step::WriteThenCut { user, ops, conn, frames } => {
                self.write(*user, ops);
                if self.conns[*conn].client.is_some() {
                    self.read_some(*conn, *frames).await;
                    self.cut(*conn);
                }
            }
            Step::Cut { conn, frames } => {
                if self.conns[*conn].client.is_some() {
                    self.read_some(*conn, *frames).await;
                    self.cut(*conn);
                }
            }
            Step::Reconnect { conn, cut_after, race } => {
                if self.conns[*conn].client.is_some() {
                    self.sync_all(&format!("at step {number}")).await;
                    return;
                }
                self.connect(*conn).await;
                if let Some((user, ops)) = race {
                    add(&self.counts.races);
                    self.write(*user, ops);
                }
                match cut_after {
                    Some(frames) => {
                        self.read_some(*conn, *frames).await;
                        self.cut(*conn);
                    }
                    None => self.catch_up(*conn).await,
                }
            }
            Step::Restart => self.restart().await,
        }
    }
}

fn no_hooks() -> HooksFactory {
    Box::new(|| Box::new(NoHooks) as Box<dyn Hooks>)
}

async fn run(case: Case, counts: &Counts, defect: Defect) {
    let server = start_with_aggregate_interval(SCHEMA, no_hooks(), Duration::ZERO).await;
    server.add_users(&[test_id("carol")]);
    let deletes = Deletes::default();
    let mut next = 0;
    let conns = case
        .connections
        .iter()
        .enumerate()
        .map(|(index, kind)| Conn {
            user: User { id: user_id(index).into(), role: "member".into() },
            client: None,
            aggs: kind
                .aggs
                .iter()
                .map(|agg| {
                    next += 1;
                    agg_of(next, agg)
                })
                .collect(),
            held: HeldAggregates::default(),
            sub: kind.sub.map(|public| {
                (format!("s{index}"), if public { json!({"eq": [{"field": "private"}, {"value": false}]}) } else { Value::Null })
            }),
            rows: Held::with_deletes(deletes.clone()),
            sockets: 0,
            ready_seq: 0,
            last_commit: 0,
            unanswered: BTreeSet::new(),
            in_commit: false,
        })
        .collect();
    let mut run = Run { server: Some(server), conns, states: BTreeMap::new(), deletes, counts, defect };
    run.record_state();
    // Every project first, so that items can name them; then each first row as its own commit.
    run.write(0, &(0..PROJECT_IDS).map(|project| Op::ProjectInsert { project }).collect::<Vec<_>>());
    for op in &case.initial {
        run.write(0, std::slice::from_ref(op));
    }
    for index in 0..run.conns.len() {
        run.connect(index).await;
    }
    run.sync_all("after the first snapshots").await;
    let flood = case.flood.map(|at| at % case.steps.len());
    for (number, step) in case.steps.iter().enumerate() {
        if flood == Some(number) {
            run.flood();
        }
        run.step(step, number).await;
    }
    for index in 0..run.conns.len() {
        if run.conns[index].client.is_none() {
            run.connect(index).await;
        }
    }
    run.sync_all("at the end").await;
}

/// Runs one case on its own runtime.
fn run_case(case: Case, counts: &Counts, defect: Defect) {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    runtime.block_on(run(case, counts, defect));
}

#[test]
fn live_aggregates_equal_a_fresh_query_and_the_model_over_random_histories_disconnects_and_restarts() {
    let counts = Counts::default();
    // A failing case is saved beside this file, in `aggregates_property.proptest-regressions`, and runs first next time.
    let config = Config {
        cases: CASES,
        source_file: Some(file!()),
        failure_persistence: Some(Box::new(FileFailurePersistence::WithSource("proptest-regressions"))),
        ..Config::default()
    };
    // A random seed: the test asserts the property only. Coverage is asserted on the fixed seed below.
    TestRunner::new(config)
        .run(&case(), |case| {
            run_case(case, &counts, Defect::None);
            Ok(())
        })
        .unwrap();
}

/// What the strategy generated, counted from the cases themselves: deterministic on a fixed seed, so a coverage
/// assertion on it never depends on the timing of threads.
#[derive(Default)]
struct Plan {
    writes: usize,
    syncs: usize,
    cuts: usize,
    writes_then_cuts: usize,
    reconnects: usize,
    races: usize,
    cuts_after_a_reconnect: usize,
    restarts: usize,
    floods: usize,
    project_deletes: usize,
    member_ops: usize,
    task_ops: usize,
    hidden_changes: usize,
    item_deletes: usize,
    max_ints: usize,
    task_aggregates: usize,
    two_field_aggregates: usize,
    real_sums: usize,
    int_sums: usize,
    id_groups: usize,
    hidden_filters: usize,
    subscriptions: usize,
    connections_of_three: usize,
}

impl Plan {
    fn ops(&mut self, ops: &[Op]) {
        for op in ops {
            match op {
                Op::ProjectDelete { .. } => self.project_deletes += 1,
                Op::MemberInsert { .. } | Op::MemberDelete { .. } => self.member_ops += 1,
                Op::TaskInsert { .. } | Op::TaskSet { .. } | Op::TaskDelete { .. } => self.task_ops += 1,
                Op::ItemSet { set: ItemSet::H(_), .. } => self.hidden_changes += 1,
                Op::ItemSet { set: ItemSet::N(Some(MAX_INT)), .. } => self.max_ints += 1,
                Op::ItemDelete { .. } => self.item_deletes += 1,
                _ => {}
            }
        }
    }

    fn add(&mut self, case: &Case) {
        self.ops(&case.initial);
        self.floods += usize::from(case.flood.is_some());
        self.connections_of_three += usize::from(case.connections.len() == 3);
        for connection in &case.connections {
            self.subscriptions += usize::from(connection.sub.is_some());
            for (index, kind) in connection.aggs.iter().enumerate() {
                let agg = agg_of(index, kind);
                self.task_aggregates += usize::from(agg.address == TASKS);
                self.two_field_aggregates += usize::from(agg.query.group_by.len() == 2);
                self.id_groups += usize::from(agg.query.group_by.iter().any(|field| field == "id"));
                self.hidden_filters += usize::from(agg.filter.to_string().contains("\"h\""));
                for measure in &agg.query.measures {
                    let summed = matches!(measure.function, AggregateFn::Sum | AggregateFn::Avg);
                    self.real_sums += usize::from(summed && measure.field.as_deref() == Some("r"));
                    self.int_sums += usize::from(summed && measure.field.as_deref() == Some("n"));
                }
            }
        }
        for step in &case.steps {
            match step {
                Step::Write { ops, .. } => {
                    self.writes += 1;
                    self.ops(ops);
                }
                Step::Sync => self.syncs += 1,
                Step::Cut { .. } => self.cuts += 1,
                Step::WriteThenCut { ops, .. } => {
                    self.writes_then_cuts += 1;
                    self.ops(ops);
                }
                Step::Reconnect { cut_after, race, .. } => {
                    self.reconnects += 1;
                    self.cuts_after_a_reconnect += usize::from(cut_after.is_some());
                    if let Some((_, ops)) = race {
                        self.races += 1;
                        self.ops(ops);
                    }
                }
                Step::Restart => self.restarts += 1,
            }
        }
    }
}

/// The strategy generates each shape (cuts, reconnects with races, restarts, floods, cascades, writes of the
/// dependency, hidden changes, `MAX_INT`, aggregates of each kind). A fixed seed, and counts of what the
/// strategy GENERATED only: a count of an observed outcome (frames, cuts that fell inside a commit, errors)
/// depends on the timing of threads and is printed, not asserted. Each such outcome is proved by a
/// deterministic example in `tests/aggregates.rs` (see `a_cut_inside_a_commit_and_a_cut_while_dirty_*` and the
/// tests of live changes, `aggregate_overflow` and `too_many_groups`).
#[test]
fn the_strategy_generates_every_shape_of_the_aggregate_property_on_a_fixed_seed() {
    let started = std::time::Instant::now();
    let counts = Counts::default();
    let plan = std::sync::Mutex::new(Plan::default());
    let config = Config { cases: CASES, failure_persistence: None, max_shrink_iters: 0, ..Config::default() };
    let mut runner =
        TestRunner::new_with_rng(config, proptest::test_runner::TestRng::deterministic_rng(proptest::test_runner::RngAlgorithm::ChaCha));
    runner
        .run(&case(), |case| {
            plan.lock().unwrap().add(&case);
            run_case(case, &counts, Defect::None);
            Ok(())
        })
        .unwrap();
    let count = |counter: &AtomicUsize| counter.load(Ordering::Relaxed);
    let observed = [
        ("commits", count(&counts.commits)),
        ("aggChange frames", count(&counts.agg_changes)),
        ("aggChange frames with deletes", count(&counts.agg_deletes)),
        ("aggSnapshot frames after a reconnect", count(&counts.reconnect_snapshots)),
        ("cuts inside a commit", count(&counts.cuts_in_a_commit)),
        ("cuts while an aggregate is dirty", count(&counts.cuts_while_dirty)),
        ("too_many_groups", count(&counts.too_many_groups)),
        ("aggregate_overflow", count(&counts.overflows)),
        ("frame checks", count(&counts.frame_checks)),
        ("settled checks", count(&counts.settled_checks)),
        ("settled checks with two group fields", count(&counts.grouped_checks)),
        ("settled checks of real sums", count(&counts.real_checks)),
        ("settled checks of the dependent collection", count(&counts.dependent_checks)),
    ];
    let plan = plan.into_inner().unwrap();
    let generated = [
        ("write steps", plan.writes),
        ("sync steps", plan.syncs),
        ("cut steps", plan.cuts),
        ("write-then-cut steps", plan.writes_then_cuts),
        ("reconnect steps", plan.reconnects),
        ("reconnects with a racing write", plan.races),
        ("reconnects cut again", plan.cuts_after_a_reconnect),
        ("restart steps", plan.restarts),
        ("floods", plan.floods),
        ("project deletes (cascade and setNull)", plan.project_deletes),
        ("member writes (the exists dependency)", plan.member_ops),
        ("task writes", plan.task_ops),
        ("hidden-field changes", plan.hidden_changes),
        ("item deletes", plan.item_deletes),
        ("updates to MAX_INT", plan.max_ints),
        ("aggregates of the dependent collection", plan.task_aggregates),
        ("aggregates with two group fields", plan.two_field_aggregates),
        ("real sums and averages", plan.real_sums),
        ("int sums and averages", plan.int_sums),
        ("aggregates grouped by id", plan.id_groups),
        ("filters on the hidden field", plan.hidden_filters),
        ("subscriptions", plan.subscriptions),
        ("cases of three connections", plan.connections_of_three),
    ];
    println!("{CASES} cases in {:.1} s: generated {generated:?}; observed {observed:?}", started.elapsed().as_secs_f64());
    for (name, value) in generated {
        assert!(value > 0, "the strategy never generated: {name}");
    }
}

/// The property finds a defect of the model client: one that drops the `deletes` of each `aggChange` keeps a
/// group that the server deleted. A fixed seed, so the result does not change between runs.
#[test]
fn the_property_detects_a_client_that_ignores_deletes() {
    let config = Config { cases: CASES, failure_persistence: None, max_shrink_iters: 0, ..Config::default() };
    let mut runner =
        TestRunner::new_with_rng(config, proptest::test_runner::TestRng::deterministic_rng(proptest::test_runner::RngAlgorithm::ChaCha));
    let counts = Counts::default();
    // The failures that this test expects print nothing; a panic on another thread prints as before.
    let quiet = std::thread::current().name().map(str::to_string);
    let previous = std::sync::Arc::new(std::panic::take_hook());
    let fallback = previous.clone();
    std::panic::set_hook(Box::new(move |info| {
        if std::thread::current().name().map(str::to_string) != quiet {
            fallback(info);
        }
    }));
    let outcome = runner.run(&case(), |case| {
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run_case(case, &counts, Defect::IgnoreDeletes))) {
            Ok(()) => Ok(()),
            Err(payload) => {
                let message = payload
                    .downcast_ref::<String>()
                    .cloned()
                    .or_else(|| payload.downcast_ref::<&str>().map(|text| (*text).to_string()))
                    .unwrap_or_default();
                Err(TestCaseError::fail(message))
            }
        }
    });
    // Gives the earlier hook back for the tests that run after this one.
    drop(std::panic::take_hook());
    std::panic::set_hook(Box::new(move |info| previous(info)));
    // The failure must be the property's own: held groups that differ from the model or a fresh query. Any
    // other panic (a frame that breaks an order rule, a socket that closed) is not this defect.
    let Err(TestError::Fail(reason, _)) = outcome else { panic!("a client that ignores deletes went unnoticed: {outcome:?}") };
    let reason = reason.to_string();
    assert!(reason.contains(DIFFERS), "another failure: {reason}");
}
