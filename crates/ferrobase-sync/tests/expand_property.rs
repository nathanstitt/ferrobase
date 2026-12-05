//! The property test of the frames of expand as a prefetch (spec 2b, section 10): model clients on the real
//! server, random subscriptions with `expand`, random histories of commits, random disconnects at any frame,
//! reconnects and server restarts. The schema and the writes are those of the shared harness
//! (`ferrobase_sync::test_support::notes_harness`), with a back-relation cap of 2.
//!
//! A connection holds 1 to 3 subscriptions of `notes`, each with a filter or an ordered window as its root, and
//! 1 to 4 paths of depth 1 to 3 of any legal shape (also back, forward, back; two paths to one collection).
//!
//! The steps: single writes and batches of every kind (inserts, updates of content, of link fields of root and
//! node rows, deletes with `cascade` and `setNull`, child moves, rule and filter changes, membership changes,
//! changes of the hidden field, writes by other users); bursts of commits that the connections handle only after
//! the last one (so that the prefetch of a `change` reads a later state than its commit); cuts after any number
//! of frames (also before the `commit` frame of a commit); reconnects (a `sub` with `expand` and no `since` gets
//! a full snapshot); restarts. A few cases insert `MAX_SNAPSHOT_ROWS + 1` notes in one commit: a later snapshot
//! of a root that holds them is refused with `too_many_rows`.
//!
//! The server keeps no related rows, and the client keeps them live through its key subscriptions: the
//! property of the client's state after any history is `tests/keys_property.rs`. This test asserts the frames:
//! - P2. On every frame: no row of `notes`, `comments` or `authors` (root, or in an `expanded`) that the user may
//!   not read, and no `secret` of another user's author; all `change` frames of a commit carry its seq, above
//!   the subscription's snapshot; no frame for a subscription after its `error`. The `expanded` of an `insert`
//!   has the nodes of the plan that are not left out, in plan order; that of an `update` has some of them, in
//!   plan order; a `delete` has none.
//! - P3. An `error` is legal only as `too_many_rows`, and only when a fresh `query_expanded` refuses with it;
//!   no frame comes for that subscription after it.
//! - P4. A snapshot whose seq is the current one equals a fresh `query_expanded` (the root and every node, with
//!   the capped parents) at once.
//!
//! Each case runs on a current-thread runtime: `TestServer::write_as` blocks the thread until the commit, so
//! the connection tasks run only while the test reads frames. Every wait is on a frame, never on a time.
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::atomic::{AtomicUsize, Ordering},
};

use ferrobase_data::{CollectionName, Extent, Hooks, HooksFactory, MAX_SNAPSHOT_ROWS, NoHooks, Scalar, User, test_id};
use ferrobase_sync::test_support::{
    Client, ExpandModel, TEST_SCHEMA_VERSION, TestServer,
    notes_harness::{
        AUTHORS, COMMENTS, Fresh, LABELS, NOTES, Op, PathKind, SCHEMA, TASKS, USERS, filter_json, first_rows, fit, op_json, path_of, shape,
        stored, user_id, walk,
    },
    start_with_back_relation_rows,
};
use proptest::{
    prelude::*,
    test_runner::{Config, FileFailurePersistence, TestRunner},
};
use serde_json::{Value, json};

#[path = "support/notes_strategies.rs"]
mod strategies;

use strategies::{op, ops, path_kind};

/// The back-relation cap of the test server: small, so that parents cross it often.
const CAP: usize = 2;
/// The proptest cases (the task brief).
const CASES: u32 = 500;
/// The text that every failure of P4 holds.
const DIFFERS: &str = "the snapshot's expansion differs from a fresh query_expanded";
/// The rows of a flood: one more than a root may hold.
const FLOOD_ROWS: usize = MAX_SNAPSHOT_ROWS + 1;
/// The author of the flood's notes: no generated write names it.
const FLOOD_AUTHOR: &str = "af";

// ---- The subscriptions ----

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
    let window = (0..2usize, any::<bool>(), any::<bool>(), 1..=4usize).prop_map(|(field, desc, nulls_last, limit)| WindowKind {
        field,
        desc,
        nulls_last,
        limit,
    });
    (0..6usize, prop::option::weighted(0.35, window), prop::collection::vec(path_kind(), 1..=4))
        .prop_map(|(filter, window, paths)| SubKind { filter, window, paths })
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

#[derive(Debug, Clone)]
enum Step {
    /// A batch of writes by one user.
    Write { user: usize, ops: Vec<Op> },
    /// 2 to 4 commits that the connections handle only after the last one: the prefetch of a `change` of the
    /// first reads a later state than its commit.
    Burst { batches: Vec<(usize, Vec<Op>)> },
    /// Every connected client reads up to the last commit.
    Sync,
    /// The client reads at most `frames` frames, and its socket is cut.
    Cut { conn: usize, frames: usize },
    /// A batch, then the client reads at most `frames` frames and its socket is cut: often inside the batch's
    /// frames (between its `change` frames, or before the `commit` frame).
    WriteThenCut { user: usize, ops: Vec<Op>, conn: usize, frames: usize },
    /// A client that is away connects again and sends its subscriptions. With `race`, a batch is written after
    /// them and before it reads; with `cut_after`, its socket is cut again after that many frames.
    Reconnect { conn: usize, cut_after: Option<usize>, race: Option<(usize, Vec<Op>)> },
    /// Every socket is cut, the server starts again on the same data directory, and the clients that were
    /// connected connect again.
    Restart,
}

fn step(connections: usize) -> impl Strategy<Value = Step> {
    let conn = 0..connections;
    let user = 0..USERS.len();
    prop_oneof![
        10 => (user.clone(), ops()).prop_map(|(user, ops)| Step::Write { user, ops }),
        4 => prop::collection::vec((user.clone(), ops()), 2..=4).prop_map(|batches| Step::Burst { batches }),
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
    /// `change` frames with an `expanded`.
    prefetched: AtomicUsize,
    reconnect_snapshots: AtomicUsize,
    /// Snapshots at the current seq compared with a fresh query at once (P4).
    snapshot_checks: AtomicUsize,
    /// Cuts between the first frame of a commit and its `commit` frame.
    cuts_in_a_commit: AtomicUsize,
    too_many_rows: AtomicUsize,
    restarts: AtomicUsize,
}

fn add(counter: &AtomicUsize) {
    counter.fetch_add(1, Ordering::Relaxed);
}

// ---- The model clients ----

/// One connection: its user, its socket and its subscriptions.
struct Conn {
    user: User,
    client: Option<Client>,
    subs: Vec<Sub>,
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
}

struct Run<'a> {
    server: Option<TestServer>,
    conns: Vec<Conn>,
    counts: &'a Counts,
    /// The new ids of the inserts.
    fresh: Fresh,
}

/// The `Extent` of a window from the end value of its snapshot.
fn extent(end: Option<&Value>) -> Extent {
    match end {
        Some(value) => Extent::Until(serde_json::from_value::<Scalar>(value.clone()).unwrap()),
        None => Extent::All,
    }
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

/// P2 for the `expanded` of a `change` frame of `sub`: its nodes come in plan order, and each is a node of the
/// plan that the left-out rule keeps (an `insert` has all of them); a `delete` has none; every row is one that
/// the user may read.
fn check_prefetch(user: &str, sub: &Sub, frame: &Value, expanded: &Value) {
    assert_ne!(frame["event"], "delete", "{user}: a delete with expanded: {frame}");
    let kept = left_in(&sub.plan);
    let nodes = expanded.as_array().unwrap_or_else(|| panic!("{user}: expanded is a list: {frame}"));
    let paths: Vec<&str> = nodes.iter().map(|node| node["path"].as_str().unwrap_or_default()).collect();
    let planned: Vec<&str> = kept.iter().map(|(path, _)| path.as_str()).collect();
    if frame["event"] == "insert" {
        assert_eq!(paths, planned, "{user}: the nodes of an insert in the plan's order: {frame}");
    } else {
        let mut rest = planned.iter();
        assert!(paths.iter().all(|path| rest.any(|planned| planned == path)), "{user}: the nodes of an update in plan order: {frame}");
    }
    for node in nodes {
        let collection = kept.iter().find(|(path, _)| node["path"] == json!(path)).map(|(_, collection)| collection.as_str());
        for row in node["rows"].as_array().unwrap_or_else(|| panic!("{user}: a node has rows: {frame}")) {
            check_visible(user, collection.unwrap_or_default(), row, frame);
        }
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
                    let fitted = fit(op, &now, &mut self.fresh);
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

    /// True when `conn` has every answer and the `commit` frame of the last commit.
    fn settled(&self, index: usize) -> bool {
        let conn = &self.conns[index];
        conn.unanswered.is_empty() && self.latest() <= conn.last_commit.max(conn.ready_seq)
    }

    /// Reads one frame of `conn` and checks it (P2, P3, P4).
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
                if conn.sockets > 1 {
                    add(&self.counts.reconnect_snapshots);
                }
                if seq == latest {
                    // P4: a snapshot at the current seq equals a fresh evaluation as it is.
                    let mut model = ExpandModel::default();
                    model.apply(&id, &frame);
                    match self.fresh(index, &sub) {
                        Ok(fresh) => {
                            assert!(model == fresh, "{user} {id} ({sub:?}) at seq {seq}: {DIFFERS}:\nheld  {model:?}\nfresh {fresh:?}");
                        }
                        Err(failure) => panic!("{user} {id} ({sub:?}) at seq {seq}: {DIFFERS}: a fresh query refuses with {failure}"),
                    }
                    add(&self.counts.snapshot_checks);
                }
            }
            "change" => {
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
                if frame["event"] != "delete" {
                    check_visible(&user, NOTES, &frame["row"], &frame);
                }
                if let Some(expanded) = frame.get("expanded") {
                    check_prefetch(&user, sub, &frame, expanded);
                    add(&self.counts.prefetched);
                }
            }
            "commit" => {
                let conn = &mut self.conns[index];
                let seq = frame["seq"].as_u64().expect("a commit has a seq");
                assert!(seq > conn.last_commit, "{user}: a commit of seq {seq} after the commit of seq {}", conn.last_commit);
                if let Some(change_seq) = conn.change_seq.take() {
                    assert_eq!(change_seq, seq, "{user}: the frames before the commit of seq {seq} carry seq {change_seq}");
                }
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
            }
            _ => panic!("{user} got an unexpected frame: {frame}"),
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
        if conn.client.take().is_some() && conn.change_seq.is_some() {
            add(&self.counts.cuts_in_a_commit);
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

async fn run(case: Case, counts: &Counts) {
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
                ends: BTreeMap::new(),
                ended: BTreeMap::new(),
                sockets: 0,
                ready_seq: 0,
                last_commit: 0,
                unanswered: BTreeSet::new(),
                snapshot_seqs: BTreeMap::new(),
                change_seq: None,
            }
        })
        .collect();
    let mut run = Run { server: Some(server), conns, counts, fresh: Fresh::default() };
    // The flood's author first, so that the flood's notes can name it.
    let alice = User { id: test_id("alice").into(), role: "member".into() };
    run.server()
        .write_as(&alice, json!([{"op": "insert", "collection": AUTHORS, "row": {"id": test_id(FLOOD_AUTHOR), "user": test_id("alice"), "private": true}}]))
        .unwrap();
    run.write(0, &first_rows(), true);
    run.fresh = Fresh::above(&stored(run.server()));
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
fn run_case(case: Case, counts: &Counts) {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    runtime.block_on(run(case, counts));
}

#[test]
fn the_frames_of_the_prefetch_are_readable_in_plan_order_and_a_current_snapshot_equals_a_fresh_query() {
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
            run_case(case, &counts);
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
                    self.add("step: burst of commits before the connections read");
                    for (_, ops) in batches {
                        self.ops(ops);
                    }
                }
                Step::Sync => self.add("step: sync"),
                Step::Cut { .. } => self.add("step: cut"),
                Step::WriteThenCut { ops, .. } => {
                    self.add("step: write then cut");
                    self.ops(ops);
                }
                Step::Reconnect { cut_after, race, .. } => {
                    self.add("step: reconnect");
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
            "step: burst of commits before the connections read",
            "step: sync",
            "step: cut",
            "step: write then cut",
            "step: reconnect",
            "step: reconnect cut again",
            "step: reconnect with a racing write",
            "step: restart",
        ]
        .iter()
        .map(ToString::to_string),
    );
    names
}

/// The strategy generates each shape (every kind of write, every path shape, bursts, cuts, reconnects, restarts,
/// floods). A fixed seed, and counts of what the strategy GENERATED only: a count of an observed outcome
/// (frames, prefetches, cuts that fell inside a commit, errors) depends on the timing of threads and is printed,
/// not asserted. Each such outcome is proved by a deterministic example in `tests/expand.rs`.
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
            run_case(case, &counts);
            Ok(())
        })
        .unwrap();
    let count = |counter: &AtomicUsize| counter.load(Ordering::Relaxed);
    let observed = [
        ("commits", count(&counts.commits)),
        ("frames", count(&counts.frames)),
        ("change frames with expanded", count(&counts.prefetched)),
        ("reconnect snapshots", count(&counts.reconnect_snapshots)),
        ("snapshot checks (P4)", count(&counts.snapshot_checks)),
        ("cuts inside a commit", count(&counts.cuts_in_a_commit)),
        ("too_many_rows ends", count(&counts.too_many_rows)),
        ("restarts", count(&counts.restarts)),
    ];
    let plan = plan.into_inner().unwrap();
    println!("{CASES} cases in {:.1} s: generated {:?}; observed {observed:?}", started.elapsed().as_secs_f64(), plan.counts);
    for name in expected_shapes() {
        assert!(plan.counts.get(&name).is_some_and(|count| *count > 0), "the strategy never generated: {name}");
    }
}

// ---- Deterministic examples of what the counts of the property cannot prove ----

fn note_row(id: &str, author: &str) -> Value {
    json!({"op": "insert", "collection": NOTES, "row": {"id": test_id(id), "title": "a", "owner": test_id("alice"), "private": false, "author": test_id(author)}})
}

fn author_row(id: &str, name: &str) -> Value {
    json!({"op": "insert", "collection": AUTHORS, "row": {"id": test_id(id), "name": name, "user": test_id("alice"), "private": false}})
}

/// A5 with P4: a cut at every frame of one commit that changes the root (after its `change` frame, before the
/// `commit` frame), then a reconnect: the snapshot alone gives what a fresh query gives, whatever the old
/// socket held.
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
        // One commit: n1 moves to the other author (an update with the author's node), and a comment of n1 comes
        // (no frame: the server keeps no node).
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
            model.apply("s", &frame);
            let done = frame["t"] == "commit" && frame["seq"] == seq;
            frames.push(frame);
            if done {
                break;
            }
        }
        if frames.last().is_some_and(|frame| frame["t"] == "commit") {
            // Every cut point of this commit was tried; the root follows it.
            assert_eq!(frames.len(), 2, "{frames:?}");
            assert_eq!(frames[0]["expanded"][0]["path"], "author", "{frames:?}");
            assert_eq!(model.root, fresh(&server).root);
            break;
        }
        cuts += 1;
        drop(client);
    }
    assert!(cuts >= 1, "a cut after the change frame, before the commit frame");
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    client.send(sub).await;
    let mut model = ExpandModel::default();
    model.apply("s", &client.next().await);
    assert_eq!(model, fresh(&server));
}
