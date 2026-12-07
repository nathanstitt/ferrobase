//! The change feed of dependent collections under real concurrency: a writer on its own OS thread
//! commits without pause while connection tasks on a multi-thread runtime query and send diffs. A
//! query can then read a state that is only partly ahead of the commit that it handles, which the
//! tests on a current-thread runtime never produce. After the last commit, each model client must hold
//! the rows of a new snapshot.
use std::{collections::BTreeSet, sync::Arc, thread};

use ferrobase_data::{Database, Hooks, HooksFactory, NoHooks, Op, Row, User, Value as Data};
use ferrobase_sync::test_support::{Client, Deletes, Held, PROJECTS_SCHEMA, start_with_commit_buffer, test_id};
use serde_json::{Value, json};

/// The number of commits that the writer makes.
const COMMITS: u64 = 2_000;
const PROJECTS: usize = 3;
const NOTE_IDS: usize = 40;
const TITLES: [&str; 3] = ["x", "y", "z"];
/// The names of the users whose memberships the writer changes (their ids are `test_id` of the names); `carol` (an admin) is a member of every project and writes every batch.
const MOVERS: [&str; 2] = ["alice", "bob"];

fn no_hooks() -> HooksFactory {
    Box::new(|| Box::new(NoHooks) as Box<dyn Hooks>)
}

fn carol() -> User {
    User { id: test_id("carol").into(), role: "admin".into() }
}

fn member_user(name: &str) -> User {
    User { id: test_id(name).into(), role: "member".into() }
}

fn name(short: &str) -> ferrobase_data::CollectionName {
    ferrobase_data::CollectionName::parse(&format!("notes/{short}")).unwrap()
}

fn row(pairs: &[(&str, &str)]) -> Row {
    pairs.iter().map(|(key, value)| ((*key).to_string(), Data::Text((*value).to_string()))).collect()
}

/// A small deterministic generator (a 64-bit LCG), so that a run can be repeated from its seed.
struct Lcg(u64);

impl Lcg {
    fn next(&mut self, below: usize) -> usize {
        self.0 = self.0.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        usize::try_from((self.0 >> 33) % u64::try_from(below).unwrap()).unwrap()
    }
}

/// The writer's model of the rows, so that each op it makes is valid and every batch commits.
#[derive(Default)]
struct State {
    /// note index -> project index
    notes: std::collections::BTreeMap<usize, usize>,
    /// note index -> index in `TITLES`: an update always sets another title (an update to the stored value is no
    /// change and makes no commit).
    titles: std::collections::BTreeMap<usize, usize>,
    /// (project, mover) of each member row of alice and bob.
    members: BTreeSet<(usize, usize)>,
}

fn member_id(project: usize, mover: usize) -> String {
    test_id(&format!("m{project}{mover}"))
}

fn note_id(note: usize) -> String {
    test_id(&format!("n{note}"))
}

fn project_id(project: usize) -> String {
    test_id(&format!("p{project}"))
}

/// One op that the state allows, chosen by `random`, and the state after it.
fn next_op(random: &mut Lcg, state: &mut State) -> Op {
    loop {
        let choice = random.next(10);
        let free: Vec<usize> = (0..NOTE_IDS).filter(|note| !state.notes.contains_key(note)).collect();
        let held: Vec<usize> = state.notes.keys().copied().collect();
        match choice {
            0..=2 if !free.is_empty() => {
                let (note, project) = (free[random.next(free.len())], random.next(PROJECTS));
                state.notes.insert(note, project);
                let title = random.next(TITLES.len());
                state.titles.insert(note, title);
                let (id, project, title) = (note_id(note), project_id(project), TITLES[title]);
                return Op::Insert {
                    collection: name("notes"),
                    row: row(&[("id", &id), ("project", &project), ("title", title), ("owner", &test_id("carol"))]),
                };
            }
            3 | 4 if !held.is_empty() => {
                let note = held[random.next(held.len())];
                let title = (state.titles[&note] + 1 + random.next(TITLES.len() - 1)) % TITLES.len();
                state.titles.insert(note, title);
                return Op::Update { collection: name("notes"), id: note_id(note).into(), set: row(&[("title", TITLES[title])]) };
            }
            5 if !held.is_empty() => {
                let note = held[random.next(held.len())];
                let project = (state.notes[&note] + 1 + random.next(PROJECTS - 1)) % PROJECTS;
                state.notes.insert(note, project);
                let project = project_id(project);
                return Op::Update { collection: name("notes"), id: note_id(note).into(), set: row(&[("project", &project)]) };
            }
            6 if !held.is_empty() => {
                let note = held[random.next(held.len())];
                state.notes.remove(&note);
                return Op::Delete { collection: name("notes"), id: note_id(note).into() };
            }
            7 | 8 => {
                let (project, mover) = (random.next(PROJECTS), random.next(MOVERS.len()));
                if state.members.insert((project, mover)) {
                    let (id, project_id) = (member_id(project, mover), project_id(project));
                    return Op::Insert {
                        collection: name("members"),
                        row: row(&[("id", &id), ("project", &project_id), ("user", &test_id(MOVERS[mover]))]),
                    };
                }
            }
            9 if !state.members.is_empty() => {
                let pairs: Vec<(usize, usize)> = state.members.iter().copied().collect();
                let (project, mover) = pairs[random.next(pairs.len())];
                state.members.remove(&(project, mover));
                return Op::Delete { collection: name("members"), id: member_id(project, mover).into() };
            }
            _ => {}
        }
    }
}

/// Commits `COMMITS` batches of one op each, as `carol`, without pause, and records each delete in
/// `deletes` before the next write (a note id is used again after its delete).
fn write_all(database: &Arc<Database>, seed: u64, mut state: State, deletes: &Deletes) {
    let mut random = Lcg(seed);
    for _ in 0..COMMITS {
        let op = next_op(&mut random, &mut state);
        let deleted = match &op {
            Op::Delete { id, .. } => Some(id.to_string()),
            _ => None,
        };
        let seq = database.write(&carol(), vec![op]).unwrap_or_else(|failure| panic!("a write of the stress test failed: {failure}"));
        if let Some(id) = deleted {
            deletes.lock().unwrap().insert(id, seq);
        }
    }
}

/// (sub id, address, filter) of one subscription.
type Subscription = (&'static str, &'static str, Value);

/// Reads frames into a model client until the `commit` of `last`, and returns the model.
async fn follow(mut client: Client, mut held: Held, last: u64) -> (Client, Held) {
    loop {
        let message = client.next().await;
        held.apply(&message);
        if message["t"] == "commit" && message["seq"].as_u64() == Some(last) {
            return (client, held);
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn under_concurrent_commits_every_client_ends_with_the_rows_of_a_new_snapshot() {
    let server = start_with_commit_buffer(PROJECTS_SCHEMA, no_hooks(), usize::try_from(COMMITS).unwrap() * 2).await;
    server.add_user_with_role(&test_id("carol"), "admin");
    let mut setup: Vec<Op> =
        (0..PROJECTS).map(|project| Op::Insert { collection: name("projects"), row: row(&[("id", &project_id(project))]) }).collect();
    for project in 0..PROJECTS {
        let (id, project) = (test_id(&format!("c{project}")), project_id(project));
        setup
            .push(Op::Insert { collection: name("members"), row: row(&[("id", &id), ("project", &project), ("user", &test_id("carol"))]) });
    }
    let mut state = State::default();
    for (project, mover) in [(0, 0), (1, 1)] {
        state.members.insert((project, mover));
        let (id, project_id) = (member_id(project, mover), project_id(project));
        setup.push(Op::Insert {
            collection: name("members"),
            row: row(&[("id", &id), ("project", &project_id), ("user", &test_id(MOVERS[mover]))]),
        });
    }
    let start_seq = server.database.write(&carol(), setup).unwrap();
    let last = start_seq + COMMITS;

    // (user, sub id, address, filter) of each subscription; carol's second one is of a pure collection.
    let title_x = json!({"title": {"_eq": "x"}});
    let plan: Vec<(User, Vec<Subscription>)> = vec![
        (member_user("alice"), vec![("a", "notes/notes", Value::Null)]),
        (member_user("bob"), vec![("b", "notes/notes", title_x)]),
        (carol(), vec![("c", "notes/notes", Value::Null), ("m", "notes/members", Value::Null)]),
    ];
    let deletes = Deletes::default();
    let mut readers = Vec::new();
    for (user, subs) in &plan {
        let mut client = Client::connect(server.port, user.id.as_str()).await;
        let mut held = Held::with_deletes(deletes.clone());
        for (id, address, filter) in subs {
            client.send(json!({"t": "sub", "id": id, "collection": address, "where": filter})).await;
            let answer = client.next().await;
            held.apply(&answer);
            assert_eq!(answer["t"], "snapshot", "{answer}");
        }
        readers.push(tokio::spawn(follow(client, held, last)));
    }

    let database = server.database.clone();
    let writer = thread::spawn(move || write_all(&database, 0x5eed, state, &deletes));
    let mut models = Vec::new();
    for reader in readers {
        models.push(reader.await.unwrap());
    }
    writer.join().unwrap();

    for ((user, subs), (_, held)) in plan.iter().zip(&models) {
        for (id, address, filter) in subs {
            let expected = server.rows_of(user, address, filter).unwrap();
            assert_eq!(held.subs.get(*id), Some(&expected), "{} {id} after the last commit", user.id);
        }
        assert_eq!((held.unknown_updates, held.unknown_deletes, held.ended.len()), (0, 0, 0), "{}", user.id);
    }
    let counts = server.hub.feed_counts();
    println!("feed counts after {COMMITS} commits: {counts:?}");
    assert!(counts.ahead_reads > 0, "no query read a state ahead of its commit: {counts:?}");
    assert!(counts.partly_ahead_reads > 0, "no query read a state only partly ahead of its commit: {counts:?}");
    assert!(counts.skipped_commits > 0, "no commit was skipped: {counts:?}");
}
