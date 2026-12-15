//! The property test of key subscriptions and expand as a prefetch (spec 2b, section 16, "Property test (the
//! core proof)"): a reference client on the real server that keeps the related rows of its subscriptions live
//! through key subscriptions, as spec sections 11.2 to 11.4 say, in their simplest form. Random subscriptions
//! with `expand`, random histories of commits, mounts and unmounts, disconnects, reconnects (resumed and not)
//! and server restarts.
//!
//! The schema and the writes are those of the shared harness (`ferrobase_sync::test_support::notes_harness`):
//! forward and back relations, a self-relation, paths of depth 1 to 3, two dependent targets (`labels` and
//! `tasks`, read through `_exists` on `members`), a field read rule, and users with different rights. The
//! back-relation cap of the prefetch is 2, so that parents are often capped.
//!
//! The reference client ([`Reference`]):
//! - It holds the rows of each collection once, by id, each with its holders: a root subscription, or a key set
//!   and a value. A row with no holder leaves. The version rule: a row with a lower `_version` does not replace
//!   the stored one (an equal one does); its holder is still added.
//! - For each (target collection, field, rest of the paths) it has one key set and one key subscription. The
//!   values that a key set needs are the filings of the rows that it holds (spec 11.3): for each held row and
//!   each first segment of its holder's paths, a forward `f` needs `row[f]` in (target, `id`, rest), a back
//!   `<child>_via_<f>` needs `row.id` in (child, `f`, rest). A value that is needed and not in the set is added
//!   (`keys` add), a value in the set that is not needed is removed (`keys` remove), and its rows leave.
//! - A row of a key subscription is held under its current value of the field (an upsert moves it).
//! - A frame with `expanded` (spec 11.4): its rows go first, then the rows of `expanded` under the key set and
//!   value of their node (when that value is needed), then the `keys`: a value whose node is in `expanded` (for a
//!   back node: its parent is not in `capped`) is prefetched and is added with `since` = the frame's `seq`.
//! - A `keyed` applies to the values whose last add has its `n` (an older answer is dropped for a value). With
//!   `full: true` its rows replace what is held under its values; with `full: false` its `deletes` apply only to
//!   the rows held under its values.
//! - After a reconnect: with `resumed: true`, each root `sub` with its `since`, each key `sub` with its live
//!   values and its `since`, then a `keys` for the others; with `resumed: false`, every subscription as a
//!   snapshot.
//!
//! The oracle, after each step, when a connection is settled (every answer came, the `commit` frame of the last
//! commit came, and a `ping` got its `pong`):
//! - each root subscription holds the rows of a fresh `Database::query` of its filter;
//! - the values of each key set are exactly the values that the truth needs: the truth starts at the fresh root
//!   rows and reads each level with `Database::query_keys` (no cap for each parent, as a key subscription has
//!   none);
//! - each key set holds exactly the rows of a fresh `query_keys` of its values;
//! - the store of each collection holds exactly the rows of the truth (no ghost row, no missing row, no stale
//!   row).
//!
//! The same property runs five times (see [`Mode`]): with the prefetch on, with `Limits::prefetch` false (no
//! frame has `expanded`), with no free feed permit (a `change` has no `expanded`), with a small row limit and
//! byte bound of the prefetch, and with a small node bound. The oracle is the same: this proves
//! spec section 10.1. The server rules that the client does not check are checked on the frames: a `since`
//! at or below a commit that the connection handled, on a resumed connection or at or above its `ready`
//! number, gets a delta (`full: false`).
//!
//! Each case runs on a current-thread runtime: `TestServer::write_as` blocks the thread until the commit, so
//! the connection tasks run only while the test reads frames. Their reads of the database run on blocking
//! threads, so a step that writes after such a wait first lets each connection finish its reads (`held`, `lag`).
//! Every wait is on a frame or an event, never on a time.
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::atomic::{AtomicUsize, Ordering},
};

use ferrobase_data::{CollectionName, RowId, User, test_id};
use ferrobase_sync::{
    limits::{HubConfig, Limits},
    test_support::{
        Client, TEST_SCHEMA_VERSION, TestServer, name_of,
        notes_harness::{
            AUTHOR_IDS, AuthorSet, COMMENT_IDS, CommentSet, Fresh, LABEL_IDS, NAMES, NOTE_IDS, NOTES, NoteSet, Op, PROJECTS, PathKind,
            SCHEMA, Stored, TASK_IDS, TITLES, USERS, comment_id, filter_json, first_rows, fit, note_id, op_json, path_of, pick, segments,
            shape, stored, user_id, walk,
        },
        start_with_config,
    },
};
use proptest::{
    prelude::*,
    test_runner::{Config, FileFailurePersistence, TestCaseError, TestError, TestRunner},
};
use serde_json::{Value, json};
use tokio::sync::OwnedSemaphorePermit;

#[path = "support/notes_strategies.rs"]
mod strategies;

use strategies::{op, ops, path_kind};

/// The back-relation cap of the prefetch: small, so that parents are capped often.
const CAP: usize = 2;
/// The cases of each run of the property.
const CASES: u32 = 128;
/// The cases of the meta-test: the most cases that it runs to find each planted defect.
const META_CASES: u32 = 256;
/// The rows of the nodes of an `expanded`, each with the key set that holds it.
type NodeRows = Vec<(usize, Value)>;
/// The values that a frame prefetched: (key set, value).
type Prefetched = BTreeSet<(usize, String)>;
/// The dependent collections (short names): their read rule has `_exists`.
const DEPENDENT: [&str; 2] = ["labels", "tasks"];
/// The text that every failure of the oracle holds: the meta-test asserts it.
const DIFFERS: &str = "the reference client differs from a fresh read";
/// The tag of each compare of the oracle, in its failure text: the rows of a root, the values of a key set, the
/// rows of a key set, the store of a collection.
const ROOT: &str = "[root]";
const VALUES: &str = "[values]";
const KEY_ROWS: &str = "[key rows]";
const STORE: &str = "[store]";

// ---- The modes of the server and the defects of the client ----

/// How the server sends the prefetch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// The default: `expanded` on answers and on `change` frames.
    Prefetch,
    /// `Limits::prefetch` is false: no frame has `expanded`.
    Off,
    /// The feed permits are held: a `change` has no `expanded`; the answers keep theirs. The permits are given
    /// back during a step whose writes can touch a dependent collection, as its change feed waits for one.
    NoFeedPermit,
    /// Small limits of the prefetch (spec 10.3 and 10.4): `prefetch_rows` [`SMALL_PREFETCH_ROWS`] and
    /// `expand.bytes` [`SMALL_BYTES`], so that the row limit of a commit and the byte budgets act.
    Small,
    /// A small node bound: `expand.node_rows` [`SMALL_NODE_ROWS`], the other limits the default, so that a
    /// node left out whole can only come from the node bound.
    SmallNodes,
}

/// The most rows of one subscription that get an `expanded` in one commit, in `Mode::Small`.
const SMALL_PREFETCH_ROWS: usize = 2;
/// The most rows of one node, in `Mode::SmallNodes`.
const SMALL_NODE_ROWS: usize = 3;
/// The byte bound of `expanded`, in `Mode::Small`: a few rows.
const SMALL_BYTES: usize = 900;

/// A defect of the reference client that the meta-test plants, to show that the property finds it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Defect {
    None,
    /// The client sends a `keys` remove and keeps the rows of the value.
    KeepsRemovedRows,
    /// The client applies the `deletes` of a `keyed` to every row of its key set, not only to those of its values.
    DeletesOfEveryValue,
    /// The client does not move a row's holder when the row's value of the key field changes.
    NoMove,
    /// A row with a lower `_version` replaces the stored one.
    NoVersionRule,
}

// ---- The roots and the steps ----

/// A root subscription of `notes`: a filter and 1 to 3 paths.
#[derive(Debug, Clone)]
struct RootKind {
    filter: usize,
    paths: Vec<PathKind>,
}

fn root_kind() -> impl Strategy<Value = RootKind> {
    (0..6usize, prop::collection::vec(path_kind(), 1..=3)).prop_map(|(filter, paths)| RootKind { filter, paths })
}

/// The child of a `HeldMove`.
#[derive(Debug, Clone, Copy)]
enum MoveKind {
    /// A comment: its author changes, then its note.
    Comment,
    /// A note: its title changes, then its parent.
    Note,
    /// A comment: its author changes, then it is deleted and made again with the same id under the new note,
    /// in one commit.
    CommentReinsert,
    /// A note: its title changes, then it is deleted and made again with the same id under the new parent, in
    /// one commit.
    NoteReinsert,
}

/// The row of a `Reinsert`.
#[derive(Debug, Clone, Copy)]
enum ReinsertKind {
    /// A note: the root rows and the rows of `parent` and `notes_via_parent`.
    Note,
    /// A comment: a related row.
    Comment,
    /// An author: a related row.
    Author,
}

/// A sequence that touches one row several times, each its own commit.
#[derive(Debug, Clone, Copy)]
enum Flip {
    /// A comment moves between two notes: P, Q, P, Q.
    CommentMove,
    /// A comment becomes private and public again (hidden from the other users, then shown).
    CommentHide,
    /// A task moves between two notes: P, Q, P, Q.
    TaskMove,
    /// A note's author goes A, B, A, B.
    NoteAuthor,
    /// A note's parent goes P, Q, P, Q.
    NoteParent,
}

#[derive(Debug, Clone)]
enum Step {
    /// A batch of writes by one user.
    Write { user: usize, ops: Vec<Op> },
    /// 2 to 4 commits that the connections handle only after the last one: an answer reads a later state than
    /// the commits that the connection still has to handle.
    Burst { batches: Vec<(usize, Vec<Op>)> },
    /// One row changed several times, each its own commit; with `read_between`, every connection settles after
    /// each commit.
    Flip { kind: Flip, user: usize, child: usize, first: usize, second: usize, read_between: bool },
    /// Membership changes interleaved with the link changes of the rows they make visible, each its own commit.
    MemberLinks { user: usize, ops: Vec<Op> },
    /// The answers wait: every permit of the queries of `sub` and `keys` is held. A batch of link changes
    /// (`links`), whose frames the client reads, so that its `keys` frames wait in the server's query slot (a
    /// `ping` shows that the server took them); then batches of changes of rows (`then`), each its own commit,
    /// which the connection handles only after the answers. So an answer reads a later state than the commits
    /// that come after it, and a frame of such a commit carries an older copy of a row than the answer.
    Held { conn: usize, user: usize, links: Vec<Op>, then: Vec<Vec<Op>> },
    /// As `Held`, in a fixed form: a new public note P (a new value of the key sets of `comments_via_note` and
    /// `notes_via_parent`), then a change of a child of another note, then a move of that child into P. The
    /// answer for P holds the child as it is after the move; the frame of the change comes after it with an older
    /// copy of the child, and the move gets no frame.
    HeldMove { conn: usize, user: usize, kind: MoveKind, child: usize, seed: usize },
    /// A new root subscription.
    Mount { conn: usize, kind: RootKind },
    /// The end of a root subscription.
    Unmount { conn: usize, seed: usize },
    /// The client reads at most `frames` frames, and its socket is cut.
    Cut { conn: usize, frames: usize },
    /// A batch, then the client reads at most `frames` frames and its socket is cut.
    WriteThenCut { user: usize, ops: Vec<Op>, conn: usize, frames: usize },
    /// A client that is away connects again, with `resume` or as a new session. With `race`, a batch is written
    /// after its subscriptions and before it reads; with `cut_after`, its socket is cut again after that many
    /// frames.
    Reconnect { conn: usize, resume: bool, cut_after: Option<usize>, race: Option<(usize, Vec<Op>)> },
    /// Every socket is cut, the server starts again on the same data directory, and the clients that were
    /// connected connect again.
    Restart,
    /// A row is deleted and made again with the same id: in one commit, or in two (with `read_between`, every
    /// connection settles between them). Its `_version` goes on above the deleted one.
    Reinsert { kind: ReinsertKind, one_commit: bool, read_between: bool, user: usize, child: usize, seed: usize },
    /// 3 to 6 public notes in one commit, and comments of one note: more rows of one subscription than the row
    /// limit of the prefetch, and nodes with more rows than a small node limit.
    Many { user: usize, notes: usize, comments: usize, seed: usize },
    /// The client is slow to send. A note that `conn` holds files values V (its id, its author): it leaves and
    /// comes back, each its own commit, so the client removes V and adds it again from a prefetch; `conn` reads
    /// those frames with its frames to the server held back, so V stays live on the server. Then one commit: with
    /// `targeted`, rows under V leave it (a link change); else `then`. Then the held frames go out: the server
    /// handled that commit before the client's `keys`, so its live deletes reach a value that the client asked
    /// for again (spec 11.2, "A skipped delete").
    Lag { conn: usize, user: usize, kind: LagKind, child: usize, other: usize, targeted: bool, then: Vec<Op> },
}

/// How the note of a `Lag` leaves and comes back.
#[derive(Debug, Clone, Copy)]
enum LagKind {
    /// Its author goes to another author and back: the value of its author leaves (when no other row files it).
    NoteAuthor,
    /// It becomes private and public again (its owner is another user): every value that it files leaves.
    Hide,
}

/// Which steps a case has: all, or only those that re-insert a row and the steps that they need.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Focus {
    All,
    Reinsert,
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

/// A change of a link field: a value that a key set needs comes or goes.
fn link_op() -> impl Strategy<Value = Op> {
    prop_oneof![
        2 => (0..NOTE_IDS, 0..AUTHOR_IDS).prop_map(|(note, author)| Op::NoteSet { note, set: NoteSet::Author(author) }),
        2 => (0..NOTE_IDS, prop::option::weighted(0.9, 0..NOTE_IDS)).prop_map(|(note, parent)| Op::NoteSet { note, set: NoteSet::Parent(parent) }),
        1 => (0..NOTE_IDS, prop::option::of(0..LABEL_IDS)).prop_map(|(note, label)| Op::NoteSet { note, set: NoteSet::Label(label) }),
        2 => (0..COMMENT_IDS, prop::option::weighted(0.9, 0..NOTE_IDS)).prop_map(|(comment, note)| Op::CommentSet { comment, set: CommentSet::Note(note) }),
        1 => (0..COMMENT_IDS, prop::option::of(0..AUTHOR_IDS)).prop_map(|(comment, author)| Op::CommentSet { comment, set: CommentSet::Author(author) }),
        1 => (0..TASK_IDS, 0..NOTE_IDS).prop_map(|(task, note)| Op::TaskMove { task, note }),
    ]
}

/// A change of a row that keeps its links: its content, or who may read it.
fn touch_op() -> impl Strategy<Value = Op> {
    prop_oneof![
        3 => (0..NOTE_IDS, 0..TITLES.len()).prop_map(|(note, title)| Op::NoteSet { note, set: NoteSet::Title(title) }),
        1 => (0..NOTE_IDS, any::<bool>()).prop_map(|(note, private)| Op::NoteSet { note, set: NoteSet::Private(private) }),
        1 => (0..NOTE_IDS, 0..USERS.len()).prop_map(|(note, owner)| Op::NoteSet { note, set: NoteSet::Owner(owner) }),
        1 => (0..COMMENT_IDS, any::<bool>()).prop_map(|(comment, private)| Op::CommentSet { comment, set: CommentSet::Private(private) }),
        1 => (0..AUTHOR_IDS, 0..NAMES.len()).prop_map(|(author, name)| Op::AuthorSet { author, set: AuthorSet::Name(name) }),
        1 => (0..AUTHOR_IDS, any::<bool>()).prop_map(|(author, private)| Op::AuthorSet { author, set: AuthorSet::Private(private) }),
    ]
}

fn flip() -> impl Strategy<Value = Flip> {
    prop_oneof![Just(Flip::CommentMove), Just(Flip::CommentHide), Just(Flip::TaskMove), Just(Flip::NoteAuthor), Just(Flip::NoteParent)]
}

/// A write that ends a row's place under a value: a link change, a delete, or a change of who may read it.
fn leave_op() -> impl Strategy<Value = Op> {
    prop_oneof![
        3 => link_op(),
        1 => touch_op(),
        1 => (0..COMMENT_IDS).prop_map(|comment| Op::CommentDelete { comment }),
        1 => (0..NOTE_IDS).prop_map(|note| Op::NoteDelete { note }),
        1 => (0..AUTHOR_IDS).prop_map(|author| Op::AuthorDelete { author }),
    ]
}

fn reinsert_kind() -> impl Strategy<Value = ReinsertKind> {
    prop_oneof![Just(ReinsertKind::Note), Just(ReinsertKind::Comment), Just(ReinsertKind::Author)]
}

fn reinsert(user: std::ops::Range<usize>) -> impl Strategy<Value = Step> {
    (reinsert_kind(), any::<bool>(), any::<bool>(), user, any::<usize>(), any::<usize>()).prop_map(
        |(kind, one_commit, read_between, user, child, seed)| Step::Reinsert { kind, one_commit, read_between, user, child, seed },
    )
}

fn held_move(conn: std::ops::Range<usize>, user: std::ops::Range<usize>, kinds: Vec<MoveKind>) -> impl Strategy<Value = Step> {
    (conn, user, prop::sample::select(kinds), any::<usize>(), any::<usize>()).prop_map(|(conn, user, kind, child, seed)| Step::HeldMove {
        conn,
        user,
        kind,
        child,
        seed,
    })
}

/// The steps of `Focus::Reinsert`: re-inserts, with answers held or not, and what makes their rows held.
fn reinsert_step(connections: usize) -> impl Strategy<Value = Step> {
    let conn = 0..connections;
    let user = 0..USERS.len();
    prop_oneof![
        4 => reinsert(user.clone()),
        4 => held_move(conn.clone(), user.clone(), vec![MoveKind::CommentReinsert, MoveKind::NoteReinsert]),
        2 => (user.clone(), ops()).prop_map(|(user, ops)| Step::Write { user, ops }),
        1 => (conn, root_kind()).prop_map(|(conn, kind)| Step::Mount { conn, kind }),
    ]
}

fn step(connections: usize) -> impl Strategy<Value = Step> {
    let conn = 0..connections;
    let user = 0..USERS.len();
    prop_oneof![
        3 => reinsert(user.clone()),
        2 => (user.clone(), 3..=6usize, 0..=4usize, any::<usize>()).prop_map(|(user, notes, comments, seed)| Step::Many { user, notes, comments, seed }),
        4 => (
            conn.clone(),
            user.clone(),
            prop_oneof![Just(LagKind::NoteAuthor), Just(LagKind::Hide)],
            any::<usize>(),
            any::<usize>(),
            prop::bool::weighted(0.7),
            prop::collection::vec(leave_op(), 1..=3),
        )
            .prop_map(|(conn, user, kind, child, other, targeted, then)| Step::Lag { conn, user, kind, child, other, targeted, then }),
        8 => (user.clone(), ops()).prop_map(|(user, ops)| Step::Write { user, ops }),
        4 => prop::collection::vec((user.clone(), ops()), 2..=4).prop_map(|batches| Step::Burst { batches }),
        4 => (flip(), user.clone(), 0..COMMENT_IDS, 0..NOTE_IDS, 0..NOTE_IDS, any::<bool>())
            .prop_map(|(kind, user, child, first, second, read_between)| Step::Flip { kind, user, child, first, second, read_between }),
        2 => (user.clone(), prop::collection::vec(member_link_op(), 2..=4)).prop_map(|(user, ops)| Step::MemberLinks { user, ops }),
        4 => (conn.clone(), user.clone(), prop::collection::vec(link_op(), 1..=3), prop::collection::vec(prop::collection::vec(touch_op(), 1..=2), 1..=3))
            .prop_map(|(conn, user, links, then)| Step::Held { conn, user, links, then }),
        4 => held_move(conn.clone(), user.clone(), vec![MoveKind::Comment, MoveKind::Note, MoveKind::CommentReinsert, MoveKind::NoteReinsert]),
        2 => (conn.clone(), root_kind()).prop_map(|(conn, kind)| Step::Mount { conn, kind }),
        1 => (conn.clone(), any::<usize>()).prop_map(|(conn, seed)| Step::Unmount { conn, seed }),
        2 => (conn.clone(), 0..10usize).prop_map(|(conn, frames)| Step::Cut { conn, frames }),
        2 => (user.clone(), ops(), conn.clone(), 0..8usize)
            .prop_map(|(user, ops, conn, frames)| Step::WriteThenCut { user, ops, conn, frames }),
        4 => (conn, any::<bool>(), prop::option::weighted(0.3, 0..10usize), prop::option::weighted(0.3, (user, ops())))
            .prop_map(|(conn, resume, cut_after, race)| Step::Reconnect { conn, resume, cut_after, race }),
        1 => Just(Step::Restart),
    ]
}

#[derive(Debug, Clone)]
struct Case {
    /// The root subscriptions of each connection at its start; connection `i` is of `USERS[i]`.
    connections: Vec<Vec<RootKind>>,
    /// Writes after the first rows, each its own commit by alice.
    initial: Vec<Op>,
    steps: Vec<Step>,
}

fn case() -> impl Strategy<Value = Case> {
    case_of(Focus::All)
}

fn case_of(focus: Focus) -> impl Strategy<Value = Case> {
    (1..=3usize).prop_flat_map(move |count| {
        let steps = match focus {
            Focus::All => step(count).boxed(),
            Focus::Reinsert => reinsert_step(count).boxed(),
        };
        (
            prop::collection::vec(prop::collection::vec(root_kind(), 1..=2), count..=count),
            prop::collection::vec(op(), 2..=8),
            prop::collection::vec(steps, 4..=12),
        )
            .prop_map(|(connections, initial, steps)| Case { connections, initial, steps })
    })
}

/// True when a commit of `op` can change a row of a dependent collection (`labels`, `tasks`) or what its rule
/// reads (`members`): its change feed then reads under a feed permit.
fn touches_dependent(op: &Op) -> bool {
    matches!(
        op,
        Op::NoteDelete { .. }
            | Op::AuthorDelete { .. }
            | Op::TaskInsert { .. }
            | Op::TaskMove { .. }
            | Op::TaskProject { .. }
            | Op::TaskDelete { .. }
            | Op::LabelInsert { .. }
            | Op::LabelProject { .. }
            | Op::LabelDelete { .. }
            | Op::MemberInsert { .. }
            | Op::MemberDelete { .. }
    )
}

impl Step {
    /// True when a write of the step can touch a dependent collection (a `Flip` of a task always does).
    fn touches_dependent(&self) -> bool {
        match self {
            Step::Write { ops, .. } | Step::MemberLinks { ops, .. } | Step::WriteThenCut { ops, .. } => ops.iter().any(touches_dependent),
            Step::Burst { batches } => batches.iter().flat_map(|(_, ops)| ops).any(touches_dependent),
            Step::Reconnect { race, .. } => race.iter().flat_map(|(_, ops)| ops).any(touches_dependent),
            Step::Flip { kind, .. } => matches!(kind, Flip::TaskMove),
            Step::Held { links, then, .. } => links.iter().chain(then.iter().flatten()).any(touches_dependent),
            Step::Lag { targeted, then, .. } => !targeted && then.iter().any(touches_dependent),
            // A deleted note or author takes its tasks and labels with it (cascade, setNull).
            Step::Reinsert { kind, .. } => matches!(kind, ReinsertKind::Note | ReinsertKind::Author),
            Step::HeldMove { kind, .. } => matches!(kind, MoveKind::NoteReinsert),
            Step::Many { .. } | Step::Mount { .. } | Step::Unmount { .. } | Step::Cut { .. } | Step::Restart => false,
        }
    }
}

// ---- What the run counts ----

#[derive(Default)]
struct Counts {
    commits: AtomicUsize,
    frames: AtomicUsize,
    /// Frames (of any type) with an `expanded`.
    expanded_frames: AtomicUsize,
    /// `change` frames with an `expanded`.
    expanded_changes: AtomicUsize,
    /// `keyed` answers with `full: false` to a `keys` add with `since`.
    keyed_deltas: AtomicUsize,
    /// Full answers (`snapshot`, or `keyed` with `full: true`) to a `since` that the server refused.
    full_after_since: AtomicUsize,
    /// Answers of a key `sub` with `since`: a `delta`.
    key_sub_deltas: AtomicUsize,
    /// Values that were added, removed and added again before the answer to their first add.
    added_again_before_answer: AtomicUsize,
    /// `keyed` answers whose `n` is not the last add of one of their values (an old answer, dropped).
    old_answers: AtomicUsize,
    /// Rows of a key subscription that moved from one value of its set to another.
    moves_in_a_set: AtomicUsize,
    /// `delete` frames of a key subscription.
    key_deletes: AtomicUsize,
    /// Rows that came with a lower `_version` than the stored copy (the version rule keeps them out).
    older_copies: AtomicUsize,
    /// Live deletes skipped for a pending value and kept with it; and those that a delta answer applied.
    skipped_kept: AtomicUsize,
    skipped_applied: AtomicUsize,
    /// Commits that deleted a row and made it again with the same id.
    reinserts: AtomicUsize,
    /// `change` frames that the prefetch wants (an `insert`, or an `update` of a forward link of a path, of a
    /// subscription with paths) that came with no `expanded` while the run held every feed permit.
    changes_without_permit: AtomicUsize,
    /// In `Mode::Small`, `insert` frames of a subscription with paths that came with no `expanded` while a
    /// permit was free, and only the row limit can explain (see `Run::count_prefetch`).
    past_row_limit: AtomicUsize,
    /// In `Mode::Small`, such frames that only a byte budget can explain (see `Run::count_prefetch`).
    byte_budget: AtomicUsize,
    /// In `Mode::SmallNodes`, nodes left out of an `expanded` whole: not of a dependent collection, under a
    /// node that is there.
    left_out_nodes: AtomicUsize,
    resumed: AtomicUsize,
    not_resumed: AtomicUsize,
    restarts: AtomicUsize,
    /// Settle points at which the oracle compared a connection.
    checks: AtomicUsize,
    /// Key sets with values that the oracle compared, of a dependent collection.
    dependent_sets: AtomicUsize,
    /// Key sets with values that the oracle compared, with paths of their own (a nested path).
    nested_sets: AtomicUsize,
}

fn add(counter: &AtomicUsize) {
    counter.fetch_add(1, Ordering::Relaxed);
}

fn count(counter: &AtomicUsize) -> usize {
    counter.load(Ordering::Relaxed)
}

// ---- The reference client ----

/// A key set: the target collection (short name), the key field, and the rest of the paths under it.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct SetKey {
    collection: &'static str,
    field: &'static str,
    rest: Vec<String>,
}

/// What holds a row: a root subscription, or a key set (by index) and a value.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Holder {
    Root(String),
    Key(usize, String),
}

#[derive(Debug, Clone)]
struct Entry {
    row: Value,
    holders: BTreeSet<Holder>,
    /// For each key set that holds the row: the highest commit of a frame that filed it there.
    filed_at: BTreeMap<usize, u64>,
}

/// The frame that last asked for a value: the `sub` of a subscription id, or a `keys` frame of it by its `n`.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Asked {
    Sub(String),
    Keys(String, u64),
}

#[derive(Debug, Clone)]
struct ValueState {
    asked: Asked,
    /// True when its answer came.
    live: bool,
}

#[derive(Debug, Clone)]
struct KeySet {
    key: SetKey,
    /// The id of its subscription on the current socket; none when it is not open.
    id: Option<String>,
    /// How many times it was opened: each `sub` has a new id, so a frame of an older one is never taken for it.
    opened: usize,
    /// The values of the set.
    values: BTreeMap<String, ValueState>,
    /// True when its `sub` was answered on the current socket.
    answered: bool,
    /// The number that a reconnect sends as `since`: the seq of its answer, raised by each later `commit`.
    applied: Option<u64>,
    n: u64,
    /// Values removed before their answer came.
    removed_pending: BTreeSet<String>,
    /// The live deletes that were skipped for a pending value (spec 11.2, "A skipped delete"): for each value,
    /// the ids of its rows that a delta answer of the value deletes first.
    skipped: BTreeMap<String, BTreeSet<String>>,
}

#[derive(Debug, Clone)]
struct Root {
    filter: Value,
    paths: Vec<String>,
    answered: bool,
    applied: Option<u64>,
}

/// What a frame changes in the counts of the run.
#[derive(Debug, Default)]
struct Seen {
    keyed_deltas: usize,
    full_after_since: usize,
    key_sub_deltas: usize,
    added_again: usize,
    old_answers: usize,
    moves: usize,
    key_deletes: usize,
    older_copies: usize,
    skipped_kept: usize,
    skipped_applied: usize,
}

/// What a frame is for the prefetch, read before the reference client applies it.
struct FrameClass {
    /// A `change` of a subscription with paths.
    change: bool,
    /// A `change` that the prefetch wants: an `insert`, or an `update` of a forward link field of a first
    /// segment, of a subscription with paths.
    wanted: bool,
    /// The nodes that its `expanded` left out whole (see `Counts::left_out_nodes`).
    left_out: usize,
}

/// The reference client of one connection (see the module).
#[derive(Debug)]
struct Reference {
    defect: Defect,
    /// The number of the current socket.
    socket: u64,
    resumed: bool,
    ready_seq: u64,
    last_commit: u64,
    /// The highest commit that the server has surely handled for this socket: the last `commit` frame, or a
    /// `change` frame of a later commit.
    handled: u64,
    roots: BTreeMap<String, Root>,
    sets: Vec<KeySet>,
    store: BTreeMap<&'static str, BTreeMap<String, Entry>>,
    /// The frames to send.
    outbox: Vec<Value>,
    /// The frames without an answer: (sub id, `n` of a `keys`).
    unanswered: BTreeSet<(String, Option<u64>)>,
    /// For each `sub` or `keys` sent with `since`: the `since`, and what the server must answer.
    since_sent: BTreeMap<(String, Option<u64>), (u64, Since)>,
    /// The removed values whose rows the defect `KeepsRemovedRows` keeps.
    kept: BTreeSet<(usize, String)>,
    seen: Seen,
}

/// What the server must answer to a `since`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Since {
    /// A delta: a commit that it handled is at or above the `since`, and the socket is resumed or the `since`
    /// is at or above its `ready` number.
    Delta,
    /// A full answer: the collection is dependent, or the socket is a new session and the `since` is below its
    /// `ready` number. (A `since` above every commit that the server handled is refused too, but the client
    /// cannot tell it: a `since` from a `keyed` answer can be above the last commit that the connection
    /// handled, so such a `since` is `Either`.)
    Full,
    /// Either (no rule decides it from what the client knows).
    Either,
}

fn id_of(row: &Value) -> String {
    row["id"].as_str().expect("a row has a text id").to_string()
}

fn text(value: &Value) -> Option<String> {
    value.as_str().map(ToString::to_string)
}

/// The key set of segment `segment` of a holder of `collection` with `paths`.
fn segment_key(collection: &str, paths: &[String], segment: &str) -> SetKey {
    let &(name, target) =
        segments(collection).iter().find(|(name, _)| *name == segment).unwrap_or_else(|| panic!("a segment {segment} of {collection}"));
    let field = name.split_once("_via_").map_or("id", |(_, field)| field);
    let prefix = format!("{segment}.");
    let rest: BTreeSet<String> = paths.iter().filter_map(|path| path.strip_prefix(&prefix)).map(ToString::to_string).collect();
    SetKey { collection: target, field, rest: rest.into_iter().collect() }
}

fn first_segments(paths: &[String]) -> BTreeSet<&str> {
    paths.iter().map(|path| path.split('.').next().expect("a path has a segment")).collect()
}

/// The value that a row files for a segment: its link for a forward one, its id for a back one.
fn link_value(row: &Value, segment: &str) -> Option<String> {
    if segment.contains("_via_") { text(&row["id"]) } else { text(&row[segment]) }
}

/// True when a segment of `path` from `collection` ends in a dependent collection.
fn reaches_dependent(collection: &str, path: &str) -> bool {
    let mut at = collection;
    for segment in path.split('.') {
        let Some(&(_, target)) = segments(at).iter().find(|(name, _)| *name == segment) else { return false };
        if DEPENDENT.contains(&target) {
            return true;
        }
        at = target;
    }
    false
}

fn address(collection: &str) -> String {
    format!("notes/{collection}")
}

/// A row as the oracle compares it: `authors` has a field read rule, and the fingerprint of such a row leaves
/// `_version` out (part 1b), so a write that changes only a field that the user does not read sends no frame,
/// and the client keeps the older `_version` by design. Every field that the user reads is compared.
fn comparable(collection: &str, row: &Value) -> Value {
    let mut row = row.clone();
    if collection == "authors"
        && let Some(object) = row.as_object_mut()
    {
        object.remove("_version");
    }
    row
}

impl Reference {
    fn new(defect: Defect) -> Reference {
        Reference {
            defect,
            socket: 0,
            resumed: false,
            ready_seq: 0,
            last_commit: 0,
            handled: 0,
            roots: BTreeMap::new(),
            sets: Vec::new(),
            store: BTreeMap::new(),
            outbox: Vec::new(),
            unanswered: BTreeSet::new(),
            since_sent: BTreeMap::new(),
            kept: BTreeSet::new(),
            seen: Seen::default(),
        }
    }

    /// What the server must answer to a `since` of a subscription of `collection` (a dependent collection never
    /// takes a delta: spec 10.4 and 2a). `handled` is a lower bound of the commits that the server handled, and
    /// `last_commit` of this socket an upper bound when the client read every frame.
    fn since_rule(&self, collection: &str, since: u64) -> Since {
        let refused = DEPENDENT.contains(&collection) || (!self.resumed && since < self.ready_seq);
        if refused {
            Since::Full
        } else if since <= self.handled {
            Since::Delta
        } else {
            Since::Either
        }
    }

    fn scope(&self, holder: &Holder) -> (&'static str, &[String]) {
        match holder {
            Holder::Root(id) => ("notes", &self.roots[id].paths),
            Holder::Key(set, _) => (self.sets[*set].key.collection, &self.sets[*set].key.rest),
        }
    }

    fn set_index(&mut self, key: &SetKey) -> usize {
        if let Some(index) = self.sets.iter().position(|set| set.key == *key) {
            return index;
        }
        self.sets.push(KeySet {
            key: key.clone(),
            id: None,
            opened: 0,
            values: BTreeMap::new(),
            answered: false,
            applied: None,
            n: 0,
            removed_pending: BTreeSet::new(),
            skipped: BTreeMap::new(),
        });
        self.sets.len() - 1
    }

    fn set_of_id(&self, id: &str) -> Option<usize> {
        self.sets.iter().position(|set| set.id.as_deref() == Some(id))
    }

    /// The count of each value that the held rows file, for each key set.
    fn needed(&mut self) -> BTreeMap<usize, BTreeMap<String, usize>> {
        let mut filings = Vec::new();
        for entries in self.store.values() {
            for entry in entries.values() {
                for holder in &entry.holders {
                    let (collection, paths) = self.scope(holder);
                    for segment in first_segments(paths) {
                        if let Some(value) = link_value(&entry.row, segment) {
                            filings.push((segment_key(collection, paths, segment), value));
                        }
                    }
                }
            }
        }
        let mut needed: BTreeMap<usize, BTreeMap<String, usize>> = BTreeMap::new();
        for (key, value) in filings {
            let set = self.set_index(&key);
            *needed.entry(set).or_default().entry(value).or_default() += 1;
        }
        needed
    }

    /// Stores `row` by the version rule and returns the row that the store holds after it.
    fn upsert(&mut self, collection: &'static str, row: &Value) -> Value {
        let take_any = self.defect == Defect::NoVersionRule;
        let entries = self.store.entry(collection).or_default();
        match entries.get_mut(&id_of(row)) {
            Some(entry) => {
                let newer = row["_version"].as_u64() >= entry.row["_version"].as_u64();
                if !newer {
                    self.seen.older_copies += 1;
                }
                if take_any || newer {
                    entry.row = row.clone();
                }
                entry.row.clone()
            }
            None => {
                entries.insert(id_of(row), Entry { row: row.clone(), holders: BTreeSet::new(), filed_at: BTreeMap::new() });
                row.clone()
            }
        }
    }

    /// True when a key set of `collection` and `field` holds the row `id`.
    fn held_by_field(&self, collection: &str, field: &str, id: &str) -> bool {
        self.store.get(collection).and_then(|entries| entries.get(id)).is_some_and(|entry| {
            entry.holders.iter().any(|holder| {
                matches!(holder, Holder::Key(set, _) if self.sets[*set].key.collection == collection && self.sets[*set].key.field == field)
            })
        })
    }

    fn holders_mut(&mut self, collection: &'static str, id: &str) -> Option<&mut BTreeSet<Holder>> {
        self.store.get_mut(collection).and_then(|entries| entries.get_mut(id)).map(|entry| &mut entry.holders)
    }

    /// Removes the rows that nothing holds.
    fn prune(&mut self) {
        for entries in self.store.values_mut() {
            entries.retain(|_, entry| !entry.holders.is_empty());
        }
    }

    fn hold_root_row(&mut self, root: &str, row: &Value) {
        self.upsert("notes", row);
        if let Some(holders) = self.holders_mut("notes", &id_of(row)) {
            holders.insert(Holder::Root(root.to_string()));
        }
    }

    /// Holds a row of key set `set` under the value of the key field of the row that the store holds after the
    /// version rule, when `wanted` takes that value; its other holders of this set go (a move). `seq` is the
    /// commit of the frame: the row's filing in the set keeps the highest. A filing ends the skipped deletes of
    /// the row in the set.
    fn hold_key_row(&mut self, set: usize, seq: u64, row: &Value, wanted: &dyn Fn(&str) -> bool) {
        let SetKey { collection, field, .. } = self.sets[set].key.clone();
        let stored = self.upsert(collection, row);
        let value = text(&stored[field]);
        let no_move = self.defect == Defect::NoMove;
        let id = id_of(row);
        for rows in self.sets[set].skipped.values_mut() {
            rows.remove(&id);
        }
        let entry = self.store.get_mut(collection).and_then(|entries| entries.get_mut(&id)).expect("an upserted row");
        let holders = &mut entry.holders;
        let before: Vec<String> = holders
            .iter()
            .filter_map(|holder| match holder {
                Holder::Key(of, value) if *of == set => Some(value.clone()),
                _ => None,
            })
            .collect();
        // A row that the set did not hold starts a new filing; a held one keeps the highest commit, so that a late
        // frame of an older commit does not lower it.
        let filed = if before.is_empty() { seq } else { entry.filed_at.get(&set).copied().unwrap_or(seq).max(seq) };
        entry.filed_at.insert(set, filed);
        if no_move && !before.is_empty() {
            return;
        }
        holders.retain(|holder| !matches!(holder, Holder::Key(of, _) if *of == set));
        if let Some(value) = value
            && wanted(&value)
        {
            let moved = before.iter().any(|old| *old != value);
            holders.insert(Holder::Key(set, value));
            if moved {
                self.seen.moves += 1;
            }
        }
    }

    /// Removes the holders of set `set` from the row `id`, those of the values that `of_value` takes.
    fn drop_key_holders(&mut self, set: usize, id: &str, of_value: &dyn Fn(&str) -> bool) {
        let collection = self.sets[set].key.collection;
        if let Some(holders) = self.holders_mut(collection, id) {
            holders.retain(|holder| !matches!(holder, Holder::Key(of, value) if *of == set && of_value(value)));
        }
    }

    /// Removes the holders of set `set` for the values that `of_value` takes, from every row.
    fn drop_values(&mut self, set: usize, of_value: &dyn Fn(&str) -> bool) {
        let collection = self.sets[set].key.collection;
        if let Some(entries) = self.store.get_mut(collection) {
            for entry in entries.values_mut() {
                entry.holders.retain(|holder| !matches!(holder, Holder::Key(of, value) if *of == set && of_value(value)));
            }
        }
    }

    /// The nodes of an `expanded` of a frame of a holder of `collection` with `paths`, whose own rows are
    /// `rows`: the rows of each node with their key set, and the values that the frame prefetched.
    fn read_expanded(&mut self, collection: &'static str, paths: &[String], rows: &[Value], expanded: &Value) -> (NodeRows, Prefetched) {
        let mut node_rows = Vec::new();
        let mut prefetched = BTreeSet::new();
        let mut by_path: BTreeMap<String, (SetKey, Vec<Value>)> = BTreeMap::new();
        for node in expanded.as_array().expect("expanded is a list") {
            let path = node["path"].as_str().expect("a node has a path");
            let (parent_path, segment) = path.rsplit_once('.').map_or(("", path), |(parent, segment)| (parent, segment));
            let (parent_collection, parent_paths, parents) = if parent_path.is_empty() {
                (collection, paths.to_vec(), rows.to_vec())
            } else {
                let Some((key, rows)) = by_path.get(parent_path) else { panic!("a node {path} without its parent node: {expanded}") };
                (key.collection, key.rest.clone(), rows.clone())
            };
            let key = segment_key(parent_collection, &parent_paths, segment);
            let set = self.set_index(&key);
            let capped: BTreeSet<String> =
                node.get("capped").and_then(Value::as_array).map(|ids| ids.iter().filter_map(text).collect()).unwrap_or_default();
            for parent in &parents {
                if let Some(value) = link_value(parent, segment)
                    && !capped.contains(&value)
                {
                    prefetched.insert((set, value));
                }
            }
            let own: Vec<Value> = node["rows"].as_array().expect("a node has rows").clone();
            node_rows.extend(own.iter().map(|row| (set, row.clone())));
            by_path.insert(path.to_string(), (key, own));
        }
        (node_rows, prefetched)
    }

    /// Steps 2 to 5 of spec 11.4 after the frame's own rows: the rows of `expanded` under their key set and
    /// value when that value is needed, then the releases and the `keys` frames.
    fn after_frame(&mut self, seq: u64, node_rows: &[(usize, Value)], prefetched: &Prefetched) {
        // A node row can file values of a node under it: a fixed number of rounds reaches every level (depth 3).
        for _ in 0..4 {
            let needed = self.needed();
            for (set, row) in node_rows {
                let field = self.sets[*set].key.field;
                if let Some(counts) = needed.get(set)
                    && text(&row[field]).is_some_and(|value| counts.contains_key(&value))
                {
                    self.hold_key_row(*set, seq, row, &|value| counts.contains_key(value));
                }
            }
        }
        self.prune();
        self.sync(Some(seq), prefetched);
    }

    /// Removes the values that no filing needs and every holder of a value that no filing needs (a removed
    /// value, or a prefetched row that no filing claimed: spec 11.4, step 5), and so on down; then adds the values
    /// that are needed, and puts the `sub`, `keys` and `unsub` frames in the outbox.
    fn sync(&mut self, seq: Option<u64>, prefetched: &Prefetched) {
        let mut removed: BTreeMap<usize, Vec<String>> = BTreeMap::new();
        loop {
            let needed = self.needed();
            let is_needed = |set: usize, value: &str| needed.get(&set).is_some_and(|counts| counts.contains_key(value));
            let mut any = false;
            for set in 0..self.sets.len() {
                let gone: Vec<String> = self.sets[set].values.keys().filter(|value| !is_needed(set, value)).cloned().collect();
                for value in gone {
                    any = true;
                    let state = self.sets[set].values.remove(&value).expect("a value of the set");
                    self.sets[set].skipped.remove(&value);
                    if !state.live {
                        self.sets[set].removed_pending.insert(value.clone());
                    }
                    if self.defect == Defect::KeepsRemovedRows {
                        self.kept.insert((set, value.clone()));
                    }
                    removed.entry(set).or_default().push(value);
                }
            }
            let kept = &self.kept;
            for entries in self.store.values_mut() {
                for entry in entries.values_mut() {
                    let before = entry.holders.len();
                    entry.holders.retain(|holder| match holder {
                        Holder::Key(set, value) => is_needed(*set, value) || kept.contains(&(*set, value.clone())),
                        Holder::Root(_) => true,
                    });
                    any |= entry.holders.len() != before;
                }
            }
            self.prune();
            if !any {
                break;
            }
        }
        let needed = self.needed();
        for set in 0..self.sets.len() {
            let new: Vec<String> = needed
                .get(&set)
                .map(|counts| counts.keys().filter(|value| !self.sets[set].values.contains_key(*value)).cloned().collect())
                .unwrap_or_default();
            for value in &new {
                self.kept.remove(&(set, value.clone()));
            }
            let gone = removed.remove(&set).unwrap_or_default();
            self.send_changes(set, seq, &new, &gone, prefetched);
        }
    }

    /// The frames for the new and the removed values of set `set`.
    fn send_changes(&mut self, set: usize, seq: Option<u64>, new: &[String], gone: &[String], prefetched: &Prefetched) {
        for value in new {
            if self.sets[set].removed_pending.remove(value) {
                self.seen.added_again += 1;
            }
        }
        let (early, late): (Vec<String>, Vec<String>) =
            new.iter().cloned().partition(|value| seq.is_some() && prefetched.contains(&(set, value.clone())));
        let since = seq.filter(|_| !early.is_empty());
        if self.sets[set].id.is_none() {
            if new.is_empty() {
                return;
            }
            // The first values open the subscription: the prefetched ones with `since`, the others in a `keys`.
            let (first, rest) = if since.is_some() { (early, late) } else { (new.to_vec(), Vec::new()) };
            self.open(set, &first, since);
            self.send_keys(set, &[], &rest, None);
            return;
        }
        if self.sets[set].values.is_empty() && new.is_empty() {
            // Nothing is left: the subscription ends; a later value opens a new one.
            let id = self.sets[set].id.take().expect("an open set");
            // The answers that are due stay in `unanswered`: the server handles the frames of a socket in order,
            // so it answers each `sub` and `keys` that came before the `unsub` (and the answer is dropped). A
            // query that runs late would hold the commit frames of a later step.
            self.outbox.push(json!({"t": "unsub", "id": id}));
            self.sets[set].answered = false;
            self.sets[set].applied = None;
            return;
        }
        if since.is_some() {
            self.send_keys(set, gone, &early, since);
            self.send_keys(set, &[], &late, None);
        } else {
            self.send_keys(set, gone, new, None);
        }
    }

    /// Sends the `sub` of set `set` with `values` and an optional `since`, under a new id.
    fn open(&mut self, set: usize, values: &[String], since: Option<u64>) {
        let key = self.sets[set].key.clone();
        self.sets[set].opened += 1;
        let id = format!("k{set}o{}", self.sets[set].opened);
        let mut frame =
            json!({"t": "sub", "id": id, "collection": address(key.collection), "keys": {"field": key.field, "values": values}});
        if !key.rest.is_empty() {
            frame["expand"] = json!(key.rest);
        }
        if let Some(since) = since {
            frame["since"] = json!(since);
            self.since_sent.insert((id.clone(), None), (since, self.since_rule(key.collection, since)));
        }
        self.outbox.push(frame);
        self.unanswered.insert((id.clone(), None));
        let set = &mut self.sets[set];
        set.answered = false;
        set.applied = None;
        for value in values {
            set.values.insert(value.clone(), ValueState { asked: Asked::Sub(id.clone()), live: false });
        }
        set.id = Some(id);
    }

    /// Sends a `keys` frame of set `set` (open) with `remove` and `add`; nothing when both are empty.
    fn send_keys(&mut self, set: usize, remove: &[String], add: &[String], since: Option<u64>) {
        if remove.is_empty() && add.is_empty() {
            return;
        }
        let id = self.sets[set].id.clone().expect("an open set");
        self.sets[set].n += 1;
        let n = self.sets[set].n;
        let mut frame = json!({"t": "keys", "sub": id, "n": n});
        if !remove.is_empty() {
            frame["remove"] = json!(remove);
        }
        if !add.is_empty() {
            frame["add"] = json!(add);
            self.unanswered.insert((id.clone(), Some(n)));
            if let Some(since) = since {
                frame["since"] = json!(since);
                self.since_sent.insert((id.clone(), Some(n)), (since, self.since_rule(self.sets[set].key.collection, since)));
            }
        }
        for value in add {
            self.sets[set].values.insert(value.clone(), ValueState { asked: Asked::Keys(id.clone(), n), live: false });
        }
        self.outbox.push(frame);
    }

    /// Mounts a root subscription.
    fn mount(&mut self, id: &str, filter: Value, paths: Vec<String>) {
        self.outbox.push(json!({"t": "sub", "id": id, "collection": NOTES, "where": filter, "expand": paths}));
        self.unanswered.insert((id.to_string(), None));
        self.roots.insert(id.to_string(), Root { filter, paths, answered: false, applied: None });
    }

    /// Unmounts a root subscription: its rows and their filings end.
    fn unmount(&mut self, id: &str) {
        // Its due answers stay in `unanswered` (see `send_changes`).
        self.outbox.push(json!({"t": "unsub", "id": id}));
        self.roots.remove(id);
        let holder = Holder::Root(id.to_string());
        for entries in self.store.values_mut() {
            for entry in entries.values_mut() {
                entry.holders.remove(&holder);
            }
        }
        self.prune();
        self.sync(None, &BTreeSet::new());
    }

    /// A new socket: its `ready`, and the subscriptions sent again (see the module).
    fn reconnect(&mut self, ready: &Value) {
        self.socket += 1;
        self.resumed = ready["resumed"] == true;
        self.ready_seq = ready["seq"].as_u64().expect("a ready has a seq");
        self.last_commit = self.ready_seq;
        self.handled = self.ready_seq;
        self.unanswered.clear();
        self.since_sent.clear();
        self.outbox.clear();
        let roots: Vec<String> = self.roots.keys().cloned().collect();
        for id in roots {
            // A new session gets the `since` too: the server takes it when it is at or above the `ready` number,
            // and refuses it (a full answer) when it is below.
            let root = self.roots.get_mut(&id).expect("a root");
            let since = root.applied;
            root.answered = false;
            let mut frame = json!({"t": "sub", "id": id, "collection": NOTES, "where": root.filter, "expand": root.paths});
            if let Some(since) = since {
                frame["since"] = json!(since);
                self.since_sent.insert((id.clone(), None), (since, self.since_rule("notes", since)));
            }
            self.outbox.push(frame);
            self.unanswered.insert((id, None));
        }
        for set in 0..self.sets.len() {
            let applied = self.sets[set].applied;
            self.sets[set].id = None;
            self.sets[set].removed_pending.clear();
            // Every pending value is asked again with no `since`: its full answer decides its rows.
            self.sets[set].skipped.clear();
            if self.sets[set].values.is_empty() {
                continue;
            }
            let live: Vec<String> = self.sets[set].values.iter().filter(|(_, state)| state.live).map(|(value, _)| value.clone()).collect();
            let all: Vec<String> = self.sets[set].values.keys().cloned().collect();
            match applied {
                Some(since) if !live.is_empty() => {
                    let rest: Vec<String> = all.into_iter().filter(|value| !live.contains(value)).collect();
                    self.open(set, &live, Some(since));
                    self.send_keys(set, &[], &rest, None);
                }
                _ => self.open(set, &all, None),
            }
        }
    }

    /// The collection and the paths of the subscription `sub`, when it is open.
    fn sub_scope(&self, sub: &str) -> Option<(&'static str, Vec<String>)> {
        match self.roots.get(sub) {
            Some(root) => Some(("notes", root.paths.clone())),
            None => self.set_of_id(sub).map(|set| (self.sets[set].key.collection, self.sets[set].key.rest.clone())),
        }
    }

    /// What `frame` is for the prefetch (see [`FrameClass`]), from the rows that the client holds before it.
    fn classify(&self, frame: &Value) -> FrameClass {
        let mut class = FrameClass { change: false, wanted: false, left_out: 0 };
        let Some((collection, paths)) = frame["sub"].as_str().and_then(|sub| self.sub_scope(sub)) else { return class };
        if paths.is_empty() {
            return class;
        }
        let event = frame["event"].as_str();
        if frame["t"] == "change" {
            class.change = true;
            class.wanted = match event {
                Some("insert") => true,
                Some("update") => {
                    let row = &frame["row"];
                    let stored = self.store.get(collection).and_then(|entries| entries.get(&id_of(row)));
                    stored.is_some_and(|entry| {
                        first_segments(&paths)
                            .iter()
                            .filter(|segment| !segment.contains("_via_"))
                            .any(|segment| entry.row[*segment] != row[*segment])
                    })
                }
                _ => false,
            };
        }
        // An `update` carries only the nodes under its changed links: the left-out nodes are counted on the other
        // frames.
        let Some(expanded) = frame.get("expanded").and_then(Value::as_array) else { return class };
        if event == Some("update") {
            return class;
        }
        let present: BTreeSet<&str> = expanded.iter().filter_map(|node| node["path"].as_str()).collect();
        let mut expected = BTreeSet::new();
        for path in &paths {
            let parts: Vec<&str> = path.split('.').collect();
            for end in 1..=parts.len() {
                expected.insert(parts[..end].join("."));
            }
        }
        for path in &expected {
            let parent_there = path.rsplit_once('.').is_none_or(|(parent, _)| present.contains(parent));
            if parent_there && !present.contains(path.as_str()) && !reaches_dependent(collection, path) {
                class.left_out += 1;
            }
        }
        class
    }

    /// Applies one frame of the server and returns true when it was a `pong`.
    fn apply(&mut self, frame: &Value) -> bool {
        let kind = frame["t"].as_str().unwrap_or_default();
        match kind {
            "pong" => return true,
            "commit" => {
                let seq = frame["seq"].as_u64().expect("a commit has a seq");
                assert!(seq > self.last_commit, "a commit of seq {seq} after the commit of seq {}: {frame}", self.last_commit);
                self.last_commit = seq;
                self.handled = self.handled.max(seq);
                for root in self.roots.values_mut().filter(|root| root.answered) {
                    root.applied = Some(root.applied.map_or(seq, |applied| applied.max(seq)));
                }
                for set in self.sets.iter_mut().filter(|set| set.answered) {
                    set.applied = Some(set.applied.map_or(seq, |applied| applied.max(seq)));
                }
                return false;
            }
            "error" => panic!("an error that the property never makes: {frame}"),
            "snapshot" | "delta" | "keyed" | "change" => {}
            _ => panic!("an unexpected frame: {frame}"),
        }
        let sub = frame["sub"].as_str().expect("a frame of a subscription has a sub").to_string();
        let seq = frame["seq"].as_u64().expect("a frame of a subscription has a seq");
        if kind == "change" {
            self.handled = self.handled.max(seq);
        }
        let n = frame["n"].as_u64();
        if kind != "change" {
            self.unanswered.remove(&(sub.clone(), n));
            self.check_since(&sub, n, frame);
        }
        if self.roots.contains_key(&sub) {
            self.apply_root(&sub, frame);
        } else if let Some(set) = self.set_of_id(&sub) {
            self.apply_key(set, &sub, frame);
        }
        // A frame of a subscription that ended (an unmount, or a key set that became empty) is dropped.
        false
    }

    /// The server rule of a `since` (see the module): a delta when it is due.
    fn check_since(&mut self, sub: &str, n: Option<u64>, frame: &Value) {
        let Some((since, rule)) = self.since_sent.remove(&(sub.to_string(), n)) else { return };
        let delta = frame["t"] == "delta" || (frame["t"] == "keyed" && frame["full"] == false);
        assert!(rule != Since::Delta || delta, "a since of {since} that the server must take got a full answer: {frame}");
        assert!(rule != Since::Full || !delta, "a since of {since} that the server must refuse got a delta: {frame}");
        if !delta {
            self.seen.full_after_since += 1;
        } else if frame["t"] == "keyed" {
            self.seen.keyed_deltas += 1;
        } else if n.is_none() && !self.roots.contains_key(sub) {
            self.seen.key_sub_deltas += 1;
        }
    }

    fn apply_root(&mut self, id: &str, frame: &Value) {
        let seq = frame["seq"].as_u64().expect("a frame of a subscription has a seq");
        let rows: Vec<Value> = match frame["t"].as_str() {
            Some("snapshot" | "delta") => {
                let rows = frame["rows"].as_array().expect("an answer has rows").clone();
                if frame["t"] == "snapshot" {
                    let holder = Holder::Root(id.to_string());
                    if let Some(entries) = self.store.get_mut("notes") {
                        for entry in entries.values_mut() {
                            entry.holders.remove(&holder);
                        }
                    }
                } else {
                    for deleted in frame["deletes"].as_array().expect("a delta has deletes") {
                        let deleted = deleted.as_str().expect("a delete is an id");
                        if let Some(holders) = self.holders_mut("notes", deleted) {
                            holders.remove(&Holder::Root(id.to_string()));
                        }
                    }
                }
                for row in &rows {
                    self.hold_root_row(id, row);
                }
                let root = self.roots.get_mut(id).expect("a root");
                root.answered = true;
                root.applied = Some(seq);
                rows
            }
            Some("change") => match frame["event"].as_str() {
                Some("insert" | "update") => {
                    self.hold_root_row(id, &frame["row"]);
                    vec![frame["row"].clone()]
                }
                Some("delete") => {
                    let deleted = frame["id"].as_str().expect("a delete has an id");
                    if let Some(holders) = self.holders_mut("notes", deleted) {
                        holders.remove(&Holder::Root(id.to_string()));
                    }
                    Vec::new()
                }
                _ => panic!("an unknown event: {frame}"),
            },
            _ => panic!("a frame that a root does not get: {frame}"),
        };
        let paths = self.roots[id].paths.clone();
        let (node_rows, prefetched) = match frame.get("expanded") {
            Some(expanded) => self.read_expanded("notes", &paths, &rows, expanded),
            None => (Vec::new(), BTreeSet::new()),
        };
        self.after_frame(seq, &node_rows, &prefetched);
    }

    /// A live `delete` of key set `set` at commit `seq` (spec 11.2, "A live delete" and "A skipped delete"): it
    /// removes the row from a holder under a live value. Under a pending value the row stays; the delete is kept
    /// with that value when every frame that filed the row there is of an earlier commit (a frame of this commit
    /// or a later one shows the row after the delete, so the delete is then nothing).
    fn live_delete(&mut self, set: usize, seq: u64, deleted: &str) {
        let collection = self.sets[set].key.collection;
        let Some(entry) = self.store.get(collection).and_then(|entries| entries.get(deleted)) else { return };
        let held: Vec<String> = entry
            .holders
            .iter()
            .filter_map(|holder| match holder {
                Holder::Key(of, value) if *of == set => Some(value.clone()),
                _ => None,
            })
            .collect();
        let earlier = entry.filed_at.get(&set).is_some_and(|filed| *filed < seq);
        for value in held {
            let live = self.sets[set].values.get(&value).is_some_and(|state| state.live);
            if live {
                self.drop_key_holders(set, deleted, &|of| of == value);
            } else if earlier {
                self.seen.skipped_kept += 1;
                self.sets[set].skipped.entry(value).or_default().insert(deleted.to_string());
            }
        }
    }

    fn apply_key(&mut self, set: usize, id: &str, frame: &Value) {
        let seq = frame["seq"].as_u64().expect("a frame of a subscription has a seq");
        let field = self.sets[set].key.field;
        let rows: Vec<Value> = match frame["t"].as_str() {
            Some(kind @ ("snapshot" | "delta" | "keyed")) => {
                // The values that this answer answers: those whose last add was this frame's `sub` or `keys`.
                let asked = match frame["n"].as_u64() {
                    Some(n) => Asked::Keys(id.to_string(), n),
                    None => Asked::Sub(id.to_string()),
                };
                let candidates: Vec<String> = if kind == "keyed" {
                    frame["values"].as_array().expect("a keyed has values").iter().filter_map(text).collect()
                } else {
                    self.sets[set].values.keys().cloned().collect()
                };
                let mut answered = BTreeSet::new();
                for value in candidates {
                    match self.sets[set].values.get_mut(&value) {
                        Some(state) if state.asked == asked => {
                            state.live = true;
                            answered.insert(value);
                        }
                        _ if kind == "keyed" => self.seen.old_answers += 1,
                        _ => {}
                    }
                }
                let full = kind == "snapshot" || (kind == "keyed" && frame["full"] == true);
                // The skipped deletes of the answered values: a full answer drops them, a delta applies them
                // first (spec 11.2, "A skipped delete").
                for value in &answered {
                    let Some(rows) = self.sets[set].skipped.remove(value) else { continue };
                    if !full {
                        for row in rows {
                            self.seen.skipped_applied += 1;
                            self.drop_key_holders(set, &row, &|of| of == value);
                        }
                    }
                }
                if full {
                    self.drop_values(set, &|value| answered.contains(value));
                }
                let rows = frame["rows"].as_array().expect("an answer has rows").clone();
                for row in &rows {
                    if text(&row[field]).is_some_and(|value| answered.contains(&value)) {
                        let values: BTreeSet<String> = self.sets[set].values.keys().cloned().collect();
                        self.hold_key_row(set, seq, row, &|value| values.contains(value));
                    } else {
                        // A row under a value that this answer does not answer (one removed after the `sub` was
                        // sent) has left the values that it answers.
                        self.drop_key_holders(set, &id_of(row), &|value| answered.contains(value));
                    }
                }
                if !full {
                    let every = kind == "keyed" && self.defect == Defect::DeletesOfEveryValue;
                    for deleted in frame["deletes"].as_array().expect("a delta has deletes") {
                        let deleted = deleted.as_str().expect("a delete is an id");
                        self.drop_key_holders(set, deleted, &|value| every || answered.contains(value));
                    }
                }
                if kind != "keyed" {
                    let state = &mut self.sets[set];
                    state.answered = true;
                    state.applied = Some(seq);
                }
                rows
            }
            Some("change") => match frame["event"].as_str() {
                Some("insert" | "update") => {
                    let values: BTreeSet<String> = self.sets[set].values.keys().cloned().collect();
                    self.hold_key_row(set, seq, &frame["row"], &|value| values.contains(value));
                    vec![frame["row"].clone()]
                }
                Some("delete") => {
                    self.seen.key_deletes += 1;
                    self.live_delete(set, seq, frame["id"].as_str().expect("a delete has an id"));
                    Vec::new()
                }
                _ => panic!("an unknown event: {frame}"),
            },
            _ => panic!("an unexpected frame of a key subscription: {frame}"),
        };
        let SetKey { collection, rest, .. } = self.sets[set].key.clone();
        let (node_rows, prefetched) = match frame.get("expanded") {
            Some(expanded) => self.read_expanded(collection, &rest, &rows, expanded),
            None => (Vec::new(), BTreeSet::new()),
        };
        self.after_frame(seq, &node_rows, &prefetched);
    }
}

// ---- The run ----

/// One connection: its user, its socket and its reference client.
struct Conn {
    user: User,
    client: Option<Client>,
    session: Option<String>,
    reference: Reference,
}

struct Run<'a> {
    server: Option<TestServer>,
    conns: Vec<Conn>,
    counts: &'a Counts,
    mode: Mode,
    /// The feed permits that the run holds in `Mode::NoFeedPermit`.
    hold: Option<OwnedSemaphorePermit>,
    fresh: Fresh,
    next_root: usize,
    /// The `change` frames, of subscriptions with paths, read so far of each (connection, subscription, commit).
    changes: BTreeMap<(usize, String, u64), usize>,
    /// The subscriptions of the `insert` frames with no `expanded` of each (connection, commit) that are not yet
    /// proven to be past the row limit.
    unproven: BTreeMap<(usize, u64), Vec<String>>,
}

/// The truth of a connection: the rows of each collection and the values of each key set.
#[derive(Default)]
struct Truth {
    rows: BTreeMap<&'static str, BTreeMap<String, Value>>,
    values: BTreeMap<SetKey, BTreeSet<String>>,
}

impl Run<'_> {
    fn server(&self) -> &TestServer {
        self.server.as_ref().expect("a run has a server")
    }

    fn latest(&self) -> u64 {
        self.server().database.seq().unwrap()
    }

    fn fitted(&mut self, ops: &[Op]) -> Vec<Op> {
        let mut now = stored(self.server());
        ops.iter()
            .map(|op| {
                let fitted = fit(op, &now, &mut self.fresh);
                now.after(&fitted);
                fitted
            })
            .collect()
    }

    /// Writes `ops` as one commit of `user`. Returns true when the commit was made (a batch can fail: an id
    /// that a cascade took, for example).
    fn write(&mut self, user: usize, ops: &[Op]) -> bool {
        let writer = ferrobase_data::test_user(user_id(user), "member");
        let made = self.server().write_as(&writer, Value::Array(ops.iter().map(op_json).collect())).is_ok();
        if made {
            add(&self.counts.commits);
            if reinserted(ops) {
                add(&self.counts.reinserts);
            }
        }
        made
    }

    fn write_fitted(&mut self, user: usize, ops: &[Op]) -> bool {
        let ops = self.fitted(ops);
        self.write(user, &ops)
    }

    async fn send_outbox(&mut self, index: usize) {
        let frames = std::mem::take(&mut self.conns[index].reference.outbox);
        let client = self.conns[index].client.as_mut().expect("a connected client");
        for frame in frames {
            client.send(frame).await;
        }
    }

    /// Counts what the prefetch did with `frame` (see `Counts`), before the reference client applies it.
    ///
    /// The proofs, from `prefetch_reads` and `prefetch` in `src/server.rs`. The `change` frames of one commit on
    /// a connection go out together, those of each subscription in one run, before the commit's `commit` frame.
    /// Of each subscription, the first `prefetch_rows` wanted frames are taken (an `insert` is always wanted);
    /// the reads of the taken frames run in the order of their first frame, and once the byte budget of the
    /// reads is spent no later read runs; then the frames get `expanded` in their order, and the first one that
    /// does not fit the second budget and every later one get none. So, for an `insert` F with no `expanded`
    /// while a permit was free:
    /// - F is the first `change` of its subscription in the commit: F was taken, so a byte budget was spent
    ///   (or its read failed, which the server logs as a warning).
    /// - A frame of a LATER subscription of the same commit has `expanded`: its read ran, so the read of F (if
    ///   taken) ran too, being earlier in the sort; and the frame budget was not spent before F. So F was not
    ///   taken: it is past the row limit.
    fn count_prefetch(&mut self, index: usize, frame: &Value) {
        if frame["t"] == "commit" {
            // The frames of this commit are over: what was not proven stays unproven.
            self.changes.retain(|(conn, ..), _| *conn != index);
            self.unproven.retain(|(conn, _), _| *conn != index);
            return;
        }
        let class = self.conns[index].reference.classify(frame);
        if self.mode == Mode::SmallNodes {
            self.counts.left_out_nodes.fetch_add(class.left_out, Ordering::Relaxed);
        } else if self.mode != Mode::Small {
            assert!(class.left_out == 0, "a node left out of expanded with the default node and byte bounds: {frame}");
        }
        if !class.change {
            return;
        }
        let sub = frame["sub"].as_str().expect("a change has a sub").to_string();
        let seq = frame["seq"].as_u64().expect("a change has a seq");
        let before = self.changes.entry((index, sub.clone(), seq)).or_default();
        let first = *before == 0;
        *before += 1;
        let has = frame.get("expanded").is_some();
        if has && let Some(unproven) = self.unproven.get_mut(&(index, seq)) {
            let proven = unproven.iter().filter(|other| **other != sub).count();
            unproven.retain(|other| *other == sub);
            self.counts.past_row_limit.fetch_add(proven, Ordering::Relaxed);
        }
        if !class.wanted || has || self.mode == Mode::Off {
            return;
        }
        if self.hold.is_some() {
            add(&self.counts.changes_without_permit);
        } else if self.mode == Mode::Small && frame["event"] == "insert" {
            if first {
                add(&self.counts.byte_budget);
            } else {
                self.unproven.entry((index, seq)).or_default().push(sub);
            }
        }
    }

    /// Checks a frame against the mode, applies it to the reference client and sends what it asks for.
    /// Returns true for a `pong`.
    async fn apply(&mut self, index: usize, frame: Value) -> bool {
        let pong = self.apply_quietly(index, frame);
        self.send_outbox(index).await;
        pong
    }

    /// As `apply`, but the frames that the reference client asks for stay in its outbox.
    fn apply_quietly(&mut self, index: usize, frame: Value) -> bool {
        add(&self.counts.frames);
        self.count_prefetch(index, &frame);
        if frame.get("expanded").is_some() {
            assert!(self.mode != Mode::Off, "a frame with expanded while the prefetch is off: {frame}");
            add(&self.counts.expanded_frames);
            if frame["t"] == "change" {
                assert!(self.hold.is_none(), "a change with expanded while no feed permit is free: {frame}");
                add(&self.counts.expanded_changes);
            }
        }
        let reference = &mut self.conns[index].reference;
        let pong = reference.apply(&frame);
        let seen = std::mem::take(&mut reference.seen);
        for (counter, number) in [
            (&self.counts.keyed_deltas, seen.keyed_deltas),
            (&self.counts.full_after_since, seen.full_after_since),
            (&self.counts.key_sub_deltas, seen.key_sub_deltas),
            (&self.counts.added_again_before_answer, seen.added_again),
            (&self.counts.old_answers, seen.old_answers),
            (&self.counts.moves_in_a_set, seen.moves),
            (&self.counts.key_deletes, seen.key_deletes),
            (&self.counts.older_copies, seen.older_copies),
            (&self.counts.skipped_kept, seen.skipped_kept),
            (&self.counts.skipped_applied, seen.skipped_applied),
        ] {
            counter.fetch_add(number, Ordering::Relaxed);
        }
        pong
    }

    /// Reads and applies the frames of `conn` up to the `commit` frame of the last commit, keeping the frames that
    /// they ask for in the outbox.
    async fn read_quietly(&mut self, index: usize) {
        while self.conns[index].reference.last_commit < self.latest() {
            let frame = self.conns[index].client.as_mut().expect("a connected client").next().await;
            assert!(!self.apply_quietly(index, frame), "a pong that no ping asked for");
        }
    }

    async fn read_frame(&mut self, index: usize) -> bool {
        let frame = self.conns[index].client.as_mut().expect("a connected client").next().await;
        self.apply(index, frame).await
    }

    /// True when `conn` has every answer and the `commit` frame of the last commit.
    fn settled(&self, index: usize) -> bool {
        let reference = &self.conns[index].reference;
        reference.unanswered.is_empty() && self.latest() <= reference.last_commit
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

    /// Reads until `conn` has every answer and the last commit, then until the `pong` of a `ping`.
    async fn settle(&mut self, index: usize) {
        loop {
            while !self.settled(index) {
                assert!(!self.read_frame(index).await, "a pong that no ping asked for");
            }
            self.conns[index].client.as_mut().expect("a connected client").send(json!({"t": "ping"})).await;
            while !self.read_frame(index).await {}
            if self.settled(index) {
                return;
            }
        }
    }

    /// Settles every connected client and compares each with the truth.
    async fn settle_and_check(&mut self) {
        for index in 0..self.conns.len() {
            if self.conns[index].client.is_some() {
                self.settle(index).await;
                self.check(index);
            }
        }
    }

    /// Walks the truth from the rows of a holder of `collection` with `paths` (see the module).
    fn walk_truth(&self, user: &User, collection: &'static str, paths: &[String], rows: &[Value], truth: &mut Truth) {
        for segment in first_segments(paths) {
            let key = segment_key(collection, paths, segment);
            let values: BTreeSet<String> = rows.iter().filter_map(|row| link_value(row, segment)).collect();
            if values.is_empty() {
                continue;
            }
            let children = self.query_keys(user, &key, &values);
            truth.values.entry(key.clone()).or_default().extend(values);
            let entries = truth.rows.entry(key.collection).or_default();
            for row in &children {
                entries.insert(id_of(row), comparable(key.collection, row));
            }
            self.walk_truth(user, key.collection, &key.rest, &children, truth);
        }
    }

    /// A fresh `Database::query_keys` of `key` for `values`.
    fn query_keys(&self, user: &User, key: &SetKey, values: &BTreeSet<String>) -> Vec<Value> {
        let database = &self.server().database;
        let collection = CollectionName::parse(&address(key.collection)).unwrap();
        let field = database.schema().key_field(&collection, key.field).unwrap();
        let values: Vec<RowId> = values.iter().map(|value| RowId::from(value.as_str())).collect();
        let snapshot = database.query_keys(user, &field, &values).unwrap();
        snapshot.rows.iter().map(|row| serde_json::to_value(row).unwrap()).collect()
    }

    /// The oracle for a settled connection (see the module).
    fn check(&self, index: usize) {
        add(&self.counts.checks);
        let conn = &self.conns[index];
        let user = &conn.user;
        let reference = &conn.reference;
        let who = user.id.as_str();
        let mut truth = Truth::default();
        for (id, root) in &reference.roots {
            let fresh = self.server().rows_of(user, NOTES, &root.filter).unwrap();
            let held: BTreeMap<String, Value> = reference
                .store
                .get("notes")
                .map(|entries| {
                    entries
                        .iter()
                        .filter(|(_, entry)| entry.holders.contains(&Holder::Root(id.clone())))
                        .map(|(row, entry)| (row.clone(), entry.row.clone()))
                        .collect()
                })
                .unwrap_or_default();
            assert!(held == fresh, "{ROOT} {who} root {id} {:?}: {DIFFERS}:\nheld  {held:?}\nfresh {fresh:?}", root.filter);
            let rows: Vec<Value> = fresh.values().cloned().collect();
            truth.rows.entry("notes").or_default().extend(fresh);
            self.walk_truth(user, "notes", &root.paths, &rows, &mut truth);
        }
        for (key, values) in &truth.values {
            let has = reference.sets.iter().any(|state| state.key == *key);
            assert!(
                values.is_empty() || has,
                "{VALUES} {who} key set {key:?}: {DIFFERS}: the truth needs {values:?}, the client has no key set"
            );
        }
        for (set, state) in reference.sets.iter().enumerate() {
            let values: BTreeSet<String> = state.values.keys().cloned().collect();
            let due = truth.values.get(&state.key).cloned().unwrap_or_default();
            assert!(values == due, "{VALUES} {who} key set {:?}: {DIFFERS}:\nheld  {values:?}\ntruth {due:?}", state.key);
            let pending: Vec<&String> = state.values.iter().filter(|(_, value)| !value.live).map(|(value, _)| value).collect();
            assert!(pending.is_empty(), "{who} key set {:?}: values with no answer at a settle point: {pending:?}", state.key);
            if values.is_empty() {
                continue;
            }
            if DEPENDENT.contains(&state.key.collection) {
                add(&self.counts.dependent_sets);
            }
            if !state.key.rest.is_empty() {
                add(&self.counts.nested_sets);
            }
            let fresh: BTreeMap<String, Value> =
                self.query_keys(user, &state.key, &values).iter().map(|row| (id_of(row), comparable(state.key.collection, row))).collect();
            let held: BTreeMap<String, Value> = reference
                .store
                .get(state.key.collection)
                .map(|entries| {
                    entries
                        .iter()
                        .filter(|(_, entry)| entry.holders.iter().any(|holder| matches!(holder, Holder::Key(of, _) if *of == set)))
                        .map(|(row, entry)| (row.clone(), comparable(state.key.collection, &entry.row)))
                        .collect()
                })
                .unwrap_or_default();
            assert!(held == fresh, "{KEY_ROWS} {who} key set {:?}: {DIFFERS}:\nheld  {held:?}\nfresh {fresh:?}", state.key);
        }
        let collections: BTreeSet<&str> = reference.store.keys().chain(truth.rows.keys()).copied().collect();
        for collection in collections {
            let held: BTreeMap<String, Value> = reference
                .store
                .get(collection)
                .map(|entries| entries.iter().map(|(id, entry)| (id.clone(), comparable(collection, &entry.row))).collect())
                .unwrap_or_default();
            let due = truth.rows.get(collection).cloned().unwrap_or_default();
            assert!(held == due, "{STORE} {who} the store of {collection}: {DIFFERS}:\nheld  {held:?}\ntruth {due:?}");
        }
    }

    fn cut(&mut self, index: usize) {
        self.conns[index].client = None;
    }

    /// Opens the socket of `conn` (with `resume` when it has a session and `resume` is true) and sends its
    /// subscriptions again.
    async fn connect(&mut self, index: usize, resume: bool) {
        let port = self.server().port;
        let conn = &mut self.conns[index];
        assert!(conn.client.is_none(), "connect a client that is away");
        let session = conn.session.clone().filter(|_| resume);
        let (client, ready) = Client::connect_resuming(port, conn.user.id.as_str(), session.as_deref()).await;
        if conn.session.is_some() {
            add(if ready["resumed"] == true { &self.counts.resumed } else { &self.counts.not_resumed });
        }
        conn.session = Some(ready["session"].as_str().expect("a ready has a session").to_string());
        conn.client = Some(client);
        conn.reference.reconnect(&ready);
        self.send_outbox(index).await;
    }

    async fn hold_permits(&mut self) {
        if self.mode == Mode::NoFeedPermit {
            self.hold = Some(self.server().hub.hold_feed_permits().await);
        }
    }

    async fn restart(&mut self) {
        let connected: Vec<usize> = (0..self.conns.len()).filter(|index| self.conns[*index].client.is_some()).collect();
        for index in 0..self.conns.len() {
            self.cut(index);
        }
        self.hold = None;
        let server = self.server.take().expect("a run has a server");
        self.server = Some(server.restart(TEST_SCHEMA_VERSION, None).await);
        add(&self.counts.restarts);
        self.hold_permits().await;
        for index in connected {
            self.connect(index, true).await;
        }
    }

    /// The commits of a `Flip` step, with the ids that exist now; empty when the ids it needs do not exist.
    fn flip_batches(&self, kind: Flip, child: usize, first: usize, second: usize) -> Vec<Vec<Op>> {
        let now: Stored = stored(self.server());
        let notes = (pick(&now.notes, first), pick(&now.notes, second));
        fn four(make: &dyn Fn(usize) -> Op, p: usize, q: usize) -> Vec<Vec<Op>> {
            [p, q, p, q].into_iter().map(|one| vec![make(one)]).collect()
        }
        match kind {
            Flip::CommentMove => match (pick(&now.comments, child), notes) {
                (Some(comment), (Some(p), Some(q))) => four(&|note| Op::CommentSet { comment, set: CommentSet::Note(Some(note)) }, p, q),
                _ => Vec::new(),
            },
            Flip::CommentHide => pick(&now.comments, child).map_or_else(Vec::new, |comment| {
                [true, false].into_iter().map(|private| vec![Op::CommentSet { comment, set: CommentSet::Private(private) }]).collect()
            }),
            Flip::TaskMove => match (pick(&now.tasks, child), notes) {
                (Some(task), (Some(p), Some(q))) => four(&|note| Op::TaskMove { task, note }, p, q),
                _ => Vec::new(),
            },
            Flip::NoteAuthor => match (pick(&now.notes, child), pick(&now.authors, first), pick(&now.authors, second)) {
                (Some(note), Some(a), Some(b)) => four(&|author| Op::NoteSet { note, set: NoteSet::Author(author) }, a, b),
                _ => Vec::new(),
            },
            Flip::NoteParent => match (pick(&now.notes, child), notes) {
                (Some(note), (Some(p), Some(q))) => four(&|parent| Op::NoteSet { note, set: NoteSet::Parent(Some(parent)) }, p, q),
                _ => Vec::new(),
            },
        }
    }

    /// Holds every permit of the queries of `sub` and `keys`, writes `first` (fitted already) and reads its
    /// frames on `conn`, so that the `keys` frames that they cause wait in the server's query slot (the `pong` of
    /// a `ping` shows that the server took them), and reads its frames on the other connections quietly; then
    /// writes each batch of `then` (fitted at its turn when `fit` is true) and gives the permits back once the
    /// connections have taken those commits from their channels. Each read of the server so runs between the
    /// same two commits on every machine.
    async fn held(&mut self, conn: usize, user: usize, first: &[Op], then: &[Vec<Op>], fit: bool) {
        if self.conns[conn].client.is_none() {
            return;
        }
        let permits = self.server().hub.hold_sub_permits().await;
        if self.write(user, first) {
            while self.conns[conn].reference.last_commit < self.latest() {
                self.read_frame(conn).await;
            }
        }
        self.conns[conn].client.as_mut().expect("a connected client").send(json!({"t": "ping"})).await;
        while !self.read_frame(conn).await {}
        let others = self.read_others_quietly(conn).await;
        for batch in then {
            if fit {
                self.write_fitted(user, batch);
            } else {
                self.write(user, batch);
            }
        }
        // The connections take those commits into their queues while their queries wait, so that the commits go
        // out before the answers. Else a query that ends before its task reads the channel answers first, at a
        // later `seq`, and the frames of those commits never come: the order would depend on the speed of the
        // machine.
        self.server().hub.until("the connections take the commits of the wait", |hub| hub.unread_commits() == 0).await;
        drop(permits);
        for other in others {
            self.send_outbox(other).await;
        }
    }

    /// The `Lag` step (see `Step::Lag`); `then` is none for a targeted one.
    async fn lag(&mut self, conn: usize, user: usize, kind: LagKind, child: usize, other: usize, then: Option<&Vec<Op>>) {
        let reference = &self.conns[conn].reference;
        let me = self.conns[conn].user.id.as_str().to_string();
        let rows = |collection: &str| -> Vec<Value> {
            reference.store.get(collection).map(|entries| entries.values().map(|entry| entry.row.clone()).collect()).unwrap_or_default()
        };
        let (notes, comments) = (rows("notes"), rows("comments"));
        let candidates: Vec<&Value> = notes
            .iter()
            .filter(|note| match kind {
                LagKind::NoteAuthor => note["author"].is_string(),
                LagKind::Hide => note["owner"].as_str() != Some(me.as_str()) && note["private"] == false,
            })
            .collect();
        let Some(note) = candidates.get(child % candidates.len().max(1)) else { return };
        let (Some(index), Some(id)) = (index_of(&id_of(note), 'n'), note["id"].as_str().map(ToString::to_string)) else { return };
        let author = note["author"].as_str().and_then(|author| index_of(author, 'a'));
        let away = pick(&stored(self.server()).authors.into_iter().filter(|other| Some(*other) != author).collect::<Vec<_>>(), other);
        let batches: Vec<Op> = match (kind, author, away) {
            (LagKind::NoteAuthor, Some(author), Some(away)) => {
                vec![Op::NoteSet { note: index, set: NoteSet::Author(away) }, Op::NoteSet { note: index, set: NoteSet::Author(author) }]
            }
            (LagKind::Hide, ..) => {
                vec![Op::NoteSet { note: index, set: NoteSet::Private(true) }, Op::NoteSet { note: index, set: NoteSet::Private(false) }]
            }
            _ => return,
        };
        // The rows under the values that leave: of `notes.author` (the notes of its author), of `comments.note`
        // and of `notes.parent` (its comments and its children).
        let author_id = note["author"].clone();
        let last: Vec<Op> = match then {
            Some(then) => then.clone(),
            None => match kind {
                LagKind::NoteAuthor => notes
                    .iter()
                    .filter(|row| row["author"] == author_id && row["id"] != note["id"])
                    .filter_map(|row| Some(Op::NoteSet { note: index_of(&id_of(row), 'n')?, set: NoteSet::Author(away?) }))
                    .collect(),
                LagKind::Hide => {
                    let elsewhere =
                        pick(&stored(self.server()).notes.into_iter().filter(|other| *other != index).collect::<Vec<_>>(), other);
                    let moved = comments
                        .iter()
                        .filter(|row| row["note"].as_str() == Some(id.as_str()))
                        .filter_map(|row| Some(Op::CommentSet { comment: index_of(&id_of(row), 'c')?, set: CommentSet::Note(elsewhere) }));
                    let children = notes
                        .iter()
                        .filter(|row| row["parent"].as_str() == Some(id.as_str()))
                        .filter_map(|row| Some(Op::NoteSet { note: index_of(&id_of(row), 'n')?, set: NoteSet::Parent(elsewhere) }));
                    moved.chain(children).collect()
                }
            },
        };
        for batch in batches {
            self.write(user, &[batch]);
        }
        // The frames of those commits, and then of the last one, are read and applied; the frames that they ask
        // for wait, so the server handles the last commit before them. The other connections read theirs too
        // before the last commit (see `read_others_quietly`).
        self.read_quietly(conn).await;
        let others = self.read_others_quietly(conn).await;
        let last = if then.is_some() { self.fitted(&last) } else { last };
        if !last.is_empty() && self.write(user, &last) {
            self.read_quietly(conn).await;
        }
        self.send_outbox(conn).await;
        for other in others {
            self.send_outbox(other).await;
        }
    }

    /// Reads the frames of the connections other than `conn` up to the last commit, keeping the frames that they
    /// ask for in the outbox, and returns them. A commit's prefetch runs on a blocking thread: without this read,
    /// a commit that the test writes next comes before or after that read, by the speed of the machine.
    async fn read_others_quietly(&mut self, conn: usize) -> Vec<usize> {
        let others: Vec<usize> = (0..self.conns.len()).filter(|other| *other != conn && self.conns[*other].client.is_some()).collect();
        for other in &others {
            self.read_quietly(*other).await;
        }
        others
    }

    async fn step(&mut self, step: &Step) {
        // The change feed of a dependent collection waits for a feed permit: give them back for such a step.
        let release = self.mode == Mode::NoFeedPermit && step.touches_dependent();
        if release {
            self.hold = None;
        }
        match step {
            Step::Write { user, ops } => {
                self.write_fitted(*user, ops);
            }
            Step::Burst { batches } => {
                for (user, ops) in batches {
                    self.write_fitted(*user, ops);
                }
            }
            Step::Flip { kind, user, child, first, second, read_between } => {
                for batch in self.flip_batches(*kind, *child, *first, *second) {
                    self.write(*user, &batch);
                    if *read_between {
                        self.settle_and_check().await;
                    }
                }
            }
            Step::MemberLinks { user, ops } => {
                for op in ops {
                    self.write_fitted(*user, std::slice::from_ref(op));
                }
            }
            Step::Held { conn, user, links, then } => {
                let links = self.fitted(links);
                self.held(*conn, *user, &links, then, true).await;
            }
            Step::HeldMove { conn, user, kind, child, seed } => {
                let now = stored(self.server());
                let author = pick(&now.authors, *seed);
                // The child is one that a key set of the same field holds, when there is one: its move out of
                // that set's value gives the set a `delete`, and no frame brings the copy of the move again.
                let (list, collection, field, id_of_index): (&[usize], _, _, fn(usize) -> String) = match kind {
                    MoveKind::Comment | MoveKind::CommentReinsert => (&now.comments, "comments", "note", comment_id),
                    MoveKind::Note | MoveKind::NoteReinsert => (&now.notes, "notes", "parent", note_id),
                };
                let reference = &self.conns[*conn].reference;
                let held: Vec<usize> =
                    list.iter().copied().filter(|index| reference.held_by_field(collection, field, &id_of_index(*index))).collect();
                let child = pick(&held, *child).or_else(|| pick(list, *child));
                if let (Some(author), Some(child)) = (author, child) {
                    let note = self.fresh.take('n');
                    let insert =
                        Op::NoteInsert { note, title: 0, rank: Some(0), owner: *user, private: false, author, parent: None, label: None };
                    let then = match kind {
                        MoveKind::Comment => vec![
                            vec![Op::CommentSet { comment: child, set: CommentSet::Author(Some(author)) }],
                            vec![Op::CommentSet { comment: child, set: CommentSet::Note(Some(note)) }],
                        ],
                        MoveKind::Note => vec![
                            vec![Op::NoteSet { note: child, set: NoteSet::Title(seed % TITLES.len()) }],
                            vec![Op::NoteSet { note: child, set: NoteSet::Parent(Some(note)) }],
                        ],
                        MoveKind::CommentReinsert => vec![
                            vec![Op::CommentSet { comment: child, set: CommentSet::Author(Some(author)) }],
                            vec![
                                Op::CommentDelete { comment: child },
                                Op::CommentInsert { comment: child, note: Some(note), author: Some(author), owner: *user, private: false },
                            ],
                        ],
                        MoveKind::NoteReinsert => vec![
                            vec![Op::NoteSet { note: child, set: NoteSet::Title(seed % TITLES.len()) }],
                            vec![
                                Op::NoteDelete { note: child },
                                Op::NoteInsert {
                                    note: child,
                                    title: seed % TITLES.len(),
                                    rank: Some(0),
                                    owner: *user,
                                    private: false,
                                    author,
                                    parent: Some(note),
                                    label: None,
                                },
                            ],
                        ],
                    };
                    self.held(*conn, *user, &[insert], &then, false).await;
                }
            }
            Step::Mount { conn, kind } => {
                let id = format!("s{}", self.next_root);
                self.next_root += 1;
                let paths: Vec<String> = kind.paths.iter().map(path_of).collect();
                self.conns[*conn].reference.mount(&id, filter_json(kind.filter), paths);
                if self.conns[*conn].client.is_some() {
                    self.send_outbox(*conn).await;
                } else {
                    // Away: the subscription goes out with the others at the next connect.
                    self.conns[*conn].reference.outbox.clear();
                    self.conns[*conn].reference.unanswered.clear();
                }
            }
            Step::Unmount { conn, seed } => {
                let roots: Vec<String> = self.conns[*conn].reference.roots.keys().cloned().collect();
                if let Some(id) = roots.get(seed % roots.len().max(1)) {
                    self.conns[*conn].reference.unmount(id);
                    if self.conns[*conn].client.is_some() {
                        self.send_outbox(*conn).await;
                    } else {
                        self.conns[*conn].reference.outbox.clear();
                        self.conns[*conn].reference.unanswered.clear();
                    }
                }
            }
            Step::WriteThenCut { user, ops, conn, frames } => {
                self.write_fitted(*user, ops);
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
            Step::Reconnect { conn, resume, cut_after, race } => {
                if self.conns[*conn].client.is_none() {
                    self.connect(*conn, *resume).await;
                    if let Some((user, ops)) = race {
                        self.write_fitted(*user, ops);
                    }
                    if let Some(frames) = cut_after {
                        self.read_some(*conn, *frames).await;
                        self.cut(*conn);
                    }
                }
            }
            Step::Restart => self.restart().await,
            Step::Reinsert { kind, one_commit, read_between, user, child, seed } => {
                if let Some((delete, insert)) = reinsert_ops(&stored(self.server()), *kind, *user, *child, *seed) {
                    if *one_commit {
                        self.write(*user, &[delete, insert]);
                    } else if self.write(*user, &[delete]) {
                        if *read_between {
                            self.settle_and_check().await;
                        }
                        if self.write(*user, &[insert]) {
                            add(&self.counts.reinserts);
                        }
                    }
                }
            }
            Step::Many { user, notes, comments, seed } => {
                let mut ops: Vec<Op> = (0..*notes)
                    .map(|index| Op::NoteInsert {
                        note: index,
                        title: (seed + index) % TITLES.len(),
                        rank: Some(0),
                        owner: *user,
                        private: false,
                        author: (seed / 3 + index) % AUTHOR_IDS,
                        parent: (index % 2 == 1).then_some(seed % NOTE_IDS),
                        label: None,
                    })
                    .collect();
                ops.extend((0..*comments).map(|index| Op::CommentInsert {
                    comment: index,
                    note: Some(seed % 3),
                    author: Some(index % AUTHOR_IDS),
                    owner: *user,
                    private: false,
                }));
                self.write_fitted(*user, &ops);
            }
            Step::Lag { conn, user, kind, child, other, targeted, then } => {
                if self.conns[*conn].client.is_some() {
                    self.lag(*conn, *user, *kind, *child, *other, if *targeted { None } else { Some(then) }).await;
                }
            }
        }
        self.settle_and_check().await;
        if release {
            self.hold_permits().await;
        }
    }
}

/// The index of a test id whose name is `letter` and a number.
fn index_of(id: &str, letter: char) -> Option<usize> {
    name_of(id).strip_prefix(letter)?.parse().ok()
}

/// True when `ops` delete a row and make it again with the same id.
fn reinserted(ops: &[Op]) -> bool {
    let deleted: BTreeSet<(char, usize)> = ops
        .iter()
        .filter_map(|op| match op {
            Op::NoteDelete { note } => Some(('n', *note)),
            Op::CommentDelete { comment } => Some(('c', *comment)),
            Op::AuthorDelete { author } => Some(('a', *author)),
            _ => None,
        })
        .collect();
    ops.iter().any(|op| match op {
        Op::NoteInsert { note, .. } => deleted.contains(&('n', *note)),
        Op::CommentInsert { comment, .. } => deleted.contains(&('c', *comment)),
        Op::AuthorInsert { author, .. } => deleted.contains(&('a', *author)),
        _ => false,
    })
}

/// The delete and the insert of a `Reinsert` of `kind`, with the ids that exist now; none when the ids that it
/// needs do not exist.
fn reinsert_ops(now: &Stored, kind: ReinsertKind, user: usize, child: usize, seed: usize) -> Option<(Op, Op)> {
    match kind {
        ReinsertKind::Note => {
            let note = pick(&now.notes, child)?;
            let author = pick(&now.authors, seed)?;
            let parent = pick(&now.notes, seed / 7).filter(|parent| *parent != note && !seed.is_multiple_of(3));
            let insert = Op::NoteInsert {
                note,
                title: seed % TITLES.len(),
                rank: Some(0),
                owner: user,
                private: false,
                author,
                parent,
                label: None,
            };
            Some((Op::NoteDelete { note }, insert))
        }
        ReinsertKind::Comment => {
            let comment = pick(&now.comments, child)?;
            let note = pick(&now.notes, seed);
            let insert = Op::CommentInsert { comment, note, author: pick(&now.authors, seed / 5), owner: user, private: false };
            Some((Op::CommentDelete { comment }, insert))
        }
        ReinsertKind::Author => {
            let author = pick(&now.authors, child)?;
            Some((Op::AuthorDelete { author }, Op::AuthorInsert { author, user: seed % USERS.len(), private: false, secret: None }))
        }
    }
}

fn limits(mode: Mode) -> Limits {
    let mut expand = ferrobase_data::ExpandLimits { back_relation_rows: CAP, ..ferrobase_data::ExpandLimits::default() };
    let mut prefetch_rows = Limits::default().prefetch_rows;
    if mode == Mode::Small {
        expand.bytes = SMALL_BYTES;
        prefetch_rows = SMALL_PREFETCH_ROWS;
    }
    if mode == Mode::SmallNodes {
        expand.node_rows = SMALL_NODE_ROWS;
    }
    Limits {
        expand,
        prefetch_rows,
        prefetch: mode != Mode::Off,
        // The reference client sends a `keys` frame for each changed key set of each frame, with no pacing.
        rate_per_second: 1_000_000,
        rate_burst: 1_000_000,
        ..Limits::default()
    }
}

async fn run(case: Case, counts: &Counts, mode: Mode, defect: Defect) {
    let server = start_with_config(SCHEMA, HubConfig { limits: limits(mode), ..HubConfig::default() }).await;
    server.add_users(&[test_id("carol")]);
    let conns = (0..case.connections.len())
        .map(|index| Conn {
            user: ferrobase_data::test_user(user_id(index), "member"),
            client: None,
            session: None,
            reference: Reference::new(defect),
        })
        .collect();
    let mut run = Run {
        server: Some(server),
        conns,
        counts,
        mode,
        hold: None,
        fresh: Fresh::default(),
        next_root: 0,
        changes: BTreeMap::new(),
        unproven: BTreeMap::new(),
    };
    run.write(0, &first_rows());
    run.fresh = Fresh::above(&stored(run.server()));
    for op in &case.initial {
        run.write_fitted(0, std::slice::from_ref(op));
    }
    for (index, kinds) in case.connections.iter().enumerate() {
        for kind in kinds {
            let id = format!("s{}", run.next_root);
            run.next_root += 1;
            run.conns[index].reference.mount(&id, filter_json(kind.filter), kind.paths.iter().map(path_of).collect());
        }
        run.conns[index].reference.outbox.clear();
        run.conns[index].reference.unanswered.clear();
        run.connect(index, false).await;
    }
    run.settle_and_check().await;
    run.hold_permits().await;
    for step in &case.steps {
        run.step(step).await;
    }
    for index in 0..run.conns.len() {
        if run.conns[index].client.is_none() {
            run.connect(index, true).await;
        }
    }
    run.settle_and_check().await;
}

/// Runs one case on its own runtime.
fn run_case(case: Case, counts: &Counts, mode: Mode, defect: Defect) {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    runtime.block_on(run(case, counts, mode, defect));
}

/// The property in `mode`, on a random seed. A failing case is saved beside this file, in
/// `keys_property.proptest-regressions`, and runs first next time.
fn property(mode: Mode) -> Counts {
    let counts = Counts::default();
    let config = Config {
        cases: CASES,
        source_file: Some(file!()),
        failure_persistence: Some(Box::new(FileFailurePersistence::WithSource("proptest-regressions"))),
        ..Config::default()
    };
    let started = std::time::Instant::now();
    TestRunner::new(config)
        .run(&case(), |case| {
            run_case(case, &counts, mode, Defect::None);
            Ok(())
        })
        .unwrap();
    println!("{mode:?}: {CASES} cases in {:.1} s; observed {:?}", started.elapsed().as_secs_f64(), observed(&counts));
    counts
}

#[test]
fn the_reference_client_equals_a_fresh_read_over_random_histories_with_the_prefetch() {
    let counts = property(Mode::Prefetch);
    // The prefetch happened at all, so that this run is not the run with the prefetch off.
    assert!(count(&counts.expanded_frames) > 0, "no frame had expanded");
    assert!(count(&counts.keyed_deltas) > 0, "no keys add with since got a delta");
}

#[test]
fn the_reference_client_equals_a_fresh_read_over_random_histories_with_the_prefetch_off() {
    let counts = property(Mode::Off);
    assert_eq!(count(&counts.expanded_frames), 0);
}

#[test]
fn the_reference_client_equals_a_fresh_read_over_random_histories_with_no_free_feed_permit() {
    let counts = property(Mode::NoFeedPermit);
    // The run held the permits while frames that the prefetch wants came, so that this run is not the default.
    assert!(count(&counts.changes_without_permit) > 0, "no wanted change came while the run held the feed permits");
}

#[test]
fn the_reference_client_equals_a_fresh_read_over_random_histories_with_small_limits() {
    let counts = property(Mode::Small);
    assert!(count(&counts.past_row_limit) > 0, "no change frame passed the row limit of a commit");
    assert!(count(&counts.byte_budget) > 0, "the byte budget of a commit never ran out");
}

#[test]
fn the_reference_client_equals_a_fresh_read_over_random_histories_with_a_small_node_bound() {
    let counts = property(Mode::SmallNodes);
    assert!(count(&counts.left_out_nodes) > 0, "no node was left out whole");
}

// ---- Coverage ----

/// What a run observed, by name.
fn observed(counts: &Counts) -> Vec<(&'static str, usize)> {
    vec![
        ("commits", count(&counts.commits)),
        ("frames", count(&counts.frames)),
        ("frames with expanded", count(&counts.expanded_frames)),
        ("change frames with expanded", count(&counts.expanded_changes)),
        ("keyed deltas after a since", count(&counts.keyed_deltas)),
        ("full answers to a refused since", count(&counts.full_after_since)),
        ("key sub deltas", count(&counts.key_sub_deltas)),
        ("values added, removed and added again before the answer", count(&counts.added_again_before_answer)),
        ("old keyed answers dropped for a value", count(&counts.old_answers)),
        ("rows that moved inside a key set", count(&counts.moves_in_a_set)),
        ("deletes of a key subscription", count(&counts.key_deletes)),
        ("older copies that the version rule kept out", count(&counts.older_copies)),
        ("rows deleted and made again with the same id", count(&counts.reinserts)),
        ("live deletes skipped for a pending value and kept", count(&counts.skipped_kept)),
        ("kept deletes that a delta answer applied", count(&counts.skipped_applied)),
        ("resumed reconnects", count(&counts.resumed)),
        ("reconnects not resumed", count(&counts.not_resumed)),
        ("restarts", count(&counts.restarts)),
        ("settle checks", count(&counts.checks)),
        ("checked key sets of a dependent collection", count(&counts.dependent_sets)),
        ("checked key sets of a nested path", count(&counts.nested_sets)),
        ("wanted changes with no expanded while the feed permits were held", count(&counts.changes_without_permit)),
        ("inserts with no expanded past the row limit", count(&counts.past_row_limit)),
        ("inserts with no expanded after the byte budget ran out", count(&counts.byte_budget)),
        ("nodes left out whole", count(&counts.left_out_nodes)),
    ]
}

/// What the strategy generated, counted from the cases themselves: deterministic on a fixed seed.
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
    }

    fn root(&mut self, kind: &RootKind) {
        for path in kind.paths.iter().map(path_of) {
            self.add(format!("path shape {}", shape(&path)));
            if walk(&path).iter().any(|(_, _, to)| matches!(*to, "labels" | "tasks")) {
                self.add("paths to a dependent collection");
            }
        }
    }

    fn case(&mut self, case: &Case) {
        self.ops(&case.initial);
        for kind in case.connections.iter().flatten() {
            self.root(kind);
        }
        for step in &case.steps {
            match step {
                Step::Write { ops, .. } | Step::MemberLinks { ops, .. } | Step::WriteThenCut { ops, .. } => self.ops(ops),
                Step::Burst { batches } => {
                    self.add("step: burst");
                    for (_, ops) in batches {
                        self.ops(ops);
                    }
                }
                Step::Flip { kind, .. } => self.add(format!("step: flip {kind:?}")),
                Step::HeldMove { kind, .. } => self.add(format!("step: answers held, a child moves into a new value: {kind:?}")),
                Step::Held { links, then, .. } => {
                    self.add("step: answers held while commits come");
                    self.ops(links);
                    for ops in then {
                        self.ops(ops);
                    }
                }
                Step::Mount { kind, .. } => {
                    self.add("step: mount");
                    self.root(kind);
                }
                Step::Unmount { .. } => self.add("step: unmount"),
                Step::Cut { .. } => self.add("step: cut"),
                Step::Reconnect { resume, .. } => {
                    self.add(if *resume { "step: reconnect with resume" } else { "step: reconnect, new session" });
                }
                Step::Restart => self.add("step: restart"),
                Step::Reinsert { kind, one_commit, .. } => {
                    self.add(format!("step: reinsert {kind:?}{}", if *one_commit { " in one commit" } else { "" }));
                }
                Step::Many { .. } => self.add("step: many rows in one commit"),
                Step::Lag { kind, targeted, then, .. } => {
                    self.add(format!("step: a client slow to send, {kind:?}{}", if *targeted { ", targeted" } else { "" }));
                    if !targeted {
                        self.ops(then);
                    }
                }
            }
        }
    }
}

/// Each shape on a fixed seed: what the strategy generated (link changes, children that move between parents,
/// rows that become unreadable, dependent targets, nested paths, reconnects of each kind), and what the run
/// observed (a value added, removed and added again before its answer; a `keyed` delta; a `keyed` full after its
/// `since` was refused; a reconnect of each kind; key sets of a dependent collection and of a nested path).
#[test]
fn the_keys_property_covers_every_shape_on_a_fixed_seed() {
    let started = std::time::Instant::now();
    let counts = Counts::default();
    let plan = std::sync::Mutex::new(Plan::default());
    let config = Config { cases: CASES, failure_persistence: None, max_shrink_iters: 0, ..Config::default() };
    let mut runner =
        TestRunner::new_with_rng(config, proptest::test_runner::TestRng::deterministic_rng(proptest::test_runner::RngAlgorithm::ChaCha));
    runner
        .run(&case(), |case| {
            plan.lock().unwrap().case(&case);
            run_case(case, &counts, Mode::Prefetch, Defect::None);
            Ok(())
        })
        .unwrap();
    let plan = plan.into_inner().unwrap();
    let observed = observed(&counts);
    println!("{CASES} cases in {:.1} s: generated {:?}; observed {observed:?}", started.elapsed().as_secs_f64(), plan.counts);
    let generated = [
        "write: note link update",
        "write: comment move",
        "write: task move",
        "write: note rule update",
        "write: comment rule update",
        "write: author rule update",
        "write: member delete",
        "write: label project update",
        "paths to a dependent collection",
        "path shape FF",
        "path shape BF",
        "path shape FBB",
        "step: burst",
        "step: answers held while commits come",
        "step: answers held, a child moves into a new value: Comment",
        "step: answers held, a child moves into a new value: Note",
        "step: answers held, a child moves into a new value: CommentReinsert",
        "step: answers held, a child moves into a new value: NoteReinsert",
        "step: reinsert Note",
        "step: reinsert Note in one commit",
        "step: reinsert Comment",
        "step: reinsert Comment in one commit",
        "step: reinsert Author",
        "step: reinsert Author in one commit",
        "step: many rows in one commit",
        "step: a client slow to send, NoteAuthor, targeted",
        "step: a client slow to send, Hide, targeted",
        "step: a client slow to send, Hide",
        "step: flip CommentMove",
        "step: flip NoteAuthor",
        "step: mount",
        "step: unmount",
        "step: reconnect with resume",
        "step: reconnect, new session",
        "step: restart",
    ];
    for name in generated {
        assert!(plan.counts.get(name).is_some_and(|count| *count > 0), "the strategy never generated: {name}");
    }
    // The counts of the other modes are asserted by their own runs.
    let other_modes = [
        "wanted changes with no expanded while the feed permits were held",
        "inserts with no expanded past the row limit",
        "inserts with no expanded after the byte budget ran out",
        "nodes left out whole",
    ];
    for (name, value) in observed {
        assert!(value > 0 || other_modes.contains(&name), "the run never observed: {name}");
    }
}

// ---- The meta-test ----

/// Runs the property with `defect` planted in the reference client on a fixed seed, and returns the reason of
/// the first failure, or none when the property does not fail.
fn find(defect: Defect, focus: Focus) -> Option<String> {
    let config = Config { cases: META_CASES, failure_persistence: None, max_shrink_iters: 0, ..Config::default() };
    let mut runner =
        TestRunner::new_with_rng(config, proptest::test_runner::TestRng::deterministic_rng(proptest::test_runner::RngAlgorithm::ChaCha));
    let counts = Counts::default();
    let outcome = runner.run(&case_of(focus), |case| {
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run_case(case, &counts, Mode::Prefetch, defect))) {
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
    match outcome {
        Err(TestError::Fail(reason, _)) => Some(reason.to_string()),
        _ => None,
    }
}

/// The property finds each planted defect of the reference client, and the failure is the oracle's own: any
/// other panic (an error frame, a socket that closed) is not the defect.
#[test]
fn the_property_detects_each_planted_defect_of_the_reference_client() {
    // The failures that this test expects print nothing; a panic on another thread prints as before.
    let quiet = std::thread::current().name().map(str::to_string);
    let previous = std::sync::Arc::new(std::panic::take_hook());
    let fallback = previous.clone();
    std::panic::set_hook(Box::new(move |info| {
        if std::thread::current().name().map(str::to_string) != quiet {
            fallback(info);
        }
    }));
    // Each defect, the steps that find it, and the compares (tags) that its failure can come from. A key set
    // defect cannot fail the root compare; only the version rule reaches root rows.
    let planted = [
        (Defect::KeepsRemovedRows, Focus::All, &[VALUES, KEY_ROWS][..]),
        (Defect::DeletesOfEveryValue, Focus::All, &[KEY_ROWS, STORE][..]),
        (Defect::NoMove, Focus::All, &[KEY_ROWS, STORE][..]),
        (Defect::NoVersionRule, Focus::All, &[ROOT, KEY_ROWS, STORE][..]),
        (Defect::NoVersionRule, Focus::Reinsert, &[ROOT, KEY_ROWS, STORE][..]),
    ];
    let reasons: Vec<(Defect, Focus, &[&str], Option<String>)> =
        planted.into_iter().map(|(defect, focus, tags)| (defect, focus, tags, find(defect, focus))).collect();
    // Gives the earlier hook back for the tests that run after this one.
    drop(std::panic::take_hook());
    std::panic::set_hook(Box::new(move |info| previous(info)));
    for (defect, focus, _, reason) in &reasons {
        println!("{defect:?} ({focus:?}): {}", reason.as_deref().and_then(|reason| reason.lines().next()).unwrap_or("not found"));
    }
    for (defect, focus, tags, reason) in reasons {
        let reason = reason.unwrap_or_else(|| panic!("the property did not find the defect {defect:?} ({focus:?})"));
        assert!(reason.contains(DIFFERS), "{defect:?}: another failure: {reason}");
        assert!(tags.iter().any(|tag| reason.starts_with(tag)), "{defect:?}: a failure of another compare: {reason}");
    }
}
