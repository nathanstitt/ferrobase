//! The core proof of reconnect (spec section 15, "Reconnect property test"): model clients on the real
//! server, random subscriptions, random histories of commits, and random disconnects. After each
//! reconnect and at the end, the rows that each model client holds for each subscription equal a new
//! snapshot of that subscription (the window query with the stored end, for a window), and no frame ever
//! held a row or a field that its user may not read.
//!
//! The collections: `notes` is plain, with a field read rule (`secret`), a read rule that hides the private
//! notes of other users, a `cascade` relation (`project`) and a `setNull` relation (`origin`) to
//! `projects`; `tasks` is dependent (`exists` over `members`). A subscription is plain, filtered, or an
//! ordered window with a limit, on `notes`, `tasks`, `projects` or `members`.
//!
//! The writes: inserts, updates that move rows across filters and window ends, deletes, a delete and an
//! insert of one id in one batch, project deletes that cascade and set null, changes of the hidden field,
//! and private rows of other users. The disconnects: a cut after any number of frames (also between the
//! `change` frames and the `commit` frame of one commit), a cut while `sub` frames are unanswered, a
//! commit that races with the `sub` frames of a reconnect, a server restart (the fingerprint still
//! matches: deltas), a restart with a new schema version or a new database id (`resumed: false`), a trim
//! that raises the horizon (a snapshot for an old number), and a restore of an older backup followed by a
//! new database id, as `ferrobase data new-id` writes it.
//!
//! Each case runs on a current-thread runtime: `TestServer::write_as` blocks the thread until the commit,
//! so the connection tasks run only while the test reads frames. Every wait is on a frame, never on a time.
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::atomic::{AtomicUsize, Ordering},
    time::Duration,
};

use ferrobase_data::{Hooks, HooksFactory, NoHooks, User, replace_database_id};
use ferrobase_sync::test_support::{Client, Deletes, Held, TEST_SCHEMA_VERSION, TestClock, TestServer, start_with_clock, test_id};
use proptest::{
    prelude::*,
    test_runner::{Config, FileFailurePersistence, TestCaseError, TestError, TestRunner},
};
use serde_json::{Value, json};

const SCHEMA: &str = r#"{
    "formatVersion": 2,
    "collections": {
        "projects": {
            "fields": { "name": { "type": "text", "required": false } },
            "indexes": [],
            "rules": { "read": { "and": [] }, "create": { "and": [] }, "update": { "and": [] }, "delete": { "and": [] } }
        },
        "notes": {
            "fields": {
                "title": { "type": "text", "required": false },
                "rank": { "type": "int", "required": false },
                "owner": { "type": "text", "required": true },
                "private": { "type": "bool", "required": true },
                "secret": { "type": "text", "required": false, "read": { "eq": [{ "field": "owner" }, { "user": "id" }] } },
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
                "title": { "type": "text", "required": false },
                "rank": { "type": "int", "required": false }
            },
            "indexes": [],
            "rules": {
                "read": { "exists": { "collection": "members", "where": [[{ "other": "project" }, { "field": "project" }], [{ "other": "user" }, { "user": "id" }]] } },
                "create": { "and": [] }, "update": { "and": [] }, "delete": { "and": [] }
            }
        }
    }
}"#;

const NOTES: &str = "notes/notes";
const PROJECTS: &str = "notes/projects";
const MEMBERS: &str = "notes/members";
const TASKS: &str = "notes/tasks";

/// The names of the users; their ids are `test_id` of the names (`user_id`).
const USERS: [&str; 3] = ["alice", "bob", "carol"];
/// The titles: a capital letter, small letters and a letter with an accent, so that the window ends fall
/// between them in code point order.
const TITLES: [&str; 5] = ["B", "a", "b", "c", "é"];
const SECRETS: [&str; 2] = ["s", "t"];
const PROJECT_IDS: usize = 3;
const NOTE_IDS: usize = 8;
const TASK_IDS: usize = 5;
/// The trim removes the tombstones older than this; the test clock moves past it.
const TOMBSTONE_RETENTION: Duration = Duration::from_secs(24 * 3600);
/// The proptest cases (spec section 15).
const CASES: u32 = 500;

#[derive(Debug, Clone)]
enum NoteSet {
    Title(Option<usize>),
    Rank(Option<i64>),
    Private(bool),
    Owner(usize),
    /// A field that only the owner reads.
    Secret(Option<usize>),
    Project(Option<usize>),
    Origin(Option<usize>),
}

#[derive(Debug, Clone)]
enum Op {
    NoteInsert {
        note: usize,
        title: Option<usize>,
        rank: Option<i64>,
        owner: usize,
        private: bool,
        secret: Option<usize>,
        project: Option<usize>,
        origin: Option<usize>,
    },
    NoteSet {
        note: usize,
        set: NoteSet,
    },
    NoteDelete {
        note: usize,
    },
    /// A delete and an insert of the same id in one batch: a tombstone and a row of one id.
    NoteReinsert {
        note: usize,
        title: Option<usize>,
        owner: usize,
        private: bool,
    },
    ProjectInsert {
        project: usize,
    },
    /// Cascades to the notes of the project and sets their `origin` to null.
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
        title: Option<usize>,
        rank: Option<i64>,
    },
    TaskSet {
        task: usize,
        title: Option<usize>,
        rank: Option<i64>,
        project: usize,
    },
    TaskDelete {
        task: usize,
    },
}

#[derive(Debug, Clone)]
enum NoteFilter {
    None,
    Public,
    Title(usize),
    /// A filter on the field with a read rule: a user who cannot read it sees null.
    Secret(usize),
    Owner(usize),
}

#[derive(Debug, Clone)]
enum SubKind {
    Notes(NoteFilter),
    /// An ordered window of notes on `title`, `rank` or `secret`, with a limit.
    NotesWindow {
        filter: NoteFilter,
        field: usize,
        desc: bool,
        nulls_last: bool,
        limit: usize,
    },
    Projects,
    Members,
    Tasks(Option<usize>),
    /// An ordered window of the dependent collection on `title` or `rank`, with a limit.
    TasksWindow {
        field: usize,
        desc: bool,
        nulls_last: bool,
        limit: usize,
    },
}

#[derive(Debug, Clone)]
enum Step {
    /// A batch of writes by one user.
    Write { user: usize, ops: Vec<Op> },
    /// Every connected client reads up to the last commit, and is checked.
    Sync,
    /// The client reads at most `frames` frames, and its socket is cut.
    Cut { conn: usize, frames: usize },
    /// A batch, then the client reads at most `frames` frames of it and its socket is cut: often between
    /// the `change` frames and the `commit` frame of the batch.
    WriteThenCut { user: usize, ops: Vec<Op>, conn: usize, frames: usize },
    /// A client that is away connects again with `resume`, `since` and `until`. With `race`, a batch is
    /// written after its `sub` frames and before it reads; with `cut_after`, its socket is cut again after
    /// that many frames (also while `sub` frames are unanswered). Else it reads everything and is checked.
    Reconnect { conn: usize, cut_after: Option<usize>, race: Option<(usize, Vec<Op>)> },
    /// The clock moves past the tombstone retention and the trim runs: the horizon rises.
    Trim,
    /// Every socket is cut and the server starts again on the same data directory, with a new schema
    /// version or a new database id when asked.
    Restart { version_change: bool, new_id: bool },
    /// A backup of the database file.
    Backup,
    /// Every socket is cut; the last backup is copied back by hand, and `ferrobase data new-id` runs.
    Restore,
}

#[derive(Debug, Clone)]
struct Case {
    /// The subscriptions of each connected user (1 to 3 users, in the order of `USERS`).
    connections: Vec<Vec<SubKind>>,
    /// The first rows, written as one batch by alice.
    initial: Vec<Op>,
    steps: Vec<Step>,
}

fn op() -> impl Strategy<Value = Op> {
    let user = 0..USERS.len();
    let title = prop::option::of(0..TITLES.len());
    let rank = prop::option::of(0..4i64);
    let project = prop::option::of(0..PROJECT_IDS);
    let note_set = prop_oneof![
        3 => title.clone().prop_map(NoteSet::Title),
        2 => rank.clone().prop_map(NoteSet::Rank),
        2 => any::<bool>().prop_map(NoteSet::Private),
        2 => user.clone().prop_map(NoteSet::Owner),
        2 => prop::option::of(0..SECRETS.len()).prop_map(NoteSet::Secret),
        1 => project.clone().prop_map(NoteSet::Project),
        1 => project.clone().prop_map(NoteSet::Origin),
    ];
    prop_oneof![
        4 => (0..NOTE_IDS, title.clone(), rank.clone(), user.clone(), prop::bool::weighted(0.3), prop::option::of(0..SECRETS.len()), project.clone(), project.clone())
            .prop_map(|(note, title, rank, owner, private, secret, project, origin)| Op::NoteInsert { note, title, rank, owner, private, secret, project, origin }),
        6 => (0..NOTE_IDS, note_set).prop_map(|(note, set)| Op::NoteSet { note, set }),
        2 => (0..NOTE_IDS).prop_map(|note| Op::NoteDelete { note }),
        1 => (0..NOTE_IDS, title.clone(), user.clone(), any::<bool>()).prop_map(|(note, title, owner, private)| Op::NoteReinsert { note, title, owner, private }),
        1 => (0..PROJECT_IDS).prop_map(|project| Op::ProjectInsert { project }),
        1 => (0..PROJECT_IDS).prop_map(|project| Op::ProjectDelete { project }),
        2 => (0..PROJECT_IDS, user.clone()).prop_map(|(project, user)| Op::MemberInsert { project, user }),
        1 => (0..PROJECT_IDS, user.clone()).prop_map(|(project, user)| Op::MemberDelete { project, user }),
        2 => (0..TASK_IDS, 0..PROJECT_IDS, title.clone(), rank.clone()).prop_map(|(task, project, title, rank)| Op::TaskInsert { task, project, title, rank }),
        2 => (0..TASK_IDS, title, rank, 0..PROJECT_IDS).prop_map(|(task, title, rank, project)| Op::TaskSet { task, title, rank, project }),
        1 => (0..TASK_IDS).prop_map(|task| Op::TaskDelete { task }),
    ]
}

fn ops() -> impl Strategy<Value = Vec<Op>> {
    prop_oneof![3 => prop::collection::vec(op(), 1..=1), 1 => prop::collection::vec(op(), 2..=3)]
}

fn note_filter() -> impl Strategy<Value = NoteFilter> {
    prop_oneof![
        3 => Just(NoteFilter::None),
        1 => Just(NoteFilter::Public),
        1 => (0..TITLES.len()).prop_map(NoteFilter::Title),
        1 => (0..SECRETS.len()).prop_map(NoteFilter::Secret),
        1 => (0..USERS.len()).prop_map(NoteFilter::Owner),
    ]
}

fn sub_kind() -> impl Strategy<Value = SubKind> {
    prop_oneof![
        3 => note_filter().prop_map(SubKind::Notes),
        4 => (note_filter(), 0..3usize, any::<bool>(), any::<bool>(), 1..=4usize)
            .prop_map(|(filter, field, desc, nulls_last, limit)| SubKind::NotesWindow { filter, field, desc, nulls_last, limit }),
        1 => Just(SubKind::Projects),
        1 => Just(SubKind::Members),
        2 => prop::option::of(0..PROJECT_IDS).prop_map(SubKind::Tasks),
        1 => (0..2usize, any::<bool>(), any::<bool>(), 1..=3usize)
            .prop_map(|(field, desc, nulls_last, limit)| SubKind::TasksWindow { field, desc, nulls_last, limit }),
    ]
}

fn step(connections: usize) -> impl Strategy<Value = Step> {
    let conn = 0..connections;
    prop_oneof![
        12 => (0..USERS.len(), ops()).prop_map(|(user, ops)| Step::Write { user, ops }),
        2 => Just(Step::Sync),
        4 => (conn.clone(), 0..8usize).prop_map(|(conn, frames)| Step::Cut { conn, frames }),
        3 => (0..USERS.len(), prop::collection::vec(op(), 2..=4), conn.clone(), 0..4usize)
            .prop_map(|(user, ops, conn, frames)| Step::WriteThenCut { user, ops, conn, frames }),
        4 => (conn, prop::option::weighted(0.3, 0..6usize), prop::option::weighted(0.3, (0..USERS.len(), ops())))
            .prop_map(|(conn, cut_after, race)| Step::Reconnect { conn, cut_after, race }),
        1 => Just(Step::Trim),
        1 => (prop::bool::weighted(0.3), prop::bool::weighted(0.3)).prop_map(|(version_change, new_id)| Step::Restart { version_change, new_id }),
        1 => Just(Step::Backup),
        1 => Just(Step::Restore),
    ]
}

fn case() -> impl Strategy<Value = Case> {
    (1..=3usize).prop_flat_map(|count| {
        (
            prop::collection::vec(prop::collection::vec(sub_kind(), 1..=3), count..=count),
            prop::collection::vec(op(), 3..=10),
            prop::collection::vec(step(count), 4..=24),
        )
            .prop_map(|(connections, initial, steps)| Case { connections, initial, steps })
    })
}

// ---- The ids and the JSON of the writes ----

fn project_id(project: usize) -> String {
    test_id(&format!("p{project}"))
}

fn note_id(note: usize) -> String {
    test_id(&format!("n{note}"))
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

fn title(title: Option<usize>) -> Value {
    title.map_or(Value::Null, |index| json!(TITLES[index]))
}

fn project_ref(project: Option<usize>) -> Value {
    project.map_or(Value::Null, |index| json!(project_id(index)))
}

fn op_json(op: &Op) -> Vec<Value> {
    let note_row = |note: usize, title_index: Option<usize>, rank: Option<i64>, owner: usize, private: bool| json!({"id": note_id(note), "title": title(title_index), "rank": rank, "owner": user_id(owner), "private": private});
    match op {
        Op::NoteInsert { note, title, rank, owner, private, secret, project, origin } => {
            let mut row = note_row(*note, *title, *rank, *owner, *private);
            row["secret"] = secret.map_or(Value::Null, |index| json!(SECRETS[index]));
            row["project"] = project_ref(*project);
            row["origin"] = project_ref(*origin);
            vec![json!({"op": "insert", "collection": NOTES, "row": row})]
        }
        Op::NoteSet { note, set } => {
            let set = match set {
                NoteSet::Title(index) => json!({"title": title(*index)}),
                NoteSet::Rank(rank) => json!({"rank": rank}),
                NoteSet::Private(private) => json!({"private": private}),
                NoteSet::Owner(owner) => json!({"owner": user_id(*owner)}),
                NoteSet::Secret(secret) => json!({"secret": secret.map_or(Value::Null, |index| json!(SECRETS[index]))}),
                NoteSet::Project(project) => json!({"project": project_ref(*project)}),
                NoteSet::Origin(project) => json!({"origin": project_ref(*project)}),
            };
            vec![json!({"op": "update", "collection": NOTES, "id": note_id(*note), "set": set})]
        }
        Op::NoteDelete { note } => vec![json!({"op": "delete", "collection": NOTES, "id": note_id(*note)})],
        Op::NoteReinsert { note, title, owner, private } => vec![
            json!({"op": "delete", "collection": NOTES, "id": note_id(*note)}),
            json!({"op": "insert", "collection": NOTES, "row": note_row(*note, *title, None, *owner, *private)}),
        ],
        Op::ProjectInsert { project } => {
            vec![json!({"op": "insert", "collection": PROJECTS, "row": {"id": project_id(*project), "name": "x"}})]
        }
        Op::ProjectDelete { project } => vec![json!({"op": "delete", "collection": PROJECTS, "id": project_id(*project)})],
        Op::MemberInsert { project, user } => vec![json!({"op": "insert", "collection": MEMBERS, "row": {
            "id": member_id(*project, *user), "project": project_id(*project), "user": user_id(*user)
        }})],
        Op::MemberDelete { project, user } => vec![json!({"op": "delete", "collection": MEMBERS, "id": member_id(*project, *user)})],
        Op::TaskInsert { task, project, title: title_index, rank } => vec![json!({"op": "insert", "collection": TASKS, "row": {
            "id": task_id(*task), "project": project_id(*project), "title": title(*title_index), "rank": rank
        }})],
        Op::TaskSet { task, title: title_index, rank, project } => {
            vec![json!({"op": "update", "collection": TASKS, "id": task_id(*task), "set": {
                "title": title(*title_index), "rank": rank, "project": project_id(*project)
            }})]
        }
        Op::TaskDelete { task } => vec![json!({"op": "delete", "collection": TASKS, "id": task_id(*task)})],
    }
}

// ---- What exists now ----

/// The ids that exist now, read with SQL, as the indexes of the ids.
#[derive(Debug, Default)]
struct Stored {
    projects: Vec<usize>,
    notes: Vec<usize>,
    members: Vec<(usize, usize)>,
    tasks: Vec<usize>,
}

impl Stored {
    /// The ids after `op`, so that the next op of the same batch fits too. A cascade is left out: an op
    /// that names a note of a deleted project fails its batch, which is a case too.
    fn after(&mut self, op: &Op) {
        let add = |list: &mut Vec<usize>, index: usize| {
            if !list.contains(&index) {
                list.push(index);
            }
        };
        match op {
            Op::NoteInsert { note, .. } => add(&mut self.notes, *note),
            Op::NoteDelete { note } => self.notes.retain(|index| index != note),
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
            Op::NoteSet { .. } | Op::NoteReinsert { .. } | Op::TaskSet { .. } => {}
        }
    }
}

fn index_of(id: &str) -> usize {
    name_of(id)[1..].parse().unwrap()
}

fn stored(server: &TestServer) -> Stored {
    server
        .database
        .with_writer(|conn| {
            let ids = |table: &str| -> Vec<String> {
                let mut statement = conn.prepare(&format!("SELECT id FROM {table} ORDER BY id")).unwrap();
                statement.query_map([], |row| row.get::<_, String>(0)).unwrap().map(Result::unwrap).collect()
            };
            Stored {
                projects: ids("notes_projects").iter().map(|id| index_of(id)).collect(),
                notes: ids("notes_notes").iter().map(|id| index_of(id)).collect(),
                members: ids("notes_members")
                    .iter()
                    .map(|id| name_of(id))
                    .map(|name| (name[1..2].parse().unwrap(), name[2..3].parse().unwrap()))
                    .collect(),
                tasks: ids("notes_tasks").iter().map(|id| index_of(id)).collect(),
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
        Op::NoteInsert { note, project: in_project, origin, .. } => {
            *note = pick(&free(NOTE_IDS, &now.notes), *note).unwrap_or(*note);
            *in_project = project(*in_project);
            *origin = project(*origin);
        }
        Op::NoteSet { note, set } => {
            *note = pick(&now.notes, *note).unwrap_or(*note);
            if let NoteSet::Project(value) | NoteSet::Origin(value) = set {
                *value = project(*value);
            }
        }
        Op::NoteDelete { note } | Op::NoteReinsert { note, .. } => *note = pick(&now.notes, *note).unwrap_or(*note),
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

// ---- Subscriptions ----

const NOTE_ORDER_FIELDS: [&str; 3] = ["title", "rank", "secret"];
const TASK_ORDER_FIELDS: [&str; 2] = ["title", "rank"];

#[derive(Debug, Clone)]
struct Sub {
    id: String,
    address: &'static str,
    filter: Value,
    order: Option<Value>,
    limit: Option<usize>,
}

fn note_filter_json(filter: &NoteFilter) -> Value {
    match filter {
        NoteFilter::None => Value::Null,
        NoteFilter::Public => json!({"eq": [{"field": "private"}, {"value": false}]}),
        NoteFilter::Title(index) => json!({"eq": [{"field": "title"}, {"value": TITLES[*index]}]}),
        NoteFilter::Secret(index) => json!({"eq": [{"field": "secret"}, {"value": SECRETS[*index]}]}),
        NoteFilter::Owner(index) => json!({"eq": [{"field": "owner"}, {"value": user_id(*index)}]}),
    }
}

fn order(field: &str, desc: bool, nulls_last: bool) -> Value {
    json!([{"field": field, "direction": if desc { "desc" } else { "asc" }, "nulls": if nulls_last { "last" } else { "first" }}])
}

fn sub_of(index: usize, kind: &SubKind) -> Sub {
    let id = format!("s{index}");
    let plain = |address, filter| Sub { id: id.clone(), address, filter, order: None, limit: None };
    match kind {
        SubKind::Notes(filter) => plain(NOTES, note_filter_json(filter)),
        SubKind::NotesWindow { filter, field, desc, nulls_last, limit } => Sub {
            id,
            address: NOTES,
            filter: note_filter_json(filter),
            order: Some(order(NOTE_ORDER_FIELDS[*field], *desc, *nulls_last)),
            limit: Some(*limit),
        },
        SubKind::Projects => plain(PROJECTS, Value::Null),
        SubKind::Members => plain(MEMBERS, Value::Null),
        SubKind::Tasks(project) => {
            plain(TASKS, project.map_or(Value::Null, |p| json!({"eq": [{"field": "project"}, {"value": project_id(p)}]})))
        }
        SubKind::TasksWindow { field, desc, nulls_last, limit } => Sub {
            id,
            address: TASKS,
            filter: Value::Null,
            order: Some(order(TASK_ORDER_FIELDS[*field], *desc, *nulls_last)),
            limit: Some(*limit),
        },
    }
}

// ---- What the run counts ----

#[derive(Default)]
struct Counts {
    commits: AtomicUsize,
    /// Answers to a `sub` with `since`: a delta, or a snapshot in its place.
    deltas: AtomicUsize,
    fallbacks: AtomicUsize,
    /// Deltas of windows (a `sub` with `until` and `since`).
    window_deltas: AtomicUsize,
    /// Cuts between the `change` frames and the `commit` frame of one commit.
    cuts_in_a_commit: AtomicUsize,
    /// Cuts while a `sub` was unanswered.
    cuts_during_a_sub: AtomicUsize,
    races: AtomicUsize,
    restarts: AtomicUsize,
    not_resumed: AtomicUsize,
    restores: AtomicUsize,
    /// Trims that raised the horizon.
    horizon_raises: AtomicUsize,
    reinserts: AtomicUsize,
    cascades: AtomicUsize,
    hidden_changes: AtomicUsize,
    checks: AtomicUsize,
    frames: AtomicUsize,
}

fn add(counter: &AtomicUsize) {
    counter.fetch_add(1, Ordering::Relaxed);
}

// ---- The model clients ----

struct Conn {
    user: User,
    client: Option<Client>,
    held: Held,
    subs: Vec<Sub>,
    /// The `session` of the last `ready`: the next `hello` sends it as `resume`.
    session: Option<String>,
    ready_seq: u64,
    last_commit: u64,
    /// The subscriptions whose `sub` is unanswered on this socket.
    unanswered: BTreeSet<String>,
    /// The subscriptions whose `sub` on this socket carried `since`.
    with_since: BTreeSet<String>,
    /// The windows whose `sub` on this socket carried `limit`: their snapshot sets the end value.
    with_limit: BTreeSet<String>,
    /// The last frame read was a `change`: a cut now falls inside a commit.
    in_commit: bool,
    /// The first entry of the membership history that a frame of this socket can show.
    history_start: usize,
}

/// The members that existed after each commit, in the order of the commits: a row of `tasks` in a frame
/// must be readable at some state that the socket can show.
type MemberHistory = Vec<BTreeSet<(String, String)>>;

struct Run<'a> {
    server: Option<TestServer>,
    clock: TestClock,
    schema_version: String,
    conns: Vec<Conn>,
    deletes: Deletes,
    members: MemberHistory,
    backups: Vec<std::path::PathBuf>,
    counts: &'a Counts,
    /// A scratch edit for the defect demonstration: the model sends a number one commit too high.
    since_skew: u64,
}

impl Run<'_> {
    fn server(&self) -> &TestServer {
        self.server.as_ref().expect("a run has a server")
    }

    fn latest(&self) -> u64 {
        self.server().database.seq().unwrap()
    }

    /// Records the tombstones (the model's `Held` needs the deletes, cascades included) and the members.
    fn record_commit(&mut self) {
        let (tombstones, members) = self
            .server()
            .database
            .with_writer(|conn| {
                let mut statement = conn.prepare("SELECT id, seq FROM _tombstones").unwrap();
                let tombstones: Vec<(String, u64)> =
                    statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?))).unwrap().map(Result::unwrap).collect();
                let mut statement = conn.prepare("SELECT project, user FROM notes_members").unwrap();
                let members: BTreeSet<(String, String)> =
                    statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?))).unwrap().map(Result::unwrap).collect();
                (tombstones, members)
            })
            .unwrap();
        let mut deletes = self.deletes.lock().unwrap();
        for (id, seq) in tombstones {
            let entry = deletes.entry(id).or_insert(seq);
            *entry = (*entry).max(seq);
        }
        drop(deletes);
        self.members.push(members);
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
        let frames: Vec<Value> = fitted.iter().flat_map(op_json).collect();
        let writer = User { id: user_id(user).into(), role: "member".into() };
        if self.server().write_as(&writer, Value::Array(frames)).is_ok() {
            add(&self.counts.commits);
            for op in &fitted {
                match op {
                    Op::NoteReinsert { .. } => add(&self.counts.reinserts),
                    Op::ProjectDelete { .. } => add(&self.counts.cascades),
                    Op::NoteSet { set: NoteSet::Secret(_), .. } => add(&self.counts.hidden_changes),
                    _ => {}
                }
            }
            self.record_commit();
        }
    }

    /// Opens the socket of `conn` with `resume`, and sends each subscription with `since` and `until` as the
    /// client does (spec section 8).
    async fn connect(&mut self, index: usize) {
        let port = self.server().port;
        let since_skew = self.since_skew;
        let history_start = self.members.len().saturating_sub(1);
        let conn = &mut self.conns[index];
        assert!(conn.client.is_none(), "connect a client that is away");
        let (mut client, ready) = Client::connect_resuming(port, conn.user.id.as_str(), conn.session.as_deref()).await;
        let resumed = ready["resumed"] == true;
        if !resumed {
            conn.held.forget_numbers();
            if conn.session.is_some() {
                add(&self.counts.not_resumed);
            }
        }
        conn.held.reconnect();
        conn.session = Some(ready["session"].as_str().unwrap().to_string());
        conn.ready_seq = ready["seq"].as_u64().unwrap();
        conn.last_commit = conn.ready_seq;
        conn.in_commit = false;
        conn.history_start = history_start;
        conn.unanswered.clear();
        conn.with_since.clear();
        conn.with_limit.clear();
        for sub in &conn.subs {
            let mut frame = json!({"t": "sub", "id": sub.id, "collection": sub.address, "where": sub.filter});
            if let Some(order) = &sub.order {
                frame["orderBy"] = order.clone();
                match conn.held.window_end(&sub.id) {
                    None => {
                        frame["limit"] = json!(sub.limit);
                        conn.with_limit.insert(sub.id.clone());
                    }
                    Some(None) => {}
                    Some(Some(value)) => frame["until"] = json!({"value": value}),
                }
            }
            if resumed
                && frame.get("limit").is_none()
                && let Some(applied) = conn.held.applied(&sub.id)
            {
                frame["since"] = json!(applied + since_skew);
                conn.with_since.insert(sub.id.clone());
            }
            client.send(frame).await;
            conn.unanswered.insert(sub.id.clone());
        }
        conn.client = Some(client);
    }

    /// True when `conn` has every answer and every commit up to the latest.
    fn settled(&self, index: usize) -> bool {
        let conn = &self.conns[index];
        conn.unanswered.is_empty() && self.latest() <= conn.last_commit.max(conn.ready_seq)
    }

    /// Reads one frame of `conn`, checks it, and applies it to the model.
    async fn read_frame(&mut self, index: usize) {
        let frame = self.conns[index].client.as_mut().expect("a connected client").next().await;
        add(&self.counts.frames);
        self.check_frame(index, &frame);
        let conn = &mut self.conns[index];
        conn.held.apply(&frame);
        conn.in_commit = frame["t"] == "change";
        match frame["t"].as_str() {
            Some("snapshot" | "delta") => {
                let sub = frame["sub"].as_str().unwrap().to_string();
                conn.unanswered.remove(&sub);
                if conn.with_since.remove(&sub) {
                    if frame["t"] == "delta" {
                        add(&self.counts.deltas);
                        if conn.subs.iter().any(|s| s.id == sub && s.order.is_some()) {
                            add(&self.counts.window_deltas);
                        }
                    } else {
                        add(&self.counts.fallbacks);
                    }
                }
            }
            Some("commit") => conn.last_commit = frame["seq"].as_u64().unwrap(),
            Some("change" | "pong") => {}
            _ => panic!("{} got an unexpected frame: {frame}", conn.user.id),
        }
    }

    /// No frame holds a row or a field that its user may not read: a note that is private to another
    /// user, the `secret` of another user's note, a member row of another user, or a task of a project
    /// that the user was not a member of at any state that this socket can show. Only the ids of a
    /// delta's `deletes` may name rows that the user cannot read (accepted, spec section 8).
    fn check_frame(&self, index: usize, frame: &Value) {
        let conn = &self.conns[index];
        let user = conn.user.id.as_str();
        let Some(sub) = frame["sub"].as_str().and_then(|id| conn.subs.iter().find(|s| s.id == id)) else { return };
        let rows: Vec<&Value> = match frame["t"].as_str() {
            Some("snapshot" | "delta") => frame["rows"].as_array().unwrap().iter().collect(),
            Some("change") if frame["event"] != "delete" => vec![&frame["row"]],
            _ => Vec::new(),
        };
        for row in &rows {
            match sub.address {
                NOTES => {
                    let owner = row["owner"].as_str().unwrap();
                    assert!(row["private"] == false || owner == user, "{user} got another user's private note: {frame}");
                    assert!(row.get("secret").is_none() || owner == user, "{user} got the secret of a note of {owner}: {frame}");
                }
                MEMBERS => assert_eq!(row["user"].as_str(), Some(user), "{user} got a member row of another user: {frame}"),
                TASKS => {
                    let key = (row["project"].as_str().unwrap().to_string(), user.to_string());
                    assert!(
                        self.members[conn.history_start..].iter().any(|members| members.contains(&key)),
                        "{user} got a task of a project that it was never a member of while connected: {frame}"
                    );
                }
                _ => {}
            }
        }
        // The end that a `limit` sets, for a window on the hidden field, is a value that the user reads in
        // one of the rows, or null. (A `sub` with `until` gets its own end back.)
        if frame["t"] == "snapshot"
            && conn.with_limit.contains(&sub.id)
            && sub.order.as_ref().is_some_and(|order| order[0]["field"] == "secret")
            && let Some(value) = frame.get("until").map(|until| &until["value"])
            && !value.is_null()
        {
            assert!(rows.iter().any(|row| row.get("secret") == Some(value)), "{user} got an end value that no readable row has: {frame}");
        }
    }

    /// Reads at most `limit` frames of `conn`, and fewer when it is settled.
    async fn read_some(&mut self, index: usize, limit: usize) {
        for _ in 0..limit {
            if self.settled(index) {
                return;
            }
            self.read_frame(index).await;
        }
    }

    async fn settle(&mut self, index: usize) {
        while !self.settled(index) {
            self.read_frame(index).await;
        }
    }

    fn cut(&mut self, index: usize) {
        let conn = &mut self.conns[index];
        if conn.client.take().is_some() {
            if conn.in_commit {
                add(&self.counts.cuts_in_a_commit);
            }
            if !conn.unanswered.is_empty() {
                add(&self.counts.cuts_during_a_sub);
            }
        }
    }

    fn cut_all(&mut self) {
        for index in 0..self.conns.len() {
            self.cut(index);
        }
    }

    /// Each subscription of `conn` holds the rows of a new snapshot (for a window: the window query with
    /// the end that the model stored). A `notes` row is compared without `_version`: a write of the hidden
    /// field alone sends no frame to a user who cannot read it.
    fn check(&self, index: usize, when: &str) {
        let conn = &self.conns[index];
        for sub in &conn.subs {
            let expected: BTreeMap<String, Value> = match &sub.order {
                None => self.server().rows_of(&conn.user, sub.address, &sub.filter).unwrap(),
                Some(order) => {
                    let end = conn.held.window_end(&sub.id).unwrap_or_else(|| panic!("{} {} has no end", conn.user.id, sub.id));
                    let rows = self.server().window_rows_of(&conn.user, sub.address, &sub.filter, order, end).unwrap();
                    rows.into_iter().map(|row| (row["id"].as_str().unwrap().to_string(), row)).collect()
                }
            };
            let held = conn.held.subs.get(&sub.id).unwrap_or_else(|| panic!("{} {} is not live", conn.user.id, sub.id));
            let strip = |rows: &BTreeMap<String, Value>| -> BTreeMap<String, Value> {
                rows.iter()
                    .map(|(id, row)| {
                        let mut row = row.clone();
                        if sub.address == NOTES {
                            row.as_object_mut().unwrap().remove("_version");
                        }
                        (id.clone(), row)
                    })
                    .collect()
            };
            assert_eq!(strip(held), strip(&expected), "{} {} ({sub:?}) {when}, latest seq {}", conn.user.id, sub.id, self.latest());
        }
        add(&self.counts.checks);
    }

    async fn sync_all(&mut self, when: &str) {
        for index in 0..self.conns.len() {
            if self.conns[index].client.is_some() {
                self.settle(index).await;
                self.check(index, when);
            }
        }
    }

    async fn restart(&mut self, restore: Option<std::path::PathBuf>) {
        self.cut_all();
        let server = self.server.take().expect("a run has a server");
        self.server = Some(server.restart(&self.schema_version, restore).await);
        add(&self.counts.restarts);
    }

    fn new_database_id(&self) {
        self.server().database.with_writer(|conn| replace_database_id(conn).unwrap()).unwrap();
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
                    self.settle(*conn).await;
                    self.check(*conn, &format!("at step {number}"));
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
                    None => {
                        self.settle(*conn).await;
                        self.check(*conn, &format!("after the reconnect of step {number}"));
                    }
                }
            }
            Step::Trim => {
                let before = self.server().database.horizon().unwrap();
                self.clock.advance(TOMBSTONE_RETENTION + Duration::from_secs(1));
                let report = self.server().database.trim_now().unwrap();
                if report.horizon > before {
                    add(&self.counts.horizon_raises);
                }
            }
            Step::Restart { version_change, new_id } => {
                if *version_change {
                    self.schema_version = format!("{:032x}", number + 1);
                }
                self.restart(None).await;
                if *new_id {
                    self.new_database_id();
                }
            }
            Step::Backup => self.backups.push(self.server().backup()),
            Step::Restore => {
                let Some(backup) = self.backups.last().cloned() else { return };
                self.restart(Some(backup)).await;
                // What an operator runs after a restore by hand: the numbers went back.
                self.new_database_id();
                add(&self.counts.restores);
                self.record_commit();
            }
        }
    }
}

fn no_hooks() -> HooksFactory {
    Box::new(|| Box::new(NoHooks) as Box<dyn Hooks>)
}

async fn run(case: Case, counts: &Counts, since_skew: u64) {
    let clock = TestClock::at(1_000_000_000_000);
    let server = start_with_clock(SCHEMA, no_hooks(), clock.clone(), TOMBSTONE_RETENTION).await;
    server.add_users(&[test_id("carol")]);
    let deletes = Deletes::default();
    let mut run = Run {
        server: Some(server),
        clock,
        schema_version: TEST_SCHEMA_VERSION.to_string(),
        conns: Vec::new(),
        deletes: deletes.clone(),
        members: vec![BTreeSet::new()],
        backups: Vec::new(),
        counts,
        since_skew,
    };
    // Every project first, so that notes can name them; then each first row as its own commit.
    run.write(0, &(0..PROJECT_IDS).map(|project| Op::ProjectInsert { project }).collect::<Vec<_>>());
    for op in &case.initial {
        run.write(0, std::slice::from_ref(op));
    }
    let mut next_sub = 0;
    for (index, kinds) in case.connections.iter().enumerate() {
        let subs = kinds
            .iter()
            .map(|kind| {
                next_sub += 1;
                sub_of(next_sub, kind)
            })
            .collect();
        run.conns.push(Conn {
            user: User { id: user_id(index).into(), role: "member".into() },
            client: None,
            held: Held::with_deletes(deletes.clone()),
            subs,
            session: None,
            ready_seq: 0,
            last_commit: 0,
            unanswered: BTreeSet::new(),
            with_since: BTreeSet::new(),
            with_limit: BTreeSet::new(),
            in_commit: false,
            history_start: 0,
        });
        run.connect(index).await;
    }
    run.sync_all("after the first snapshots").await;
    for (number, step) in case.steps.iter().enumerate() {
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
fn run_case(case: Case, counts: &Counts, since_skew: u64) {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    runtime.block_on(run(case, counts, since_skew));
}

#[test]
fn after_every_reconnect_each_client_holds_a_new_snapshot_and_no_frame_holds_what_its_user_may_not_read() {
    let counts = Counts::default();
    // A failing case is saved beside this file, in `reconnect_property.proptest-regressions`, and runs first next time.
    let config = Config {
        cases: CASES,
        source_file: Some(file!()),
        failure_persistence: Some(Box::new(FileFailurePersistence::WithSource("proptest-regressions"))),
        ..Config::default()
    };
    // A random seed: the test asserts the property only. Coverage is asserted on the fixed seed below.
    TestRunner::new(config)
        .run(&case(), |case| {
            run_case(case, &counts, 0);
            Ok(())
        })
        .unwrap();
}

/// What the strategy generated, counted from the cases themselves: deterministic on a fixed seed.
#[derive(Default)]
struct Plan {
    writes: usize,
    syncs: usize,
    cuts: usize,
    writes_then_cuts: usize,
    reconnects: usize,
    races: usize,
    cuts_after_a_reconnect: usize,
    trims: usize,
    restarts: usize,
    version_changes: usize,
    new_ids: usize,
    backups: usize,
    restores: usize,
    reinserts: usize,
    project_deletes: usize,
    hidden_changes: usize,
    windows: usize,
    task_subs: usize,
}

impl Plan {
    fn ops(&mut self, ops: &[Op]) {
        for op in ops {
            match op {
                Op::NoteReinsert { .. } => self.reinserts += 1,
                Op::ProjectDelete { .. } => self.project_deletes += 1,
                Op::NoteSet { set: NoteSet::Secret(_), .. } => self.hidden_changes += 1,
                _ => {}
            }
        }
    }

    fn add(&mut self, case: &Case) {
        self.ops(&case.initial);
        for kind in case.connections.iter().flatten() {
            self.windows += usize::from(matches!(kind, SubKind::NotesWindow { .. } | SubKind::TasksWindow { .. }));
            self.task_subs += usize::from(matches!(kind, SubKind::Tasks(_) | SubKind::TasksWindow { .. }));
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
                Step::Trim => self.trims += 1,
                Step::Restart { version_change, new_id } => {
                    self.restarts += 1;
                    self.version_changes += usize::from(*version_change);
                    self.new_ids += usize::from(*new_id);
                }
                Step::Backup => self.backups += 1,
                Step::Restore => self.restores += 1,
            }
        }
    }
}

/// The strategy generates each shape (cuts, reconnects with races, trims, restarts with and without a new
/// schema version or database id, backups and restores, reinserts, cascades, hidden changes, windows). A fixed
/// seed, and counts of what the strategy GENERATED only: an observed outcome (a delta, a snapshot in place of a
/// delta, a cut that fell inside a commit or during a `sub`) depends on the timing of threads and is printed,
/// not asserted. Each such outcome is proved by a deterministic example in `tests/reconnect.rs`: deltas
/// (`a_resumed_sub_with_since_gets_a_delta_*`, `a_window_with_until_and_since_gets_a_delta_of_its_range`),
/// snapshots in place of a delta (`a_since_below_the_horizon_gets_a_snapshot`,
/// `a_connection_that_is_not_resumed_ignores_every_since`, `a_since_above_the_current_number_gets_a_snapshot`),
/// and the cuts (`a_cut_inside_a_commit_and_a_cut_during_a_sub_resume_with_a_delta_of_what_was_cut`).
#[test]
fn the_strategy_generates_every_shape_of_the_reconnect_property_on_a_fixed_seed() {
    let started = std::time::Instant::now();
    let counts = Counts::default();
    let plan = std::sync::Mutex::new(Plan::default());
    let config = Config { cases: CASES, failure_persistence: None, max_shrink_iters: 0, ..Config::default() };
    let mut runner =
        TestRunner::new_with_rng(config, proptest::test_runner::TestRng::deterministic_rng(proptest::test_runner::RngAlgorithm::ChaCha));
    runner
        .run(&case(), |case| {
            plan.lock().unwrap().add(&case);
            run_case(case, &counts, 0);
            Ok(())
        })
        .unwrap();
    let count = |counter: &AtomicUsize| counter.load(Ordering::Relaxed);
    let observed = [
        ("commits", count(&counts.commits)),
        ("deltas", count(&counts.deltas)),
        ("window deltas", count(&counts.window_deltas)),
        ("snapshots in place of a delta", count(&counts.fallbacks)),
        ("cuts inside a commit", count(&counts.cuts_in_a_commit)),
        ("cuts during a sub", count(&counts.cuts_during_a_sub)),
        ("races", count(&counts.races)),
        ("restarts", count(&counts.restarts)),
        ("not resumed", count(&counts.not_resumed)),
        ("restores", count(&counts.restores)),
        ("horizon raises", count(&counts.horizon_raises)),
        ("reinserts", count(&counts.reinserts)),
        ("cascades", count(&counts.cascades)),
        ("hidden changes", count(&counts.hidden_changes)),
        ("checks", count(&counts.checks)),
        ("frames", count(&counts.frames)),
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
        ("trim steps", plan.trims),
        ("restart steps", plan.restarts),
        ("restarts with a new schema version", plan.version_changes),
        ("restarts with a new database id", plan.new_ids),
        ("backup steps", plan.backups),
        ("restore steps", plan.restores),
        ("reinserts", plan.reinserts),
        ("project deletes", plan.project_deletes),
        ("hidden changes", plan.hidden_changes),
        ("window subscriptions", plan.windows),
        ("subscriptions of the dependent collection", plan.task_subs),
    ];
    println!("{CASES} cases in {:.1} s: generated {generated:?}; observed {observed:?}", started.elapsed().as_secs_f64());
    for (name, value) in generated {
        assert!(value > 0, "the strategy never generated: {name}");
    }
}

/// The property finds a defect of the client model: a `since` one commit too high (the number raised
/// before the commit's changes were applied) skips the changes of that commit in every delta. A fixed
/// seed, so the result does not change between runs.
#[test]
fn the_property_detects_a_since_one_commit_too_high() {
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
    let outcome = runner.run(&case(), |case| match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run_case(case, &counts, 1))) {
        Ok(()) => Ok(()),
        Err(payload) => {
            let message = payload
                .downcast_ref::<String>()
                .cloned()
                .or_else(|| payload.downcast_ref::<&str>().map(|text| (*text).to_string()))
                .unwrap_or_default();
            Err(TestCaseError::fail(message))
        }
    });
    // Gives the earlier hook back for the tests that run after this one.
    drop(std::panic::take_hook());
    std::panic::set_hook(Box::new(move |info| previous(info)));
    // The failure must be the property's own: a held subscription that differs from a new snapshot. Any
    // other panic (a frame that breaks an order rule, a socket that closed) is not this defect.
    let Err(TestError::Fail(reason, _)) = outcome else { panic!("a since one commit too high went unnoticed: {outcome:?}") };
    let reason = reason.to_string();
    assert!(reason.contains("assertion `left == right` failed") && reason.contains(", latest seq "), "another failure: {reason}");
}
