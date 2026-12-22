//! Snapshots of a dependent collection (a read rule with `exists`), the id query of the change feed,
//! the row limit, and the consistency of `seq` with the rows.
use std::{
    collections::BTreeSet,
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use ferrobase_data::{
    Authority, CollectionName, Commit, Database, Exists, Expr, MAX_SNAPSHOT_ROWS, Op, Operand, Options, PackageName, QueryError, Row,
    RowId, RowRule, RuleTree, Schema, Snapshot, Through, ThroughOperand, User, Value, test_id,
};
use proptest::{
    prelude::*,
    test_runner::{Config, TestRunner},
};

use crate::support;

/// `notes` is dependent: a note is visible to a member of its project. `members` has a pure read rule:
/// a user reads the own member rows. `members` declares an index on `project`.
const SCHEMA: &str = r#"{
    "formatVersion": 6,
    "collections": {
        "projects": {
            "fields": { "name": { "type": "text", "required": false } },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": null, "delete": null }
        },
        "members": {
            "fields": {
                "project": { "type": "relation", "target": "projects", "onDelete": "cascade", "required": true },
                "user": { "type": "text", "required": true }
            },
            "indexes": [{ "fields": ["project"], "unique": false }],
            "rules": {
                "read": { "user": { "_eq": { "_user": "id" } } },
                "create": {}, "update": {}, "delete": {}
            }
        },
        "notes": {
            "fields": {
                "project": { "type": "relation", "target": "projects", "onDelete": "cascade", "required": true },
                "title": { "type": "text", "required": true },
                "owner": { "type": "text", "required": true }
            },
            "indexes": [],
            "rules": {
                "read": { "_exists": { "_collection": "members", "_on": { "project": { "_field": "project" }, "user": { "_user": "id" } } } },
                "create": {}, "update": {}, "delete": {}
            }
        }
    }
}"#;

fn schema() -> Schema {
    Schema::from_compiled(&PackageName::parse("dep").unwrap(), SCHEMA).unwrap()
}

fn name(short: &str) -> CollectionName {
    CollectionName::parse(&format!("dep/{short}")).unwrap()
}

fn notes() -> CollectionName {
    name("notes")
}

fn members() -> CollectionName {
    name("members")
}

/// The user whose id is `test_id(name)`.
fn user(name: &str) -> User {
    ferrobase_data::test_user(test_id(name), "member")
}

/// The name of a test id: the inverse of `test_id`.
fn name_of(id: &str) -> String {
    let bytes: Vec<u8> =
        (1..id.len() - 1).step_by(2).map(|at| u8::from_str_radix(&id[at..at + 2], 16).unwrap()).take_while(|byte| *byte != 0).collect();
    String::from_utf8(bytes).unwrap()
}

fn text(value: &str) -> Value {
    Value::Text(value.into())
}

/// The tables of the schema, and the index that `members` declares.
fn open(dir: &Path) -> Database {
    let db = Database::open(&dir.join("data"), schema(), Options::default()).unwrap();
    let ddl = support::ddl(&schema());
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    db
}

#[derive(Debug, Clone)]
struct Member {
    id: String,
    project: String,
    user: String,
}

#[derive(Debug, Clone)]
struct Note {
    id: String,
    project: String,
    title: String,
    owner: String,
}

#[derive(Debug, Clone, Default)]
struct Data {
    projects: Vec<String>,
    members: Vec<Member>,
    notes: Vec<Note>,
}

impl Member {
    /// A member whose id, project and user are `test_id` of the names.
    fn new(id: impl AsRef<str>, project: impl AsRef<str>, user: impl AsRef<str>) -> Self {
        Member { id: test_id(id.as_ref()), project: test_id(project.as_ref()), user: test_id(user.as_ref()) }
    }

    fn row(&self) -> Row {
        [("id", text(&self.id)), ("project", text(&self.project)), ("user", text(&self.user)), ("_version", Value::Int(1))]
            .into_iter()
            .map(|(key, value)| (key.to_string(), value))
            .collect()
    }
}

impl Note {
    /// A note whose id, project and owner are `test_id` of the names.
    fn new(id: impl AsRef<str>, project: impl AsRef<str>, title: impl Into<String>, owner: impl AsRef<str>) -> Self {
        Note { id: test_id(id.as_ref()), project: test_id(project.as_ref()), title: title.into(), owner: test_id(owner.as_ref()) }
    }

    fn row(&self) -> Row {
        [
            ("id", text(&self.id)),
            ("project", text(&self.project)),
            ("title", text(&self.title)),
            ("owner", text(&self.owner)),
            ("_version", Value::Int(1)),
        ]
        .into_iter()
        .map(|(key, value)| (key.to_string(), value))
        .collect()
    }
}

/// Replaces the rows of all three tables with `data`, in one transaction on the writer (no commit, no seq).
fn load(db: &Database, data: &Data) {
    let data = data.clone();
    db.with_writer(move |conn| {
        let tx = conn.transaction().unwrap();
        tx.execute_batch("DELETE FROM dep_notes; DELETE FROM dep_members; DELETE FROM dep_projects;").unwrap();
        {
            let mut project = tx.prepare("INSERT INTO dep_projects (id) VALUES (?)").unwrap();
            for id in &data.projects {
                project.execute([id]).unwrap();
            }
            let mut member = tx.prepare("INSERT INTO dep_members (id, project, user) VALUES (?, ?, ?)").unwrap();
            for m in &data.members {
                member.execute([&m.id, &m.project, &m.user]).unwrap();
            }
            let mut note = tx.prepare("INSERT INTO dep_notes (id, project, title, owner) VALUES (?, ?, ?, ?)").unwrap();
            for n in &data.notes {
                note.execute([&n.id, &n.project, &n.title, &n.owner]).unwrap();
            }
        }
        tx.commit().unwrap();
    })
    .unwrap();
}

/// The model of the read rule of `notes`: a member row of the note's project for the user exists.
fn is_member(data: &Data, project: &str, user: &str) -> bool {
    data.members.iter().any(|m| m.project == project && m.user == user)
}

/// The notes that the model lets `user` read and that pass `filter`, in id order.
fn model_notes(data: &Data, user: &User, filter: Option<&Expr>) -> Vec<Row> {
    let mut rows: Vec<Row> = data
        .notes
        .iter()
        .filter(|n| is_member(data, &n.project, user.id.as_str()))
        .map(Note::row)
        .filter(|row| filter.is_none_or(|f| f.eval(row, user)))
        .collect();
    rows.sort_by(|a, b| id_of(a).cmp(id_of(b)));
    rows
}

fn model_members(data: &Data, user: &User, filter: Option<&Expr>) -> Vec<Row> {
    let mut rows: Vec<Row> = data
        .members
        .iter()
        .filter(|m| m.user == user.id.as_str())
        .map(Member::row)
        .filter(|row| filter.is_none_or(|f| f.eval(row, user)))
        .collect();
    rows.sort_by(|a, b| id_of(a).cmp(id_of(b)));
    rows
}

fn id_of(row: &Row) -> &str {
    match &row["id"] {
        Value::Text(id) => id,
        other => panic!("an id is text, not {other:?}"),
    }
}

fn row_ids(snapshot: &Snapshot) -> Vec<String> {
    snapshot.rows.iter().map(|row| id_of(row).to_string()).collect()
}

/// The filter of a test, read from its text as the server reads a frame.
fn expr(json: serde_json::Value) -> Expr {
    ferrobase_data::condition_from_str(&json.to_string()).unwrap()
}

fn row_id_list(ids: &[&str]) -> Vec<RowId> {
    ids.iter().map(|id| RowId::from(*id)).collect()
}

/// Projects p0..p5; users u0..u3 are members of some projects (u0 twice of p1), u4 of none; 60 notes.
fn sample() -> Data {
    let projects: Vec<String> = (0..6).map(|p| test_id(&format!("p{p}"))).collect();
    let mut members = Vec::new();
    for u in 0..4 {
        for p in 0..6 {
            if (u * 3 + p) % 4 != 0 {
                members.push(Member::new(format!("m{u}{p}"), format!("p{p}"), format!("u{u}")));
            }
        }
    }
    members.push(Member::new("m_dup", "p1", "u0"));
    let titles = ["a", "b", "m", "x", "z"];
    let notes = (0..60).map(|i| Note::new(format!("n{i:02}"), format!("p{}", i % 6), titles[i % 5], format!("u{}", i % 3))).collect();
    Data { projects, members, notes }
}

fn filters() -> Vec<Expr> {
    vec![
        expr(serde_json::json!({"owner": {"_eq": test_id("u1")}})),
        expr(serde_json::json!({"title": {"_gt": "m"}})),
        expr(serde_json::json!({"_or": [{"owner": {"_eq": test_id("u0")}}, {"project": {"_in": [test_id("p2"), test_id("p3")]}}]})),
        expr(serde_json::json!({"_not": {"title": {"_eq": "b"}}})),
    ]
}

#[test]
fn a_query_of_a_dependent_collection_gives_the_rows_of_the_model_for_each_user_with_and_without_a_filter() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    let data = sample();
    load(&db, &data);
    for u in 0..5 {
        let user = user(&format!("u{u}"));
        let snapshot = db.query(&user, &notes(), None).unwrap();
        assert_eq!(snapshot.rows, model_notes(&data, &user, None), "{}", user.id);
        assert_eq!(snapshot.seq, 1, "the load by raw SQL moved the number up by 1, with no commit");
        if u == 4 {
            assert!(snapshot.rows.is_empty(), "a user who is a member of no project sees no note");
        } else {
            assert!(!snapshot.rows.is_empty(), "{} sees some notes", user.id);
        }
        for filter in filters() {
            let snapshot = db.query(&user, &notes(), Some(&filter)).unwrap();
            assert_eq!(snapshot.rows, model_notes(&data, &user, Some(&filter)), "{} {filter:?}", user.id);
        }
    }
    // u0 is a member of p1 twice: each note of p1 comes once
    let p1 = expr(serde_json::json!({"project": {"_eq": test_id("p1")}}));
    assert_eq!(db.query(&user("u0"), &notes(), Some(&p1)).unwrap().rows.len(), 10);
}

#[test]
fn a_dependent_query_reads_the_member_rows_as_they_are_now() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    let data = sample();
    load(&db, &data);
    let u1 = user("u1");
    let before = db.query(&u1, &notes(), None).unwrap();
    // u1 leaves p0 (m10): the notes of p0 leave the snapshot, and the snapshot has the commit's seq
    let seq = db.write(&u1, vec![Op::Delete { collection: members(), id: test_id("m10").into() }]).unwrap();
    let after = db.query(&u1, &notes(), None).unwrap();
    assert_eq!(after.seq, seq);
    let mut changed = data.clone();
    changed.members.retain(|m| m.id != test_id("m10"));
    assert_eq!(after.rows, model_notes(&changed, &u1, None));
    assert!(after.rows.len() < before.rows.len());
}

#[test]
fn query_ids_gives_the_visible_rows_among_the_ids_once_each_in_id_order() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    let data = sample();
    load(&db, &data);
    // Full authority: u1 may not read n59, and a user's delete of it is `not_found`.
    let seq = db.write_as(&Authority::Full, vec![Op::Delete { collection: name("notes"), id: test_id("n59").into() }]).unwrap();
    let u1 = user("u1");
    let n59 = test_id("n59");
    let visible: Vec<String> = model_notes(&data, &u1, None).iter().map(|row| id_of(row).to_string()).filter(|id| *id != n59).collect();
    let hidden: Vec<String> = data.notes.iter().map(|n| n.id.clone()).filter(|id| !visible.contains(id) && *id != n59).collect();
    let (v1, v2, h1) = (visible[3].as_str(), visible[0].as_str(), hidden[0].as_str());
    // a visible id twice, a hidden id, an id that does not exist, the deleted id; the order of the list does not count
    let snapshot = db.query_ids(&u1, &notes(), None, &row_id_list(&[v1, &test_id("nobody"), h1, v2, v1, &n59])).unwrap();
    assert_eq!(row_ids(&snapshot), vec![v2.to_string(), v1.to_string()]);
    assert_eq!(snapshot.seq, seq);
    let full = db.query(&u1, &notes(), None).unwrap();
    assert_eq!(snapshot.rows, full.rows.iter().filter(|row| [v1, v2].contains(&id_of(row))).cloned().collect::<Vec<_>>());
    // with a filter
    let filter = expr(serde_json::json!({"id": {"_eq": v1}}));
    assert_eq!(row_ids(&db.query_ids(&u1, &notes(), Some(&filter), &row_id_list(&[v1, v2])).unwrap()), vec![v1.to_string()]);
    // an empty list: no rows, the current seq
    let empty = db.query_ids(&u1, &notes(), None, &[]).unwrap();
    assert_eq!((empty.rows.len(), empty.seq), (0, seq));
    // a pure collection: u1's own member rows only
    let own =
        db.query_ids(&u1, &members(), None, &row_id_list(&[&test_id("m13"), &test_id("m01"), &test_id("m12"), &test_id("m13")])).unwrap();
    assert_eq!(row_ids(&own), vec![test_id("m12"), test_id("m13")]);
}

#[test]
fn query_ids_refuses_an_unknown_collection_and_a_bad_filter_as_query_does() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    let unknown = name("nothing");
    let ids = row_id_list(&[&test_id("n1")]);
    assert_eq!(db.query_ids(&user("u0"), &unknown, None, &ids).unwrap_err(), db.query(&user("u0"), &unknown, None).unwrap_err());
    let bad = expr(serde_json::json!({"owner": {"_eq": {"_user": "id"}}}));
    let error = db.query_ids(&user("u0"), &notes(), Some(&bad), &ids).unwrap_err();
    assert_eq!(error, db.query(&user("u0"), &notes(), Some(&bad)).unwrap_err());
    assert_eq!(error.code(), "invalid_expression");
}

#[test]
fn query_ids_with_more_ids_than_one_chunk_reads_every_chunk() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    let data = Data {
        projects: vec![test_id("p0"), test_id("p1")],
        members: vec![Member::new("m0", "p0", "u0")],
        notes: (0..1300).map(|i| Note::new(format!("n{i:04}"), format!("p{}", i % 7 / 6), format!("t{}", i % 2), "u0")).collect(),
    };
    load(&db, &data);
    let u0 = user("u0");
    // 1 200 ids in reverse order, plus 30 that do not exist: three chunks
    let mut ids: Vec<RowId> = (0..1200).rev().map(|i| RowId::from(test_id(&format!("n{i:04}")))).collect();
    ids.extend((0..30).map(|i| RowId::from(test_id(&format!("x{i}")))));
    let wanted: BTreeSet<String> = (0..1200).map(|i| test_id(&format!("n{i:04}"))).collect();
    let expected: Vec<Row> = model_notes(&data, &u0, None).into_iter().filter(|row| wanted.contains(id_of(row))).collect();
    assert!(expected.len() > 1000, "most of them are visible: {}", expected.len());
    assert_eq!(db.query_ids(&u0, &notes(), None, &ids).unwrap().rows, expected);
    let filter = expr(serde_json::json!({"title": {"_eq": "t1"}}));
    let expected: Vec<Row> = model_notes(&data, &u0, Some(&filter)).into_iter().filter(|row| wanted.contains(id_of(row))).collect();
    assert_eq!(db.query_ids(&u0, &notes(), Some(&filter), &ids).unwrap().rows, expected);
}

/// `count` notes of p0 that u0 can read, and 50 of p1 that u0 cannot.
fn many_notes(count: usize) -> Data {
    let mut notes: Vec<Note> = (0..count).map(|i| Note::new(format!("n{i:05}"), "p0", format!("t{}", i % 2), "u0")).collect();
    notes.extend((0..50).map(|i| Note::new(format!("h{i:05}"), "p1", "t0", "u0")));
    Data { projects: vec![test_id("p0"), test_id("p1")], members: vec![Member::new("m0", "p0", "u0")], notes }
}

#[test]
fn a_dependent_query_gives_at_most_ten_thousand_rows_and_refuses_more_with_too_many_rows() {
    assert_eq!(MAX_SNAPSHOT_ROWS, 10_000);
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    let u0 = user("u0");
    load(&db, &many_notes(10_000));
    assert_eq!(db.query(&u0, &notes(), None).unwrap().rows.len(), 10_000, "10 000 visible rows pass; hidden rows do not count");
    load(&db, &many_notes(10_001));
    let error = db.query(&u0, &notes(), None).unwrap_err();
    assert_eq!(error, QueryError::TooManyRows { limit: 10_000 });
    assert_eq!(error.code(), "too_many_rows");
    assert!(error.to_string().contains("10000"), "{error}");
    // a filter that narrows the result passes
    let filter = expr(serde_json::json!({"title": {"_eq": "t1"}}));
    assert_eq!(db.query(&u0, &notes(), Some(&filter)).unwrap().rows.len(), 5_000);
    // query_ids has no limit: its input bounds it
    let ids: Vec<RowId> = (0..10_001).map(|i| RowId::from(test_id(&format!("n{i:05}")))).collect();
    assert_eq!(db.query_ids(&u0, &notes(), None, &ids).unwrap().rows.len(), 10_001);
}

/// The limit holds for every collection (spec 2a, section 6): also one whose read rule has no `exists`.
#[test]
fn a_collection_whose_read_rule_has_no_exists_has_the_same_row_limit() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    let data = Data {
        projects: vec![test_id("p0")],
        members: (0..10_001).map(|i| Member::new(format!("m{i:05}"), "p0", "u0")).collect(),
        notes: vec![],
    };
    load(&db, &data);
    assert_eq!(db.query(&user("u0"), &members(), None).unwrap_err(), QueryError::TooManyRows { limit: 10_000 });
}

// ---- Consistency: rows and seq come from one read transaction ----

/// The project of alice's member row after commit `n`: pa after an odd commit, pb after an even one
/// (and before the first).
fn project_after(n: u64) -> &'static str {
    if n % 2 == 1 { "pa" } else { "pb" }
}

fn note_id(n: u64) -> String {
    test_id(&format!("n{n:06}"))
}

/// The state at seq `s`: commit k (base + 1..=s) added note k to `project_after(k)` and moved alice's member
/// row to that project. So alice sees exactly the notes k <= s of the parity of s, and note s is one
/// of them. `snapshot` must be exactly that state, restricted to `among` when given.
fn assert_state_at_seq(snapshot: &Snapshot, base: u64, among: Option<&BTreeSet<u64>>) {
    let s = snapshot.seq;
    let expected: Vec<String> =
        (base + 1..=s).filter(|k| k % 2 == s % 2).filter(|k| among.is_none_or(|ids| ids.contains(k))).map(note_id).collect();
    assert_eq!(row_ids(snapshot), expected, "seq {s}");
    for row in &snapshot.rows {
        let n: u64 = name_of(id_of(row))[1..].parse().unwrap();
        assert_eq!(row["title"], text(&n.to_string()), "seq {s}");
        assert_eq!(row["project"], text(&test_id(project_after(n))), "seq {s}");
    }
}

#[test]
fn a_snapshot_is_the_state_at_its_seq_while_a_writer_commits() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    let alice = user("alice");
    // set-up outside the change feed: no commit, and the number moves up by 1 (the base); commit n has the number n
    load(
        &db,
        &Data {
            projects: vec![test_id("pa"), test_id("pb")],
            members: vec![Member::new("m_alice", project_after(0), "alice")],
            notes: vec![],
        },
    );
    let base = db.seq().unwrap();
    let stop = AtomicBool::new(false);
    std::thread::scope(|scope| {
        let writer = ferrobase_spawn::spawn_scoped(scope, || {
            let mut n = base;
            // at most 5 000 commits: alice then sees at most 2 500 notes, far below the row limit
            while !stop.load(Ordering::Relaxed) && n < base + 5_000 {
                n += 1;
                let note: Row = [
                    ("id", text(&note_id(n))),
                    ("project", text(&test_id(project_after(n)))),
                    ("title", text(&n.to_string())),
                    ("owner", text(&test_id("alice"))),
                ]
                .into_iter()
                .map(|(key, value)| (key.to_string(), value))
                .collect();
                let ops = vec![
                    Op::Insert { collection: notes(), row: note },
                    Op::Update {
                        collection: members(),
                        id: test_id("m_alice").into(),
                        set: [("project".to_string(), text(&test_id(project_after(n))))].into(),
                    },
                ];
                assert_eq!(db.write(&alice, ops).unwrap(), n);
            }
            n
        });
        let started = Instant::now();
        let (mut full, mut by_id) = (0, 0);
        let mut seen = BTreeSet::new();
        let mut last = 0;
        while full < 300 || by_id < 300 || seen.len() < 50 {
            assert!(started.elapsed() < Duration::from_secs(120), "the reader saw {} seqs in {full} queries", seen.len());
            let snapshot = db.query(&alice, &notes(), None).unwrap();
            assert_state_at_seq(&snapshot, base, None);
            assert!(snapshot.seq >= last, "seq went back from {last} to {}", snapshot.seq);
            last = snapshot.seq;
            seen.insert(snapshot.seq);
            full += 1;
            // ids up to beyond the commits that can come, every third one left out, in reverse and twice
            let among: BTreeSet<u64> = (1..=last + 600).filter(|k| k % 3 != 0).collect();
            let mut ids: Vec<RowId> = among.iter().rev().map(|k| RowId::from(note_id(*k).as_str())).collect();
            ids.extend(among.iter().take(20).map(|k| RowId::from(note_id(*k).as_str())));
            let snapshot = db.query_ids(&alice, &notes(), None, &ids).unwrap();
            assert_state_at_seq(&snapshot, base, Some(&among));
            assert!(snapshot.seq >= last);
            last = snapshot.seq;
            seen.insert(snapshot.seq);
            by_id += 1;
        }
        stop.store(true, Ordering::Relaxed);
        let commits = writer.join().unwrap() - base;
        println!("consistency: {full} queries and {by_id} id queries saw {} seqs during {commits} commits", seen.len());
    });
}

// ---- Property: query_ids is query restricted to the ids ----

#[derive(Debug, Clone)]
struct Case {
    data: Data,
    user: usize,
    note_filter: Option<usize>,
    member_filter: Option<usize>,
    note_ids: Vec<usize>,
    member_ids: Vec<usize>,
}

const TITLES: [&str; 4] = ["a", "b", "m", "z"];

fn case() -> impl Strategy<Value = Case> {
    let members = proptest::collection::vec((0..4usize, 0..4usize), 0..12);
    let notes = proptest::collection::vec((0..4usize, 0..4usize, 0..4usize), 0..25);
    let ids = || proptest::collection::vec(0..30usize, 0..40);
    (members, notes, 0..4usize, proptest::option::of(0..5usize), proptest::option::of(0..3usize), ids(), ids()).prop_map(
        |(members, notes, user, note_filter, member_filter, note_ids, member_ids)| Case {
            data: Data {
                projects: (0..4).map(|p| test_id(&format!("p{p}"))).collect(),
                members: members
                    .into_iter()
                    .enumerate()
                    .map(|(i, (p, u))| Member::new(format!("m{i:02}"), format!("p{p}"), format!("u{u}")))
                    .collect(),
                notes: notes
                    .into_iter()
                    .enumerate()
                    .map(|(i, (p, t, o))| Note::new(format!("n{i:02}"), format!("p{p}"), TITLES[t], format!("u{o}")))
                    .collect(),
            },
            user,
            note_filter,
            member_filter,
            note_ids,
            member_ids,
        },
    )
}

fn note_filter(index: usize) -> Expr {
    let mut all = filters();
    all.push(expr(serde_json::json!({"_and": [{"owner": {"_eq": test_id("u2")}}, {"title": {"_lte": "m"}}]})));
    all.swap_remove(index)
}

fn member_filter(index: usize) -> Expr {
    let all = [
        serde_json::json!({"project": {"_eq": test_id("p1")}}),
        serde_json::json!({"project": {"_in": [test_id("p0"), test_id("p3")]}}),
        serde_json::json!({"_not": {"project": {"_eq": test_id("p2")}}}),
    ];
    expr(all[index].clone())
}

/// `query_ids` against `query` restricted to the ids, and `query` against the model.
fn check(
    db: &Database,
    collection: &CollectionName,
    user: &User,
    filter: Option<&Expr>,
    ids: &[RowId],
    model: &[Row],
) -> Result<(), TestCaseError> {
    let full = db.query(user, collection, filter).unwrap();
    prop_assert_eq!(&full.rows, &model.to_vec());
    let wanted: BTreeSet<&str> = ids.iter().map(RowId::as_str).collect();
    let by_id = db.query_ids(user, collection, filter, ids).unwrap();
    let expected: Vec<Row> = full.rows.iter().filter(|row| wanted.contains(id_of(row))).cloned().collect();
    prop_assert_eq!(by_id.rows, expected);
    prop_assert_eq!(by_id.seq, full.seq);
    Ok(())
}

#[test]
fn query_ids_equals_query_restricted_to_the_ids_for_a_dependent_and_a_pure_collection() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    let mut runner = TestRunner::new(Config::with_cases(300));
    runner
        .run(&case(), |case| {
            load(&db, &case.data);
            let user = user(&format!("u{}", case.user));
            let ids =
                |list: &[usize], prefix: &str| list.iter().map(|i| RowId::from(test_id(&format!("{prefix}{i:02}")))).collect::<Vec<_>>();
            let filter = case.note_filter.map(note_filter);
            let model = model_notes(&case.data, &user, filter.as_ref());
            check(&db, &notes(), &user, filter.as_ref(), &ids(&case.note_ids, "n"), &model)?;
            let filter = case.member_filter.map(member_filter);
            let model = model_members(&case.data, &user, filter.as_ref());
            check(&db, &members(), &user, filter.as_ref(), &ids(&case.member_ids, "m"), &model)
        })
        .unwrap();
}

// ---- Performance: the exists subquery searches the members index ----

#[test]
fn a_dependent_query_searches_the_index_of_the_dependency() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    let projects: Vec<String> = (0..50).map(|p| test_id(&format!("p{p:02}"))).collect();
    let mut members: Vec<Member> = (0..5).map(|p| Member::new(format!("ma{p}"), format!("p{p:02}"), "alice")).collect();
    members.extend((0..1995).map(|i| Member::new(format!("m{i:04}"), format!("p{:02}", i % 50), format!("x{}", i % 400))));
    let notes_rows: Vec<Note> = (0..5000).map(|i| Note::new(format!("n{i:04}"), format!("p{:02}", i % 50), "t", "x")).collect();
    load(&db, &Data { projects, members, notes: notes_rows });
    let alice = user("alice");
    let started = Instant::now();
    let snapshot = db.query(&alice, &notes(), None).unwrap();
    let elapsed = started.elapsed();
    assert_eq!(snapshot.rows.len(), 500);
    let started = Instant::now();
    assert_eq!(db.query(&alice, &notes(), None).unwrap().rows.len(), 500);
    let warm = started.elapsed();
    // the statement of `query`: the read rule over the table aliased `r`, in id order, with the limit
    let schema = schema();
    let rule = schema.collections[&notes()].rules.read.clone().unwrap();
    let (condition, params) = rule.to_sql(&schema, &notes(), &alice);
    // Allowed text built from a variable: the condition is the SQL that the rule compiler under test generates, and the
    // plan of the product's own statement is what the test reads.
    let sql = format!(
        "EXPLAIN QUERY PLAN SELECT r.\"id\", r.\"owner\", r.\"project\", r.\"title\", r.\"_version\" FROM \"dep_notes\" AS r WHERE ({condition}) ORDER BY r.\"id\" COLLATE BINARY LIMIT 10001"
    );
    let details: Vec<String> = db
        .with_writer(move |conn| {
            let mut statement = conn.prepare(&sql).unwrap();
            statement
                .query_map(rusqlite::params_from_iter(params.iter()), |row| row.get::<_, String>(3))
                .unwrap()
                .map(Result::unwrap)
                .collect()
        })
        .unwrap();
    println!("query of 500 of 5000 notes for a member of 5 of 50 projects: {elapsed:?} (again: {warm:?}); plan: {details:?}");
    let index = format!("SEARCH o0 USING INDEX {}", ferrobase_data::index_name("dep_members", &["project".to_string()]));
    assert!(details.iter().any(|detail| detail.starts_with(&index)), "{details:#?}");
    assert!(!details.iter().any(|detail| detail.starts_with("SCAN o0")), "{details:#?}");
}

// ---- A join step (`_through`; Task 1e of plan mail-2): the join collection is a dependency ----

/// The membership of ruling 8 of plan mail-2 on `notes`: a direct `members` row of the note's mailbox for the user, or a
/// `members` row of the mailbox whose group has the user (a join step through `group_members`).
const GROUP_SCHEMA: &str = r#"{
    "formatVersion": 6,
    "collections": {
        "mailboxes": { "fields": { "name": { "type": "text", "required": false } }, "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} } },
        "user_groups": { "fields": { "name": { "type": "text", "required": false } }, "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} } },
        "group_members": {
            "fields": {
                "group_id": { "type": "relation", "target": "user_groups", "onDelete": "cascade", "required": true },
                "user": { "type": "text", "required": true }
            },
            "indexes": [], "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        },
        "members": {
            "fields": {
                "mailbox": { "type": "relation", "target": "mailboxes", "onDelete": "cascade", "required": true },
                "user": { "type": "text", "required": false },
                "group_id": { "type": "relation", "target": "user_groups", "onDelete": "cascade", "required": false }
            },
            "indexes": [], "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        },
        "notes": {
            "fields": {
                "mailbox": { "type": "relation", "target": "mailboxes", "onDelete": "cascade", "required": true },
                "title": { "type": "text", "required": true }
            },
            "indexes": [],
            "rules": {
                "read": { "_or": [
                    { "_exists": { "_collection": "members", "_on": { "mailbox": { "_field": "mailbox" }, "user": { "_user": "id" } } } },
                    { "_exists": { "_collection": "members", "_on": { "mailbox": { "_field": "mailbox" } },
                        "_through": { "_collection": "group_members", "_on": { "group_id": { "_other": "group_id" }, "user": { "_user": "id" } } } } }
                ] },
                "create": {}, "update": {}, "delete": {}
            }
        }
    }
}"#;

fn group_schema() -> Schema {
    Schema::from_compiled(&PackageName::parse("grp").unwrap(), GROUP_SCHEMA).unwrap()
}

fn grp(short: &str) -> CollectionName {
    CollectionName::parse(&format!("grp/{short}")).unwrap()
}

/// A database of the group schema whose commits go to the returned list.
///
/// Rows: mailboxes b1 and b2; group g1 with alice (gm1) and g2 with bob (gm2); members m1 (b1 by group g1) and m2 (b2
/// by group g2); notes n1 and n2 in b1, n3 in b2. Alice reads n1 and n2 by her group only: she has no direct row.
fn open_groups(dir: &Path) -> (Database, Arc<Mutex<Vec<Arc<Commit>>>>) {
    let commits: Arc<Mutex<Vec<Arc<Commit>>>> = Arc::default();
    let sink = commits.clone();
    let on_commit = Box::new(move |commit: Arc<Commit>| sink.lock().unwrap().push(commit));
    let db = Database::open(&dir.join("data"), group_schema(), Options { on_commit, ..Options::default() }).unwrap();
    let ddl = support::ddl(&group_schema());
    let id = test_id;
    db.with_writer(move |conn| {
        conn.execute_batch(&ddl).unwrap();
        for mailbox in ["b1", "b2"] {
            conn.execute("INSERT INTO grp_mailboxes (id) VALUES (?)", [id(mailbox)]).unwrap();
        }
        for group in ["g1", "g2"] {
            conn.execute("INSERT INTO grp_user_groups (id) VALUES (?)", [id(group)]).unwrap();
        }
        for (row, group, user) in [("gm1", "g1", "alice"), ("gm2", "g2", "bob")] {
            conn.execute("INSERT INTO grp_group_members (id, group_id, user) VALUES (?, ?, ?)", [id(row), id(group), id(user)]).unwrap();
        }
        for (row, mailbox, group) in [("m1", "b1", "g1"), ("m2", "b2", "g2")] {
            conn.execute("INSERT INTO grp_members (id, mailbox, group_id) VALUES (?, ?, ?)", [id(row), id(mailbox), id(group)]).unwrap();
        }
        for (row, mailbox) in [("n1", "b1"), ("n2", "b1"), ("n3", "b2")] {
            conn.execute("INSERT INTO grp_notes (id, mailbox, title) VALUES (?, ?, 't')", [id(row), id(mailbox)]).unwrap();
        }
    })
    .unwrap();
    (db, commits)
}

/// The ids of the notes that `user` reads, and the seq of the snapshot.
fn group_notes(db: &Database, user: &User) -> (Vec<String>, u64) {
    let snapshot = db.query(user, &grp("notes"), None).unwrap();
    (row_ids(&snapshot), snapshot.seq)
}

/// Runs `ops` with full authority and gives the commit that they made, and whether the commit makes the sync server
/// query `notes` again: a collection that the commit changed is a dependency of the read rule of `notes`.
fn commit(db: &Database, commits: &Mutex<Vec<Arc<Commit>>>, ops: Vec<Op>) -> (Arc<Commit>, bool) {
    let seq = db.write_as(&Authority::Full, ops).unwrap();
    let commit = commits.lock().unwrap().last().cloned().expect("a commit");
    assert_eq!(commit.seq, seq);
    let schema = db.schema();
    let touched: BTreeSet<&CollectionName> = commit.changes.iter().map(|change| &change.collection).collect();
    assert!(!touched.is_empty());
    let requery = touched.iter().any(|collection| schema.dependents_of(collection).contains(&grp("notes")));
    (commit, requery)
}

/// The twin of each revoke: a change of an unrelated row of the join collection keeps alice's notes.
fn an_unrelated_change_keeps_the_notes(db: &Database, commits: &Mutex<Vec<Arc<Commit>>>) {
    let alice = user("alice");
    assert_eq!(group_notes(db, &alice).0, [test_id("n1"), test_id("n2")]);
    let row: Row = [("id", text(&test_id("gm3"))), ("group_id", text(&test_id("g2"))), ("user", text(&test_id("carol")))]
        .into_iter()
        .map(|(key, value)| (key.to_string(), value))
        .collect();
    let (commit, requery) = commit(db, commits, vec![Op::Insert { collection: grp("group_members"), row }]);
    assert!(requery, "a change of the join collection is a dependency change");
    assert_eq!(group_notes(db, &alice), (vec![test_id("n1"), test_id("n2")], commit.seq));
}

/// J4: the delete of alice's `group_members` row removes her notes in that commit: the commit makes `notes` query
/// again, and the query at the commit's seq has none of them.
#[test]
fn a_revoked_group_member_loses_the_rows_at_the_commit() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, commits) = open_groups(dir.path());
    an_unrelated_change_keeps_the_notes(&db, &commits);
    let (commit, requery) = commit(&db, &commits, vec![Op::Delete { collection: grp("group_members"), id: test_id("gm1").into() }]);
    assert!(requery, "the delete of a group member row makes the notes query again");
    assert_eq!(group_notes(&db, &user("alice")), (vec![], commit.seq));
    assert_eq!(group_notes(&db, &user("bob")).0, [test_id("n3")], "bob keeps his notes");
}

/// J4: the delete of the `members` row of the group removes the notes of its mailbox in that commit.
#[test]
fn a_deleted_group_membership_of_a_mailbox_loses_the_rows_at_the_commit() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, commits) = open_groups(dir.path());
    an_unrelated_change_keeps_the_notes(&db, &commits);
    let (commit, requery) = commit(&db, &commits, vec![Op::Delete { collection: grp("members"), id: test_id("m1").into() }]);
    assert!(requery);
    assert_eq!(group_notes(&db, &user("alice")), (vec![], commit.seq));
}

/// J4: the delete of the group removes its member rows (cascade), and the notes in that commit.
#[test]
fn a_deleted_group_loses_the_rows_at_the_commit() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, commits) = open_groups(dir.path());
    an_unrelated_change_keeps_the_notes(&db, &commits);
    let (commit, requery) = commit(&db, &commits, vec![Op::Delete { collection: grp("user_groups"), id: test_id("g1").into() }]);
    let removed: BTreeSet<&CollectionName> = commit.changes.iter().map(|change| &change.collection).collect();
    assert!(removed.contains(&grp("group_members")) && removed.contains(&grp("members")), "{removed:?}");
    assert!(requery);
    assert_eq!(group_notes(&db, &user("alice")), (vec![], commit.seq));
}

/// J5: the dependencies of the rule name the join collection too.
#[test]
fn dependencies_name_the_join() {
    let schema = group_schema();
    let rule = schema.collections[&grp("notes")].rules.read.clone().unwrap();
    assert_eq!(rule.dependencies(), BTreeSet::from([grp("members"), grp("group_members")]));
    assert_eq!(schema.dependents_of(&grp("group_members")), [grp("notes")]);
    assert!(schema.dependents_of(&grp("user_groups")).is_empty(), "the group is not read by the rule");
    // A rule with the join `exists` only: its dependencies are the `exists` collection and the join collection.
    let by_group = |collection: &str, join: &str| {
        RowRule::new(RuleTree::Exists(Exists {
            collection: grp(collection),
            pairs: vec![("mailbox".into(), Operand::Field("mailbox".into()))],
            through: Some(Through { collection: grp(join), pairs: vec![("group_id".into(), ThroughOperand::Other("group_id".into()))] }),
        }))
    };
    assert_eq!(by_group("members", "group_members").dependencies(), BTreeSet::from([grp("members"), grp("group_members")]));
    assert_eq!(by_group("access", "groups_of").dependencies(), BTreeSet::from([grp("access"), grp("groups_of")]));
}

/// J4: an update of alice's `group_members` row to another group revokes the notes of the old group at that commit, and
/// gives her the notes of the new one. The twin: an update of bob's row keeps alice's notes.
#[test]
fn a_moved_group_member_loses_the_rows_at_the_commit() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, commits) = open_groups(dir.path());
    let alice = user("alice");
    let group = |id: &str| -> Row { [("group_id".to_string(), text(&test_id(id)))].into_iter().collect() };
    let (twin, requery) =
        commit(&db, &commits, vec![Op::Update { collection: grp("group_members"), id: test_id("gm2").into(), set: group("g1") }]);
    assert!(requery);
    assert_eq!(group_notes(&db, &alice), (vec![test_id("n1"), test_id("n2")], twin.seq), "a change of bob's row keeps alice's notes");
    let (moved, requery) =
        commit(&db, &commits, vec![Op::Update { collection: grp("group_members"), id: test_id("gm1").into(), set: group("g2") }]);
    assert!(requery, "the update of a group member row makes the notes query again");
    assert_eq!(group_notes(&db, &alice), (vec![test_id("n3")], moved.seq));
}
