//! The guarantee of the change feed for search subscriptions (1d spec, sections 10.2 and 16, "Feed"), as a property: for
//! random rows, random searches (a filter, a window, the dependent collection `tasks`) by random users, and random batches
//! of writes by random users, the rows that each client holds after the `commit` of each batch equal a new query of its
//! search window (`TestServer::search_window_rows_of`), `_snippets` included. `Held` is the model client: it applies the
//! frames as the client's `subset-rows` does, and checks their order.
//!
//! Each case runs a test server on a current-thread runtime. After each batch every connection reads up to the batch's
//! `commit` before the next write, so no query of the feed reads a later state: the frames of a fixed seed do not depend
//! on timing, and the fixed-seed test can assert the counts of what the clients observed.
use std::{
    collections::BTreeMap,
    sync::atomic::{AtomicUsize, Ordering},
};

use ferrobase_data::User;
use ferrobase_sync::test_support::{Client, Held, SEARCH_SCHEMA, TestServer, start, test_id};
use proptest::{
    prelude::*,
    test_runner::{Config, FileFailurePersistence, RngAlgorithm, TestRng, TestRunner},
};
use serde_json::{Value, json};

/// The names of the users; their ids are `test_id` of the names.
const USERS: [&str; 3] = ["alice", "bob", "carol"];
/// The words of titles and bodies. A search piece is one of them or one of `PREFIXES`.
const WORDS: [&str; 6] = ["fox", "fog", "dog", "dot", "cat", "cab"];
/// Pieces that match a word only as a prefix term (the last piece of a text with `prefix: true`).
const PREFIXES: [&str; 3] = ["fo", "do", "ca"];
/// The projects `p0` and `p1`. A project can be deleted (a cascade) and made again.
const PROJECTS: usize = 2;
const NOTES: &str = "notes/notes";
const TASKS: &str = "notes/tasks";

/// Words of `WORDS` by index: a title or a body.
type Text = Vec<usize>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Target {
    Notes,
    Tasks,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Order {
    Id,
    /// `rank` ascending; `tasks` has no `rank`, so a search of `tasks` orders by `id`.
    Rank,
}

#[derive(Debug, Clone)]
struct Search {
    /// Indexes into `WORDS` then `PREFIXES`.
    terms: Vec<usize>,
    excluded: Option<usize>,
    prefix: bool,
    /// `fields`: `title` (0) or `body` (1, `notes` only); none for every field of the index.
    field: Option<usize>,
    /// One snippet: its field (as `field`) and its tokens.
    snippet: Option<(usize, u32)>,
}

#[derive(Debug, Clone)]
struct Sub {
    user: usize,
    target: Target,
    search: Search,
    filtered: bool,
    order: Order,
    limit: usize,
}

/// One write. Each `seed` picks a row that exists (or a pair that does not, for an insert) when the batch is written.
#[derive(Debug, Clone)]
enum Write {
    NoteInsert {
        title: Text,
        body: Option<Text>,
        archived: bool,
        private: bool,
        rank: i64,
        owner: usize,
        seed: usize,
    },
    /// An index field.
    NoteTitle {
        seed: usize,
        title: Text,
    },
    /// An index field that can be null.
    NoteBody {
        seed: usize,
        body: Option<Text>,
    },
    /// The filter field.
    NoteArchived {
        seed: usize,
        archived: bool,
    },
    /// The rule field.
    NotePrivate {
        seed: usize,
        private: bool,
    },
    /// The first order term of a window ordered by `rank`.
    NoteRank {
        seed: usize,
        rank: i64,
    },
    /// A field that only the owner reads.
    NoteSecret {
        seed: usize,
        secret: Option<usize>,
    },
    NoteDelete {
        seed: usize,
    },
    TaskInsert {
        title: Text,
        seed: usize,
    },
    TaskTitle {
        seed: usize,
        title: Text,
    },
    TaskDelete {
        seed: usize,
    },
    /// A cascade to its members, notes and tasks.
    ProjectDelete {
        seed: usize,
    },
    ProjectInsert {
        seed: usize,
    },
    /// A dependency of the read rule of `tasks`.
    MemberInsert {
        seed: usize,
    },
    MemberDelete {
        seed: usize,
    },
    /// A word added to the end of the title (`field` 0) or the body (1) of a note: a row that matched keeps matching, and
    /// the snippet of that field changes.
    NoteAppend {
        seed: usize,
        field: usize,
        word: usize,
    },
}

#[derive(Debug, Clone)]
struct Batch {
    user: usize,
    writes: Vec<Write>,
    /// A connection (by this seed) goes away before the batch and comes back after it with `resume` and `since`.
    away: Option<usize>,
}

#[derive(Debug, Clone)]
struct Case {
    /// (project, user) of the first members.
    members: Vec<(usize, usize)>,
    notes: Vec<Write>,
    tasks: Vec<Write>,
    subs: Vec<Sub>,
    batches: Vec<Batch>,
}

/// A word of `WORDS`, mostly one of the first two: many rows hold the word of a search, so windows end before the last
/// matching row and a change of a held row's text keeps it in the window.
fn word() -> impl Strategy<Value = usize> {
    prop_oneof![3 => 0..2usize, 1 => 0..WORDS.len()]
}

fn text() -> impl Strategy<Value = Text> {
    prop::collection::vec(word(), 1..=3)
}

fn note_insert() -> impl Strategy<Value = Write> {
    (text(), prop::option::of(text()), any::<bool>(), prop::bool::weighted(0.25), 0..5i64, 0..USERS.len(), any::<usize>()).prop_map(
        |(title, body, archived, private, rank, owner, seed)| Write::NoteInsert { title, body, archived, private, rank, owner, seed },
    )
}

fn task_insert() -> impl Strategy<Value = Write> {
    (text(), any::<usize>()).prop_map(|(title, seed)| Write::TaskInsert { title, seed })
}

fn write() -> impl Strategy<Value = Write> {
    let seed = any::<usize>();
    prop_oneof![
        3 => note_insert(),
        3 => (seed, text()).prop_map(|(seed, title)| Write::NoteTitle { seed, title }),
        2 => (seed, prop::option::of(text())).prop_map(|(seed, body)| Write::NoteBody { seed, body }),
        2 => (seed, any::<bool>()).prop_map(|(seed, archived)| Write::NoteArchived { seed, archived }),
        2 => (seed, any::<bool>()).prop_map(|(seed, private)| Write::NotePrivate { seed, private }),
        8 => (seed, 0..5i64).prop_map(|(seed, rank)| Write::NoteRank { seed, rank }),
        1 => (seed, prop::option::of(0..2usize)).prop_map(|(seed, secret)| Write::NoteSecret { seed, secret }),
        2 => seed.prop_map(|seed| Write::NoteDelete { seed }),
        3 => task_insert(),
        2 => (seed, text()).prop_map(|(seed, title)| Write::TaskTitle { seed, title }),
        1 => seed.prop_map(|seed| Write::TaskDelete { seed }),
        1 => seed.prop_map(|seed| Write::ProjectDelete { seed }),
        1 => seed.prop_map(|seed| Write::ProjectInsert { seed }),
        3 => seed.prop_map(|seed| Write::MemberInsert { seed }),
        2 => seed.prop_map(|seed| Write::MemberDelete { seed }),
        4 => (seed, 0..2usize, 0..WORDS.len()).prop_map(|(seed, field, word)| Write::NoteAppend { seed, field, word }),
    ]
}

fn search(target: Target) -> impl Strategy<Value = Search> {
    let fields: usize = if target == Target::Notes { 2 } else { 1 };
    // Mostly one word, so that many rows match and windows close; sometimes two pieces, also a prefix.
    let terms = prop_oneof![
        3 => prop::collection::vec(word(), 1..=1),
        1 => prop::collection::vec(0..WORDS.len() + PREFIXES.len(), 1..=2),
    ];
    (
        terms,
        prop::option::weighted(0.25, 0..WORDS.len()),
        any::<bool>(),
        prop::option::of(0..fields),
        // Mostly enough tokens for the whole field, so that a word added at its end changes the snippet.
        prop::option::weighted(0.5, (0..fields, prop_oneof![1 => 1..=8u32, 3 => 16..=64u32])),
    )
        .prop_map(|(terms, excluded, prefix, field, snippet)| Search { terms, excluded, prefix, field, snippet })
}

fn sub() -> impl Strategy<Value = Sub> {
    (0..USERS.len(), prop_oneof![2 => Just(Target::Notes), 1 => Just(Target::Tasks)]).prop_flat_map(|(user, target)| {
        // Mostly `rank` and a small limit: a window that ends before the last matching row, which a change of `rank` crosses.
        let order = prop_oneof![1 => Just(Order::Id), 2 => Just(Order::Rank)];
        let limit = prop_oneof![2 => 1..=2usize, 1 => 3..=5usize];
        let parts = (search(target), any::<bool>(), order, limit);
        parts.prop_map(move |(search, filtered, order, limit)| Sub { user, target, search, filtered, order, limit })
    })
}

fn case() -> impl Strategy<Value = Case> {
    // Mostly one write, so that a batch that changes only `rank` (a move across the end of a window) is frequent.
    let rank = (any::<usize>(), 0..5i64).prop_map(|(seed, rank)| vec![Write::NoteRank { seed, rank }]);
    let append = (any::<usize>(), 0..2usize, word()).prop_map(|(seed, field, word)| vec![Write::NoteAppend { seed, field, word }]);
    // Batches of one change of `rank`, and of one word added to an indexed field, are weighted: they make the two rarest
    // paths (a move across the end of a window, an update of a snippet).
    let writes = prop_oneof![
        3 => prop::collection::vec(write(), 1..=1),
        2 => rank,
        2 => append,
        1 => prop::collection::vec(write(), 2..=2),
    ];
    let away = prop::option::weighted(1.0 / 8.0, any::<usize>());
    let batch = (0..USERS.len(), writes, away).prop_map(|(user, writes, away)| Batch { user, writes, away });
    (
        prop::collection::vec((0..PROJECTS, 0..USERS.len()), 0..=4),
        prop::collection::vec(note_insert(), 4..=10),
        prop::collection::vec(task_insert(), 0..=5),
        prop::collection::vec(sub(), 1..=4),
        prop::collection::vec(batch, 4..=15),
    )
        .prop_map(|(members, notes, tasks, subs, batches)| Case { members, notes, tasks, subs, batches })
}

fn user_id(user: usize) -> String {
    test_id(USERS[user])
}

fn project_id(project: usize) -> String {
    test_id(&format!("p{project}"))
}

fn project_insert(project: usize) -> Value {
    json!({"op": "insert", "collection": "notes/projects", "row": {"id": project_id(project), "name": null}})
}

fn member_id(project: usize, user: usize) -> String {
    test_id(&format!("m{project}{user}"))
}

fn words(text: &[usize]) -> String {
    text.iter().map(|word| WORDS[*word]).collect::<Vec<_>>().join(" ")
}

fn piece(index: usize) -> &'static str {
    WORDS.get(index).copied().unwrap_or_else(|| PREFIXES[index - WORDS.len()])
}

const FIELDS: [&str; 2] = ["title", "body"];

impl Sub {
    fn address(&self) -> &'static str {
        match self.target {
            Target::Notes => NOTES,
            Target::Tasks => TASKS,
        }
    }

    fn search_json(&self) -> Value {
        let Search { terms, excluded, prefix, field, snippet } = &self.search;
        let mut pieces: Vec<String> = excluded.iter().map(|word| format!("-{}", WORDS[*word])).collect();
        pieces.extend(terms.iter().map(|term| piece(*term).to_string()));
        let mut search = json!({"text": pieces.join(" "), "prefix": prefix});
        if let Some(field) = field {
            search["fields"] = json!([FIELDS[*field]]);
        }
        if let Some((field, tokens)) = snippet {
            search["snippets"] = json!([{"field": FIELDS[*field], "tokens": tokens}]);
        }
        search
    }

    fn filter_json(&self) -> Value {
        match (self.filtered, self.target) {
            (false, _) => Value::Null,
            (true, Target::Notes) => json!({"archived": {"_eq": false}}),
            (true, Target::Tasks) => json!({"project": {"_eq": project_id(0)}}),
        }
    }

    fn by_rank(&self) -> bool {
        self.order == Order::Rank && self.target == Target::Notes
    }

    fn order_json(&self) -> Value {
        if self.by_rank() {
            json!([{"field": "rank", "direction": "asc", "nulls": "last"}])
        } else {
            json!([{"field": "id", "direction": "desc", "nulls": "last"}])
        }
    }
}

/// The ids that exist now, read with SQL, and the next fresh number of each kind of row: an insert always takes an id
/// that no row had before, so a row never comes back with a lower `_version`.
struct Stored {
    notes: Vec<String>,
    /// The title and the body of each note, by id.
    texts: BTreeMap<String, (String, Option<String>)>,
    tasks: Vec<String>,
    projects: Vec<usize>,
    members: Vec<(usize, usize)>,
}

fn texts(server: &TestServer) -> BTreeMap<String, (String, Option<String>)> {
    server
        .database
        .with_writer(|conn| {
            let mut statement = conn.prepare("SELECT id, title, body FROM notes_notes").unwrap();
            statement.query_map([], |row| Ok((row.get(0)?, (row.get(1)?, row.get(2)?)))).unwrap().map(Result::unwrap).collect()
        })
        .unwrap()
}

fn ids(server: &TestServer, table: &'static str) -> Vec<String> {
    let sql = match table {
        "notes_projects" => "SELECT id FROM notes_projects ORDER BY id",
        "notes_members" => "SELECT id FROM notes_members ORDER BY id",
        "notes_notes" => "SELECT id FROM notes_notes ORDER BY id",
        "notes_tasks" => "SELECT id FROM notes_tasks ORDER BY id",
        other => panic!("no id statement for {other}"),
    };
    server
        .database
        .with_writer(move |conn| {
            let mut statement = conn.prepare(sql).unwrap();
            statement.query_map([], |row| row.get::<_, String>(0)).unwrap().map(Result::unwrap).collect()
        })
        .unwrap()
}

fn stored(server: &TestServer) -> Stored {
    let projects = (0..PROJECTS).filter(|project| ids(server, "notes_projects").contains(&project_id(*project))).collect();
    let members = ids(server, "notes_members");
    let members = (0..PROJECTS)
        .flat_map(|project| (0..USERS.len()).map(move |user| (project, user)))
        .filter(|(project, user)| members.contains(&member_id(*project, *user)))
        .collect();
    Stored { notes: ids(server, "notes_notes"), texts: texts(server), tasks: ids(server, "notes_tasks"), projects, members }
}

/// The source of fresh row ids of a case.
#[derive(Default)]
struct Fresh(usize);

impl Fresh {
    fn take(&mut self, letter: char) -> String {
        self.0 += 1;
        test_id(&format!("{letter}{}", self.0))
    }
}

fn pick<T: Clone>(list: &[T], seed: usize) -> Option<T> {
    (!list.is_empty()).then(|| list[seed % list.len()].clone())
}

/// The operation of `write` on the rows that exist now, or `None` when there is no row for it.
fn op(write: &Write, now: &Stored, fresh: &mut Fresh) -> Option<Value> {
    let set = |collection: &str, id: Option<String>, set: Value| {
        id.map(|id| json!({"op": "update", "collection": collection, "id": id, "set": set}))
    };
    let delete = |collection: &str, id: Option<String>| id.map(|id| json!({"op": "delete", "collection": collection, "id": id}));
    let note = |seed: &usize| pick(&now.notes, *seed);
    match write {
        Write::NoteInsert { title, body, archived, private, rank, owner, seed } => {
            let project = pick(&now.projects, *seed)?;
            Some(json!({"op": "insert", "collection": NOTES, "row": {
                "id": fresh.take('n'), "title": words(title), "body": body.as_deref().map(words), "archived": archived,
                "private": private, "rank": rank, "owner": user_id(*owner), "project": project_id(project), "secret": "s"
            }}))
        }
        Write::NoteTitle { seed, title } => set(NOTES, note(seed), json!({"title": words(title)})),
        Write::NoteBody { seed, body } => set(NOTES, note(seed), json!({"body": body.as_deref().map(words)})),
        Write::NoteArchived { seed, archived } => set(NOTES, note(seed), json!({"archived": archived})),
        Write::NotePrivate { seed, private } => set(NOTES, note(seed), json!({"private": private})),
        Write::NoteRank { seed, rank } => set(NOTES, note(seed), json!({"rank": rank})),
        Write::NoteSecret { seed, secret } => set(NOTES, note(seed), json!({"secret": secret.map(|s| ["s", "t"][s])})),
        Write::NoteDelete { seed } => delete(NOTES, note(seed)),
        Write::TaskInsert { title, seed } => {
            let project = pick(&now.projects, *seed)?;
            let row = json!({"id": fresh.take('t'), "title": words(title), "project": project_id(project)});
            Some(json!({"op": "insert", "collection": TASKS, "row": row}))
        }
        Write::TaskTitle { seed, title } => set(TASKS, pick(&now.tasks, *seed), json!({"title": words(title)})),
        Write::TaskDelete { seed } => delete(TASKS, pick(&now.tasks, *seed)),
        Write::ProjectDelete { seed } => delete("notes/projects", pick(&now.projects, *seed).map(project_id)),
        Write::ProjectInsert { seed } => {
            let absent: Vec<usize> = (0..PROJECTS).filter(|project| !now.projects.contains(project)).collect();
            pick(&absent, *seed).map(project_insert)
        }
        Write::MemberInsert { seed } => {
            let absent: Vec<(usize, usize)> = now
                .projects
                .iter()
                .flat_map(|project| (0..USERS.len()).map(move |user| (*project, user)))
                .filter(|pair| !now.members.contains(pair))
                .collect();
            pick(&absent, *seed).map(|(project, user)| {
                json!({"op": "insert", "collection": "notes/members", "row": {
                    "id": member_id(project, user), "project": project_id(project), "user": user_id(user)
                }})
            })
        }
        Write::NoteAppend { seed, field, word } => {
            let id = note(seed)?;
            let (title, body) = &now.texts[&id];
            let old = if *field == 0 { Some(title.as_str()) } else { body.as_deref() };
            let new = old.map_or_else(|| WORDS[*word].to_string(), |old| format!("{old} {}", WORDS[*word]));
            set(NOTES, Some(id), json!({ FIELDS[*field]: new }))
        }
        Write::MemberDelete { seed } => delete("notes/members", pick(&now.members, *seed).map(|(project, user)| member_id(project, user))),
    }
}

/// What the clients observed, summed over the cases.
#[derive(Default)]
struct Coverage {
    commits: AtomicUsize,
    inserts: AtomicUsize,
    updates: AtomicUsize,
    deletes: AtomicUsize,
    /// `update` frames whose `_snippets` differ from the held copy's.
    snippet_updates: AtomicUsize,
    /// Snapshots that answered a `sub` with `since` after a reconnect.
    reconnect_snapshots: AtomicUsize,
    /// `insert` or `delete` frames of a window ordered by `rank` with an end, for a commit that changed only `rank`: the row
    /// moved across the end of the window.
    window_moves: AtomicUsize,
    /// Commits that changed `members` while a search of `tasks` was live: a full query of the feed.
    full_queries: AtomicUsize,
    /// Rows held after a commit, over all checks: the searches are not all empty.
    held_rows: AtomicUsize,
    cases: AtomicUsize,
    /// Cases with at least one count of `window_moves`.
    cases_with_a_move: AtomicUsize,
    /// Cases with at least one count of `snippet_updates`.
    cases_with_a_snippet_update: AtomicUsize,
}

fn add(counter: &AtomicUsize, count: usize) {
    counter.fetch_add(count, Ordering::Relaxed);
}

struct Connection {
    user: User,
    /// `None` while the connection is away.
    client: Option<Client>,
    session: String,
    held: Held,
    /// The index in `Case::subs` of each subscription of the connection; its id is `s<index>`.
    subs: Vec<usize>,
}

/// A row of `notes` without `_version`: a write of `secret` alone sends no frame to a user who cannot read it, so the
/// client's `_version` can be older (spec 1b, section 4).
fn comparable(address: &str, rows: &BTreeMap<String, Value>) -> BTreeMap<String, Value> {
    rows.iter()
        .map(|(id, row)| {
            let mut row = row.clone();
            if address == NOTES {
                row.as_object_mut().unwrap().remove("_version");
            }
            (id.clone(), row)
        })
        .collect()
}

/// Sends the `sub` of each subscription of `connection` (with `since` when the client has a number for it) and applies the
/// frames up to each answer, which must be a snapshot. Returns the number of answers.
async fn subscribe(connection: &mut Connection, subs: &[Sub], with_since: bool) -> usize {
    let client = connection.client.as_mut().expect("a connection that is here");
    for index in &connection.subs {
        let sub = &subs[*index];
        let id = format!("s{index}");
        let mut frame = json!({
            "t": "sub", "id": id, "collection": sub.address(), "where": sub.filter_json(), "search": sub.search_json(),
            "orderBy": sub.order_json(), "limit": sub.limit
        });
        if with_since && let Some(since) = connection.held.applied(&id) {
            frame["since"] = json!(since);
        }
        client.send(frame).await;
        loop {
            let message = client.next().await;
            connection.held.apply(&message);
            let answer = (message["t"] == "snapshot" || message["t"] == "delta") && message["sub"] == id
                || message["t"] == "error" && message["id"] == id;
            if answer {
                assert_eq!(message["t"], "snapshot", "{} {id}: {message}", connection.user.id);
                break;
            }
        }
    }
    connection.subs.len()
}

/// Each connection that is here reads up to the commit of `seq` (`Held::apply_until_commit`), counting the frames; then
/// every subscription holds the rows of a new query of its window.
async fn check(server: &TestServer, connections: &mut [Connection], subs: &[Sub], seq: Option<u64>, rank_only: bool, coverage: &Coverage) {
    for connection in connections.iter_mut() {
        // A connection that is away is checked after it comes back.
        let Some(client) = connection.client.as_mut() else { continue };
        if let Some(seq) = seq {
            let before = connection.held.subs.clone();
            let frames = client.apply_until_commit(&mut connection.held, seq).await;
            for frame in frames.iter().filter(|frame| frame["t"] == "change") {
                let sub = frame["sub"].as_str().unwrap();
                match frame["event"].as_str() {
                    Some("insert") => add(&coverage.inserts, 1),
                    Some("update") => {
                        add(&coverage.updates, 1);
                        let old = before.get(sub).and_then(|rows| rows.get(frame["row"]["id"].as_str().unwrap()));
                        if old.is_some_and(|old| old.get("_snippets") != frame["row"].get("_snippets")) {
                            add(&coverage.snippet_updates, 1);
                        }
                    }
                    _ => add(&coverage.deletes, 1),
                }
                let index: usize = sub[1..].parse().unwrap();
                let closed = matches!(connection.held.window_end(sub), Some(Some(_)));
                if rank_only && subs[index].by_rank() && closed && frame["event"] != "update" {
                    add(&coverage.window_moves, 1);
                }
            }
        }
        assert!(connection.held.ended.is_empty(), "{}: a search ended: {:?}", connection.user.id, connection.held.ended);
        assert_eq!((connection.held.unknown_updates, connection.held.unknown_deletes), (0, 0), "{}", connection.user.id);
        for index in &connection.subs {
            let (sub, id) = (&subs[*index], format!("s{index}"));
            let end = connection.held.window_end(&id).unwrap_or_else(|| panic!("{id} is not live"));
            let expected = server
                .search_window_rows_of(&connection.user, sub.address(), &sub.filter_json(), &sub.search_json(), &sub.order_json(), end)
                .unwrap();
            let held = &connection.held.subs[&id];
            add(&coverage.held_rows, held.len());
            assert_eq!(
                comparable(sub.address(), held),
                comparable(sub.address(), &expected),
                "{} {id} {sub:?} after seq {seq:?}",
                connection.user.id
            );
        }
    }
}

async fn run(case: Case, coverage: &Coverage) {
    let server = start(SEARCH_SCHEMA).await;
    server.add_users(&[user_id(2)]);
    let users: Vec<User> = (0..USERS.len()).map(|user| ferrobase_data::test_user(user_id(user), "member")).collect();
    let mut fresh = Fresh::default();
    // The first rows, in one commit before any connection.
    let mut first: Vec<Value> = (0..PROJECTS).map(project_insert).collect();
    let mut members = case.members.clone();
    members.sort_unstable();
    members.dedup();
    first.extend(members.iter().map(|(project, user)| {
        json!({"op": "insert", "collection": "notes/members", "row": {
            "id": member_id(*project, *user), "project": project_id(*project), "user": user_id(*user)
        }})
    }));
    let now = Stored { notes: Vec::new(), texts: BTreeMap::new(), tasks: Vec::new(), projects: (0..PROJECTS).collect(), members };
    first.extend(case.notes.iter().chain(&case.tasks).filter_map(|write| op(write, &now, &mut fresh)));
    let mut last = server.write_as(&users[0], Value::Array(first)).unwrap();
    let mut connections: Vec<Connection> = Vec::new();
    for (index, sub) in case.subs.iter().enumerate() {
        let position = match connections.iter().position(|connection| connection.user.id.as_str() == user_id(sub.user)) {
            Some(position) => position,
            None => {
                let (client, ready) = Client::connect_resuming(server.port, &user_id(sub.user), None).await;
                let session = ready["session"].as_str().unwrap().to_string();
                connections.push(Connection {
                    user: users[sub.user].clone(),
                    client: Some(client),
                    session,
                    held: Held::default(),
                    subs: Vec::new(),
                });
                connections.len() - 1
            }
        };
        connections[position].subs.push(index);
    }
    for connection in &mut connections {
        subscribe(connection, &case.subs, false).await;
    }
    check(&server, &mut connections, &case.subs, None, false, coverage).await;
    let tasks_live = case.subs.iter().any(|sub| sub.target == Target::Tasks);
    for batch in &case.batches {
        let away = batch.away.map(|seed| seed % connections.len());
        if let Some(away) = away {
            // The client goes away; the server sees the socket close.
            connections[away].client = None;
        }
        let now = stored(&server);
        let ops: Vec<Value> = batch.writes.iter().filter_map(|write| op(write, &now, &mut fresh)).collect();
        let written = if ops.is_empty() { None } else { server.write_as(&users[batch.user], Value::Array(ops)).ok() };
        // A batch whose changes cancel out (an update to the stored value) makes no commit, and the write gives the
        // current sequence number (part 3a): no client gets a commit frame for it.
        let seq = written.filter(|seq| *seq > last);
        if let Some(seq) = seq {
            last = seq;
            add(&coverage.commits, 1);
            let members = batch.writes.iter().any(|write| matches!(write, Write::MemberInsert { .. } | Write::MemberDelete { .. }));
            if members && tasks_live {
                add(&coverage.full_queries, 1);
            }
        }
        let rank_only = batch.writes.iter().all(|write| matches!(write, Write::NoteRank { .. }));
        check(&server, &mut connections, &case.subs, seq, rank_only, coverage).await;
        if let Some(away) = away {
            let connection = &mut connections[away];
            let (client, ready) = Client::connect_resuming(server.port, connection.user.id.as_str(), Some(&connection.session)).await;
            assert_eq!(ready["resumed"], true, "{ready}");
            connection.client = Some(client);
            connection.held.reconnect();
            add(&coverage.reconnect_snapshots, subscribe(connection, &case.subs, true).await);
            check(&server, &mut connections, &case.subs, None, false, coverage).await;
        }
    }
}

/// Runs the cases with `runner` and returns what the clients observed.
fn run_cases(mut runner: TestRunner) -> Coverage {
    let coverage = Coverage::default();
    runner
        .run(&case(), |case| {
            let load = |counter: &AtomicUsize| counter.load(Ordering::Relaxed);
            let (moves, snippets) = (load(&coverage.window_moves), load(&coverage.snippet_updates));
            let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
            runtime.block_on(run(case, &coverage));
            add(&coverage.cases, 1);
            add(&coverage.cases_with_a_move, usize::from(load(&coverage.window_moves) > moves));
            add(&coverage.cases_with_a_snippet_update, usize::from(load(&coverage.snippet_updates) > snippets));
            Ok(())
        })
        .unwrap();
    coverage
}

const CASES: u32 = 200;

#[test]
fn after_every_commit_a_search_holds_the_rows_of_a_new_query() {
    // A failing case is saved beside this file, in `search_property.proptest-regressions`, and runs first next time.
    let config = Config {
        cases: CASES,
        source_file: Some(file!()),
        failure_persistence: Some(Box::new(FileFailurePersistence::WithSource("proptest-regressions"))),
        ..Config::default()
    };
    // A random seed: the test asserts the property only. The counts are asserted on the fixed seed below.
    run_cases(TestRunner::new(config));
}

/// The cases reach every path of the feed of a search. A fixed seed, so that a count of zero is a defect of the strategy,
/// never a chance of one run. Each connection reads up to the commit of a batch before the next write, so no query reads
/// ahead and the frames that the clients observe are the same in each run.
#[test]
fn the_strategy_reaches_every_path_of_a_live_search_on_a_fixed_seed() {
    let config = Config { cases: CASES, failure_persistence: None, max_shrink_iters: 0, ..Config::default() };
    let coverage = run_cases(TestRunner::new_with_rng(config, TestRng::deterministic_rng(RngAlgorithm::ChaCha)));
    let counts = [
        ("commits", &coverage.commits),
        ("inserts", &coverage.inserts),
        ("updates", &coverage.updates),
        ("deletes", &coverage.deletes),
        ("updates of a snippet", &coverage.snippet_updates),
        ("snapshots after a reconnect", &coverage.reconnect_snapshots),
        ("moves across the end of a window", &coverage.window_moves),
        ("full queries (a dependency changed)", &coverage.full_queries),
        ("held rows", &coverage.held_rows),
    ]
    .map(|(name, counter)| (name, counter.load(Ordering::Relaxed)));
    println!("{counts:?}");
    for (name, count) in counts {
        assert!(count > 0, "the cases reach no {name}: {counts:?}");
    }
    // The two rarest paths have a stated minimum share of the cases (the strategy weights them: small limits on `rank`
    // with 4 to 10 notes, and words added to the indexed fields of held rows).
    let cases = coverage.cases.load(Ordering::Relaxed);
    for (name, counter) in [
        ("a move across the end of a window", &coverage.cases_with_a_move),
        ("an update of a snippet", &coverage.cases_with_a_snippet_update),
    ] {
        let reached = counter.load(Ordering::Relaxed);
        println!("cases with {name}: {reached} of {cases}");
        assert!(reached * 100 >= cases * MIN_SHARE_PERCENT, "only {reached} of {cases} cases have {name}");
    }
}

/// The least share of the cases, in percent, that has a move across the end of a window, and that has an update of a snippet.
const MIN_SHARE_PERCENT: usize = 12;
