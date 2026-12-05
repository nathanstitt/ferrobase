//! A test server and a WebSocket test client. Compiled only with the `test-support` feature.
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    future::IntoFuture,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicI64, Ordering},
    },
    time::Duration,
};

/// A fixed ULID for a short name: the id of a row or a user in a test.
pub use ferrobase_data::test_id;
use ferrobase_data::{
    Clock, CollectionName, Database, Expr, Extent, Group, HooksFactory, Op, Options, OrderTerm, PackageName, QueryError, Scalar, Schema,
    SystemClock, User, WriteError, condition_from_str,
};
use ferrobase_migrate::{create_statements, run_statements};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::net::TcpStream;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async, tungstenite::Message};

use crate::{
    limits::{HubConfig, Limits},
    protocol::PROTOCOL_VERSION,
    server::{Hub, router},
};

const TIME_LIMIT: Duration = Duration::from_secs(2);

/// The name that [`test_id`] made `id` of: the bytes of the hex digits after the first `0`, up to the padding.
///
/// # Panics
///
/// When `id` is not a test id: its digits are not hex, or its bytes are not UTF-8.
#[must_use]
pub fn name_of(id: &str) -> String {
    let bytes: Vec<u8> =
        (1..id.len() - 1).step_by(2).map(|at| u8::from_str_radix(&id[at..at + 2], 16).unwrap()).take_while(|byte| *byte != 0).collect();
    String::from_utf8(bytes).unwrap()
}

/// A server on a free port of 127.0.0.1, with its database in a temporary directory that lives as long as it.
pub struct TestServer {
    /// The port.
    pub port: u16,
    /// The hub, to look at its connections.
    pub hub: Arc<Hub>,
    /// The database, to change it outside the protocol (with `Database::with_writer`).
    pub database: Arc<Database>,
    /// The task that accepts connections.
    serve: tokio::task::JoinHandle<std::io::Result<()>>,
    /// What `restart` needs to open the database again; none for `serve_again`.
    reopen: Option<Reopen>,
    _dir: tempfile::TempDir,
}

/// The settings of a test server's database, kept for `TestServer::restart`.
struct Reopen {
    schema_json: String,
    /// The hub's limits at the start: a restart keeps them (an aggregate interval of 0, for example).
    limits: Limits,
    clock: Arc<dyn Clock>,
    tombstone_retention: Duration,
}

/// A clock for the writer that moves only when the test moves it, in milliseconds since the Unix epoch.
#[derive(Debug, Clone, Default)]
pub struct TestClock(Arc<AtomicI64>);

impl TestClock {
    /// A clock at `ms`.
    #[must_use]
    pub fn at(ms: i64) -> TestClock {
        TestClock(Arc::new(AtomicI64::new(ms)))
    }

    /// Moves the clock forward by `by`.
    pub fn advance(&self, by: Duration) {
        self.0.fetch_add(i64::try_from(by.as_millis()).expect("a test duration fits i64"), Ordering::SeqCst);
    }
}

impl Clock for TestClock {
    fn now_ms(&self) -> i64 {
        self.0.load(Ordering::SeqCst)
    }
}

impl TestServer {
    /// Adds users with the default role `member` to `users`, as `--dev-user <id>` does for the real server. Raw SQL on the writer: no commit goes out.
    pub fn add_users(&self, ids: &[String]) {
        let ids = ids.to_vec();
        self.database
            .with_writer(move |conn| {
                for id in ids {
                    conn.execute("INSERT INTO users (id) VALUES (?1)", [id]).unwrap();
                }
            })
            .unwrap();
    }

    /// Adds a user with a role to `users`, as `--dev-user <id>:<role>` does. Raw SQL on the writer: no commit goes out.
    pub fn add_user_with_role(&self, id: &str, role: &str) {
        let (id, role) = (id.to_string(), role.to_string());
        self.database.with_writer(move |conn| conn.execute("INSERT INTO users (id, role) VALUES (?1, ?2)", [id, role]).unwrap()).unwrap();
    }

    /// Writes a batch as `user`, straight through the database: `ops` is the `ops` array of a `write`
    /// frame. It blocks the calling thread until the commit, so a test on a current-thread runtime can
    /// make several commits before any connection task runs. The commit goes out to the hub as any other.
    ///
    /// # Panics
    ///
    /// When `ops` is not an array of write operations.
    ///
    /// # Errors
    ///
    /// The write's error, such as `rule_denied`.
    pub fn write_as(&self, user: &User, ops: Value) -> Result<u64, WriteError> {
        let ops: Vec<crate::protocol::WriteOp> = serde_json::from_value(ops).unwrap();
        let ops: Vec<Op> = ops.into_iter().map(|op| Op::try_from(op).unwrap()).collect();
        self.database.write(user, ops)
    }

    /// The rows of a new snapshot of `address` for `user` with the JSON `filter`, as JSON by `id`: what a
    /// client must hold for that subscription.
    ///
    /// # Panics
    ///
    /// When the address or the filter does not parse.
    ///
    /// # Errors
    ///
    /// The query's error, such as `too_many_rows`.
    pub fn rows_of(&self, user: &User, address: &str, filter: &Value) -> Result<BTreeMap<String, Value>, QueryError> {
        let collection = CollectionName::parse(address).unwrap();
        let filter = filter_of(filter);
        let snapshot = self.database.query(user, &collection, filter.as_ref())?;
        Ok(snapshot.rows.into_iter().map(|row| (id_of(&row_json(&row)), row_json(&row))).collect())
    }

    /// The rows of a new ordered window of `address` for `user`, in the window's order, as JSON: the
    /// JSON `filter`, the `orderBy` JSON `order`, and the end value `until` (the `value` of a snapshot's
    /// `until`; `None` for an open window). What a client must hold for an ordered subscription whose
    /// snapshot had this `until`.
    ///
    /// # Panics
    ///
    /// When the address, the filter, the order or the end value does not parse.
    ///
    /// # Errors
    ///
    /// The query's error, such as `too_many_rows`.
    pub fn window_rows_of(
        &self,
        user: &User,
        address: &str,
        filter: &Value,
        order: &Value,
        until: Option<&Value>,
    ) -> Result<Vec<Value>, QueryError> {
        let collection = CollectionName::parse(address).unwrap();
        let filter = filter_of(filter);
        let order: Vec<OrderTerm> = serde_json::from_value(order.clone()).unwrap();
        let extent = match until {
            Some(value) => Extent::Until(serde_json::from_value::<Scalar>(value.clone()).unwrap()),
            None => Extent::All,
        };
        let snapshot = self.database.query_ordered(user, &collection, filter.as_ref(), &order, &extent)?;
        Ok(snapshot.rows.iter().map(row_json).collect())
    }
}

/// The filter of a test, `null` for none. It is read from its text, as the server reads a frame: the
/// test built it with `json!`, which keeps only the last entry of a duplicate key, so a duplicate never
/// reaches this reader.
fn filter_of(filter: &Value) -> Option<Expr> {
    (!filter.is_null()).then(|| condition_from_str(&filter.to_string()).unwrap())
}

fn row_json(row: &ferrobase_data::Row) -> Value {
    serde_json::to_value(row).unwrap()
}

fn id_of(row: &Value) -> String {
    row["id"].as_str().expect("a row has a text id").to_string()
}

/// A compiled schema of the package `notes` with a dependent collection, for the tests of its change
/// feed. `notes` is readable through membership: a note is visible to a user who has a `members` row
/// for the note's project. A user reads the own `members` rows. An `admin` creates and deletes projects
/// and creates and deletes members; a member of a project creates, updates (in the old and in the new
/// project) and deletes its notes. A project's delete cascades to its members and notes, and sets the
/// `origin` of a note that names it to null.
///
/// `threads` is dependent on itself: a row is readable by a user who has a row of the same `thread`. Every
/// user creates and deletes rows.
pub const PROJECTS_SCHEMA: &str = r#"{
    "formatVersion": 3,
    "collections": {
        "projects": {
            "fields": { "name": { "type": "text", "required": false } },
            "indexes": [],
            "rules": {
                "read": {},
                "create": { "_user": { "role": { "_eq": "admin" } } },
                "update": null,
                "delete": { "_user": { "role": { "_eq": "admin" } } }
            }
        },
        "members": {
            "fields": {
                "project": { "type": "relation", "target": "projects", "onDelete": "cascade", "required": true },
                "user": { "type": "text", "required": true }
            },
            "indexes": [{ "fields": ["project"], "unique": false }],
            "rules": {
                "read": { "user": { "_eq": { "_user": "id" } } },
                "create": { "_user": { "role": { "_eq": "admin" } } },
                "update": null,
                "delete": { "_user": { "role": { "_eq": "admin" } } }
            }
        },
        "notes": {
            "fields": {
                "project": { "type": "relation", "target": "projects", "onDelete": "cascade", "required": true },
                "title": { "type": "text", "required": true },
                "owner": { "type": "text", "required": true },
                "origin": { "type": "relation", "target": "projects", "onDelete": "setNull", "required": false }
            },
            "indexes": [{ "fields": ["project"], "unique": false }],
            "rules": {
                "read": { "_exists": { "_collection": "members", "_on": { "project": { "_field": "project" }, "user": { "_user": "id" } } } },
                "create": { "_exists": { "_collection": "members", "_on": { "project": { "_field": "project" }, "user": { "_user": "id" } } } },
                "update": { "_exists": { "_collection": "members", "_on": { "project": { "_field": "project" }, "user": { "_user": "id" } } } },
                "delete": { "_exists": { "_collection": "members", "_on": { "project": { "_field": "project" }, "user": { "_user": "id" } } } }
            }
        },
        "threads": {
            "fields": { "thread": { "type": "text", "required": true }, "user": { "type": "text", "required": true } },
            "indexes": [],
            "rules": {
                "read": { "_exists": { "_collection": "threads", "_on": { "thread": { "_field": "thread" }, "user": { "_user": "id" } } } },
                "create": {},
                "update": null,
                "delete": {}
            }
        }
    }
}"#;

/// The last sequence number at which a row of each id was deleted, as the test that writes records it
/// (after the commit, before its next write). Ids of different collections must differ.
pub type Deletes = Arc<Mutex<BTreeMap<String, u64>>>;

/// The rows that one connection holds for each of its subscriptions, built from the server's frames as
/// the client's `subset-rows` builds them: a snapshot replaces the rows, a delta upserts its rows and
/// removes its deletes (a delete of a row that is not held does nothing), an insert adds, an update
/// replaces (or adds), a delete removes, and an `error` with a subscription's id releases its rows.
///
/// It also checks the order of the frames: the sequence number of `change` and `commit` frames never
/// goes down; a subscription gets no change at or below the number of its snapshot or delta; an insert never comes for a
/// row that is held; an update never carries a `_version` lower than the held copy's (a row never goes
/// back in time, also inside a burst of commits), unless a row of that id was deleted after the copy came
/// (`deletes`): a row made again with the same id starts at `_version` 1, and one query can read it in
/// place of the delete. An update of a row that is not held and a delete of a row that is not held are
/// counted (the real client takes the first as an insert and ignores the second).
#[derive(Debug, Default)]
pub struct Held {
    /// The rows of each live subscription, as JSON by `id`.
    pub subs: BTreeMap<String, BTreeMap<String, Value>>,
    /// The subscriptions that ended with an `error`, with its code.
    pub ended: BTreeMap<String, String>,
    /// The number of `update` frames for a row that the subscription did not hold.
    pub unknown_updates: usize,
    /// The number of `delete` frames for a row that the subscription did not hold.
    pub unknown_deletes: usize,
    /// The deletes that the test has made, shared with the test's writer; empty when the test deletes nothing.
    pub deletes: Deletes,
    /// For each (sub, id) that is held: the seq of the frame that brought the copy.
    held_since: BTreeMap<(String, String), u64>,
    snapshot_seqs: BTreeMap<String, u64>,
    /// The seq of the last `change` or `commit` frame.
    last_seq: u64,
    last_commit: u64,
    /// The seq of the changes since the last `commit` frame.
    change_seq: Option<u64>,
    /// The client's one number for each subscription (spec section 8): the seq of its snapshot or delta,
    /// raised by each later `commit` frame on the connection that answered it.
    applied: BTreeMap<String, u64>,
    /// The end of each ordered subscription as its last snapshot gave it (`None` for an open window).
    ends: BTreeMap<String, Option<Value>>,
    /// The subscriptions whose answer came on the current connection.
    answered: BTreeSet<String>,
}

impl Held {
    /// A model client that reads the test's deletes from `deletes`.
    #[must_use]
    pub fn with_deletes(deletes: Deletes) -> Held {
        Held { deletes, ..Held::default() }
    }

    /// Starts a new connection: the rows and the numbers stay (a `delta` applies to them, a `snapshot`
    /// replaces them). The order rules start again, as they are rules of one connection: the changes of a
    /// commit whose `commit` frame did not come are forgotten, and no subscription has its answer yet.
    pub fn reconnect(&mut self) {
        self.change_seq = None;
        self.last_seq = 0;
        self.last_commit = 0;
        self.snapshot_seqs.clear();
        self.answered.clear();
    }

    /// The number that the client sends as `since` for `sub` after a reconnect: the last commit that it
    /// applied for it, or none before its first answer.
    #[must_use]
    pub fn applied(&self, sub: &str) -> Option<u64> {
        self.applied.get(sub).copied()
    }

    /// The end of the window of the ordered subscription `sub` from its last snapshot: `Some(None)` for an
    /// open window, `None` before its first snapshot.
    #[must_use]
    pub fn window_end(&self, sub: &str) -> Option<Option<&Value>> {
        self.ends.get(sub).map(Option::as_ref)
    }

    /// Forgets the numbers of every subscription, as the client does on a `ready` with `resumed: false`.
    pub fn forget_numbers(&mut self) {
        self.applied.clear();
    }

    /// Applies one frame from the server.
    ///
    /// # Panics
    ///
    /// When the frame breaks an order rule of the protocol (see the type).
    pub fn apply(&mut self, message: &Value) {
        let sub = message["sub"].as_str().map(str::to_string);
        match message["t"].as_str() {
            Some("snapshot") => {
                let sub = sub.expect("a snapshot has a sub");
                let rows: BTreeMap<String, Value> =
                    message["rows"].as_array().expect("a snapshot has rows").iter().map(|row| (id_of(row), row.clone())).collect();
                let seq = message["seq"].as_u64().expect("a snapshot has a seq");
                self.snapshot_seqs.insert(sub.clone(), seq);
                self.applied.insert(sub.clone(), seq);
                self.answered.insert(sub.clone());
                self.ends.insert(sub.clone(), message.get("until").map(|until| until["value"].clone()));
                self.held_since.retain(|(held_sub, _), _| *held_sub != sub);
                self.held_since.extend(rows.keys().map(|id| ((sub.clone(), id.clone()), seq)));
                self.subs.insert(sub, rows);
            }
            Some("delta") => {
                let sub = sub.expect("a delta has a sub");
                let seq = message["seq"].as_u64().expect("a delta has a seq");
                let since = message["since"].as_u64().expect("a delta has a since");
                assert!(since <= seq, "a delta from {since} to {seq}: {message}");
                let rows = message["rows"].as_array().expect("a delta has rows");
                let deletes = message["deletes"].as_array().expect("a delta has deletes");
                let ids: Vec<String> = rows.iter().map(id_of).collect();
                assert!(ids.windows(2).all(|pair| pair[0] < pair[1]), "the rows of a delta come in id order: {message}");
                let deleted: Vec<&str> = deletes.iter().map(|id| id.as_str().expect("a delete is an id")).collect();
                assert!(deleted.iter().all(|id| !ids.iter().any(|row| row == id)), "an id is a row and a delete: {message}");
                self.snapshot_seqs.insert(sub.clone(), seq);
                self.applied.insert(sub.clone(), seq);
                self.answered.insert(sub.clone());
                let held = self.subs.entry(sub.clone()).or_default();
                for row in rows {
                    held.insert(id_of(row), row.clone());
                    self.held_since.insert((sub.clone(), id_of(row)), seq);
                }
                for id in deleted {
                    held.remove(id);
                    self.held_since.remove(&(sub.clone(), id.to_string()));
                }
            }
            Some("change") => {
                let sub = sub.expect("a change has a sub");
                let seq = message["seq"].as_u64().expect("a change has a seq");
                assert!(seq >= self.last_seq, "a change of seq {seq} after a frame of seq {}: {message}", self.last_seq);
                assert!(seq > self.last_commit, "a change of seq {seq} after the commit of seq {}: {message}", self.last_commit);
                assert!(self.change_seq.is_none_or(|first| first == seq), "changes of two seqs before one commit: {message}");
                self.change_seq = Some(seq);
                self.last_seq = seq;
                let snapshot_seq =
                    self.snapshot_seqs.get(&sub).copied().unwrap_or_else(|| panic!("a change before the snapshot: {message}"));
                assert!(seq > snapshot_seq, "a change at or below the snapshot's seq {snapshot_seq}: {message}");
                let rows = self.subs.get_mut(&sub).unwrap_or_else(|| panic!("a change for a subscription that is not live: {message}"));
                match message["event"].as_str() {
                    Some("insert") => {
                        let row = &message["row"];
                        assert!(rows.insert(id_of(row), row.clone()).is_none(), "an insert of a row that is held: {message}");
                        self.held_since.insert((sub, id_of(row)), seq);
                    }
                    Some("update") => {
                        let row = &message["row"];
                        let id = id_of(row);
                        if let Some(old) = rows.get(&id) {
                            let (before, after) = (old["_version"].as_u64(), row["_version"].as_u64());
                            let since = self.held_since.get(&(sub.clone(), id.clone())).copied().unwrap_or_default();
                            let deleted = self.deletes.lock().unwrap().get(&id).copied();
                            assert!(
                                after >= before || deleted.is_some_and(|deleted| deleted > since),
                                "an update back in time, from _version {before:?} (held since seq {since}) to {after:?}, last delete {deleted:?}: {message}"
                            );
                        }
                        if rows.insert(id.clone(), row.clone()).is_none() {
                            self.unknown_updates += 1;
                        }
                        self.held_since.insert((sub, id), seq);
                    }
                    Some("delete") => {
                        let id = message["id"].as_str().expect("a delete has an id");
                        if rows.remove(id).is_none() {
                            self.unknown_deletes += 1;
                        }
                        self.held_since.remove(&(sub, id.to_string()));
                    }
                    _ => panic!("an unknown event: {message}"),
                }
            }
            Some("commit") => {
                let seq = message["seq"].as_u64().expect("a commit has a seq");
                assert!(seq > self.last_commit, "a commit of seq {seq} after the commit of seq {}", self.last_commit);
                assert!(seq >= self.last_seq, "a commit of seq {seq} after a change of seq {}", self.last_seq);
                if let Some(change_seq) = self.change_seq.take() {
                    assert_eq!(change_seq, seq, "the changes before the commit of seq {seq} carry seq {change_seq}");
                }
                self.last_commit = seq;
                self.last_seq = seq;
                // Every change of this commit came before this frame.
                for sub in &self.answered {
                    if let Some(applied) = self.applied.get_mut(sub) {
                        *applied = (*applied).max(seq);
                    }
                }
            }
            Some("error") => {
                if let Some(id) = message["id"].as_str()
                    && self.subs.remove(id).is_some()
                {
                    self.applied.remove(id);
                    self.ends.remove(id);
                    self.answered.remove(id);
                    self.ended.insert(id.to_string(), message["code"].as_str().unwrap_or_default().to_string());
                }
            }
            _ => {}
        }
    }
}

/// The rows that a client holds for ONE subscription with `expand` (spec sections 6.4, 6.5 and 7.2): the root
/// rows, and for each node (by `path`) its rows and its capped parents. It is built from the server's frames:
/// a `snapshot` replaces the root and every node; a `change` without `path` changes the root, one with `path`
/// changes that node; a `cap` sets or clears a capped parent. A parent that leaves its parent holder is not
/// capped any more (the server sends no `cap` frame for it): the model drops such marks at each `commit`.
///
/// It checks the rules of the frames: a node `insert` never comes for a row that the node holds, an `update`
/// and a `delete` only for a row that it holds; a `cap` changes the mark; no frame names a path that the
/// snapshot did not have.
///
/// [`ExpandModel::fresh`] gives what a client must hold: a new evaluation (`Database::query_expanded`) for the
/// user. Compare the two with `assert_eq!` after each `commit` frame.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExpandModel {
    /// The root rows, as JSON by `id`.
    pub root: BTreeMap<String, Value>,
    /// The nodes, by path.
    pub nodes: BTreeMap<String, ModelNode>,
}

/// The rows of one node of an [`ExpandModel`] and its capped parents.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ModelNode {
    /// The rows, as JSON by `id`.
    pub rows: BTreeMap<String, Value>,
    /// The capped parents (always empty for a forward node).
    pub capped: BTreeSet<String>,
}

/// The path of the holder that a node's parent rows are in: the path without its last segment, or `None` for the root.
fn parent_path(path: &str) -> Option<&str> {
    path.rsplit_once('.').map(|(parent, _)| parent)
}

impl ExpandModel {
    /// Applies one frame of the server, when it is for `sub` (or a `commit`); other frames are ignored.
    ///
    /// # Panics
    ///
    /// When the frame breaks a rule of the type's list.
    pub fn apply(&mut self, sub: &str, frame: &Value) {
        if frame["t"] == "commit" {
            self.drop_marks_of_gone_parents();
            return;
        }
        // An `error` names its subscription in `id`; every other frame of a subscription in `sub`.
        let named = if frame["t"] == "error" { &frame["id"] } else { &frame["sub"] };
        if named != sub {
            return;
        }
        match frame["t"].as_str() {
            Some("snapshot") => {
                let by_id = |rows: &Value| -> BTreeMap<String, Value> {
                    rows.as_array().expect("rows are a list").iter().map(|row| (id_of(row), row.clone())).collect()
                };
                self.root = by_id(&frame["rows"]);
                self.nodes = frame["expanded"]
                    .as_array()
                    .expect("a snapshot of a sub with expand has expanded")
                    .iter()
                    .map(|node| {
                        let capped = node.get("capped").map_or_else(BTreeSet::new, |capped| {
                            capped.as_array().expect("capped is a list").iter().map(|id| id.as_str().expect("an id").to_string()).collect()
                        });
                        (node["path"].as_str().expect("a node has a path").to_string(), ModelNode { rows: by_id(&node["rows"]), capped })
                    })
                    .collect();
            }
            Some("change") => {
                let rows = match frame["path"].as_str() {
                    None => &mut self.root,
                    Some(path) => &mut self.nodes.get_mut(path).unwrap_or_else(|| panic!("a change of an unknown path: {frame}")).rows,
                };
                match frame["event"].as_str() {
                    Some("insert") => {
                        let row = &frame["row"];
                        let held = rows.insert(id_of(row), row.clone());
                        assert!(held.is_none() || frame.get("path").is_none(), "a node insert of a row that the node holds: {frame}");
                    }
                    Some("update") => {
                        let row = &frame["row"];
                        let held = rows.insert(id_of(row), row.clone());
                        assert!(
                            held.is_some() || frame.get("path").is_none(),
                            "a node update of a row that the node does not hold: {frame}"
                        );
                    }
                    Some("delete") => {
                        let held = rows.remove(frame["id"].as_str().expect("a delete has an id"));
                        assert!(
                            held.is_some() || frame.get("path").is_none(),
                            "a node delete of a row that the node does not hold: {frame}"
                        );
                    }
                    _ => panic!("an unknown event: {frame}"),
                }
            }
            Some("cap") => {
                let path = frame["path"].as_str().expect("a cap has a path");
                // The parent can come later in the same commit: the frames of the deepest node come first.
                let parent = frame["parent"].as_str().expect("a cap has a parent").to_string();
                let node = self.nodes.get_mut(path).unwrap_or_else(|| panic!("a cap of an unknown path: {frame}"));
                let changed = if frame["capped"] == true { node.capped.insert(parent) } else { node.capped.remove(&parent) };
                assert!(changed, "a cap that does not change the mark: {frame}");
            }
            Some("error") => {
                *self = ExpandModel::default();
            }
            _ => {}
        }
    }

    fn drop_marks_of_gone_parents(&mut self) {
        let paths: Vec<String> = self.nodes.keys().cloned().collect();
        for path in paths {
            let parents: BTreeSet<String> = match parent_path(&path) {
                None => self.root.keys().cloned().collect(),
                Some(parent_path) => self.nodes.get(parent_path).map(|node| node.rows.keys().cloned().collect()).unwrap_or_default(),
            };
            if let Some(node) = self.nodes.get_mut(&path) {
                node.capped.retain(|parent| parents.contains(parent));
            }
        }
    }

    /// What a client must hold for a subscription of `address` for `user` with the JSON `filter`, the
    /// optional ordered window (`orderBy` JSON and the `Extent` that its snapshot fixed), the `expand`
    /// paths and the cap: a new `Database::query_expanded`, keyed as the model is.
    ///
    /// # Panics
    ///
    /// When an argument does not parse or the query fails.
    #[must_use]
    pub fn fresh(
        database: &Database,
        user: &User,
        address: &str,
        filter: &Value,
        window: Option<(&Value, Extent)>,
        paths: &[&str],
        cap: usize,
    ) -> ExpandModel {
        ExpandModel::try_fresh(database, user, address, filter, window, paths, cap).unwrap()
    }

    /// As [`ExpandModel::fresh`], with the query's refusal (such as `too_many_rows`) as the error.
    ///
    /// # Panics
    ///
    /// When an argument does not parse or a path is refused.
    ///
    /// # Errors
    ///
    /// The error of `Database::query_expanded`.
    pub fn try_fresh(
        database: &Database,
        user: &User,
        address: &str,
        filter: &Value,
        window: Option<(&Value, Extent)>,
        paths: &[&str],
        cap: usize,
    ) -> Result<ExpandModel, QueryError> {
        let collection = CollectionName::parse(address).unwrap();
        let filter = filter_of(filter);
        let paths: Vec<String> = paths.iter().map(ToString::to_string).collect();
        let plan = database.schema().expand_plan(&collection, &paths).unwrap();
        let order: Option<(Vec<OrderTerm>, Extent)> =
            window.map(|(order, extent)| (serde_json::from_value(order.clone()).unwrap(), extent));
        let order_ref = order.as_ref().map(|(terms, extent)| (terms.as_slice(), extent));
        let answer = database.query_expanded(user, &collection, filter.as_ref(), order_ref, &plan, cap)?;
        let by_id = |rows: &[ferrobase_data::Row]| -> BTreeMap<String, Value> {
            rows.iter().map(|row| (id_of(&row_json(row)), row_json(row))).collect()
        };
        Ok(ExpandModel {
            root: by_id(&answer.rows),
            // A node that the answer left out (spec section 10.4) has no entry, as in the snapshot frame.
            nodes: answer
                .nodes
                .iter()
                .map(|rows| {
                    let capped = rows.capped.iter().map(ToString::to_string).collect();
                    (plan.nodes()[rows.node].path.clone(), ModelNode { rows: by_id(&rows.rows), capped })
                })
                .collect(),
        })
    }
}

/// The groups that one connection holds for each of its live aggregates, built from the server's frames as
/// the client's `ferrobaseAggregate` builds them: an `aggSnapshot` replaces the groups of its aggregate, an
/// `aggChange` upserts its groups and removes the keys of its deletes, and an `error` with an aggregate's id
/// ends the aggregate (its groups stay, as the client keeps them).
///
/// It also checks the rules of the protocol for one aggregate: an `aggChange` comes only after the
/// aggregate's `aggSnapshot` on the same connection; the `seq` of the frames of one aggregate on one
/// connection never goes down, and that of an `aggChange` rises; a delete names a group that is held; no frame
/// comes for an aggregate after its `error`.
#[derive(Debug, Default)]
pub struct HeldAggregates {
    /// The groups of each aggregate: the JSON text of the group's key to the JSON object of its values.
    pub groups: BTreeMap<String, BTreeMap<String, Value>>,
    /// The aggregates that ended with an `error`, with its code.
    pub ended: BTreeMap<String, String>,
    /// The `seq` of the last `aggSnapshot` or `aggChange` of each aggregate on the current connection.
    seqs: BTreeMap<String, u64>,
}

impl HeldAggregates {
    /// Starts a new connection: the groups stay until the new `aggSnapshot` replaces them; the order rules
    /// start again, as they are rules of one connection.
    pub fn reconnect(&mut self) {
        self.seqs.clear();
    }

    /// The `seq` of the last `aggSnapshot` or `aggChange` of `agg` on the current connection.
    #[must_use]
    pub fn seq(&self, agg: &str) -> Option<u64> {
        self.seqs.get(agg).copied()
    }

    /// Applies one frame of the server; returns the id of the aggregate that it was for (`None` for a frame
    /// that is not an aggregate's: an `error` with no id or the id of no aggregate that `agg` names).
    ///
    /// # Panics
    ///
    /// When the frame breaks a rule of the type's list.
    pub fn apply(&mut self, frame: &Value) -> Option<String> {
        let kind = frame["t"].as_str();
        let id = match kind {
            Some("aggSnapshot" | "aggChange") => frame["agg"].as_str().expect("an aggregate frame has an agg").to_string(),
            Some("error") => frame["id"].as_str()?.to_string(),
            _ => return None,
        };
        assert!(!self.ended.contains_key(&id), "a frame for the aggregate {id} after its error: {frame}");
        let key = |group: &Value| group["key"].to_string();
        match kind {
            Some("aggSnapshot") => {
                let seq = frame["seq"].as_u64().expect("an aggSnapshot has a seq");
                assert!(
                    self.seqs.get(&id).is_none_or(|last| *last <= seq),
                    "an aggSnapshot of seq {seq} after a frame of a higher seq: {frame}"
                );
                let groups = frame["groups"].as_array().expect("an aggSnapshot has groups");
                self.groups.insert(id.clone(), groups.iter().map(|group| (key(group), group["values"].clone())).collect());
                self.seqs.insert(id.clone(), seq);
            }
            Some("aggChange") => {
                let seq = frame["seq"].as_u64().expect("an aggChange has a seq");
                let last = self.seqs.get(&id).copied().unwrap_or_else(|| panic!("an aggChange before the aggSnapshot of {id}: {frame}"));
                assert!(seq > last, "an aggChange of seq {seq} after a frame of seq {last} for {id}: {frame}");
                let held = self.groups.entry(id.clone()).or_default();
                for group in frame["upserts"].as_array().expect("an aggChange has upserts") {
                    held.insert(key(group), group["values"].clone());
                }
                for deleted in frame["deletes"].as_array().expect("an aggChange has deletes") {
                    assert!(held.remove(&deleted.to_string()).is_some(), "a delete of a group that {id} does not hold: {frame}");
                }
                self.seqs.insert(id.clone(), seq);
            }
            _ => {
                if !self.groups.contains_key(&id) && !self.seqs.contains_key(&id) {
                    // The error of something else: a subscription or a write.
                    return None;
                }
                self.ended.insert(id.clone(), frame["code"].as_str().unwrap_or_default().to_string());
            }
        }
        Some(id)
    }

    /// Marks `agg` as an aggregate of this connection whose `agg` was sent: an `error` with its id ends it,
    /// also before its first `aggSnapshot`.
    pub fn sent(&mut self, agg: &str) {
        self.groups.entry(agg.to_string()).or_default();
    }

    /// The groups that `agg` holds, as groups of the data layer, in no order.
    ///
    /// # Panics
    ///
    /// When a held key or value is not a scalar.
    #[must_use]
    pub fn groups_of(&self, agg: &str) -> Vec<Group> {
        let Some(held) = self.groups.get(agg) else { return Vec::new() };
        held.iter()
            .map(|(key, values)| Group {
                key: serde_json::from_str(key).expect("a held key is a JSON array of scalars"),
                values: serde_json::from_value(values.clone()).expect("held values are scalars by name"),
            })
            .collect()
    }
}

/// The package of the test server's schema: its collections have the addresses `notes/<collection>`.
pub const PACKAGE: &str = "notes";

/// The compiled core schema: the `users` collection, with its `role`. It must equal `crates/ferrobase/core/schema.compiled.json`;
/// a test of the `ferrobase` crate compares them.
pub const CORE_SCHEMA: &str = r#"{"formatVersion":3,"collections":{"users":{"fields":{"role":{"type":"text","required":true,"default":"member"}},"indexes":[],"rules":{"read":{"id":{"_eq":{"_user":"id"}}},"create":null,"update":null,"delete":null}}}}"#;

/// The names of the users that the test server has in `users`, as `--dev-user` gives them to the real
/// server. The id of each is [`test_id`] of its name.
pub const USERS: [&str; 2] = ["alice", "bob"];

/// Serves a new database on a free port. `schema_json` is the compiled schema of the package `notes`;
/// the server's schema is it merged with the core schema. The tables are made by the canonical DDL
/// of `ferrobase-migrate`, and `users` holds [`USERS`].
pub async fn start(schema_json: &str, hooks: HooksFactory) -> TestServer {
    start_with_hub(schema_json, hooks, Hub::new(), TEST_SCHEMA_VERSION).await
}

/// The schema version that `start` gives the hub. The real server computes it (a hash); a test server needs a fixed one.
pub const TEST_SCHEMA_VERSION: &str = "00112233445566778899aabbccddeeff";

/// Like `start`, with the schema version `schema_version` for the hub.
pub async fn start_with_schema_version(schema_json: &str, hooks: HooksFactory, schema_version: &str) -> TestServer {
    start_with_hub(schema_json, hooks, Hub::new(), schema_version).await
}

/// Like `start`, with a hub whose connections buffer at most `commits` commits each.
pub async fn start_with_commit_buffer(schema_json: &str, hooks: HooksFactory, commits: usize) -> TestServer {
    start_with_hub(schema_json, hooks, Hub::with_commit_buffer(commits), TEST_SCHEMA_VERSION).await
}

/// Like `start`, with a hub whose change-feed queries run at most `feed_queries` at a time.
pub async fn start_with_feed_permits(schema_json: &str, hooks: HooksFactory, feed_queries: usize) -> TestServer {
    start_with_hub(schema_json, hooks, Hub::with_limits(crate::server::COMMIT_BUFFER, feed_queries), TEST_SCHEMA_VERSION).await
}

/// Like `start`, with a hub whose queries of `sub` run at most `sub_queries` at a time.
pub async fn start_with_sub_queries(schema_json: &str, hooks: HooksFactory, sub_queries: usize) -> TestServer {
    start_with_hub(schema_json, hooks, Hub::with_sub_queries(sub_queries), TEST_SCHEMA_VERSION).await
}

/// Like `start`, with a hub of this configuration. The database keeps write keys for `config.write_key_retention`.
pub async fn start_with_config(schema_json: &str, hooks: HooksFactory, config: HubConfig) -> TestServer {
    let retention = config.write_key_retention;
    start_with_options(schema_json, hooks, Hub::with_config(config), TEST_SCHEMA_VERSION, retention, Arc::new(SystemClock), None).await
}

/// Like `start`, with a hub whose dirty aggregates run again `interval` after their last query
/// (`Limits::aggregate_interval`). `Duration::ZERO` runs them at the first free turn of the connection's loop.
pub async fn start_with_aggregate_interval(schema_json: &str, hooks: HooksFactory, interval: Duration) -> TestServer {
    let limits = Limits { aggregate_interval: interval, ..Limits::default() };
    start_with_config(schema_json, hooks, HubConfig { limits, ..HubConfig::default() }).await
}

/// Like `start`, with a hub whose back-relation nodes keep at most `cap` children for each parent
/// (`Limits::back_relation_rows`).
pub async fn start_with_back_relation_rows(schema_json: &str, hooks: HooksFactory, cap: usize) -> TestServer {
    let limits = Limits { back_relation_rows: cap, ..Limits::default() };
    start_with_config(schema_json, hooks, HubConfig { limits, ..HubConfig::default() }).await
}

/// Like `start`, with the writer's clock `clock` and the tombstone retention `tombstone_retention`, for a
/// test of the trim. [`TestServer::restart`] opens the database again with the same settings.
pub async fn start_with_clock(schema_json: &str, hooks: HooksFactory, clock: TestClock, tombstone_retention: Duration) -> TestServer {
    let retention = ferrobase_data::DEFAULT_WRITE_KEY_RETENTION;
    start_with_options(schema_json, hooks, Hub::new(), TEST_SCHEMA_VERSION, retention, Arc::new(clock), Some(tombstone_retention)).await
}

async fn start_with_hub(schema_json: &str, hooks: HooksFactory, hub: Arc<Hub>, schema_version: &str) -> TestServer {
    let retention = ferrobase_data::DEFAULT_WRITE_KEY_RETENTION;
    start_with_options(schema_json, hooks, hub, schema_version, retention, Arc::new(SystemClock), None).await
}

/// The server's schema: `schema_json` as the package `notes`, merged with the core schema.
fn test_schema(schema_json: &str) -> Schema {
    let mut schema = Schema::from_compiled(&PackageName::core(), CORE_SCHEMA).unwrap();
    schema.merge(Schema::from_compiled(&PackageName::parse(PACKAGE).unwrap(), schema_json).unwrap()).unwrap();
    schema
}

/// Accepts connections for `hub` on a free port.
async fn listen(hub: &Arc<Hub>) -> (u16, tokio::task::JoinHandle<std::io::Result<()>>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    (port, tokio::spawn(axum::serve(listener, router(hub.clone())).into_future()))
}

async fn start_with_options(
    schema_json: &str,
    hooks: HooksFactory,
    hub: Arc<Hub>,
    schema_version: &str,
    write_key_retention: Duration,
    clock: Arc<dyn Clock>,
    tombstone_retention: Option<Duration>,
) -> TestServer {
    let dir = tempfile::tempdir().unwrap();
    let tombstone_retention = tombstone_retention.unwrap_or(ferrobase_data::DEFAULT_TOMBSTONE_RETENTION);
    let options = Options { hooks, on_commit: hub.on_commit(), write_key_retention, tombstone_retention, clock: clock.clone() };
    let schema = test_schema(schema_json);
    let mut statements = Vec::new();
    for name in schema.collections.keys() {
        statements.extend(create_statements(&schema, &name.table()).unwrap());
    }
    let database = Database::open(&dir.path().join("data"), schema, options).unwrap();
    database
        .with_writer(move |conn| {
            run_statements(conn, &statements).unwrap();
            for user in USERS {
                conn.execute("INSERT INTO users (id) VALUES (?1)", [test_id(user)]).unwrap();
            }
        })
        .unwrap();
    let database = Arc::new(database);
    hub.attach(database.clone(), schema_version.to_string());
    let (port, serve) = listen(&hub).await;
    let reopen = Some(Reopen { schema_json: schema_json.to_string(), limits: hub.limits.clone(), clock, tombstone_retention });
    TestServer { port, hub, database, serve, reopen, _dir: dir }
}

impl TestServer {
    /// Serves the same database on another free port, through a new hub with the schema version
    /// `schema_version`. The new hub gets no commits (its `on_commit` is not the database's), so use it
    /// for `hello` and `ready` only.
    pub async fn serve_again(&self, schema_version: &str) -> TestServer {
        let hub = Hub::new();
        hub.attach(self.database.clone(), schema_version.to_string());
        let (port, serve) = listen(&hub).await;
        TestServer { port, hub, database: self.database.clone(), serve, reopen: None, _dir: tempfile::tempdir().unwrap() }
    }

    /// Copies the database to a new file in the server's temporary directory, as a backup that a restore
    /// by hand copies back (`restart` with `restore`). The copy is consistent: one `VACUUM INTO`.
    ///
    /// # Panics
    ///
    /// When the copy fails.
    pub fn backup(&self) -> PathBuf {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let path = self._dir.path().join(format!("backup-{}.sqlite", NEXT.fetch_add(1, Ordering::SeqCst)));
        let target = path.to_str().expect("a temporary path is UTF-8").to_string();
        self.database
            .with_writer(move |conn| {
                conn.execute("VACUUM INTO ?1", [&target]).unwrap();
                // `with_writer` sets its crash marker before the closure, so the copy holds it: a restore
                // would raise the horizon at the next open. A backup taken between two writes has none.
                conn.execute("ATTACH DATABASE ?1 AS backup", [&target]).unwrap();
                conn.execute("DELETE FROM backup._meta WHERE key = 'dirty'", []).unwrap();
                conn.execute("DETACH DATABASE backup", []).unwrap();
            })
            .unwrap();
        path
    }

    /// Stops the server and opens the same data directory again with a new hub of the schema version
    /// `schema_version` and the limits of the first start, on a new port, as a restart of the process does. With `restore`, the database file
    /// is replaced by that backup first, as an operator who restores a data directory by hand does. Every
    /// client must have dropped its socket before the call: the database closes only when no connection
    /// holds it.
    ///
    /// # Panics
    ///
    /// For a server of `serve_again`, when a connection does not end in 5 seconds, or when the database
    /// does not open again.
    pub async fn restart(self, schema_version: &str, restore: Option<PathBuf>) -> TestServer {
        let TestServer { hub, database, serve, reopen, _dir: dir, .. } = self;
        let reopen = reopen.expect("restart a server of start, not of serve_again");
        serve.abort();
        // A cancelled task gives a JoinError; nothing else is left to read from it.
        let _ = serve.await;
        drop(hub);
        // The tasks of the connections end when their clients have gone; the last one drops the database.
        let mut database = Some(database);
        let database = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                match Arc::try_unwrap(database.take().expect("the loop keeps the database")) {
                    Ok(database) => break database,
                    Err(shared) => {
                        database = Some(shared);
                        tokio::task::yield_now().await;
                    }
                }
            }
        })
        .await
        .expect("every connection ends after its client has gone");
        drop(database);
        let data = dir.path().join("data");
        if let Some(backup) = restore {
            for name in ["data.sqlite-wal", "data.sqlite-shm"] {
                let _ = std::fs::remove_file(data.join(name));
            }
            std::fs::copy(backup, data.join("data.sqlite")).unwrap();
        }
        let hub = Hub::with_config(HubConfig { limits: reopen.limits.clone(), ..HubConfig::default() });
        let options = Options {
            on_commit: hub.on_commit(),
            tombstone_retention: reopen.tombstone_retention,
            clock: reopen.clock.clone(),
            ..Options::default()
        };
        let database = Arc::new(Database::open(&data, test_schema(&reopen.schema_json), options).unwrap());
        hub.attach(database.clone(), schema_version.to_string());
        let (port, serve) = listen(&hub).await;
        TestServer { port, hub, database, serve, reopen: Some(reopen), _dir: dir }
    }
}

/// A write key that no other call of this function in the process gets: 32 hex characters.
pub fn fresh_key() -> String {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    format!("{:032x}", NEXT.fetch_add(1, std::sync::atomic::Ordering::SeqCst))
}

/// A WebSocket client of the protocol, for tests. Each method panics when the socket fails.
pub struct Client {
    socket: WebSocketStream<MaybeTlsStream<TcpStream>>,
    backlog: VecDeque<Value>,
}

impl Client {
    /// Opens the socket and sends nothing.
    pub async fn connect_raw(port: u16) -> Client {
        let (socket, _) = connect_async(format!("ws://127.0.0.1:{port}/ws")).await.unwrap();
        Client { socket, backlog: VecDeque::new() }
    }

    /// Opens the socket with an `Origin` header (none for `None`) and sends nothing. The error is the HTTP
    /// status of a refused upgrade (403 for an origin, 503 for the connection limit).
    ///
    /// # Errors
    ///
    /// The HTTP status when the server refuses the upgrade.
    ///
    /// # Panics
    ///
    /// When the connection fails for a reason other than an HTTP status.
    pub async fn try_connect_raw(port: u16, origin: Option<&str>) -> Result<Client, u16> {
        use tokio_tungstenite::tungstenite::{Error, client::IntoClientRequest};
        let mut request = format!("ws://127.0.0.1:{port}/ws").into_client_request().unwrap();
        if let Some(origin) = origin {
            request.headers_mut().insert("Origin", origin.parse().unwrap());
        }
        match connect_async(request).await {
            Ok((socket, _)) => Ok(Client { socket, backlog: VecDeque::new() }),
            Err(Error::Http(response)) => Err(response.status().as_u16()),
            Err(other) => panic!("unexpected error {other:?}"),
        }
    }

    /// Opens the socket, sends `hello` and waits for `ready`.
    pub async fn connect(port: u16, user: &str) -> Client {
        Client::connect_resuming(port, user, None).await.0
    }

    /// Opens the socket, sends `hello` with `protocol` (a client of that version) and returns the client and
    /// its `ready`. `connect` speaks the newest version of the server.
    pub async fn connect_with_protocol(port: u16, user: &str, protocol: u32) -> (Client, Value) {
        Client::connect_hello(port, user, None, protocol).await
    }

    /// Opens the socket, sends `hello` with `resume` (the `session` of an earlier `ready`, or none), and
    /// returns the client and its `ready`.
    pub async fn connect_resuming(port: u16, user: &str, resume: Option<&str>) -> (Client, Value) {
        Client::connect_hello(port, user, resume, PROTOCOL_VERSION).await
    }

    async fn connect_hello(port: u16, user: &str, resume: Option<&str>, protocol: u32) -> (Client, Value) {
        let mut client = Client::connect_raw(port).await;
        let mut hello = json!({"t": "hello", "protocol": protocol, "userId": user});
        if let Some(resume) = resume {
            hello["resume"] = json!(resume);
        }
        client.send(hello).await;
        let ready = client.next().await;
        assert_eq!(ready["t"], "ready", "{ready}");
        (client, ready)
    }

    /// Sends a message as one text frame.
    pub async fn send(&mut self, message: Value) {
        self.send_text(message.to_string()).await;
    }

    /// Sends a text frame as it is, also one that is not JSON.
    pub async fn send_text(&mut self, text: String) {
        self.socket.send(Message::text(text)).await.unwrap();
    }

    /// Sends a binary frame.
    pub async fn send_binary(&mut self, bytes: Vec<u8>) {
        self.socket.send(Message::binary(bytes)).await.unwrap();
    }

    /// Sends a text frame as it is; false when the socket failed during the send (the server may close
    /// it while a large frame is still on its way).
    pub async fn try_send_text(&mut self, text: String) -> bool {
        self.socket.send(Message::text(text)).await.is_ok()
    }

    /// The next message. Panics when none comes in 2 seconds or the socket is closed.
    pub async fn next(&mut self) -> Value {
        if let Some(message) = self.backlog.pop_front() {
            return message;
        }
        loop {
            let frame = tokio::time::timeout(TIME_LIMIT, self.socket.next())
                .await
                .expect("no message in 2 seconds")
                .expect("the socket closed")
                .unwrap();
            match frame {
                Message::Text(text) => return serde_json::from_str(text.as_str()).unwrap(),
                Message::Ping(_) | Message::Pong(_) => {}
                other => panic!("unexpected frame {other:?}"),
            }
        }
    }

    /// The next message, or `None` when none comes within `wait`. Panics when the socket closes.
    pub async fn next_within(&mut self, wait: Duration) -> Option<Value> {
        if let Some(message) = self.backlog.pop_front() {
            return Some(message);
        }
        let end = tokio::time::Instant::now() + wait;
        loop {
            let frame = tokio::time::timeout_at(end, self.socket.next()).await.ok()?.expect("the socket closed").unwrap();
            match frame {
                Message::Text(text) => return Some(serde_json::from_str(text.as_str()).unwrap()),
                Message::Ping(_) | Message::Pong(_) => {}
                other => panic!("unexpected frame {other:?}"),
            }
        }
    }

    /// Reads the next frame, which must be a close frame, and returns its code (`None` for a close frame
    /// with no code). Panics when a message comes first, the socket ends with no close frame, or nothing
    /// comes in 2 seconds.
    pub async fn close_code(&mut self) -> Option<u16> {
        assert!(self.backlog.is_empty(), "unexpected messages {:?}", self.backlog);
        loop {
            match tokio::time::timeout(TIME_LIMIT, self.socket.next()).await.expect("no frame in 2 seconds") {
                Some(Ok(Message::Close(frame))) => return frame.map(|frame| u16::from(frame.code)),
                Some(Ok(Message::Ping(_) | Message::Pong(_))) => {}
                other => panic!("expected a close frame, got {other:?}"),
            }
        }
    }

    /// The next message, which must be the answer to a `ping`; the name says why a test calls it.
    pub async fn next_ping(&mut self) -> Value {
        self.send(json!({"t": "ping"})).await;
        self.next().await
    }

    /// Reads WebSocket frames for `wait` and drops them: the client library answers a ping of the server
    /// with a pong while it reads. Panics when a text frame comes, or the socket closes.
    pub async fn listen(&mut self, wait: Duration) {
        let end = tokio::time::Instant::now() + wait;
        loop {
            match tokio::time::timeout_at(end, self.socket.next()).await {
                Err(_) => return,
                Ok(Some(Ok(Message::Ping(_) | Message::Pong(_)))) => {}
                Ok(other) => panic!("unexpected frame while listening: {other:?}"),
            }
        }
    }

    /// Reads, and drops what is not a close frame, until the close frame, and returns its code and
    /// reason (`None` when the socket ends with no close frame). Panics when nothing comes for 2 seconds.
    pub async fn read_close(&mut self) -> Option<(u16, String)> {
        self.backlog.clear();
        loop {
            match tokio::time::timeout(TIME_LIMIT, self.socket.next()).await.expect("no close frame in 2 seconds") {
                None | Some(Err(_)) => return None,
                Some(Ok(Message::Close(frame))) => return frame.map(|frame| (u16::from(frame.code), frame.reason.to_string())),
                Some(Ok(_)) => {}
            }
        }
    }

    /// Reads until the server closes the socket and returns the number of messages read before it.
    /// Panics when nothing comes for 2 seconds.
    pub async fn read_until_closed(&mut self) -> usize {
        let mut count = std::mem::take(&mut self.backlog).len();
        loop {
            match tokio::time::timeout(TIME_LIMIT, self.socket.next()).await.expect("the socket did not close in 2 seconds") {
                None | Some(Err(_) | Ok(Message::Close(_))) => return count,
                Some(Ok(Message::Text(_))) => count += 1,
                Some(Ok(_)) => {}
            }
        }
    }

    /// Panics when a message comes during `wait`.
    pub async fn expect_none(&mut self, wait: Duration) {
        assert!(self.backlog.is_empty(), "unexpected messages {:?}", self.backlog);
        if let Ok(frame) = tokio::time::timeout(wait, self.socket.next()).await {
            panic!("unexpected message {frame:?}");
        }
    }

    /// Reads frames into `held` up to and with the `commit` frame of `seq`, and returns the frames read.
    /// Panics when a commit of a higher seq comes first.
    pub async fn apply_until_commit(&mut self, held: &mut Held, seq: u64) -> Vec<Value> {
        let mut frames = Vec::new();
        loop {
            let message = self.next().await;
            held.apply(&message);
            let commit = (message["t"] == "commit").then(|| message["seq"].as_u64().expect("a commit has a seq"));
            frames.push(message);
            if let Some(commit) = commit {
                assert!(commit <= seq, "the commit of seq {commit} came before the commit of seq {seq}");
                if commit == seq {
                    return frames;
                }
            }
        }
    }

    /// Sends a `write` under a new write key and returns its `writeResult`. A message that comes before
    /// the result (the `commit` of the write may) is kept, in order, for the next call of `next`.
    pub async fn write(&mut self, id: &str, ops: Value) -> Value {
        self.write_keyed(id, &fresh_key(), ops).await
    }

    /// Sends a `write` under `key` and returns its `writeResult`; see [`Client::write`].
    pub async fn write_keyed(&mut self, id: &str, key: &str, ops: Value) -> Value {
        self.send(json!({"t": "write", "id": id, "key": key, "ops": ops})).await;
        let mut earlier = Vec::new();
        loop {
            let message = self.next().await;
            if message["t"] == "writeResult" && message["id"] == id {
                self.backlog.extend(earlier);
                return message;
            }
            earlier.push(message);
        }
    }
}
