//! The guarantee of the change feed, as a property: for random members and notes, random users,
//! random subscriptions and random batches of writes, the rows that each client holds after each commit
//! equal a new snapshot of its subscription. `Held` is the model client: it applies the frames as the
//! client's `subset-rows` does, and checks their order.
//!
//! Each case runs a test server on a current-thread runtime. `TestServer::write_as` blocks that thread
//! until the commit, so a group of batches written back to back reaches every connection's channel
//! before any connection task runs: the queries of the first commit then read the state after the last.
use std::sync::atomic::{AtomicUsize, Ordering};

use ferrobase_data::{Hooks, HooksFactory, NoHooks, User};
use ferrobase_sync::test_support::{Client, Held, PROJECTS_SCHEMA, TestServer, start};
use proptest::{
    prelude::*,
    test_runner::{Config, FileFailurePersistence, TestRunner},
};
use serde_json::{Value, json};

const USERS: [&str; 3] = ["alice", "bob", "carol"];
const TITLES: [&str; 3] = ["x", "y", "z"];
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
    /// (project, title) of the initial notes `n0`, `n1`, ...
    notes: Vec<(usize, usize)>,
    /// (thread, user) of each initial `threads` row; duplicates are dropped.
    threads: Vec<(usize, usize)>,
    subs: Vec<Sub>,
    batches: Vec<Batch>,
}

fn write(projects: usize) -> impl Strategy<Value = Write> {
    let (project, user, note, title) = (0..projects, 0..USERS.len(), 0..NOTE_IDS, 0..TITLES.len());
    prop_oneof![
        3 => (project.clone(), user.clone()).prop_map(|(project, user)| Write::MemberInsert { project, user }),
        3 => (project.clone(), user).prop_map(|(project, user)| Write::MemberDelete { project, user }),
        2 => (note.clone(), project.clone(), title.clone()).prop_map(|(note, project, title)| Write::NoteInsert { note, project, title }),
        2 => (note.clone(), title).prop_map(|(note, title)| Write::NoteTitle { note, title }),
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
            prop::collection::vec((0..projects, 0..TITLES.len()), 2..=INITIAL_NOTES),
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
    format!("p{project}")
}

fn member_id(project: usize, user: usize) -> String {
    format!("m{project}{user}")
}

fn note_id(note: usize) -> String {
    format!("n{note}")
}

fn thread_name(thread: usize) -> String {
    format!("x{thread}")
}

fn post_id(thread: usize, user: usize) -> String {
    format!("t{thread}{user}")
}

fn op(write: &Write) -> Value {
    match write {
        Write::MemberInsert { project, user } => json!({"op": "insert", "collection": "notes/members", "row": {
            "id": member_id(*project, *user), "project": project_id(*project), "user": USERS[*user]
        }}),
        Write::MemberDelete { project, user } => json!({"op": "delete", "collection": "notes/members", "id": member_id(*project, *user)}),
        Write::NoteInsert { note, project, title } => json!({"op": "insert", "collection": "notes/notes", "row": {
            "id": note_id(*note), "project": project_id(*project), "title": TITLES[*title], "owner": "alice"
        }}),
        Write::NoteTitle { note, title } => {
            json!({"op": "update", "collection": "notes/notes", "id": note_id(*note), "set": {"title": TITLES[*title]}})
        }
        Write::NoteMove { note, project } => {
            json!({"op": "update", "collection": "notes/notes", "id": note_id(*note), "set": {"project": project_id(*project)}})
        }
        Write::NoteDelete { note } => json!({"op": "delete", "collection": "notes/notes", "id": note_id(*note)}),
        Write::ThreadInsert { thread, user } => json!({"op": "insert", "collection": "notes/threads", "row": {
            "id": post_id(*thread, *user), "thread": thread_name(*thread), "user": USERS[*user]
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
    }
}

fn no_hooks() -> HooksFactory {
    Box::new(|| Box::new(NoHooks) as Box<dyn Hooks>)
}

/// The users with their roles, in the order of `USERS`.
fn users(case: &Case) -> Vec<User> {
    USERS
        .iter()
        .zip(case.admins)
        .map(|(id, admin)| User { id: (*id).into(), role: if admin { "admin" } else { "member" }.into() })
        .collect()
}

/// Loads the initial rows with raw SQL (no commit goes out) and gives each user its role.
fn load(server: &TestServer, case: &Case) {
    let case = case.clone();
    server
        .database
        .with_writer(move |conn| {
            let tx = conn.transaction().unwrap();
            tx.execute("INSERT INTO users (id) VALUES ('carol')", []).unwrap();
            for (user, admin) in USERS.iter().zip(case.admins) {
                tx.execute("UPDATE users SET role = ?1 WHERE id = ?2", [if admin { "admin" } else { "member" }, user]).unwrap();
            }
            for project in 0..case.projects {
                tx.execute("INSERT INTO notes_projects (id) VALUES (?1)", [project_id(project)]).unwrap();
            }
            for (project, user) in &case.members {
                tx.execute(
                    "INSERT OR IGNORE INTO notes_members (id, project, user) VALUES (?1, ?2, ?3)",
                    [member_id(*project, *user), project_id(*project), USERS[*user].to_string()],
                )
                .unwrap();
            }
            for (note, (project, title)) in case.notes.iter().enumerate() {
                tx.execute(
                    "INSERT INTO notes_notes (id, project, title, owner) VALUES (?1, ?2, ?3, 'alice')",
                    [note_id(note), project_id(*project), TITLES[*title].to_string()],
                )
                .unwrap();
            }
            for (thread, user) in &case.threads {
                tx.execute(
                    "INSERT OR IGNORE INTO notes_threads (id, thread, user) VALUES (?1, ?2, ?3)",
                    [post_id(*thread, *user), thread_name(*thread), USERS[*user].to_string()],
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

/// The two digits after the first character of an id, as a pair.
fn pair_of(id: &str) -> (usize, usize) {
    (id[1..2].parse().unwrap(), id[2..3].parse().unwrap())
}

fn stored(server: &TestServer) -> Stored {
    server
        .database
        .with_writer(|conn| {
            let mut notes = conn.prepare("SELECT id FROM notes_notes").unwrap();
            let notes: Vec<usize> =
                notes.query_map([], |row| row.get::<_, String>(0)).unwrap().map(|id| id.unwrap()[1..].parse().unwrap()).collect();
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
        Write::NoteTitle { note, .. } | Write::NoteMove { note, .. } | Write::NoteDelete { note } => {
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
        (0..USERS.len()).filter(|user| lists.iter().all(|list| list.iter().any(|id| id == USERS[*user]))).collect()
    };
    match write {
        Write::MemberInsert { .. } | Write::MemberDelete { .. } => (0..users.len()).filter(|user| users[*user].role == "admin").collect(),
        Write::NoteInsert { project, .. } => in_projects(vec![project_id(*project)]),
        Write::NoteTitle { note, .. } | Write::NoteDelete { note } => {
            project_of(*note).map(|project| in_projects(vec![project])).unwrap_or_default()
        }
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
}

struct Connection {
    user: User,
    client: Client,
    held: Held,
    /// (sub id, address, filter) of each subscription.
    subs: Vec<(String, &'static str, Value)>,
}

/// Every connection reads up to the commit of `seq`; then each subscription holds a new snapshot's rows.
async fn check(server: &TestServer, connections: &mut [Connection], seq: u64, coverage: &Coverage) {
    for connection in connections.iter_mut() {
        let frames = connection.client.apply_until_commit(&mut connection.held, seq).await;
        coverage.frames.fetch_add(frames.iter().filter(|frame| frame["t"] == "change").count(), Ordering::Relaxed);
        coverage.deletes.fetch_add(frames.iter().filter(|frame| frame["event"] == "delete").count(), Ordering::Relaxed);
        for (sub, address, filter) in &connection.subs {
            let expected = server.rows_of(&connection.user, address, filter).unwrap();
            assert_eq!(
                connection.held.subs.get(sub),
                Some(&expected),
                "{} {sub} on {address} with {filter} after seq {seq}",
                connection.user.id
            );
        }
        assert_eq!((connection.held.unknown_updates, connection.held.unknown_deletes), (0, 0), "{}", connection.user.id);
    }
}

async fn run(case: Case, coverage: &Coverage) {
    let server = start(PROJECTS_SCHEMA, no_hooks()).await;
    load(&server, &case);
    let users = users(&case);
    let mut connections: Vec<Connection> = Vec::new();
    for (index, sub) in case.subs.iter().enumerate() {
        let position = match connections.iter().position(|c| c.user.id.as_str() == USERS[sub.connection]) {
            Some(position) => position,
            None => {
                let client = Client::connect(server.port, USERS[sub.connection]).await;
                connections.push(Connection { user: users[sub.connection].clone(), client, held: Held::default(), subs: Vec::new() });
                connections.len() - 1
            }
        };
        let connection = &mut connections[position];
        let address = match sub.collection {
            Subscribed::Notes => "notes/notes",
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

#[test]
fn every_client_holds_the_rows_of_a_new_snapshot_after_each_commit() {
    let coverage = Coverage::default();
    // A failing case is saved beside this file, in `dependent_property.proptest-regressions`, and runs first next time.
    let config = Config {
        cases: 300,
        source_file: Some(file!()),
        failure_persistence: Some(Box::new(FileFailurePersistence::WithSource("proptest-regressions"))),
        ..Config::default()
    };
    let mut runner = TestRunner::new(config);
    runner
        .run(&case(), |case| {
            let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
            runtime.block_on(run(case, &coverage));
            Ok(())
        })
        .unwrap();
    let count = |counter: &AtomicUsize| counter.load(Ordering::Relaxed);
    let (commits, member_commits, thread_commits, groups, frames, deletes) = (
        count(&coverage.commits),
        count(&coverage.member_commits_with_a_dependent_sub),
        count(&coverage.thread_commits_with_a_thread_sub),
        count(&coverage.groups_of_two_or_more),
        count(&coverage.frames),
        count(&coverage.deletes),
    );
    println!(
        "commits {commits}, member commits with a dependent sub {member_commits}, thread commits with a thread sub {thread_commits}, back-to-back groups {groups}, frames {frames}, deletes {deletes}"
    );
    assert!(
        commits >= 600 && member_commits >= 150 && thread_commits >= 60 && groups >= 50 && frames >= 600 && deletes >= 100,
        "the strategy reaches too little"
    );
}
