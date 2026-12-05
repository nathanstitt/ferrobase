//! The property test of live expansions (spec section 12, "Expand property test", the core proof of expand):
//! model clients on the real server, random subscriptions with `expand`, random histories of commits, random
//! disconnects at any frame, reconnects and server restarts.
//!
//! The collections (package `notes`, a back-relation cap of 2):
//! - `notes`, the root: `author` (required, `cascade`) to `authors`, `parent` (nullable, `setNull`) to `notes`
//!   (a self-relation), `label` (nullable, `setNull`) to `labels`; indexes on `author` and `parent`.
//! - `comments`: `note` (nullable, `cascade`) to `notes` and `author` (nullable, `setNull`) to `authors`, both
//!   indexed: a back-relation from `notes` and from `authors`, and a forward link to a third collection.
//! - `authors`: a field read rule on `secret` (a field that is no link).
//! - `notes`, `comments` and `authors` hide the private rows of other users (a row rule for each user).
//! - `labels` (forward) and `tasks` (back, `note` indexed, `cascade`) are dependent: a user reads them for the
//!   projects that a `members` row of the user names. By the left-out rule (spec section 10.4) a node of them,
//!   and every node under it, has no entry in a snapshot and is never followed.
//!
//! A connection holds 1 to 3 subscriptions of `notes`, each with a filter or an ordered window as its root, and
//! 1 to 4 paths of depth 1 to 3 of any legal shape (also back, forward, back; two paths to one collection).
//!
//! The steps: single writes and batches of every kind (inserts, updates of content, of link fields of root and
//! node rows, deletes with `cascade` and `setNull`, child moves, rule and filter changes, membership changes,
//! changes of the hidden field, writes by other users); bursts of commits that the connections handle only after
//! the last one (so that the node queries read a later state than the commit that they serve); sequences that
//! touch one row twice (a move P to Q to P, a hide and an unhide, a delete and an insert of the same id, a
//! link A to B to A); crowds of children of one parent around the cap, and deletes of its members and of
//! the children beyond the cap; membership changes interleaved with the link changes of the rows that they
//! make visible; cuts after any number of frames (also between the node frames and the root's frames of a
//! commit, and before its `commit` frame); reconnects (a `sub` with `expand` gets a full snapshot); restarts.
//! A few cases insert `MAX_SNAPSHOT_ROWS + 1` notes in one commit: the subscriptions whose root grows past it
//! end with `too_many_rows`.
//!
//! What is asserted:
//! - P1. At each settle point of a connection (after a `commit`, a `snapshot` or an `error` frame, when the
//!   connection has every answer and the `commit` frame of the last commit of the database), each live
//!   subscription's model (root rows, and for each node its rows and capped parents) equals a fresh
//!   `Database::query_expanded` for the connection's user at the current state.
//! - P2. On every frame: no row of `notes`, `comments` or `authors` (root or node) that the user may not read,
//!   and no `secret` of another user's author (the rules of these three collections read the row alone, so this
//!   holds at any state; the dependent rows are covered by P1); in one commit, the frames of a subscription come
//!   deepest node first (reverse plan order), the `change` frames of a node before its `cap` frames, then the
//!   root's frames; all `change` and `cap` frames of a commit carry its seq, above the subscription's snapshot;
//!   no frame for a subscription after its `error`; each `cap` frame names a parent that the model holds in the
//!   node's parent holder when the commit's frames are applied (the deepest node comes first, so the parent
//!   itself can come later in the same commit).
//! - P3. An `error` is legal only as `too_many_rows`, and only when a fresh `query_expanded` refuses with it;
//!   no frame comes for that subscription after it, and the connection's other subscriptions stay equal to
//!   fresh queries (P1).
//! - P4. A reconnect snapshot whose seq is the current one equals a fresh `query_expanded` at once; at a later
//!   settle point P1 holds too. The model keeps the old socket's rows until the snapshot replaces them, so a
//!   snapshot that leaves any of them behind fails P1.
//!
//! Each case runs on a current-thread runtime: `TestServer::write_as` blocks the thread until the commit, so
//! the connection tasks run only while the test reads frames. Every wait is on a frame, never on a time.
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::atomic::{AtomicUsize, Ordering},
};

use ferrobase_data::{CollectionName, Extent, Hooks, HooksFactory, MAX_SNAPSHOT_ROWS, NoHooks, Scalar, User, test_id};
use ferrobase_sync::test_support::{Client, ExpandModel, TEST_SCHEMA_VERSION, TestServer, name_of, start_with_back_relation_rows};
use proptest::{
    prelude::*,
    test_runner::{Config, FileFailurePersistence, TestCaseError, TestError, TestRunner},
};
use serde_json::{Value, json};

const SCHEMA: &str = r#"{
    "formatVersion": 3,
    "collections": {
        "authors": {
            "fields": {
                "name": { "type": "text", "required": false },
                "user": { "type": "text", "required": true },
                "private": { "type": "bool", "required": true },
                "secret": { "type": "text", "required": false, "read": { "user": { "_eq": { "_user": "id" } } } }
            },
            "indexes": [],
            "rules": {
                "read": { "_or": [{ "private": { "_eq": false } }, { "user": { "_eq": { "_user": "id" } } }] },
                "create": {}, "update": {}, "delete": {}
            }
        },
        "notes": {
            "fields": {
                "title": { "type": "text", "required": false },
                "rank": { "type": "int", "required": false },
                "owner": { "type": "text", "required": true },
                "private": { "type": "bool", "required": true },
                "author": { "type": "relation", "target": "authors", "onDelete": "cascade", "required": true },
                "parent": { "type": "relation", "target": "notes", "onDelete": "setNull", "required": false },
                "label": { "type": "relation", "target": "labels", "onDelete": "setNull", "required": false }
            },
            "indexes": [{ "fields": ["author"], "unique": false }, { "fields": ["parent"], "unique": false }],
            "rules": {
                "read": { "_or": [{ "private": { "_eq": false } }, { "owner": { "_eq": { "_user": "id" } } }] },
                "create": {}, "update": {}, "delete": {}
            }
        },
        "comments": {
            "fields": {
                "note": { "type": "relation", "target": "notes", "onDelete": "cascade", "required": false },
                "author": { "type": "relation", "target": "authors", "onDelete": "setNull", "required": false },
                "owner": { "type": "text", "required": true },
                "private": { "type": "bool", "required": true },
                "body": { "type": "text", "required": false }
            },
            "indexes": [{ "fields": ["note"], "unique": false }, { "fields": ["author"], "unique": false }],
            "rules": {
                "read": { "_or": [{ "private": { "_eq": false } }, { "owner": { "_eq": { "_user": "id" } } }] },
                "create": {}, "update": {}, "delete": {}
            }
        },
        "members": {
            "fields": { "project": { "type": "text", "required": true }, "user": { "type": "text", "required": true } },
            "indexes": [],
            "rules": { "read": { "user": { "_eq": { "_user": "id" } } }, "create": {}, "update": {}, "delete": {} }
        },
        "labels": {
            "fields": { "project": { "type": "text", "required": true }, "name": { "type": "text", "required": false } },
            "indexes": [],
            "rules": {
                "read": { "_exists": { "_collection": "members", "_on": { "project": { "_field": "project" }, "user": { "_user": "id" } } } },
                "create": {}, "update": {}, "delete": {}
            }
        },
        "tasks": {
            "fields": {
                "note": { "type": "relation", "target": "notes", "onDelete": "cascade", "required": true },
                "project": { "type": "text", "required": true },
                "title": { "type": "text", "required": false }
            },
            "indexes": [{ "fields": ["note"], "unique": false }],
            "rules": {
                "read": { "_exists": { "_collection": "members", "_on": { "project": { "_field": "project" }, "user": { "_user": "id" } } } },
                "create": {}, "update": {}, "delete": {}
            }
        }
    }
}"#;

const NOTES: &str = "notes/notes";
const AUTHORS: &str = "notes/authors";
const COMMENTS: &str = "notes/comments";
const TASKS: &str = "notes/tasks";
const LABELS: &str = "notes/labels";
const MEMBERS: &str = "notes/members";

const USERS: [&str; 3] = ["alice", "bob", "carol"];
const PROJECTS: [&str; 2] = ["p0", "p1"];
const TITLES: [&str; 3] = ["a", "b", "c"];
const NAMES: [&str; 3] = ["x", "y", "z"];
const SECRETS: [&str; 2] = ["s0", "s1"];
const NOTE_IDS: usize = 6;
const AUTHOR_IDS: usize = 3;
const COMMENT_IDS: usize = 10;
const TASK_IDS: usize = 5;
const LABEL_IDS: usize = 2;
/// The back-relation cap of the test server: small, so that parents cross it often.
const CAP: usize = 2;
/// The proptest cases (the task brief).
const CASES: u32 = 500;
/// The text that every failure of P1 holds: the meta-test asserts it.
const DIFFERS: &str = "the held expansion differs from a fresh query_expanded";
/// The rows of a flood: one more than a root may hold.
const FLOOD_ROWS: usize = MAX_SNAPSHOT_ROWS + 1;
/// The author of the flood's notes: no generated write names it.
const FLOOD_AUTHOR: &str = "af";

// ---- The writes ----

#[derive(Debug, Clone)]
enum NoteSet {
    Title(usize),
    Rank(Option<i64>),
    Owner(usize),
    Private(bool),
    Author(usize),
    Parent(Option<usize>),
    Label(Option<usize>),
}

#[derive(Debug, Clone)]
enum AuthorSet {
    Name(usize),
    Private(bool),
    /// The field that only the author's own user reads.
    Secret(Option<usize>),
    User(usize),
}

#[derive(Debug, Clone)]
enum CommentSet {
    /// A move between parents (or to none).
    Note(Option<usize>),
    Author(Option<usize>),
    Private(bool),
    Owner(usize),
}

#[derive(Debug, Clone)]
enum Op {
    NoteInsert {
        note: usize,
        title: usize,
        rank: Option<i64>,
        owner: usize,
        private: bool,
        author: usize,
        parent: Option<usize>,
        label: Option<usize>,
    },
    NoteSet {
        note: usize,
        set: NoteSet,
    },
    /// Cascades to the note's comments and tasks; sets the `parent` of its children to null.
    NoteDelete {
        note: usize,
    },
    AuthorInsert {
        author: usize,
        user: usize,
        private: bool,
        secret: Option<usize>,
    },
    AuthorSet {
        author: usize,
        set: AuthorSet,
    },
    /// Cascades to the author's notes (and their comments and tasks); sets `comments.author` to null.
    AuthorDelete {
        author: usize,
    },
    CommentInsert {
        comment: usize,
        note: Option<usize>,
        author: Option<usize>,
        owner: usize,
        private: bool,
    },
    CommentSet {
        comment: usize,
        set: CommentSet,
    },
    CommentDelete {
        comment: usize,
    },
    TaskInsert {
        task: usize,
        note: usize,
        project: usize,
    },
    TaskMove {
        task: usize,
        note: usize,
    },
    TaskProject {
        task: usize,
        project: usize,
    },
    TaskDelete {
        task: usize,
    },
    LabelInsert {
        label: usize,
        project: usize,
    },
    LabelProject {
        label: usize,
        project: usize,
    },
    /// Sets the `label` of its notes to null.
    LabelDelete {
        label: usize,
    },
    MemberInsert {
        project: usize,
        user: usize,
    },
    MemberDelete {
        project: usize,
        user: usize,
    },
}

impl Op {
    /// The kind of the write, for the coverage counts.
    fn kind(&self) -> &'static str {
        match self {
            Op::NoteInsert { .. } => "note insert",
            Op::NoteSet { set: NoteSet::Author(_) | NoteSet::Parent(_) | NoteSet::Label(_), .. } => "note link update",
            Op::NoteSet { set: NoteSet::Title(_) | NoteSet::Rank(_), .. } => "note filter or window update",
            Op::NoteSet { set: NoteSet::Owner(_) | NoteSet::Private(_), .. } => "note rule update",
            Op::NoteDelete { .. } => "note delete (cascade, setNull)",
            Op::AuthorInsert { .. } => "author insert",
            Op::AuthorSet { set: AuthorSet::Secret(_), .. } => "hidden field update",
            Op::AuthorSet { set: AuthorSet::Name(_), .. } => "author content update",
            Op::AuthorSet { set: AuthorSet::Private(_) | AuthorSet::User(_), .. } => "author rule update",
            Op::AuthorDelete { .. } => "author delete (cascade, setNull)",
            Op::CommentInsert { .. } => "comment insert",
            Op::CommentSet { set: CommentSet::Note(_), .. } => "comment move",
            Op::CommentSet { set: CommentSet::Author(_), .. } => "comment link update",
            Op::CommentSet { set: CommentSet::Private(_) | CommentSet::Owner(_), .. } => "comment rule update",
            Op::CommentDelete { .. } => "comment delete",
            Op::TaskInsert { .. } => "task insert",
            Op::TaskMove { .. } => "task move",
            Op::TaskProject { .. } => "task project update",
            Op::TaskDelete { .. } => "task delete",
            Op::LabelInsert { .. } => "label insert",
            Op::LabelProject { .. } => "label project update",
            Op::LabelDelete { .. } => "label delete (setNull)",
            Op::MemberInsert { .. } => "member insert",
            Op::MemberDelete { .. } => "member delete",
        }
    }
}

fn rank() -> impl Strategy<Value = Option<i64>> {
    prop::option::weighted(0.8, -2i64..=2)
}

fn op() -> impl Strategy<Value = Op> {
    let user = 0..USERS.len();
    let note = 0..NOTE_IDS;
    let note_set = prop_oneof![
        2 => (0..TITLES.len()).prop_map(NoteSet::Title),
        2 => rank().prop_map(NoteSet::Rank),
        1 => user.clone().prop_map(NoteSet::Owner),
        2 => any::<bool>().prop_map(NoteSet::Private),
        2 => (0..AUTHOR_IDS).prop_map(NoteSet::Author),
        2 => prop::option::of(note.clone()).prop_map(NoteSet::Parent),
        2 => prop::option::of(0..LABEL_IDS).prop_map(NoteSet::Label),
    ];
    let author_set = prop_oneof![
        2 => (0..NAMES.len()).prop_map(AuthorSet::Name),
        2 => any::<bool>().prop_map(AuthorSet::Private),
        2 => prop::option::of(0..SECRETS.len()).prop_map(AuthorSet::Secret),
        1 => user.clone().prop_map(AuthorSet::User),
    ];
    let comment_set = prop_oneof![
        3 => prop::option::weighted(0.9, 0..3usize).prop_map(CommentSet::Note),
        2 => prop::option::of(0..AUTHOR_IDS).prop_map(CommentSet::Author),
        2 => any::<bool>().prop_map(CommentSet::Private),
        1 => user.clone().prop_map(CommentSet::Owner),
    ];
    prop_oneof![
        3 => (note.clone(), 0..TITLES.len(), rank(), user.clone(), prop::bool::weighted(0.3), 0..AUTHOR_IDS,
              prop::option::weighted(0.3, note.clone()), prop::option::weighted(0.4, 0..LABEL_IDS))
            .prop_map(|(note, title, rank, owner, private, author, parent, label)| Op::NoteInsert { note, title, rank, owner, private, author, parent, label }),
        6 => (note.clone(), note_set).prop_map(|(note, set)| Op::NoteSet { note, set }),
        1 => note.clone().prop_map(|note| Op::NoteDelete { note }),
        1 => (0..AUTHOR_IDS, user.clone(), prop::bool::weighted(0.3), prop::option::of(0..SECRETS.len()))
            .prop_map(|(author, user, private, secret)| Op::AuthorInsert { author, user, private, secret }),
        3 => (0..AUTHOR_IDS, author_set).prop_map(|(author, set)| Op::AuthorSet { author, set }),
        1 => (0..AUTHOR_IDS).prop_map(|author| Op::AuthorDelete { author }),
        // The note of a new comment is one of the first notes more often, so that parents cross the cap.
        4 => (0..COMMENT_IDS, prop::option::weighted(0.9, 0..3usize), prop::option::of(0..AUTHOR_IDS), user.clone(), prop::bool::weighted(0.3))
            .prop_map(|(comment, note, author, owner, private)| Op::CommentInsert { comment, note, author, owner, private }),
        4 => (0..COMMENT_IDS, comment_set).prop_map(|(comment, set)| Op::CommentSet { comment, set }),
        2 => (0..COMMENT_IDS).prop_map(|comment| Op::CommentDelete { comment }),
        2 => (0..TASK_IDS, note.clone(), 0..PROJECTS.len()).prop_map(|(task, note, project)| Op::TaskInsert { task, note, project }),
        1 => (0..TASK_IDS, note).prop_map(|(task, note)| Op::TaskMove { task, note }),
        1 => (0..TASK_IDS, 0..PROJECTS.len()).prop_map(|(task, project)| Op::TaskProject { task, project }),
        1 => (0..TASK_IDS).prop_map(|task| Op::TaskDelete { task }),
        1 => (0..LABEL_IDS, 0..PROJECTS.len()).prop_map(|(label, project)| Op::LabelInsert { label, project }),
        1 => (0..LABEL_IDS, 0..PROJECTS.len()).prop_map(|(label, project)| Op::LabelProject { label, project }),
        1 => (0..LABEL_IDS).prop_map(|label| Op::LabelDelete { label }),
        2 => (0..PROJECTS.len(), user.clone()).prop_map(|(project, user)| Op::MemberInsert { project, user }),
        2 => (0..PROJECTS.len(), user).prop_map(|(project, user)| Op::MemberDelete { project, user }),
    ]
}

/// One write or a batch of 2 to 4 writes (several levels in one commit).
fn ops() -> impl Strategy<Value = Vec<Op>> {
    prop_oneof![3 => prop::collection::vec(op(), 1..=1), 2 => prop::collection::vec(op(), 2..=4)]
}

/// A membership change, or a link change of a row that a membership makes visible.
fn member_link_op() -> impl Strategy<Value = Op> {
    prop_oneof![
        2 => (0..PROJECTS.len(), 0..USERS.len()).prop_map(|(project, user)| Op::MemberInsert { project, user }),
        2 => (0..PROJECTS.len(), 0..USERS.len()).prop_map(|(project, user)| Op::MemberDelete { project, user }),
        2 => (0..NOTE_IDS, prop::option::weighted(0.8, 0..LABEL_IDS)).prop_map(|(note, label)| Op::NoteSet { note, set: NoteSet::Label(label) }),
        2 => (0..TASK_IDS, 0..NOTE_IDS).prop_map(|(task, note)| Op::TaskMove { task, note }),
        1 => (0..LABEL_IDS, 0..PROJECTS.len()).prop_map(|(label, project)| Op::LabelProject { label, project }),
        1 => (0..TASK_IDS, 0..PROJECTS.len()).prop_map(|(task, project)| Op::TaskProject { task, project }),
    ]
}

// ---- The ids and the JSON of the writes ----

fn note_id(index: usize) -> String {
    test_id(&format!("n{index}"))
}

fn author_id(index: usize) -> String {
    test_id(&format!("a{index}"))
}

fn comment_id(index: usize) -> String {
    test_id(&format!("c{index}"))
}

fn task_id(index: usize) -> String {
    test_id(&format!("t{index}"))
}

fn label_id(index: usize) -> String {
    test_id(&format!("l{index}"))
}

fn member_id(project: usize, user: usize) -> String {
    test_id(&format!("m{project}{user}"))
}

/// The id of the user `USERS[index]`.
fn user_id(index: usize) -> String {
    test_id(USERS[index])
}

fn optional(value: Option<usize>, id: impl FnOnce(usize) -> String) -> Value {
    value.map_or(Value::Null, |value| json!(id(value)))
}

fn op_json(op: &Op) -> Value {
    let update = |collection: &str, id: String, set: Value| json!({"op": "update", "collection": collection, "id": id, "set": set});
    let delete = |collection: &str, id: String| json!({"op": "delete", "collection": collection, "id": id});
    let insert = |collection: &str, row: Value| json!({"op": "insert", "collection": collection, "row": row});
    match op {
        Op::NoteInsert { note, title, rank, owner, private, author, parent, label } => insert(
            NOTES,
            json!({"id": note_id(*note), "title": TITLES[*title], "rank": rank, "owner": user_id(*owner), "private": private,
                   "author": author_id(*author), "parent": optional(*parent, note_id), "label": optional(*label, label_id)}),
        ),
        Op::NoteSet { note, set } => {
            let set = match set {
                NoteSet::Title(title) => json!({"title": TITLES[*title]}),
                NoteSet::Rank(rank) => json!({"rank": rank}),
                NoteSet::Owner(owner) => json!({"owner": user_id(*owner)}),
                NoteSet::Private(private) => json!({"private": private}),
                NoteSet::Author(author) => json!({"author": author_id(*author)}),
                NoteSet::Parent(parent) => json!({"parent": optional(*parent, note_id)}),
                NoteSet::Label(label) => json!({"label": optional(*label, label_id)}),
            };
            update(NOTES, note_id(*note), set)
        }
        Op::NoteDelete { note } => delete(NOTES, note_id(*note)),
        Op::AuthorInsert { author, user, private, secret } => insert(
            AUTHORS,
            json!({"id": author_id(*author), "name": NAMES[0], "user": user_id(*user), "private": private,
                   "secret": secret.map_or(Value::Null, |secret| json!(SECRETS[secret]))}),
        ),
        Op::AuthorSet { author, set } => {
            let set = match set {
                AuthorSet::Name(name) => json!({"name": NAMES[*name]}),
                AuthorSet::Private(private) => json!({"private": private}),
                AuthorSet::Secret(secret) => json!({"secret": secret.map_or(Value::Null, |secret| json!(SECRETS[secret]))}),
                AuthorSet::User(user) => json!({"user": user_id(*user)}),
            };
            update(AUTHORS, author_id(*author), set)
        }
        Op::AuthorDelete { author } => delete(AUTHORS, author_id(*author)),
        Op::CommentInsert { comment, note, author, owner, private } => insert(
            COMMENTS,
            json!({"id": comment_id(*comment), "note": optional(*note, note_id), "author": optional(*author, author_id),
                   "owner": user_id(*owner), "private": private, "body": "b"}),
        ),
        Op::CommentSet { comment, set } => {
            let set = match set {
                CommentSet::Note(note) => json!({"note": optional(*note, note_id)}),
                CommentSet::Author(author) => json!({"author": optional(*author, author_id)}),
                CommentSet::Private(private) => json!({"private": private}),
                CommentSet::Owner(owner) => json!({"owner": user_id(*owner)}),
            };
            update(COMMENTS, comment_id(*comment), set)
        }
        Op::CommentDelete { comment } => delete(COMMENTS, comment_id(*comment)),
        Op::TaskInsert { task, note, project } => {
            insert(TASKS, json!({"id": task_id(*task), "note": note_id(*note), "project": PROJECTS[*project], "title": "t"}))
        }
        Op::TaskMove { task, note } => update(TASKS, task_id(*task), json!({"note": note_id(*note)})),
        Op::TaskProject { task, project } => update(TASKS, task_id(*task), json!({"project": PROJECTS[*project]})),
        Op::TaskDelete { task } => delete(TASKS, task_id(*task)),
        Op::LabelInsert { label, project } => insert(LABELS, json!({"id": label_id(*label), "project": PROJECTS[*project], "name": "l"})),
        Op::LabelProject { label, project } => update(LABELS, label_id(*label), json!({"project": PROJECTS[*project]})),
        Op::LabelDelete { label } => delete(LABELS, label_id(*label)),
        Op::MemberInsert { project, user } => {
            insert(MEMBERS, json!({"id": member_id(*project, *user), "project": PROJECTS[*project], "user": user_id(*user)}))
        }
        Op::MemberDelete { project, user } => delete(MEMBERS, member_id(*project, *user)),
    }
}

// ---- What exists now ----

/// The ids that exist now, read with SQL, as indexes (the flood's rows are left out).
#[derive(Debug, Default)]
struct Stored {
    notes: Vec<usize>,
    authors: Vec<usize>,
    comments: Vec<usize>,
    tasks: Vec<usize>,
    labels: Vec<usize>,
    members: Vec<(usize, usize)>,
}

fn add_index(list: &mut Vec<usize>, index: usize) {
    if !list.contains(&index) {
        list.push(index);
    }
}

impl Stored {
    /// The ids after `op`, so that the next op of the same batch fits too. A cascade is left out: an op that
    /// names a row that a cascade deleted fails its batch, which is a case too.
    fn after(&mut self, op: &Op) {
        match op {
            Op::NoteInsert { note, .. } => add_index(&mut self.notes, *note),
            Op::NoteDelete { note } => self.notes.retain(|index| index != note),
            Op::AuthorInsert { author, .. } => add_index(&mut self.authors, *author),
            Op::AuthorDelete { author } => self.authors.retain(|index| index != author),
            Op::CommentInsert { comment, .. } => add_index(&mut self.comments, *comment),
            Op::CommentDelete { comment } => self.comments.retain(|index| index != comment),
            Op::TaskInsert { task, .. } => add_index(&mut self.tasks, *task),
            Op::TaskDelete { task } => self.tasks.retain(|index| index != task),
            Op::LabelInsert { label, .. } => add_index(&mut self.labels, *label),
            Op::LabelDelete { label } => self.labels.retain(|index| index != label),
            Op::MemberInsert { project, user } => {
                if !self.members.contains(&(*project, *user)) {
                    self.members.push((*project, *user));
                }
            }
            Op::MemberDelete { project, user } => self.members.retain(|pair| *pair != (*project, *user)),
            _ => {}
        }
    }
}

fn ids(server: &TestServer, sql: &'static str, parameter: Option<String>) -> Vec<String> {
    server
        .database
        .with_writer(move |conn| {
            let mut statement = conn.prepare(sql).unwrap();
            let values: Vec<String> = match parameter {
                Some(value) => statement.query_map([value], |row| row.get::<_, String>(0)).unwrap().map(Result::unwrap).collect(),
                None => statement.query_map([], |row| row.get::<_, String>(0)).unwrap().map(Result::unwrap).collect(),
            };
            drop(statement);
            values
        })
        .unwrap()
}

fn stored(server: &TestServer) -> Stored {
    // Each id is the `test_id` of a name of one letter and the index ("n3"); the flood's notes and its author
    // have other names and are not counted.
    let names = |sql: &'static str| -> Vec<String> { ids(server, sql, None).iter().map(|id| name_of(id)).collect() };
    let indexes = |sql: &'static str, letter: char| -> Vec<usize> {
        names(sql).iter().filter(|name| name.len() == 2).filter_map(|name| name.strip_prefix(letter)?.parse().ok()).collect()
    };
    Stored {
        notes: indexes("SELECT id FROM notes_notes ORDER BY id", 'n'),
        authors: indexes("SELECT id FROM notes_authors ORDER BY id", 'a'),
        comments: indexes("SELECT id FROM notes_comments ORDER BY id", 'c'),
        tasks: indexes("SELECT id FROM notes_tasks ORDER BY id", 't'),
        labels: indexes("SELECT id FROM notes_labels ORDER BY id", 'l'),
        members: names("SELECT id FROM notes_members ORDER BY id")
            .iter()
            .map(|name| (name[1..2].parse().unwrap(), name[2..3].parse().unwrap()))
            .collect(),
    }
}

fn pick(list: &[usize], seed: usize) -> Option<usize> {
    (!list.is_empty()).then(|| list[seed % list.len()])
}

fn free(count: usize, used: &[usize]) -> Vec<usize> {
    (0..count).filter(|index| !used.contains(index)).collect()
}

/// `op` moved to ids that exist (an update, a delete) or do not (an insert), and to link values that exist,
/// when there are such ids: without it most batches fail.
fn fit(op: &Op, now: &Stored) -> Op {
    let existing = |list: &[usize], seed: usize| pick(list, seed).unwrap_or(seed);
    let new = |count: usize, used: &[usize], seed: usize| pick(&free(count, used), seed).unwrap_or(seed);
    let link = |list: &[usize], seed: Option<usize>| seed.and_then(|seed| pick(list, seed));
    let mut fitted = op.clone();
    match &mut fitted {
        Op::NoteInsert { note, author, parent, label, .. } => {
            *note = new(NOTE_IDS, &now.notes, *note);
            *author = existing(&now.authors, *author);
            *parent = link(&now.notes, *parent);
            *label = link(&now.labels, *label);
        }
        Op::NoteSet { note, set } => {
            *note = existing(&now.notes, *note);
            match set {
                NoteSet::Author(author) => *author = existing(&now.authors, *author),
                NoteSet::Parent(parent) => *parent = link(&now.notes, *parent),
                NoteSet::Label(label) => *label = link(&now.labels, *label),
                _ => {}
            }
        }
        Op::NoteDelete { note } => *note = existing(&now.notes, *note),
        Op::AuthorInsert { author, .. } => *author = new(AUTHOR_IDS, &now.authors, *author),
        Op::AuthorSet { author, .. } | Op::AuthorDelete { author } => *author = existing(&now.authors, *author),
        Op::CommentInsert { comment, note, author, .. } => {
            *comment = new(COMMENT_IDS, &now.comments, *comment);
            *note = link(&now.notes, *note);
            *author = link(&now.authors, *author);
        }
        Op::CommentSet { comment, set } => {
            *comment = existing(&now.comments, *comment);
            match set {
                CommentSet::Note(note) => *note = link(&now.notes, *note),
                CommentSet::Author(author) => *author = link(&now.authors, *author),
                _ => {}
            }
        }
        Op::CommentDelete { comment } => *comment = existing(&now.comments, *comment),
        Op::TaskInsert { task, note, .. } => {
            *task = new(TASK_IDS, &now.tasks, *task);
            *note = existing(&now.notes, *note);
        }
        Op::TaskMove { task, note } => {
            *task = existing(&now.tasks, *task);
            *note = existing(&now.notes, *note);
        }
        Op::TaskProject { task, .. } | Op::TaskDelete { task } => *task = existing(&now.tasks, *task),
        Op::LabelInsert { label, .. } => *label = new(LABEL_IDS, &now.labels, *label),
        Op::LabelProject { label, .. } | Op::LabelDelete { label } => *label = existing(&now.labels, *label),
        Op::MemberInsert { project, user } => {
            let absent: Vec<(usize, usize)> = (0..PROJECTS.len())
                .flat_map(|p| (0..USERS.len()).map(move |u| (p, u)))
                .filter(|pair| !now.members.contains(pair))
                .collect();
            if !absent.is_empty() {
                (*project, *user) = absent[(*project * USERS.len() + *user) % absent.len()];
            }
        }
        Op::MemberDelete { project, user } => {
            if !now.members.is_empty() {
                (*project, *user) = now.members[(*project * USERS.len() + *user) % now.members.len()];
            }
        }
    }
    fitted
}

// ---- The subscriptions ----

/// The segments of a path from each collection: (segment, target collection's short name).
fn segments(collection: &str) -> &'static [(&'static str, &'static str)] {
    match collection {
        "notes" => &[
            ("author", "authors"),
            ("parent", "notes"),
            ("label", "labels"),
            ("comments_via_note", "comments"),
            ("tasks_via_note", "tasks"),
            ("notes_via_parent", "notes"),
        ],
        "authors" => &[("notes_via_author", "notes"), ("comments_via_author", "comments")],
        "comments" => &[("note", "notes"), ("author", "authors")],
        "tasks" => &[("note", "notes")],
        _ => &[],
    }
}

/// Paths that the walks reach less often: back, forward, back and the other shapes of depth 3.
const FIXED_PATHS: [&str; 8] = [
    "comments_via_note.author.notes_via_author",
    "author.notes_via_author.comments_via_note",
    "comments_via_note.author",
    "notes_via_parent.comments_via_note.author",
    "parent.parent.author",
    "tasks_via_note",
    "label",
    "author.comments_via_author.note",
];

#[derive(Debug, Clone)]
enum PathKind {
    /// A random walk: its depth seed, then one seed for each segment.
    Walk(usize, [usize; 3]),
    Fixed(usize),
}

fn path_of(kind: &PathKind) -> String {
    match kind {
        PathKind::Fixed(index) => FIXED_PATHS[index % FIXED_PATHS.len()].to_string(),
        PathKind::Walk(depth, seeds) => {
            let mut collection = "notes";
            let mut path: Vec<&str> = Vec::new();
            for seed in seeds.iter().take(1 + depth % 3) {
                let choices = segments(collection);
                if choices.is_empty() {
                    break;
                }
                let (segment, target) = choices[seed % choices.len()];
                path.push(segment);
                collection = target;
            }
            path.join(".")
        }
    }
}

/// The segments of a path: (from, segment, to), by short collection names.
fn walk(path: &str) -> Vec<(&'static str, &'static str, &'static str)> {
    let mut collection = "notes";
    let mut out = Vec::new();
    for segment in path.split('.') {
        let &(name, target) = segments(collection).iter().find(|(name, _)| *name == segment).expect("a generated segment");
        out.push((collection, name, target));
        collection = target;
    }
    out
}

/// The shape of a path: `F` for a forward segment, `B` for a back one.
fn shape(path: &str) -> String {
    walk(path).iter().map(|(_, segment, _)| if segment.contains("_via_") { 'B' } else { 'F' }).collect()
}

#[derive(Debug, Clone)]
struct WindowKind {
    field: usize,
    desc: bool,
    nulls_last: bool,
    limit: usize,
}

#[derive(Debug, Clone)]
struct SubKind {
    filter: usize,
    window: Option<WindowKind>,
    paths: Vec<PathKind>,
}

fn sub_kind() -> impl Strategy<Value = SubKind> {
    let path = prop_oneof![
        3 => (0..3usize, any::<[usize; 3]>()).prop_map(|(depth, seeds)| PathKind::Walk(depth, seeds)),
        2 => (0..FIXED_PATHS.len()).prop_map(PathKind::Fixed),
    ];
    let window = (0..2usize, any::<bool>(), any::<bool>(), 1..=4usize).prop_map(|(field, desc, nulls_last, limit)| WindowKind {
        field,
        desc,
        nulls_last,
        limit,
    });
    (0..6usize, prop::option::weighted(0.35, window), prop::collection::vec(path, 1..=4)).prop_map(|(filter, window, paths)| SubKind {
        filter,
        window,
        paths,
    })
}

/// The filters of the root: none, on the rule fields, on the window fields, and on a link.
fn filter_json(index: usize) -> Value {
    match index {
        0 => Value::Null,
        1 => json!({"private": {"_eq": false}}),
        2 => json!({"rank": {"_gte": 0}}),
        3 => json!({"title": {"_in": ["a", "b"]}}),
        4 => json!({"owner": {"_eq": user_id(1)}}),
        _ => json!({"author": {"_eq": author_id(0)}}),
    }
}

/// One subscription of a connection.
#[derive(Debug, Clone)]
struct Sub {
    id: String,
    filter: Value,
    order: Option<Value>,
    limit: Option<usize>,
    paths: Vec<String>,
    /// The nodes of its plan, in breadth-first order: (path, collection address).
    plan: Vec<(String, String)>,
}

/// The nodes of `plan` that a snapshot holds: every node that is not of a dependent collection and not under one.
fn left_in(plan: &[(String, String)]) -> Vec<&(String, String)> {
    let left_out: Vec<&str> =
        plan.iter().filter(|(_, collection)| matches!(collection.as_str(), LABELS | TASKS)).map(|(path, _)| path.as_str()).collect();
    plan.iter().filter(|(path, _)| !left_out.iter().any(|out| path == out || path.starts_with(&format!("{out}.")))).collect()
}

fn sub_of(index: usize, kind: &SubKind) -> Sub {
    let order = kind.window.as_ref().map(|window| {
        let field = ["rank", "title"][window.field % 2];
        let direction = if window.desc { "desc" } else { "asc" };
        let nulls = if window.nulls_last { "last" } else { "first" };
        json!([{"field": field, "direction": direction, "nulls": nulls}])
    });
    Sub {
        id: format!("s{index}"),
        filter: filter_json(kind.filter),
        order,
        limit: kind.window.as_ref().map(|window| window.limit),
        paths: kind.paths.iter().map(path_of).collect(),
        plan: Vec::new(),
    }
}

// ---- The steps ----

/// A sequence that touches one row twice across commits.
#[derive(Debug, Clone, Copy)]
enum Twice {
    /// A comment moves from note P to note Q and back.
    CommentMove,
    /// A comment becomes private and public again (hidden from the other users, then shown).
    CommentHide,
    /// A comment is deleted and inserted again with the same id.
    CommentReinsert,
    /// A task moves from note P to note Q and back.
    TaskMove,
    /// A note's author goes from A to B and back.
    NoteAuthor,
}

#[derive(Debug, Clone)]
enum Step {
    /// A batch of writes by one user.
    Write { user: usize, ops: Vec<Op> },
    /// 2 to 4 commits that the connections handle only after the last one: a node query that one of them
    /// needs reads a later state than the commit that it serves.
    Burst { batches: Vec<(usize, Vec<Op>)> },
    /// One row touched twice across commits; with `read_between`, every connection reads up to each commit.
    Twice { kind: Twice, user: usize, child: usize, first: usize, second: usize, read_between: bool },
    /// Readable children of one note around the cap (each its own commit, or one batch), then updates of some of
    /// its children (a link, the readability, or a move), then deletes of some of its children (members or
    /// children beyond the cap). Updates and deletes beyond the cap are the cases that need no children query.
    Crowd { user: usize, note: usize, inserts: Vec<usize>, updates: Vec<(usize, CommentSet)>, deletes: Vec<usize>, one_batch: bool },
    /// Membership changes interleaved with the link changes of the rows they make visible, each its own commit.
    MemberLinks { user: usize, ops: Vec<Op> },
    /// Every connected client reads up to the last commit.
    Sync,
    /// The client reads at most `frames` frames, and its socket is cut.
    Cut { conn: usize, frames: usize },
    /// A batch, then the client reads at most `frames` frames and its socket is cut: often inside the batch's
    /// frames (between node frames and root frames, or before the `commit` frame).
    WriteThenCut { user: usize, ops: Vec<Op>, conn: usize, frames: usize },
    /// A client that is away connects again and sends its subscriptions. With `race`, a batch is written after
    /// them and before it reads; with `cut_after`, its socket is cut again after that many frames.
    Reconnect { conn: usize, cut_after: Option<usize>, race: Option<(usize, Vec<Op>)> },
    /// Every socket is cut, the server starts again on the same data directory, and the clients that were
    /// connected connect again.
    Restart,
}

fn twice() -> impl Strategy<Value = Twice> {
    prop_oneof![
        Just(Twice::CommentMove),
        Just(Twice::CommentHide),
        Just(Twice::CommentReinsert),
        Just(Twice::TaskMove),
        Just(Twice::NoteAuthor)
    ]
}

/// An update of a child of a crowd: mostly a change that keeps its parent and its readability (a link), so that
/// children beyond the cap are updated in place.
fn crowd_update() -> impl Strategy<Value = CommentSet> {
    prop_oneof![
        3 => prop::option::of(0..AUTHOR_IDS).prop_map(CommentSet::Author),
        1 => any::<bool>().prop_map(CommentSet::Private),
        1 => (0..3usize).prop_map(|note| CommentSet::Note(Some(note))),
    ]
}

fn step(connections: usize) -> impl Strategy<Value = Step> {
    let conn = 0..connections;
    let user = 0..USERS.len();
    prop_oneof![
        10 => (user.clone(), ops()).prop_map(|(user, ops)| Step::Write { user, ops }),
        4 => prop::collection::vec((user.clone(), ops()), 2..=4).prop_map(|batches| Step::Burst { batches }),
        3 => (twice(), user.clone(), 0..COMMENT_IDS, 0..NOTE_IDS, 0..NOTE_IDS, any::<bool>())
            .prop_map(|(kind, user, child, first, second, read_between)| Step::Twice { kind, user, child, first, second, read_between }),
        3 => (
            user.clone(),
            0..3usize,
            prop::collection::vec(0..COMMENT_IDS, 2..=4),
            prop::collection::vec((0..COMMENT_IDS, crowd_update()), 0..=2),
            prop::collection::vec(0..COMMENT_IDS, 0..=2),
            any::<bool>(),
        )
            .prop_map(|(user, note, inserts, updates, deletes, one_batch)| Step::Crowd { user, note, inserts, updates, deletes, one_batch }),
        2 => (user.clone(), prop::collection::vec(member_link_op(), 2..=5)).prop_map(|(user, ops)| Step::MemberLinks { user, ops }),
        3 => Just(Step::Sync),
        2 => (conn.clone(), 0..10usize).prop_map(|(conn, frames)| Step::Cut { conn, frames }),
        3 => (user.clone(), ops(), conn.clone(), 0..8usize)
            .prop_map(|(user, ops, conn, frames)| Step::WriteThenCut { user, ops, conn, frames }),
        4 => (conn, prop::option::weighted(0.3, 0..10usize), prop::option::weighted(0.3, (user, ops())))
            .prop_map(|(conn, cut_after, race)| Step::Reconnect { conn, cut_after, race }),
        1 => Just(Step::Restart),
    ]
}

#[derive(Debug, Clone)]
struct Case {
    /// The subscriptions of each connection; connection `i` is of `USERS[i]`.
    connections: Vec<Vec<SubKind>>,
    /// The first rows, each written as its own commit by alice.
    initial: Vec<Op>,
    steps: Vec<Step>,
    /// The step before which `FLOOD_ROWS` notes are inserted in one commit (an index into `steps`, modulo
    /// their count).
    flood: Option<usize>,
}

fn case() -> impl Strategy<Value = Case> {
    (1..=3usize).prop_flat_map(|count| {
        (
            prop::collection::vec(prop::collection::vec(sub_kind(), 1..=3), count..=count),
            prop::collection::vec(op(), 4..=12),
            prop::collection::vec(step(count), 4..=16),
            prop::option::weighted(0.03, 0..16usize),
        )
            .prop_map(|(connections, initial, steps, flood)| Case { connections, initial, steps, flood })
    })
}

// ---- What the run counts ----

#[derive(Default)]
struct Counts {
    commits: AtomicUsize,
    frames: AtomicUsize,
    node_inserts: AtomicUsize,
    node_updates: AtomicUsize,
    node_deletes: AtomicUsize,
    caps_true: AtomicUsize,
    caps_false: AtomicUsize,
    reconnect_snapshots: AtomicUsize,
    /// Snapshots at the current seq compared with a fresh query at once (P4).
    snapshot_checks: AtomicUsize,
    /// Subscriptions compared with a fresh query at a settle point (P1).
    settled_checks: AtomicUsize,
    /// Settle checks of a subscription that held a capped parent.
    capped_checks: AtomicUsize,
    /// Cuts between the first frame of a commit and its `commit` frame.
    cuts_in_a_commit: AtomicUsize,
    /// Cuts right after a node frame (before the root's frames or the `commit` frame).
    cuts_after_a_node_frame: AtomicUsize,
    too_many_rows: AtomicUsize,
    restarts: AtomicUsize,
}

fn add(counter: &AtomicUsize) {
    counter.fetch_add(1, Ordering::Relaxed);
}

// ---- The model clients ----

/// A defect of the model client that the meta-test seeds, to show that the property finds it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Defect {
    None,
    /// The model client drops every `cap` frame.
    IgnoreCaps,
}

/// One connection: its user, its socket, its subscriptions and one model client for each.
struct Conn {
    user: User,
    client: Option<Client>,
    subs: Vec<Sub>,
    models: BTreeMap<String, ExpandModel>,
    /// The end of each ordered subscription from its last snapshot (`None` for an open window).
    ends: BTreeMap<String, Option<Value>>,
    /// The subscriptions that ended with an `error`, with its code.
    ended: BTreeMap<String, String>,
    sockets: usize,
    ready_seq: u64,
    last_commit: u64,
    /// The `sub` frames of this socket without an answer.
    unanswered: BTreeSet<String>,
    /// The seq of the snapshot of each subscription on this socket.
    snapshot_seqs: BTreeMap<String, u64>,
    /// The seq of the frames of the current commit (none before its first frame).
    change_seq: Option<u64>,
    /// The position of the last frame of each subscription in the current commit (see `Run::position`).
    positions: BTreeMap<String, usize>,
    /// The `cap` frames of the current commit: (sub, path, parent).
    caps: Vec<(String, String, String)>,
    /// The last frame was a node frame.
    after_node_frame: bool,
}

struct Run<'a> {
    server: Option<TestServer>,
    conns: Vec<Conn>,
    counts: &'a Counts,
    defect: Defect,
}

/// The `Extent` of a window from the end value of its snapshot.
fn extent(end: Option<&Value>) -> Extent {
    match end {
        Some(value) => Extent::Until(serde_json::from_value::<Scalar>(value.clone()).unwrap()),
        None => Extent::All,
    }
}

/// The expansion as P1 compares it: the rows of a collection with a field read rule (`authors`) without
/// `_version`. The fingerprint of such a row leaves `_version` out (part 1b), so a write that changes no field
/// that the user reads (a hidden field, or a value set to itself) sends no frame, and the client keeps the
/// older `_version` by design; every field that the user reads is still compared.
fn comparable(model: &ExpandModel, sub: &Sub) -> ExpandModel {
    let mut model = model.clone();
    for (path, collection) in &sub.plan {
        if collection != AUTHORS {
            continue;
        }
        if let Some(node) = model.nodes.get_mut(path) {
            for row in node.rows.values_mut() {
                if let Some(object) = row.as_object_mut() {
                    object.remove("_version");
                }
            }
        }
    }
    model
}

/// P2 for one row of `collection`: the rows whose rule reads the row alone (`notes`, `comments`, `authors`).
fn check_visible(user: &str, collection: &str, row: &Value, frame: &Value) {
    match collection {
        NOTES | COMMENTS => {
            assert!(row["private"] == false || row["owner"] == user, "{user} got a private row of another user: {frame}");
        }
        AUTHORS => {
            assert!(row["private"] == false || row["user"] == user, "{user} got a private author of another user: {frame}");
            assert!(row.get("secret").is_none() || row["user"] == user, "{user} got the secret of another user's author: {frame}");
        }
        _ => {}
    }
}

impl Run<'_> {
    fn server(&self) -> &TestServer {
        self.server.as_ref().expect("a run has a server")
    }

    fn latest(&self) -> u64 {
        self.server().database.seq().unwrap()
    }

    /// Writes `ops` as one commit of `user`, fitted to the ids that exist first when `fitted` is false.
    /// Returns true when the commit was made (a batch can fail: an id that a cascade took, for example).
    fn write(&mut self, user: usize, ops: &[Op], fitted: bool) -> bool {
        let ops: Vec<Op> = if fitted {
            ops.to_vec()
        } else {
            let mut now = stored(self.server());
            ops.iter()
                .map(|op| {
                    let fitted = fit(op, &now);
                    now.after(&fitted);
                    fitted
                })
                .collect()
        };
        let writer = User { id: user_id(user).into(), role: "member".into() };
        let made = self.server().write_as(&writer, Value::Array(ops.iter().map(op_json).collect())).is_ok();
        if made {
            add(&self.counts.commits);
        }
        made
    }

    /// The fresh evaluation of `sub` of connection `index` at the current state.
    fn fresh(&self, index: usize, sub: &Sub) -> Result<ExpandModel, ferrobase_data::QueryError> {
        let conn = &self.conns[index];
        let paths: Vec<&str> = sub.paths.iter().map(String::as_str).collect();
        let window = sub.order.as_ref().map(|order| {
            let end = conn.ends.get(&sub.id).expect("a window is compared after its snapshot");
            (order, extent(end.as_ref()))
        });
        ExpandModel::try_fresh(&self.server().database, &conn.user, NOTES, &sub.filter, window, &paths, CAP)
    }

    /// P1 for one subscription.
    fn compare(&self, index: usize, sub: &Sub, when: &str) {
        let conn = &self.conns[index];
        let user = conn.user.id.as_str();
        let model = conn.models.get(&sub.id).unwrap_or_else(|| panic!("{user} {}: no model {when}", sub.id));
        let model = &comparable(model, sub);
        match self.fresh(index, sub).map(|fresh| comparable(&fresh, sub)) {
            Ok(fresh) => assert!(*model == fresh, "{user} {} ({sub:?}) {when}: {DIFFERS}:\nheld  {model:?}\nfresh {fresh:?}", sub.id),
            Err(failure) => {
                panic!("{user} {} ({sub:?}) {when}: {DIFFERS}: the subscription is live, a fresh query refuses with {failure}", sub.id)
            }
        }
        if model.nodes.values().any(|node| !node.capped.is_empty()) {
            add(&self.counts.capped_checks);
        }
    }

    /// P1 for each live subscription of a settled connection.
    fn compare_all(&self, index: usize, when: &str) {
        let conn = &self.conns[index];
        for sub in &conn.subs {
            if !conn.ended.contains_key(&sub.id) {
                self.compare(index, sub, when);
                add(&self.counts.settled_checks);
            }
        }
    }

    /// True when `conn` has every answer and the `commit` frame of the last commit.
    fn settled(&self, index: usize) -> bool {
        let conn = &self.conns[index];
        conn.unanswered.is_empty() && self.latest() <= conn.last_commit.max(conn.ready_seq)
    }

    /// The order of a frame of `sub` inside one commit: the nodes from the last of the plan to the first, each
    /// with its `change` frames before its `cap` frames, then the root's frames.
    fn position(sub: &Sub, frame: &Value) -> usize {
        let count = sub.plan.len();
        match frame["path"].as_str() {
            None => 2 * count,
            Some(path) => {
                let node =
                    sub.plan.iter().position(|(node, _)| node == path).unwrap_or_else(|| panic!("a frame of an unknown path: {frame}"));
                2 * (count - 1 - node) + usize::from(frame["t"] == "cap")
            }
        }
    }

    /// Reads one frame of `conn`, checks it (P2, P3), applies it to the model clients, and at a settle point
    /// compares them with fresh queries (P1).
    async fn read_frame(&mut self, index: usize) {
        let frame = self.conns[index].client.as_mut().expect("a connected client").next().await;
        add(&self.counts.frames);
        let latest = self.latest();
        let kind = frame["t"].as_str().unwrap_or_default().to_string();
        let user = self.conns[index].user.id.as_str().to_string();
        match kind.as_str() {
            "snapshot" => {
                let conn = &mut self.conns[index];
                let id = frame["sub"].as_str().expect("a snapshot has a sub").to_string();
                assert!(!conn.ended.contains_key(&id), "{user}: a frame for {id} after its error: {frame}");
                assert!(conn.unanswered.remove(&id), "{user}: a snapshot that no open sub asked for: {frame}");
                let sub = conn.subs.iter().find(|sub| sub.id == id).expect("a sub of the connection").clone();
                let seq = frame["seq"].as_u64().expect("a snapshot has a seq");
                conn.snapshot_seqs.insert(id.clone(), seq);
                if sub.order.is_some() {
                    conn.ends.insert(id.clone(), frame.get("until").map(|until| until["value"].clone()));
                }
                for row in frame["rows"].as_array().expect("a snapshot has rows") {
                    check_visible(&user, NOTES, row, &frame);
                }
                let expanded = frame["expanded"]
                    .as_array()
                    .unwrap_or_else(|| panic!("{user}: a snapshot of a sub with expand without expanded: {frame}"));
                let paths: Vec<&str> = expanded.iter().map(|node| node["path"].as_str().unwrap_or_default()).collect();
                // The left-out rule (spec section 10.4): a node of a dependent collection (`labels`, `tasks`) has no
                // entry, and neither has a node under it. The rows of a case are far below the other limits.
                let kept = left_in(&sub.plan);
                let planned: Vec<&str> = kept.iter().map(|(path, _)| path.as_str()).collect();
                assert_eq!(paths, planned, "{user}: the nodes of a snapshot in the plan's order: {frame}");
                for (node, (_, collection)) in expanded.iter().zip(&kept) {
                    assert_eq!(node["collection"], json!(collection), "{frame}");
                    for row in node["rows"].as_array().expect("a node has rows") {
                        check_visible(&user, collection, row, &frame);
                    }
                }
                conn.models.entry(id.clone()).or_default().apply(&id, &frame);
                if conn.sockets > 1 {
                    add(&self.counts.reconnect_snapshots);
                }
                if seq == latest {
                    // P4: a snapshot at the current seq equals a fresh evaluation as it is.
                    self.compare(index, &sub, &format!("at its snapshot of seq {seq}"));
                    add(&self.counts.snapshot_checks);
                }
            }
            "change" | "cap" => {
                let defect = self.defect;
                let conn = &mut self.conns[index];
                let id = frame["sub"].as_str().expect("a change has a sub").to_string();
                assert!(!conn.ended.contains_key(&id), "{user}: a frame for {id} after its error: {frame}");
                let snapshot = *conn.snapshot_seqs.get(&id).unwrap_or_else(|| panic!("{user}: a frame before the snapshot: {frame}"));
                let seq = frame["seq"].as_u64().expect("a change has a seq");
                assert!(
                    seq > snapshot && seq > conn.last_commit,
                    "{user}: a frame of seq {seq} at or below its snapshot or the last commit: {frame}"
                );
                assert!(conn.change_seq.is_none_or(|first| first == seq), "{user}: frames of two seqs in one commit: {frame}");
                conn.change_seq = Some(seq);
                let sub = conn.subs.iter().find(|sub| sub.id == id).expect("a sub of the connection");
                let position = Run::position(sub, &frame);
                let last = conn.positions.insert(id.clone(), position).unwrap_or(0);
                assert!(
                    position >= last,
                    "{user}: a frame out of order in its commit (deepest node first, change before cap, root last): {frame}"
                );
                let path = frame["path"].as_str();
                conn.after_node_frame = path.is_some();
                if kind == "change" {
                    let collection = path.map_or(NOTES, |path| {
                        sub.plan.iter().find(|(node, _)| node == path).map_or(NOTES, |(_, collection)| collection.as_str())
                    });
                    if frame["event"] != "delete" {
                        check_visible(&user, collection, &frame["row"], &frame);
                    }
                    if path.is_some() {
                        add(match frame["event"].as_str() {
                            Some("insert") => &self.counts.node_inserts,
                            Some("update") => &self.counts.node_updates,
                            _ => &self.counts.node_deletes,
                        });
                    }
                } else {
                    add(if frame["capped"] == true { &self.counts.caps_true } else { &self.counts.caps_false });
                    let parent = frame["parent"].as_str().expect("a cap has a parent").to_string();
                    conn.caps.push((id.clone(), path.expect("a cap has a path").to_string(), parent));
                }
                if !(kind == "cap" && defect == Defect::IgnoreCaps) {
                    conn.models.get_mut(&id).expect("a model after the snapshot").apply(&id, &frame);
                }
            }
            "commit" => {
                let conn = &mut self.conns[index];
                let seq = frame["seq"].as_u64().expect("a commit has a seq");
                assert!(seq > conn.last_commit, "{user}: a commit of seq {seq} after the commit of seq {}", conn.last_commit);
                if let Some(change_seq) = conn.change_seq.take() {
                    assert_eq!(change_seq, seq, "{user}: the frames before the commit of seq {seq} carry seq {change_seq}");
                }
                for (id, model) in &mut conn.models {
                    model.apply(id, &frame);
                }
                // A cap names a parent that the parent holder has once the commit's frames are applied.
                for (id, path, parent) in std::mem::take(&mut conn.caps) {
                    let Some(model) = conn.models.get(&id) else { continue };
                    let held = match path.rsplit_once('.') {
                        None => model.root.contains_key(&parent),
                        Some((parent_path, _)) => model.nodes.get(parent_path).is_some_and(|node| node.rows.contains_key(&parent)),
                    };
                    assert!(
                        held,
                        "{user} {id}: a cap of {path} for the parent {parent} that its parent holder does not hold after the commit {seq}"
                    );
                }
                conn.positions.clear();
                conn.after_node_frame = false;
                conn.last_commit = seq;
            }
            "error" => {
                let id = frame["id"].as_str().unwrap_or_else(|| panic!("{user}: an error with no id: {frame}")).to_string();
                let conn = &self.conns[index];
                let sub =
                    conn.subs.iter().find(|sub| sub.id == id).unwrap_or_else(|| panic!("{user}: an error for no sub: {frame}")).clone();
                assert!(!conn.ended.contains_key(&id), "{user}: a second error for {id}: {frame}");
                assert_eq!(frame["code"], "too_many_rows", "{user}: an error that the property never makes: {frame}");
                // P3: a fresh query refuses as well (the flood's rows stay, so a later state still refuses).
                let refused = match conn.ends.get(&id) {
                    None if sub.order.is_some() => {
                        // No snapshot yet: the window's end is not fixed; the whole range is the largest.
                        let paths: Vec<&str> = sub.paths.iter().map(String::as_str).collect();
                        ExpandModel::try_fresh(&self.server().database, &conn.user, NOTES, &sub.filter, None, &paths, CAP).err()
                    }
                    _ => self.fresh(index, &sub).err(),
                };
                assert!(
                    refused.as_ref().is_some_and(|failure| failure.code() == "too_many_rows"),
                    "{user} {id} ({sub:?}): too_many_rows where a fresh query gives {refused:?}: {frame}"
                );
                add(&self.counts.too_many_rows);
                let conn = &mut self.conns[index];
                conn.ended.insert(id.clone(), "too_many_rows".into());
                conn.unanswered.remove(&id);
                conn.models.remove(&id);
            }
            _ => panic!("{user} got an unexpected frame: {frame}"),
        }
        if matches!(kind.as_str(), "commit" | "snapshot" | "error") && self.settled(index) {
            self.compare_all(index, &format!("at the settle point after the {kind} frame {frame}"));
        }
    }

    /// Reads at most `limit` frames of `conn`, and fewer when it has settled.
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

    async fn settle_all(&mut self) {
        for index in 0..self.conns.len() {
            if self.conns[index].client.is_some() {
                self.settle(index).await;
            }
        }
    }

    fn cut(&mut self, index: usize) {
        let conn = &mut self.conns[index];
        if conn.client.take().is_some() {
            if conn.change_seq.is_some() {
                add(&self.counts.cuts_in_a_commit);
            }
            if conn.after_node_frame {
                add(&self.counts.cuts_after_a_node_frame);
            }
        }
    }

    /// Opens the socket of `conn` and sends each live subscription with its `expand` paths (and for a window,
    /// its `limit` before its first snapshot, its stored end after it), as the client does.
    async fn connect(&mut self, index: usize) {
        let port = self.server().port;
        let conn = &mut self.conns[index];
        assert!(conn.client.is_none(), "connect a client that is away");
        let (mut client, ready) = Client::connect_resuming(port, conn.user.id.as_str(), None).await;
        conn.sockets += 1;
        conn.ready_seq = ready["seq"].as_u64().unwrap();
        conn.last_commit = conn.ready_seq;
        conn.unanswered.clear();
        conn.snapshot_seqs.clear();
        conn.change_seq = None;
        conn.positions.clear();
        conn.caps.clear();
        conn.after_node_frame = false;
        for sub in &conn.subs {
            if conn.ended.contains_key(&sub.id) {
                continue;
            }
            let mut frame = json!({"t": "sub", "id": sub.id, "collection": NOTES, "where": sub.filter, "expand": sub.paths});
            if let Some(order) = &sub.order {
                frame["orderBy"] = order.clone();
                match conn.ends.get(&sub.id) {
                    None => frame["limit"] = json!(sub.limit),
                    Some(None) => {}
                    Some(Some(value)) => frame["until"] = json!({"value": value}),
                }
            }
            client.send(frame).await;
            conn.unanswered.insert(sub.id.clone());
        }
        conn.client = Some(client);
    }

    async fn restart(&mut self) {
        let connected: Vec<usize> = (0..self.conns.len()).filter(|index| self.conns[*index].client.is_some()).collect();
        for index in 0..self.conns.len() {
            self.cut(index);
        }
        let server = self.server.take().expect("a run has a server");
        self.server = Some(server.restart(TEST_SCHEMA_VERSION, None).await);
        add(&self.counts.restarts);
        for index in connected {
            self.connect(index).await;
        }
    }

    /// `FLOOD_ROWS` private notes of alice in one commit: a root of alice with no filter that excludes them
    /// passes `MAX_SNAPSHOT_ROWS`.
    fn flood(&mut self) {
        let rows: Vec<Value> = (0..FLOOD_ROWS)
            .map(|index| json!({"op": "insert", "collection": NOTES, "row": {"id": test_id(&format!("f{index:05}")), "title": "z", "owner": test_id("alice"), "private": true, "author": test_id(FLOOD_AUTHOR)}}))
            .collect();
        let alice = User { id: test_id("alice").into(), role: "member".into() };
        self.server().write_as(&alice, Value::Array(rows)).unwrap();
        add(&self.counts.commits);
    }

    /// The commits of a `Twice` step, with the ids that exist now; empty when the ids it needs do not exist.
    fn twice_batches(&self, kind: Twice, child: usize, first: usize, second: usize) -> Vec<Vec<Op>> {
        let now = stored(self.server());
        let notes = (pick(&now.notes, first), pick(&now.notes, second));
        match kind {
            Twice::CommentMove => match (pick(&now.comments, child), notes) {
                (Some(comment), (Some(p), Some(q))) => {
                    [p, q, p].into_iter().map(|note| vec![Op::CommentSet { comment, set: CommentSet::Note(Some(note)) }]).collect()
                }
                _ => Vec::new(),
            },
            Twice::CommentHide => pick(&now.comments, child).map_or_else(Vec::new, |comment| {
                [true, false].into_iter().map(|private| vec![Op::CommentSet { comment, set: CommentSet::Private(private) }]).collect()
            }),
            Twice::CommentReinsert => match (pick(&now.comments, child), notes.0) {
                (Some(comment), note) => vec![
                    vec![Op::CommentDelete { comment }],
                    vec![Op::CommentInsert {
                        comment,
                        note,
                        author: pick(&now.authors, second),
                        owner: first % USERS.len(),
                        private: false,
                    }],
                ],
                _ => Vec::new(),
            },
            Twice::TaskMove => match (pick(&now.tasks, child), notes) {
                (Some(task), (Some(p), Some(q))) => [p, q, p].into_iter().map(|note| vec![Op::TaskMove { task, note }]).collect(),
                _ => Vec::new(),
            },
            Twice::NoteAuthor => match (pick(&now.notes, child), pick(&now.authors, first), pick(&now.authors, second)) {
                (Some(note), Some(a), Some(b)) => {
                    [a, b, a].into_iter().map(|author| vec![Op::NoteSet { note, set: NoteSet::Author(author) }]).collect()
                }
                _ => Vec::new(),
            },
        }
    }

    /// The commits of a `Crowd` step: readable children of one note (new ids), then deletes of children of it.
    fn crowd_batches(&self, user: usize, note: usize, inserts: &[usize], one_batch: bool) -> (Option<usize>, Vec<Vec<Op>>) {
        let now = stored(self.server());
        let Some(note) = pick(&now.notes, note) else { return (None, Vec::new()) };
        let mut free = free(COMMENT_IDS, &now.comments);
        let mut ops = Vec::new();
        for seed in inserts {
            if free.is_empty() {
                break;
            }
            let comment = free.remove(seed % free.len());
            ops.push(Op::CommentInsert { comment, note: Some(note), author: None, owner: user, private: false });
        }
        let batches = if one_batch { vec![ops] } else { ops.into_iter().map(|op| vec![op]).collect() };
        (Some(note), batches)
    }

    async fn step(&mut self, step: &Step) {
        match step {
            Step::Write { user, ops } => {
                self.write(*user, ops, false);
            }
            Step::Burst { batches } => {
                for (user, ops) in batches {
                    self.write(*user, ops, false);
                }
            }
            Step::Twice { kind, user, child, first, second, read_between } => {
                for batch in self.twice_batches(*kind, *child, *first, *second) {
                    self.write(*user, &batch, true);
                    if *read_between {
                        self.settle_all().await;
                    }
                }
            }
            Step::Crowd { user, note, inserts, updates, deletes, one_batch } => {
                let (note, batches) = self.crowd_batches(*user, *note, inserts, *one_batch);
                for batch in batches {
                    self.write(*user, &batch, true);
                }
                if let Some(note) = note {
                    let children = |run: &Self| -> Vec<usize> {
                        ids(run.server(), "SELECT id FROM notes_comments WHERE note = ?1 ORDER BY id", Some(note_id(note)))
                            .iter()
                            .map(|id| name_of(id)[1..].parse().unwrap())
                            .collect()
                    };
                    for (seed, set) in updates {
                        if let Some(comment) = pick(&children(self), *seed) {
                            self.write(*user, &[Op::CommentSet { comment, set: set.clone() }], true);
                        }
                    }
                    let children = children(self);
                    for seed in deletes {
                        if let Some(comment) = pick(&children, *seed) {
                            self.write(*user, &[Op::CommentDelete { comment }], true);
                        }
                    }
                }
            }
            Step::MemberLinks { user, ops } => {
                for op in ops {
                    self.write(*user, std::slice::from_ref(op), false);
                }
            }
            Step::Sync => self.settle_all().await,
            Step::WriteThenCut { user, ops, conn, frames } => {
                self.write(*user, ops, false);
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
                    self.settle_all().await;
                    return;
                }
                self.connect(*conn).await;
                if let Some((user, ops)) = race {
                    self.write(*user, ops, false);
                }
                match cut_after {
                    Some(frames) => {
                        self.read_some(*conn, *frames).await;
                        self.cut(*conn);
                    }
                    None => self.settle(*conn).await,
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
    let server = start_with_back_relation_rows(SCHEMA, no_hooks(), CAP).await;
    server.add_users(&[test_id("carol")]);
    let root = CollectionName::parse(NOTES).unwrap();
    let conns = case
        .connections
        .iter()
        .enumerate()
        .map(|(index, kinds)| {
            let subs = kinds
                .iter()
                .enumerate()
                .map(|(position, kind)| {
                    let mut sub = sub_of(position, kind);
                    let plan = server.database.schema().expand_plan(&root, &sub.paths).unwrap();
                    sub.plan = plan.nodes().iter().map(|node| (node.path.clone(), node.collection.to_string())).collect();
                    sub
                })
                .collect();
            Conn {
                user: User { id: user_id(index).into(), role: "member".into() },
                client: None,
                subs,
                models: BTreeMap::new(),
                ends: BTreeMap::new(),
                ended: BTreeMap::new(),
                sockets: 0,
                ready_seq: 0,
                last_commit: 0,
                unanswered: BTreeSet::new(),
                snapshot_seqs: BTreeMap::new(),
                change_seq: None,
                positions: BTreeMap::new(),
                caps: Vec::new(),
                after_node_frame: false,
            }
        })
        .collect();
    let mut run = Run { server: Some(server), conns, counts, defect };
    // The authors and labels first, and the flood's author, so that notes can name them.
    let alice = User { id: test_id("alice").into(), role: "member".into() };
    run.server()
        .write_as(&alice, json!([{"op": "insert", "collection": AUTHORS, "row": {"id": test_id(FLOOD_AUTHOR), "user": test_id("alice"), "private": true}}]))
        .unwrap();
    let mut first: Vec<Op> =
        (0..AUTHOR_IDS).map(|author| Op::AuthorInsert { author, user: author, private: author == 2, secret: Some(0) }).collect();
    first.extend((0..LABEL_IDS).map(|label| Op::LabelInsert { label, project: label }));
    // Notes of each author, three comments of n0 (past the cap) and one of n1, a task, and memberships, so that
    // every node has rows from the start.
    first.extend((0..4).map(|note| Op::NoteInsert {
        note,
        title: note % TITLES.len(),
        rank: Some(i64::try_from(note).unwrap() - 1),
        owner: note % USERS.len(),
        private: note == 3,
        author: note % AUTHOR_IDS,
        parent: note.checked_sub(1),
        label: Some(note % LABEL_IDS),
    }));
    first.extend([0, 0, 0, 1].into_iter().enumerate().map(|(comment, note)| Op::CommentInsert {
        comment: comment * 2 + 1,
        note: Some(note),
        author: Some(comment % AUTHOR_IDS),
        owner: comment % USERS.len(),
        private: comment == 2,
    }));
    first.extend([Op::TaskInsert { task: 0, note: 0, project: 0 }, Op::TaskInsert { task: 1, note: 1, project: 1 }]);
    first.extend([Op::MemberInsert { project: 0, user: 0 }, Op::MemberInsert { project: 1, user: 1 }]);
    run.write(0, &first, true);
    for op in &case.initial {
        run.write(0, std::slice::from_ref(op), false);
    }
    for index in 0..run.conns.len() {
        run.connect(index).await;
    }
    run.settle_all().await;
    let flood = case.flood.map(|at| at % case.steps.len());
    for (number, step) in case.steps.iter().enumerate() {
        if flood == Some(number) {
            run.flood();
        }
        run.step(step).await;
    }
    for index in 0..run.conns.len() {
        if run.conns[index].client.is_none() {
            run.connect(index).await;
        }
    }
    run.settle_all().await;
}

/// Runs one case on its own runtime.
fn run_case(case: Case, counts: &Counts, defect: Defect) {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    runtime.block_on(run(case, counts, defect));
}

#[test]
fn live_expansions_equal_a_fresh_query_over_random_histories_disconnects_and_restarts() {
    let counts = Counts::default();
    // A failing case is saved beside this file, in `expand_property.proptest-regressions`, and runs first next time.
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
    counts: BTreeMap<String, usize>,
}

impl Plan {
    fn add(&mut self, name: impl Into<String>) {
        *self.counts.entry(name.into()).or_default() += 1;
    }

    fn ops(&mut self, ops: &[Op]) {
        for op in ops {
            self.add(format!("write: {}", op.kind()));
        }
        if ops.len() > 1 {
            self.add("batches of several writes");
        }
    }

    fn case(&mut self, case: &Case) {
        self.ops(&case.initial);
        if case.flood.is_some() {
            self.add("floods (too_many_rows)");
        }
        if case.connections.len() == 3 {
            self.add("cases of three connections");
        }
        for kinds in &case.connections {
            if kinds.len() > 1 {
                self.add("connections of several subscriptions");
            }
            for (index, kind) in kinds.iter().enumerate() {
                let sub = sub_of(index, kind);
                self.add(if sub.order.is_some() { "window roots" } else { "filter roots" });
                let mut targets = BTreeMap::new();
                for path in &sub.paths {
                    let segments = walk(path);
                    self.add(format!("path shape {}", shape(path)));
                    if segments.iter().any(|(from, _, to)| from == to) {
                        self.add("paths through a self-relation");
                    }
                    if segments.iter().any(|(_, _, to)| matches!(*to, "labels" | "tasks")) {
                        self.add("paths to a dependent collection");
                    }
                    for prefix in 1..=segments.len() {
                        let node = path.split('.').take(prefix).collect::<Vec<_>>().join(".");
                        targets.entry(segments[prefix - 1].2).or_insert_with(BTreeSet::new).insert(node);
                    }
                }
                if targets.values().any(|nodes| nodes.len() > 1) {
                    self.add("subscriptions with two nodes of one collection");
                }
            }
        }
        for step in &case.steps {
            match step {
                Step::Write { ops, .. } => {
                    self.add("step: write");
                    self.ops(ops);
                }
                Step::Burst { batches } => {
                    self.add("step: burst of commits before the connections read (A1)");
                    for (_, ops) in batches {
                        self.ops(ops);
                    }
                }
                Step::Twice { kind, read_between, .. } => {
                    self.add(format!("step: one row touched twice (A2): {kind:?}"));
                    if *read_between {
                        self.add("step: one row touched twice, read between the commits");
                    }
                }
                Step::Crowd { updates, deletes, one_batch, .. } => {
                    self.add("step: a crowd of children of one parent around the cap (A3)");
                    if !updates.is_empty() {
                        self.add("step: a crowd with updates of children (A3)");
                    }
                    if !deletes.is_empty() {
                        self.add("step: a crowd with deletes of children (A3)");
                    }
                    if *one_batch {
                        self.add("step: a crowd in one batch (A3)");
                    }
                }
                Step::MemberLinks { ops, .. } => {
                    self.add("step: memberships interleaved with links (A4)");
                    self.ops(ops);
                }
                Step::Sync => self.add("step: sync"),
                Step::Cut { .. } => self.add("step: cut (A5)"),
                Step::WriteThenCut { ops, .. } => {
                    self.add("step: write then cut (A5)");
                    self.ops(ops);
                }
                Step::Reconnect { cut_after, race, .. } => {
                    self.add("step: reconnect (A5)");
                    if cut_after.is_some() {
                        self.add("step: reconnect cut again");
                    }
                    if let Some((_, ops)) = race {
                        self.add("step: reconnect with a racing write");
                        self.ops(ops);
                    }
                }
                Step::Restart => self.add("step: restart"),
            }
        }
    }
}

/// Every name that the fixed-seed run must have generated at least once.
fn expected_shapes() -> Vec<String> {
    let mut names: Vec<String> = [
        "note insert",
        "note link update",
        "note filter or window update",
        "note rule update",
        "note delete (cascade, setNull)",
        "author insert",
        "hidden field update",
        "author content update",
        "author rule update",
        "author delete (cascade, setNull)",
        "comment insert",
        "comment move",
        "comment link update",
        "comment rule update",
        "comment delete",
        "task insert",
        "task move",
        "task project update",
        "task delete",
        "label insert",
        "label project update",
        "label delete (setNull)",
        "member insert",
        "member delete",
    ]
    .iter()
    .map(|kind| format!("write: {kind}"))
    .collect();
    names.extend(["F", "B", "FF", "FB", "BF", "BB", "FFF", "FBB", "BFB", "BBF"].iter().map(|shape| format!("path shape {shape}")));
    for kind in ["CommentMove", "CommentHide", "CommentReinsert", "TaskMove", "NoteAuthor"] {
        names.push(format!("step: one row touched twice (A2): {kind}"));
    }
    names.extend(
        [
            "batches of several writes",
            "floods (too_many_rows)",
            "cases of three connections",
            "connections of several subscriptions",
            "window roots",
            "filter roots",
            "paths through a self-relation",
            "paths to a dependent collection",
            "subscriptions with two nodes of one collection",
            "step: write",
            "step: burst of commits before the connections read (A1)",
            "step: one row touched twice, read between the commits",
            "step: a crowd of children of one parent around the cap (A3)",
            "step: a crowd with updates of children (A3)",
            "step: a crowd with deletes of children (A3)",
            "step: a crowd in one batch (A3)",
            "step: memberships interleaved with links (A4)",
            "step: sync",
            "step: cut (A5)",
            "step: write then cut (A5)",
            "step: reconnect (A5)",
            "step: reconnect cut again",
            "step: reconnect with a racing write",
            "step: restart",
        ]
        .iter()
        .map(ToString::to_string),
    );
    names
}

/// The strategy generates each shape (every kind of write, every path shape, the step kinds of bursts, rows
/// touched twice, crowds at the cap, memberships with links, cuts, reconnects and restarts, floods). A fixed
/// seed, and counts of what the strategy GENERATED only: a count of an observed outcome (frames, caps, cuts that
/// fell inside a commit, errors) depends on the timing of threads and is printed, not asserted. Each such outcome
/// is proved by a deterministic example (the list is in the task report and in `tests/expand.rs`).
#[test]
fn the_strategy_generates_every_shape_of_the_expand_property_on_a_fixed_seed() {
    let started = std::time::Instant::now();
    let counts = Counts::default();
    let plan = std::sync::Mutex::new(Plan::default());
    let config = Config { cases: CASES, failure_persistence: None, max_shrink_iters: 0, ..Config::default() };
    let mut runner =
        TestRunner::new_with_rng(config, proptest::test_runner::TestRng::deterministic_rng(proptest::test_runner::RngAlgorithm::ChaCha));
    runner
        .run(&case(), |case| {
            plan.lock().unwrap().case(&case);
            run_case(case, &counts, Defect::None);
            Ok(())
        })
        .unwrap();
    let count = |counter: &AtomicUsize| counter.load(Ordering::Relaxed);
    let observed = [
        ("commits", count(&counts.commits)),
        ("frames", count(&counts.frames)),
        ("node inserts", count(&counts.node_inserts)),
        ("node updates", count(&counts.node_updates)),
        ("node deletes", count(&counts.node_deletes)),
        ("cap true", count(&counts.caps_true)),
        ("cap false", count(&counts.caps_false)),
        ("reconnect snapshots", count(&counts.reconnect_snapshots)),
        ("snapshot checks (P4)", count(&counts.snapshot_checks)),
        ("settle checks (P1)", count(&counts.settled_checks)),
        ("settle checks with a capped parent", count(&counts.capped_checks)),
        ("cuts inside a commit", count(&counts.cuts_in_a_commit)),
        ("cuts after a node frame", count(&counts.cuts_after_a_node_frame)),
        ("too_many_rows ends", count(&counts.too_many_rows)),
        ("restarts", count(&counts.restarts)),
    ];
    let plan = plan.into_inner().unwrap();
    println!("{CASES} cases in {:.1} s: generated {:?}; observed {observed:?}", started.elapsed().as_secs_f64(), plan.counts);
    for name in expected_shapes() {
        assert!(plan.counts.get(&name).is_some_and(|count| *count > 0), "the strategy never generated: {name}");
    }
}

/// The property finds a defect of the model client: one that drops every `cap` frame keeps a capped set that
/// differs from a fresh query. A fixed seed, so the result does not change between runs. The failure must be
/// the property's own (P1): any other panic is not this defect.
#[test]
fn the_property_detects_a_client_that_ignores_cap_frames() {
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
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run_case(case, &counts, Defect::IgnoreCaps))) {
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
    let Err(TestError::Fail(reason, _)) = outcome else { panic!("a client that ignores cap frames went unnoticed: {outcome:?}") };
    let reason = reason.to_string();
    assert!(reason.contains(DIFFERS), "another failure: {reason}");
}

// ---- Deterministic examples of what the counts of the property cannot prove ----

async fn next_until_commit(client: &mut Client, model: &mut ExpandModel, seq: u64) -> Vec<Value> {
    let mut frames = Vec::new();
    loop {
        let frame = client.next().await;
        model.apply("s", &frame);
        let done = frame["t"] == "commit" && frame["seq"] == seq;
        frames.push(frame);
        if done {
            return frames;
        }
    }
}

fn note_row(id: &str, author: &str) -> Value {
    json!({"op": "insert", "collection": NOTES, "row": {"id": test_id(id), "title": "a", "owner": test_id("alice"), "private": false, "author": test_id(author)}})
}

fn author_row(id: &str, name: &str) -> Value {
    json!({"op": "insert", "collection": AUTHORS, "row": {"id": test_id(id), "name": name, "user": test_id("alice"), "private": false}})
}

/// A1: node queries that read ahead of their commit. The feed permits are held, so the connection handles
/// C1 only after C3 is made: C1 adds the link of n1 to X (an id query for X, which reads X's state after C3),
/// C2 changes X's name, C3 removes the link again. Once the stream is settled, the client equals a fresh query.
#[tokio::test]
async fn node_queries_that_read_a_later_state_than_their_commit_settle_to_a_fresh_query() {
    let server = start_with_back_relation_rows(SCHEMA, no_hooks(), CAP).await;
    let alice = User { id: test_id("alice").into(), role: "member".into() };
    server.write_as(&alice, json!([author_row("a0", "A"), author_row("ax", "X"), note_row("n1", "a0"), note_row("n2", "a0")])).unwrap();
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    client.send(json!({"t": "sub", "id": "s", "collection": NOTES, "where": null, "expand": ["author", "comments_via_note"]})).await;
    let mut model = ExpandModel::default();
    let snapshot = client.next().await;
    model.apply("s", &snapshot);
    let fresh = |server: &TestServer| {
        ExpandModel::fresh(&server.database, &alice, NOTES, &Value::Null, None, &["author", "comments_via_note"], CAP)
    };
    assert_eq!(model, fresh(&server));
    let before = server.hub.feed_counts().expand_queries;
    let permits = server.hub.hold_feed_permits().await;
    let update = |id: &str, set: Value| json!([{"op": "update", "collection": NOTES, "id": test_id(id), "set": set}]);
    server.write_as(&alice, update("n1", json!({"author": test_id("ax")}))).unwrap();
    server.write_as(&alice, json!([{"op": "update", "collection": AUTHORS, "id": test_id("ax"), "set": {"name": "X2"}}])).unwrap();
    let last = server.write_as(&alice, update("n1", json!({"author": test_id("a0")}))).unwrap();
    drop(permits);
    next_until_commit(&mut client, &mut model, last).await;
    assert_eq!(model, fresh(&server));
    assert!(server.hub.feed_counts().expand_queries > before, "C1's id query ran");
}

/// A5 with P4: a cut at every frame of one commit that changes a node and the root (between the node frames
/// and the root's frames, and before the `commit` frame), then a reconnect: the snapshot alone gives what a
/// fresh query gives, whatever the old socket held.
#[tokio::test]
async fn a_cut_at_any_frame_of_a_commit_then_a_reconnect_snapshot_equals_a_fresh_query() {
    let server = start_with_back_relation_rows(SCHEMA, no_hooks(), CAP).await;
    let alice = User { id: test_id("alice").into(), role: "member".into() };
    server.write_as(&alice, json!([author_row("a0", "A"), author_row("a1", "B"), note_row("n1", "a0")])).unwrap();
    let paths = ["author", "comments_via_note"];
    let sub = json!({"t": "sub", "id": "s", "collection": NOTES, "where": null, "expand": paths});
    let fresh = |server: &TestServer| ExpandModel::fresh(&server.database, &alice, NOTES, &Value::Null, None, &paths, CAP);
    let mut cuts = 0;
    for round in 0.. {
        let mut client = Client::connect(server.port, &test_id("alice")).await;
        client.send(sub.clone()).await;
        let mut model = ExpandModel::default();
        model.apply("s", &client.next().await);
        assert_eq!(model, fresh(&server), "round {round}: the reconnect snapshot");
        // One commit: n1 moves to the other author (node insert and delete), a comment comes (node insert), and
        // the root's update comes last.
        let author = if round % 2 == 0 { "a1" } else { "a0" };
        let comment = json!({"op": "insert", "collection": COMMENTS, "row": {"id": test_id(&format!("c{round}")), "note": test_id("n1"), "owner": test_id("alice"), "private": false}});
        let seq = server
            .write_as(
                &alice,
                json!([{"op": "update", "collection": NOTES, "id": test_id("n1"), "set": {"author": test_id(author)}}, comment]),
            )
            .unwrap();
        let mut frames = Vec::new();
        for _ in 0..=round {
            let frame = client.next().await;
            let done = frame["t"] == "commit" && frame["seq"] == seq;
            frames.push(frame);
            if done {
                break;
            }
        }
        if frames.last().is_some_and(|frame| frame["t"] == "commit") {
            // Every cut point of this commit was tried.
            assert!(
                frames.iter().any(|frame| frame["path"].is_string())
                    && frames.iter().any(|frame| frame["t"] == "change" && frame["path"].is_null())
            );
            break;
        }
        cuts += 1;
        drop(client);
    }
    assert!(cuts >= 3, "cuts after a node frame, between node and root frames, and before the commit frame");
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    client.send(sub).await;
    let mut model = ExpandModel::default();
    model.apply("s", &client.next().await);
    assert_eq!(model, fresh(&server));
}
