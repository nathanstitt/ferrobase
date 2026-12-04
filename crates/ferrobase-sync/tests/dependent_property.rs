//! The guarantee of the change feed, as a property: for random members and notes, random users,
//! random subscriptions and random batches of writes, the rows that each client holds after each commit
//! equal a new snapshot of its subscription. `Held` is the model client: it applies the frames as the
//! client's `subset-rows` does, and checks their order.
//!
//! `notes` gets two fields with read rules here (`secret`: its note's owner and an admin; `score`: an
//! admin), and the notes have different owners, so that projection, the fingerprint of the visible row
//! and "no frame when only hidden content changed" are under the property: a `notes` row is compared
//! without `_version` (a write of hidden content alone sends no frame, so the client's `_version` can
//! be older), and an `update` frame of a `notes` row must change the visible row that the client holds.
//!
//! Each case runs a test server on a current-thread runtime. `TestServer::write_as` blocks that thread
//! until the commit, so a group of batches written back to back reaches every connection's channel
//! before any connection task runs: the queries of the first commit then read the state after the last.
use std::{
    collections::BTreeMap,
    sync::atomic::{AtomicUsize, Ordering},
};

use ferrobase_data::{Hooks, HooksFactory, NoHooks, User};
use ferrobase_sync::test_support::{Client, Deletes, Held, PROJECTS_SCHEMA, TestServer, start, test_id};
use proptest::{
    prelude::*,
    test_runner::{Config, FileFailurePersistence, TestRunner},
};
use serde_json::{Value, json};

/// The names of the users; their ids are `test_id` of the names (`user_id`).
const USERS: [&str; 3] = ["alice", "bob", "carol"];
const TITLES: [&str; 3] = ["x", "y", "z"];
const SECRETS: [&str; 2] = ["s", "t"];
/// The note ids are `n0` to `n9`; the initial notes take at most the first `INITIAL_NOTES`.
const NOTE_IDS: usize = 10;
const INITIAL_NOTES: usize = 6;

#[derive(Debug, Clone)]
enum Write {
    MemberInsert {
        project: usize,
        user: usize,
    },
    MemberDelete {
        project: usize,
        user: usize,
    },
    NoteInsert {
        note: usize,
        project: usize,
        title: usize,
        owner: usize,
    },
    /// A change of the owner: `secret` becomes visible or hidden for some users.
    NoteOwner {
        note: usize,
        owner: usize,
    },
    /// A change of `secret` (None is null): hidden content for the users who are not the owner or an admin.
    NoteSecret {
        note: usize,
        secret: Option<usize>,
    },
    /// A change of `score`: hidden content for the users who are not an admin.
    NoteScore {
        note: usize,
        score: i64,
    },
    NoteTitle {
        note: usize,
        title: usize,
    },
    NoteMove {
        note: usize,
        project: usize,
    },
    NoteDelete {
        note: usize,
    },
    /// A row of `threads`, which is dependent on itself.
    ThreadInsert {
        thread: usize,
        user: usize,
    },
    ThreadDelete {
        thread: usize,
        user: usize,
    },
}

/// The threads of `threads`: a thread's rows are readable by a user with a row in it.
const THREADS: usize = 3;

#[derive(Debug, Clone, Copy, PartialEq)]
enum Subscribed {
    Notes,
    Members,
    Threads,
}

#[derive(Debug, Clone)]
enum Filter {
    None,
    Title(usize),
    Titles(Vec<usize>),
    Project(usize),
    Thread(usize),
    /// A filter on a field with a read rule: a user who cannot read it sees null.
    Secret(usize),
}

#[derive(Debug, Clone)]
struct Sub {
    connection: usize,
    collection: Subscribed,
    filter: Filter,
}

#[derive(Debug, Clone)]
struct Batch {
    /// The writer, or with `fitted` a choice among the users whose rules allow the first write.
    user: usize,
    /// The writes' ids are moved to rows that exist (an update, a delete) or do not (an insert), and the
    /// writer is chosen among the users that the rules allow: without it most batches fail.
    fitted: bool,
    writes: Vec<Write>,
    /// The next batch is written at once, before any connection handles this one.
    back_to_back: bool,
}

#[derive(Debug, Clone)]
struct Case {
    projects: usize,
    admins: [bool; 3],
    /// (project, user) of each initial member row; duplicates are dropped.
    members: Vec<(usize, usize)>,
    /// (project, title, owner, secret) of the initial notes `n0`, `n1`, ...
    notes: Vec<(usize, usize, usize, Option<usize>)>,
    /// (thread, user) of each initial `threads` row; duplicates are dropped.
    threads: Vec<(usize, usize)>,
    subs: Vec<Sub>,
    batches: Vec<Batch>,
}

fn write(projects: usize) -> impl Strategy<Value = Write> {
    let (project, user, note, title) = (0..projects, 0..USERS.len(), 0..NOTE_IDS, 0..TITLES.len());
    prop_oneof![
        3 => (project.clone(), user.clone()).prop_map(|(project, user)| Write::MemberInsert { project, user }),
        3 => (project.clone(), user.clone()).prop_map(|(project, user)| Write::MemberDelete { project, user }),
        2 => (note.clone(), project.clone(), title.clone(), user.clone())
            .prop_map(|(note, project, title, owner)| Write::NoteInsert { note, project, title, owner }),
        2 => (note.clone(), title).prop_map(|(note, title)| Write::NoteTitle { note, title }),
        3 => (note.clone(), user.clone()).prop_map(|(note, owner)| Write::NoteOwner { note, owner }),
        2 => (note.clone(), prop::option::of(0..SECRETS.len())).prop_map(|(note, secret)| Write::NoteSecret { note, secret }),
        1 => (note.clone(), 0..3i64).prop_map(|(note, score)| Write::NoteScore { note, score }),
        2 => (note.clone(), project).prop_map(|(note, project)| Write::NoteMove { note, project }),
        1 => note.prop_map(|note| Write::NoteDelete { note }),
        2 => (0..THREADS, 0..USERS.len()).prop_map(|(thread, user)| Write::ThreadInsert { thread, user }),
        1 => (0..THREADS, 0..USERS.len()).prop_map(|(thread, user)| Write::ThreadDelete { thread, user }),
    ]
}

fn filter(projects: usize, collection: Subscribed) -> BoxedStrategy<Filter> {
    if collection == Subscribed::Threads {
        return prop_oneof![2 => Just(Filter::None), 1 => (0..THREADS).prop_map(Filter::Thread)].boxed();
    }
    if collection == Subscribed::Notes {
        prop_oneof![
            3 => Just(Filter::None),
            1 => (0..TITLES.len()).prop_map(Filter::Title),
            1 => prop::collection::vec(0..TITLES.len(), 0..3).prop_map(Filter::Titles),
            1 => (0..projects).prop_map(Filter::Project),
            1 => (0..SECRETS.len()).prop_map(Filter::Secret),
        ]
        .boxed()
    } else {
        prop_oneof![2 => Just(Filter::None), 1 => (0..projects).prop_map(Filter::Project)].boxed()
    }
}

fn case() -> impl Strategy<Value = Case> {
    (2..=3usize).prop_flat_map(|projects| {
        let collection = prop_oneof![3 => Just(Subscribed::Notes), 1 => Just(Subscribed::Members), 1 => Just(Subscribed::Threads)];
        let sub = (0..USERS.len(), collection).prop_flat_map(move |(connection, collection)| {
            filter(projects, collection).prop_map(move |filter| Sub { connection, collection, filter })
        });
        // Most batches have one write: any failed write fails its batch, and rule denials are frequent.
        let writes = prop_oneof![3 => prop::collection::vec(write(projects), 1..=1), 1 => prop::collection::vec(write(projects), 2..=3)];
        let batch = (0..USERS.len(), prop::bool::weighted(0.75), writes, prop::bool::weighted(0.3))
            .prop_map(|(user, fitted, writes, back_to_back)| Batch { user, fitted, writes, back_to_back });
        (
            Just(projects),
            prop::array::uniform3(prop::bool::weighted(0.5)),
            prop::collection::vec((0..projects, 0..USERS.len()), 2..9),
            prop::collection::vec((0..projects, 0..TITLES.len(), 0..USERS.len(), prop::option::of(0..SECRETS.len())), 2..=INITIAL_NOTES),
            prop::collection::vec((0..THREADS, 0..USERS.len()), 0..6),
            prop::collection::vec(sub, 1..=3),
            prop::collection::vec(batch, 1..=12),
        )
            .prop_map(|(projects, admins, members, notes, threads, subs, batches)| Case {
                projects,
                admins,
                members,
                notes,
                threads,
                subs,
                batches,
            })
    })
}

fn project_id(project: usize) -> String {
    test_id(&format!("p{project}"))
}

fn member_id(project: usize, user: usize) -> String {
    test_id(&format!("m{project}{user}"))
}

fn note_id(note: usize) -> String {
    test_id(&format!("n{note}"))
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

fn thread_name(thread: usize) -> String {
    format!("x{thread}")
}

fn post_id(thread: usize, user: usize) -> String {
    test_id(&format!("t{thread}{user}"))
}

fn op(write: &Write) -> Value {
    match write {
        Write::MemberInsert { project, user } => json!({"op": "insert", "collection": "notes/members", "row": {
            "id": member_id(*project, *user), "project": project_id(*project), "user": user_id(*user)
        }}),
        Write::MemberDelete { project, user } => json!({"op": "delete", "collection": "notes/members", "id": member_id(*project, *user)}),
        Write::NoteInsert { note, project, title, owner } => json!({"op": "insert", "collection": "notes/notes", "row": {
            "id": note_id(*note), "project": project_id(*project), "title": TITLES[*title], "owner": user_id(*owner)
        }}),
        Write::NoteOwner { note, owner } => {
            json!({"op": "update", "collection": "notes/notes", "id": note_id(*note), "set": {"owner": user_id(*owner)}})
        }
        Write::NoteSecret { note, secret } => {
            json!({"op": "update", "collection": "notes/notes", "id": note_id(*note), "set": {"secret": secret.map(|s| SECRETS[s])}})
        }
        Write::NoteScore { note, score } => {
            json!({"op": "update", "collection": "notes/notes", "id": note_id(*note), "set": {"score": score}})
        }
        Write::NoteTitle { note, title } => {
            json!({"op": "update", "collection": "notes/notes", "id": note_id(*note), "set": {"title": TITLES[*title]}})
        }
        Write::NoteMove { note, project } => {
            json!({"op": "update", "collection": "notes/notes", "id": note_id(*note), "set": {"project": project_id(*project)}})
        }
        Write::NoteDelete { note } => json!({"op": "delete", "collection": "notes/notes", "id": note_id(*note)}),
        Write::ThreadInsert { thread, user } => json!({"op": "insert", "collection": "notes/threads", "row": {
            "id": post_id(*thread, *user), "thread": thread_name(*thread), "user": user_id(*user)
        }}),
        Write::ThreadDelete { thread, user } => json!({"op": "delete", "collection": "notes/threads", "id": post_id(*thread, *user)}),
    }
}

fn filter_json(filter: &Filter) -> Value {
    match filter {
        Filter::None => Value::Null,
        Filter::Title(title) => json!({"eq": [{"field": "title"}, {"value": TITLES[*title]}]}),
        Filter::Titles(titles) => {
            json!({"in": [{"field": "title"}, titles.iter().map(|t| json!({"value": TITLES[*t]})).collect::<Vec<_>>()]})
        }
        Filter::Project(project) => json!({"eq": [{"field": "project"}, {"value": project_id(*project)}]}),
        Filter::Thread(thread) => json!({"eq": [{"field": "thread"}, {"value": thread_name(*thread)}]}),
        Filter::Secret(secret) => json!({"eq": [{"field": "secret"}, {"value": SECRETS[*secret]}]}),
    }
}

/// `PROJECTS_SCHEMA` with two fields with read rules on `notes`, the dependent collection: `secret` for
/// the note's owner and an admin, `score` for an admin. Neither has a write rule.
fn schema() -> String {
    let mut schema: Value = serde_json::from_str(PROJECTS_SCHEMA).unwrap();
    let fields = &mut schema["collections"]["notes"]["fields"];
    fields["secret"] = json!({"type": "text", "required": false, "read": {"or": [
        {"eq": [{"field": "owner"}, {"user": "id"}]}, {"eq": [{"user": "role"}, {"value": "admin"}]}
    ]}});
    fields["score"] = json!({"type": "int", "required": false, "read": {"eq": [{"user": "role"}, {"value": "admin"}]}});
    schema.to_string()
}

/// The address of the collection with field read rules.
const NOTES: &str = "notes/notes";

/// The rows without `_version`: a write of hidden content alone sends no frame, so the client's copy can
/// keep an older `_version` (spec 1b, section 4).
fn without_versions(rows: &BTreeMap<String, Value>) -> BTreeMap<String, Value> {
    rows.iter()
        .map(|(id, row)| {
            let mut row = row.clone();
            row.as_object_mut().unwrap().remove("_version");
            (id.clone(), row)
        })
        .collect()
}

fn no_hooks() -> HooksFactory {
    Box::new(|| Box::new(NoHooks) as Box<dyn Hooks>)
}

/// The users with their roles, in the order of `USERS`.
fn users(case: &Case) -> Vec<User> {
    USERS
        .iter()
        .zip(case.admins)
        .map(|(name, admin)| User { id: test_id(name).into(), role: if admin { "admin" } else { "member" }.into() })
        .collect()
}

/// Loads the initial rows with raw SQL (no commit goes out) and gives each user its role.
fn load(server: &TestServer, case: &Case) {
    let case = case.clone();
    server
        .database
        .with_writer(move |conn| {
            let tx = conn.transaction().unwrap();
            tx.execute("INSERT INTO users (id) VALUES (?1)", [test_id("carol")]).unwrap();
            for (user, admin) in USERS.iter().zip(case.admins) {
                tx.execute("UPDATE users SET role = ?1 WHERE id = ?2", [if admin { "admin" } else { "member" }, &test_id(user)]).unwrap();
            }
            for project in 0..case.projects {
                tx.execute("INSERT INTO notes_projects (id) VALUES (?1)", [project_id(project)]).unwrap();
            }
            for (project, user) in &case.members {
                tx.execute(
                    "INSERT OR IGNORE INTO notes_members (id, project, user) VALUES (?1, ?2, ?3)",
                    [member_id(*project, *user), project_id(*project), user_id(*user)],
                )
                .unwrap();
            }
            for (note, (project, title, owner, secret)) in case.notes.iter().enumerate() {
                tx.execute(
                    "INSERT INTO notes_notes (id, project, title, owner, secret) VALUES (?1, ?2, ?3, ?4, ?5)",
                    (note_id(note), project_id(*project), TITLES[*title], user_id(*owner), secret.map(|s| SECRETS[s])),
                )
                .unwrap();
            }
            for (thread, user) in &case.threads {
                tx.execute(
                    "INSERT OR IGNORE INTO notes_threads (id, thread, user) VALUES (?1, ?2, ?3)",
                    [post_id(*thread, *user), thread_name(*thread), user_id(*user)],
                )
                .unwrap();
            }
            tx.commit().unwrap();
        })
        .unwrap();
}

/// What exists now, read with SQL.
struct Stored {
    notes: Vec<usize>,
    /// (project, user) of each member row.
    members: Vec<(usize, usize)>,
    /// (thread, user) of each `threads` row.
    posts: Vec<(usize, usize)>,
}

/// The two digits after the first character of the name of an id, as a pair.
fn pair_of(id: &str) -> (usize, usize) {
    let name = name_of(id);
    (name[1..2].parse().unwrap(), name[2..3].parse().unwrap())
}

fn stored(server: &TestServer) -> Stored {
    server
        .database
        .with_writer(|conn| {
            let mut notes = conn.prepare("SELECT id FROM notes_notes").unwrap();
            let notes: Vec<usize> =
                notes.query_map([], |row| row.get::<_, String>(0)).unwrap().map(|id| name_of(&id.unwrap())[1..].parse().unwrap()).collect();
            let pairs = |table: &str| -> Vec<(usize, usize)> {
                let mut statement = conn.prepare(&format!("SELECT id FROM {table}")).unwrap();
                statement.query_map([], |row| row.get::<_, String>(0)).unwrap().map(|id| pair_of(&id.unwrap())).collect()
            };
            let (members, posts) = (pairs("notes_members"), pairs("notes_threads"));
            Stored { notes, members, posts }
        })
        .unwrap()
}

/// `write` moved to a row that exists (an update or a delete) or that does not (an insert), when there is one.
fn fit(write: &Write, projects: usize, stored: &Stored) -> Write {
    let (notes, members) = (&stored.notes, &stored.members);
    let pick = |list: &[usize], seed: usize| (!list.is_empty()).then(|| list[seed % list.len()]);
    let free: Vec<usize> = (0..NOTE_IDS).filter(|note| !notes.contains(note)).collect();
    let pairs: Vec<(usize, usize)> = (0..projects).flat_map(|p| (0..USERS.len()).map(move |u| (p, u))).collect();
    let absent: Vec<(usize, usize)> = pairs.iter().copied().filter(|pair| !members.contains(pair)).collect();
    let mut fitted = write.clone();
    match &mut fitted {
        Write::MemberInsert { project, user } => {
            if !absent.is_empty() {
                (*project, *user) = absent[(*project * USERS.len() + *user) % absent.len()];
            }
        }
        Write::MemberDelete { project, user } => {
            if !members.is_empty() {
                (*project, *user) = members[(*project * USERS.len() + *user) % members.len()];
            }
        }
        Write::NoteInsert { note, .. } => *note = pick(&free, *note).unwrap_or(*note),
        Write::NoteTitle { note, .. }
        | Write::NoteMove { note, .. }
        | Write::NoteDelete { note }
        | Write::NoteOwner { note, .. }
        | Write::NoteSecret { note, .. }
        | Write::NoteScore { note, .. } => {
            *note = pick(notes, *note).unwrap_or(*note);
        }
        Write::ThreadInsert { thread, user } => {
            let absent: Vec<(usize, usize)> =
                (0..THREADS).flat_map(|t| (0..USERS.len()).map(move |u| (t, u))).filter(|pair| !stored.posts.contains(pair)).collect();
            if !absent.is_empty() {
                (*thread, *user) = absent[(*thread * USERS.len() + *user) % absent.len()];
            }
        }
        Write::ThreadDelete { thread, user } => {
            if !stored.posts.is_empty() {
                (*thread, *user) = stored.posts[(*thread * USERS.len() + *user) % stored.posts.len()];
            }
        }
    }
    fitted
}

/// The users whose rules allow `write` in the current state, read with SQL: an admin for a member
/// write; a member of the note's project (and of the target project for a move or an insert) for a note write.
fn allowed_writers(server: &TestServer, users: &[User], write: &Write) -> Vec<usize> {
    let members = |project: String| -> Vec<String> {
        server
            .database
            .with_writer(move |conn| {
                let mut statement = conn.prepare("SELECT user FROM notes_members WHERE project = ?1").unwrap();
                statement.query_map([project], |row| row.get::<_, String>(0)).unwrap().map(Result::unwrap).collect()
            })
            .unwrap()
    };
    let project_of = |note: usize| -> Option<String> {
        server
            .database
            .with_writer(move |conn| {
                conn.query_row("SELECT project FROM notes_notes WHERE id = ?1", [note_id(note)], |row| row.get(0)).ok()
            })
            .unwrap()
    };
    let in_projects = |projects: Vec<String>| -> Vec<usize> {
        let lists: Vec<Vec<String>> = projects.into_iter().map(members).collect();
        (0..USERS.len()).filter(|user| lists.iter().all(|list| list.iter().any(|id| *id == user_id(*user)))).collect()
    };
    match write {
        Write::MemberInsert { .. } | Write::MemberDelete { .. } => (0..users.len()).filter(|user| users[*user].role == "admin").collect(),
        Write::NoteInsert { project, .. } => in_projects(vec![project_id(*project)]),
        Write::NoteTitle { note, .. }
        | Write::NoteDelete { note }
        | Write::NoteOwner { note, .. }
        | Write::NoteSecret { note, .. }
        | Write::NoteScore { note, .. } => project_of(*note).map(|project| in_projects(vec![project])).unwrap_or_default(),
        Write::NoteMove { note, project } => project_of(*note).map(|old| in_projects(vec![old, project_id(*project)])).unwrap_or_default(),
        Write::ThreadInsert { .. } | Write::ThreadDelete { .. } => (0..users.len()).collect(),
    }
}

/// What the cases exercised, summed over all of them: the strategy must reach each path.
#[derive(Default)]
struct Coverage {
    commits: AtomicUsize,
    member_commits_with_a_dependent_sub: AtomicUsize,
    thread_commits_with_a_thread_sub: AtomicUsize,
    groups_of_two_or_more: AtomicUsize,
    frames: AtomicUsize,
    deletes: AtomicUsize,
    /// Commits that changed only `secret` or `score` while a `notes` subscription was live.
    hidden_commits_with_a_notes_sub: AtomicUsize,
    /// Commits that changed a note's owner while a `notes` subscription was live.
    owner_commits_with_a_notes_sub: AtomicUsize,
    /// `update` frames of `notes` whose keys differ from the held copy's: a field became visible or hidden.
    visibility_frames: AtomicUsize,
}

struct Connection {
    user: User,
    client: Client,
    held: Held,
    /// (sub id, address, filter) of each subscription.
    subs: Vec<(String, &'static str, Value)>,
}

/// An `update` frame of a `notes` row changes the visible row that the client holds (not only
/// `_version`): a write of content that the user cannot read gives that user no frame. Returns whether
/// the frame changes which keys the row has.
fn check_notes_update(connection: &Connection, frame: &Value) -> bool {
    let Some(sub) = frame["sub"].as_str() else { return false };
    let is_notes = connection.subs.iter().any(|(id, address, _)| id == sub && *address == NOTES);
    if !is_notes || frame["t"] != "change" || frame["event"] != "update" {
        return false;
    }
    let row = &frame["row"];
    let Some(old) = connection.held.subs.get(sub).and_then(|rows| rows.get(row["id"].as_str().unwrap())) else { return false };
    let id = row["id"].as_str().unwrap().to_string();
    let (old, new) = (BTreeMap::from([(id.clone(), old.clone())]), BTreeMap::from([(id, row.clone())]));
    assert_ne!(
        without_versions(&old),
        without_versions(&new),
        "{} got an update that changes no visible field: {frame}",
        connection.user.id
    );
    let keys = |row: &Value| row.as_object().unwrap().keys().cloned().collect::<Vec<_>>();
    keys(&old.values().next().unwrap().clone()) != keys(row)
}

/// Every connection reads up to the commit of `seq`; then each subscription holds a new snapshot's rows
/// (for `notes`, without `_version`).
async fn check(server: &TestServer, connections: &mut [Connection], seq: u64, coverage: &Coverage) {
    for connection in connections.iter_mut() {
        let mut frames = Vec::new();
        loop {
            let frame = connection.client.next().await;
            if check_notes_update(connection, &frame) {
                coverage.visibility_frames.fetch_add(1, Ordering::Relaxed);
            }
            connection.held.apply(&frame);
            let commit = (frame["t"] == "commit").then(|| frame["seq"].as_u64().unwrap());
            frames.push(frame);
            if let Some(commit) = commit {
                assert!(commit <= seq, "the commit of seq {commit} came before the commit of seq {seq}");
                if commit == seq {
                    break;
                }
            }
        }
        coverage.frames.fetch_add(frames.iter().filter(|frame| frame["t"] == "change").count(), Ordering::Relaxed);
        coverage.deletes.fetch_add(frames.iter().filter(|frame| frame["event"] == "delete").count(), Ordering::Relaxed);
        for (sub, address, filter) in &connection.subs {
            let expected = server.rows_of(&connection.user, address, filter).unwrap();
            let held = connection.held.subs.get(sub).unwrap_or_else(|| panic!("{} {sub} is not live", connection.user.id));
            let (held, expected) =
                if *address == NOTES { (without_versions(held), without_versions(&expected)) } else { (held.clone(), expected) };
            assert_eq!(held, expected, "{} {sub} on {address} with {filter} after seq {seq}", connection.user.id);
        }
        assert_eq!((connection.held.unknown_updates, connection.held.unknown_deletes), (0, 0), "{}", connection.user.id);
    }
}

async fn run(case: Case, coverage: &Coverage) {
    let server = start(&schema(), no_hooks()).await;
    let deletes = Deletes::default();
    load(&server, &case);
    let users = users(&case);
    let mut connections: Vec<Connection> = Vec::new();
    for (index, sub) in case.subs.iter().enumerate() {
        let position = match connections.iter().position(|c| c.user.id.as_str() == user_id(sub.connection)) {
            Some(position) => position,
            None => {
                let client = Client::connect(server.port, &user_id(sub.connection)).await;
                let held = Held::with_deletes(deletes.clone());
                connections.push(Connection { user: users[sub.connection].clone(), client, held, subs: Vec::new() });
                connections.len() - 1
            }
        };
        let connection = &mut connections[position];
        let address = match sub.collection {
            Subscribed::Notes => NOTES,
            Subscribed::Members => "notes/members",
            Subscribed::Threads => "notes/threads",
        };
        let (id, filter) = (format!("s{index}"), filter_json(&sub.filter));
        connection.client.send(json!({"t": "sub", "id": id, "collection": address, "where": filter})).await;
        let answer = connection.client.next().await;
        connection.held.apply(&answer);
        assert_eq!((answer["t"].as_str(), answer["sub"].as_str()), (Some("snapshot"), Some(id.as_str())), "{answer}");
        connection.subs.push((id, address, filter));
    }
    let dependent_sub = case.subs.iter().any(|sub| sub.collection == Subscribed::Notes);
    let thread_sub = case.subs.iter().any(|sub| sub.collection == Subscribed::Threads);
    let mut pending = None;
    let mut group = 0;
    for batch in &case.batches {
        let writes: Vec<Write> = if batch.fitted {
            let now = stored(&server);
            batch.writes.iter().map(|write| fit(write, case.projects, &now)).collect()
        } else {
            batch.writes.clone()
        };
        let allowed = if batch.fitted { allowed_writers(&server, &users, &writes[0]) } else { Vec::new() };
        let writer = if allowed.is_empty() { batch.user } else { allowed[batch.user % allowed.len()] };
        let result = server.write_as(&users[writer], Value::Array(writes.iter().map(op).collect()));
        if let Ok(seq) = result {
            // A note id is used again after its delete; the model client must know of each delete.
            for write in &writes {
                let deleted = match write {
                    Write::MemberDelete { project, user } => Some(member_id(*project, *user)),
                    Write::NoteDelete { note } => Some(note_id(*note)),
                    Write::ThreadDelete { thread, user } => Some(post_id(*thread, *user)),
                    _ => None,
                };
                if let Some(id) = deleted {
                    deletes.lock().unwrap().insert(id, seq);
                }
            }
            if dependent_sub && writes.iter().all(|write| matches!(write, Write::NoteSecret { .. } | Write::NoteScore { .. })) {
                coverage.hidden_commits_with_a_notes_sub.fetch_add(1, Ordering::Relaxed);
            }
            if dependent_sub && writes.iter().any(|write| matches!(write, Write::NoteOwner { .. })) {
                coverage.owner_commits_with_a_notes_sub.fetch_add(1, Ordering::Relaxed);
            }
            pending = Some(seq);
            group += 1;
            coverage.commits.fetch_add(1, Ordering::Relaxed);
            if dependent_sub && writes.iter().any(|write| matches!(write, Write::MemberInsert { .. } | Write::MemberDelete { .. })) {
                coverage.member_commits_with_a_dependent_sub.fetch_add(1, Ordering::Relaxed);
            }
            if thread_sub && writes.iter().any(|write| matches!(write, Write::ThreadInsert { .. } | Write::ThreadDelete { .. })) {
                coverage.thread_commits_with_a_thread_sub.fetch_add(1, Ordering::Relaxed);
            }
        }
        if !batch.back_to_back
            && let Some(seq) = pending.take()
        {
            if group > 1 {
                coverage.groups_of_two_or_more.fetch_add(1, Ordering::Relaxed);
            }
            group = 0;
            check(&server, &mut connections, seq, coverage).await;
        }
    }
    if let Some(seq) = pending {
        check(&server, &mut connections, seq, coverage).await;
    }
}

/// Runs the cases with the given runner and returns what they covered.
fn run_cases(mut runner: TestRunner) -> Coverage {
    let coverage = Coverage::default();
    runner
        .run(&case(), |case| {
            let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
            runtime.block_on(run(case, &coverage));
            Ok(())
        })
        .unwrap();
    coverage
}

const CASES: u32 = 500;

#[test]
fn every_client_holds_the_rows_of_a_new_snapshot_after_each_commit() {
    // A failing case is saved beside this file, in `dependent_property.proptest-regressions`, and runs first next time.
    let config = Config {
        cases: CASES,
        source_file: Some(file!()),
        failure_persistence: Some(Box::new(FileFailurePersistence::WithSource("proptest-regressions"))),
        ..Config::default()
    };
    // A random seed: the test asserts the property only. Coverage is asserted on the fixed seed below.
    run_cases(TestRunner::new(config));
}

/// What the strategy generated, counted from the cases themselves: deterministic on a fixed seed.
#[derive(Default)]
struct Plan {
    batches: usize,
    back_to_back: usize,
    deletes: usize,
    owner_changes: usize,
    hidden_writes: usize,
    member_writes: usize,
    thread_writes: usize,
    note_subs: usize,
    secret_filters: usize,
}

impl Plan {
    fn add(&mut self, case: &Case) {
        for sub in &case.subs {
            self.note_subs += usize::from(sub.collection == Subscribed::Notes);
            self.secret_filters += usize::from(matches!(sub.filter, Filter::Secret(_)));
        }
        for batch in &case.batches {
            self.batches += 1;
            self.back_to_back += usize::from(batch.back_to_back);
            for write in &batch.writes {
                match write {
                    Write::MemberDelete { .. } | Write::NoteDelete { .. } | Write::ThreadDelete { .. } => self.deletes += 1,
                    Write::NoteOwner { .. } => self.owner_changes += 1,
                    Write::NoteSecret { .. } | Write::NoteScore { .. } => self.hidden_writes += 1,
                    _ => {}
                }
                self.member_writes += usize::from(matches!(write, Write::MemberInsert { .. } | Write::MemberDelete { .. }));
                self.thread_writes += usize::from(matches!(write, Write::ThreadInsert { .. } | Write::ThreadDelete { .. }));
            }
        }
    }
}

/// The strategy reaches enough of each shape. A fixed seed, so that a low count is a defect of the strategy
/// and never a chance of one run. Only counts that do not depend on the timing of threads are asserted: what
/// the strategy generated, and the commits and their kinds (the data that a case writes does not depend on
/// timing). The frames, the deletes and the visibility frames that the clients observe depend on whether a
/// feed query read ahead (it then sends fewer frames), so they are printed, not asserted. Their outcomes are
/// proved by deterministic examples: deletes in `tests/dependent.rs`
/// (`a_new_member_gets_the_notes_of_the_project_as_inserts_and_a_removed_member_gets_deletes`,
/// `a_note_insert_update_and_delete_by_a_member_reach_the_members_and_no_one_else`), visibility frames in
/// `tests/field_read.rs` (`a_change_of_owner_moves_the_key_from_one_row_to_the_other`,
/// `a_write_of_a_hidden_field_only_sends_nothing_to_who_cannot_read_it_and_an_update_to_who_can`).
#[test]
fn the_strategy_reaches_enough_of_each_shape_on_a_fixed_seed() {
    let config = Config { cases: CASES, failure_persistence: None, max_shrink_iters: 0, ..Config::default() };
    let mut runner =
        TestRunner::new_with_rng(config, proptest::test_runner::TestRng::deterministic_rng(proptest::test_runner::RngAlgorithm::ChaCha));
    let plan = std::sync::Mutex::new(Plan::default());
    let coverage = Coverage::default();
    runner
        .run(&case(), |case| {
            plan.lock().unwrap().add(&case);
            let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
            runtime.block_on(run(case, &coverage));
            Ok(())
        })
        .unwrap();
    let plan = plan.into_inner().unwrap();
    let count = |counter: &AtomicUsize| counter.load(Ordering::Relaxed);
    let (commits, member_commits, thread_commits, groups, frames, deletes) = (
        count(&coverage.commits),
        count(&coverage.member_commits_with_a_dependent_sub),
        count(&coverage.thread_commits_with_a_thread_sub),
        count(&coverage.groups_of_two_or_more),
        count(&coverage.frames),
        count(&coverage.deletes),
    );
    let (hidden, owners, visibility) = (
        count(&coverage.hidden_commits_with_a_notes_sub),
        count(&coverage.owner_commits_with_a_notes_sub),
        count(&coverage.visibility_frames),
    );
    println!(
        "generated: batches {}, back-to-back {}, deletes {}, owner changes {}, hidden writes {}, member writes {}, thread writes {}, notes subs {}, secret filters {}; commits {commits}, member commits with a dependent sub {member_commits}, thread commits with a thread sub {thread_commits}, back-to-back groups {groups}, hidden-only commits with a notes sub {hidden}, owner commits with a notes sub {owners}; observed (not asserted): frames {frames}, deletes {deletes}, visibility frames {visibility}",
        plan.batches,
        plan.back_to_back,
        plan.deletes,
        plan.owner_changes,
        plan.hidden_writes,
        plan.member_writes,
        plan.thread_writes,
        plan.note_subs,
        plan.secret_filters
    );
    assert!(
        plan.deletes >= 100 && plan.owner_changes >= 50 && plan.hidden_writes >= 50 && plan.secret_filters > 0 && plan.back_to_back >= 50,
        "the strategy generates too little"
    );
    assert!(commits >= 600 && member_commits >= 150 && thread_commits >= 60 && groups >= 50, "the strategy reaches too little");
    assert!(hidden >= 60 && owners >= 100, "the strategy reaches too little of the field rules");
}
