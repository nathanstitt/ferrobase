//! The search index follows the rows (spec sections 6.2 and 16): after every kind of write, the index of
//! `demo/notes` passes its integrity check, and a search finds the rows that hold a word and no other.
#[path = "support/search_fixture.rs"]
mod search_fixture;
mod support;

use std::{
    cell::RefCell,
    collections::BTreeMap,
    sync::{Arc, Mutex},
};

use ferrobase_data::{
    Analyzer, CollectionName, Commit, Database, Op, Options, Row, Scope, User, Value, WriteError, engine, index_is_intact, indexed_tables,
    read_text, rebuild_index, test_id,
};
use proptest::{
    prelude::*,
    test_runner::{Config, FileFailurePersistence, RngAlgorithm, TestCaseError, TestRng, TestRunner},
};
use search_fixture::{integrity, notes_schema, search_db};

const NOTES: &str = "demo_notes";

fn notes() -> CollectionName {
    CollectionName::parse("demo/notes").expect("notes")
}

fn projects() -> CollectionName {
    CollectionName::parse("demo/projects").expect("projects")
}

fn users() -> CollectionName {
    CollectionName::parse("users").expect("users")
}

fn alice() -> User {
    ferrobase_data::test_user(test_id("alice"), "member")
}

fn text(value: &str) -> Value {
    Value::Text(value.to_owned())
}

fn row(pairs: &[(&str, Value)]) -> Row {
    pairs.iter().map(|(k, v)| ((*k).to_owned(), v.clone())).collect()
}

fn note(id: &str, title: &str, body: &str, owner: Option<&str>, project: Option<&str>) -> Row {
    let link = |v: Option<&str>| v.map_or(Value::Null, text);
    row(&[
        ("id", text(id)),
        ("title", text(title)),
        ("body", text(body)),
        ("state", text("draft")),
        ("owner", link(owner)),
        ("project", link(project)),
    ])
}

/// The ids of the notes that a search for `word` in the index of `demo/notes` gives.
fn search(db: &Database, word: &str) -> Vec<String> {
    let query = read_text(word, false).expect("text");
    let index = notes_schema(Analyzer::Words).collections[&notes()].search.clone().expect("index");
    let condition = engine().condition(NOTES, &index, &query, Scope::All);
    db.with_writer(move |conn| {
        // Allowed text built from a variable: the condition is the output of the search engine under test.
        let mut statement = conn.prepare(&format!(r#"SELECT r."id" FROM "{NOTES}" AS r WHERE {} ORDER BY r."id""#, condition.text))?;
        statement.query_map(rusqlite::params_from_iter(&condition.params), |r| r.get(0))?.collect::<rusqlite::Result<Vec<String>>>()
    })
    .expect("writer")
    .expect("search")
}

/// The ids of the notes in the table.
fn stored_ids(db: &Database) -> Vec<String> {
    db.with_writer(|conn| {
        let mut statement = conn.prepare(r#"SELECT "id" FROM "demo_notes" ORDER BY "id""#)?;
        statement.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<Vec<String>>>()
    })
    .expect("writer")
    .expect("ids")
}

// ---- The property ----

/// One op of a batch, with indexes that pick a row of the model (modulo the count).
#[derive(Debug, Clone)]
enum OpSpec {
    InsertNote { owner: usize, project: usize },
    UpdateTitle(usize),
    UpdateBody(usize),
    UpdateState(usize),
    DeleteNote(usize),
    DeleteProject(usize),
    DeleteUser(usize),
}

#[derive(Debug, Clone)]
enum Step {
    Batch(Vec<OpSpec>),
    FailingBatch(Vec<OpSpec>),
    Replace(usize),
    UpdateId(usize),
    RolledBack,
    Savepoint,
}

fn op_spec() -> impl Strategy<Value = OpSpec> {
    let i = || any::<usize>();
    prop_oneof![
        3 => (i(), i()).prop_map(|(owner, project)| OpSpec::InsertNote { owner, project }),
        2 => i().prop_map(OpSpec::UpdateTitle),
        1 => i().prop_map(OpSpec::UpdateBody),
        2 => i().prop_map(OpSpec::UpdateState),
        1 => i().prop_map(OpSpec::DeleteNote),
        1 => i().prop_map(OpSpec::DeleteProject),
        1 => i().prop_map(OpSpec::DeleteUser),
    ]
}

fn step() -> impl Strategy<Value = Step> {
    prop_oneof![
        6 => prop::collection::vec(op_spec(), 1..=5).prop_map(Step::Batch),
        1 => prop::collection::vec(op_spec(), 0..=3).prop_map(Step::FailingBatch),
        1 => any::<usize>().prop_map(Step::Replace),
        1 => any::<usize>().prop_map(Step::UpdateId),
        1 => Just(Step::RolledBack),
        1 => Just(Step::Savepoint),
    ]
}

/// What the test knows of the database: each note's title, owner and project; the projects and users.
#[derive(Default, Clone)]
struct Model {
    notes: BTreeMap<String, (String, Option<String>, Option<String>)>,
    projects: Vec<String>,
    users: Vec<String>,
    /// The titles of the notes that are gone: each word was in one note only.
    gone: Vec<String>,
    next: usize,
}

impl Model {
    /// A word that no other row holds.
    fn word(&mut self, prefix: &str) -> String {
        self.next += 1;
        format!("{prefix}{}", self.next)
    }

    fn new_id(&mut self) -> String {
        self.next += 1;
        test_id(&format!("n{}", self.next))
    }

    fn pick_note(&self, index: usize) -> Option<String> {
        (!self.notes.is_empty()).then(|| self.notes.keys().nth(index % self.notes.len()).cloned()).flatten()
    }

    fn remove(&mut self, id: &str) {
        if let Some((title, _, _)) = self.notes.remove(id) {
            self.gone.push(title);
        }
    }
}

/// The ops of a batch from their specs, applied to `model` (which the caller keeps only when the batch commits).
fn ops_of(specs: &[OpSpec], model: &mut Model, stats: &Stats) -> Vec<Op> {
    let mut ops = Vec::new();
    for spec in specs {
        let op = match spec {
            OpSpec::InsertNote { owner, project } => {
                let (id, title, body) = (model.new_id(), model.word("t"), model.word("b"));
                let owner = (!model.users.is_empty()).then(|| model.users[owner % model.users.len()].clone());
                let project = (!model.projects.is_empty()).then(|| model.projects[project % model.projects.len()].clone());
                model.notes.insert(id.clone(), (title.clone(), owner.clone(), project.clone()));
                stats.add("op: insert a note");
                Some(Op::Insert { collection: notes(), row: note(&id, &title, &body, owner.as_deref(), project.as_deref()) })
            }
            OpSpec::UpdateTitle(index) => model.pick_note(*index).map(|id| {
                let title = model.word("t");
                let old = model.notes.get_mut(&id).map(|entry| std::mem::replace(&mut entry.0, title.clone()));
                model.gone.extend(old);
                stats.add("op: update the title");
                Op::Update { collection: notes(), id: id.into(), set: row(&[("title", text(&title))]) }
            }),
            OpSpec::UpdateBody(index) => model.pick_note(*index).map(|id| {
                let body = model.word("b");
                stats.add("op: update the body");
                Op::Update { collection: notes(), id: id.into(), set: row(&[("body", text(&body))]) }
            }),
            OpSpec::UpdateState(index) => model.pick_note(*index).map(|id| {
                stats.add("an update that changed no index field");
                Op::Update { collection: notes(), id: id.into(), set: row(&[("state", text("done"))]) }
            }),
            OpSpec::DeleteNote(index) => model.pick_note(*index).map(|id| {
                model.remove(&id);
                stats.add("op: delete a note");
                Op::Delete { collection: notes(), id: id.into() }
            }),
            OpSpec::DeleteProject(index) => (!model.projects.is_empty()).then(|| {
                let project = model.projects.remove(index % model.projects.len());
                let cascaded: Vec<String> =
                    model.notes.iter().filter(|(_, (_, _, p))| p.as_deref() == Some(project.as_str())).map(|(id, _)| id.clone()).collect();
                for id in &cascaded {
                    model.remove(id);
                }
                stats.add("op: delete a project (cascade)");
                Op::Delete { collection: projects(), id: project.into() }
            }),
            OpSpec::DeleteUser(index) => (!model.users.is_empty()).then(|| {
                let user = model.users.remove(index % model.users.len());
                for entry in model.notes.values_mut().filter(|(_, owner, _)| owner.as_deref() == Some(user.as_str())) {
                    entry.1 = None;
                }
                stats.add("op: delete a user (set null)");
                Op::Delete { collection: users(), id: user.into() }
            }),
        };
        ops.extend(op);
    }
    ops
}

#[derive(Default)]
struct Stats(RefCell<BTreeMap<String, usize>>);

impl Stats {
    fn add(&self, name: &str) {
        *self.0.borrow_mut().entry(name.to_owned()).or_default() += 1;
    }
}

/// Runs one step on the database and on the model.
fn run_step(db: &Database, step: &Step, model: &mut Model, stats: &Stats) -> Result<(), String> {
    match step {
        Step::Batch(specs) => {
            let mut next = model.clone();
            let ops = ops_of(specs, &mut next, stats);
            if ops.is_empty() {
                return Ok(());
            }
            db.write(&alice(), ops).map_err(|e| format!("the batch fails: {e}"))?;
            *model = next;
            stats.add("step: a batch");
        }
        Step::FailingBatch(specs) => {
            let mut next = model.clone();
            let mut ops = ops_of(specs, &mut next, stats);
            // The last op inserts an id that exists after the other ops of the batch.
            let Some(existing) = next.pick_note(0) else { return Ok(()) };
            ops.push(Op::Insert { collection: notes(), row: note(&existing, "zzzduplicate", "zzz", None, None) });
            match db.write(&alice(), ops) {
                Err(WriteError::Conflict { .. }) => stats.add("step: a batch that fails at its last op"),
                other => return Err(format!("a batch with a duplicate id gives {other:?}")),
            }
        }
        Step::Replace(index) => {
            let Some(id) = model.pick_note(*index) else { return Ok(()) };
            let title = model.word("t");
            let old = model.notes.get(&id).cloned().expect("the note");
            model.gone.push(old.0.clone());
            model.notes.insert(id.clone(), (title.clone(), None, None));
            let sql = r#"INSERT OR REPLACE INTO "demo_notes" ("id", "title", "body", "state") VALUES (?1, ?2, 'replaced', 'draft')"#;
            db.with_writer(move |conn| conn.execute(sql, [id, title])).expect("writer").map_err(|e| format!("replace: {e}"))?;
            stats.add("step: INSERT OR REPLACE of an existing id");
        }
        Step::UpdateId(index) => {
            let Some(id) = model.pick_note(*index) else { return Ok(()) };
            let new = model.new_id();
            let entry = model.notes.remove(&id).expect("the note");
            model.notes.insert(new.clone(), entry);
            let sql = r#"UPDATE "demo_notes" SET "id" = ?1 WHERE "id" = ?2"#;
            db.with_writer(move |conn| conn.execute(sql, [new, id])).expect("writer").map_err(|e| format!("update of id: {e}"))?;
            stats.add("step: UPDATE of id by raw SQL");
        }
        Step::RolledBack => {
            let (id, title) = (model.new_id(), model.word("t"));
            let other = model.pick_note(0);
            let sql = r#"INSERT INTO "demo_notes" ("id", "title") VALUES (?1, ?2)"#;
            let update = r#"UPDATE "demo_notes" SET "title" = 'rolled back' WHERE "id" = ?1"#;
            db.with_writer(move |conn| -> rusqlite::Result<()> {
                let tx = conn.transaction()?;
                tx.execute(sql, [&id, &title])?;
                if let Some(other) = other {
                    tx.execute(update, [other])?;
                }
                tx.rollback()
            })
            .expect("writer")
            .map_err(|e| format!("rolled back: {e}"))?;
            stats.add("step: a transaction that the closure rolls back");
        }
        Step::Savepoint => {
            let (id, title) = (model.new_id(), model.word("t"));
            let other = model.pick_note(1);
            let sql = r#"INSERT INTO "demo_notes" ("id", "title") VALUES (?1, ?2)"#;
            let update = r#"UPDATE "demo_notes" SET "title" = 'rolled back' WHERE "id" = ?1"#;
            db.with_writer(move |conn| -> rusqlite::Result<()> {
                conn.execute_batch("SAVEPOINT s")?;
                conn.execute(sql, [&id, &title])?;
                if let Some(other) = other {
                    conn.execute(update, [other])?;
                }
                conn.execute_batch("ROLLBACK TO s; RELEASE s")
            })
            .expect("writer")
            .map_err(|e| format!("savepoint: {e}"))?;
            stats.add("step: a SAVEPOINT with ROLLBACK TO");
        }
    }
    Ok(())
}

fn one_case(steps: &[Step], seed: usize, stats: &Stats) -> Result<(), String> {
    let (_dir, db) = search_db(notes_schema(Analyzer::Words), Options::default());
    let mut model = Model::default();
    let mut seed_ops = Vec::new();
    for n in 0..3 {
        let (user, project) = (test_id(&format!("u{n}")), test_id(&format!("p{n}")));
        seed_ops.push(Op::Insert { collection: users(), row: row(&[("id", text(&user))]) });
        seed_ops.push(Op::Insert { collection: projects(), row: row(&[("id", text(&project)), ("name", text("p"))]) });
        model.users.push(user);
        model.projects.push(project);
    }
    db.write(&alice(), seed_ops).map_err(|e| format!("seed: {e}"))?;
    for (number, step) in steps.iter().enumerate() {
        run_step(&db, step, &mut model, stats).map_err(|e| format!("step {number} {step:?}: {e}"))?;
        if !integrity(&db, NOTES) {
            return Err(format!("the index differs from the rows after step {number}: {step:?}"));
        }
    }
    let ids: Vec<String> = model.notes.keys().cloned().collect();
    if stored_ids(&db) != ids {
        return Err(format!("the rows are {:?}, the model has {ids:?}", stored_ids(&db)));
    }
    for k in 0..3 {
        if let Some(id) = model.pick_note(seed + k) {
            let title = &model.notes[&id].0;
            if search(&db, title) != [id.clone()] {
                return Err(format!("a search for {title} gives {:?}, not {id}", search(&db, title)));
            }
            stats.add("a row found by its title");
        }
        if !model.gone.is_empty() {
            let gone = &model.gone[(seed + k) % model.gone.len()];
            if !search(&db, gone).is_empty() {
                return Err(format!("a search for the gone word {gone} gives {:?}", search(&db, gone)));
            }
            stats.add("a gone word found nothing");
        }
    }
    Ok(())
}

fn case() -> impl Strategy<Value = (Vec<Step>, usize)> {
    (prop::collection::vec(step(), 1..=20), any::<usize>())
}

fn run(runner: &mut TestRunner) -> Stats {
    let stats = Stats::default();
    runner.run(&case(), |(steps, seed)| one_case(&steps, seed, &stats).map_err(TestCaseError::fail)).unwrap_or_else(|e| panic!("{e}"));
    stats
}

#[test]
fn the_index_equals_the_rows_after_every_batch() {
    let config = Config {
        cases: 300,
        source_file: Some(file!()),
        failure_persistence: Some(Box::new(FileFailurePersistence::WithSource("proptest-regressions"))),
        ..Config::default()
    };
    run(&mut TestRunner::new(config));
}

#[test]
fn the_strategy_reaches_every_kind_of_write_on_a_fixed_seed() {
    let config = Config { cases: 100, failure_persistence: None, max_shrink_iters: 0, ..Config::default() };
    let stats = run(&mut TestRunner::new_with_rng(config, TestRng::deterministic_rng(RngAlgorithm::ChaCha)));
    let counts = stats.0.borrow();
    for counter in [
        "op: insert a note",
        "op: update the title",
        "op: update the body",
        "an update that changed no index field",
        "op: delete a note",
        "op: delete a project (cascade)",
        "op: delete a user (set null)",
        "step: a batch",
        "step: a batch that fails at its last op",
        "step: INSERT OR REPLACE of an existing id",
        "step: UPDATE of id by raw SQL",
        "step: a transaction that the closure rolls back",
        "step: a SAVEPOINT with ROLLBACK TO",
        "a row found by its title",
        "a gone word found nothing",
    ] {
        assert!(counts.get(counter).copied().unwrap_or(0) > 0, "no case reaches '{counter}': {counts:?}");
    }
}

// ---- Fixed tests ----

fn one_note(db: &Database, name: &str, title: &str) -> String {
    let id = test_id(name);
    db.write(&alice(), vec![Op::Insert { collection: notes(), row: note(&id, title, "body", None, None) }]).expect("insert");
    id
}

fn index_blocks(db: &Database) -> Vec<(i64, Vec<u8>)> {
    db.with_writer(|conn| {
        let mut statement = conn.prepare(r#"SELECT id, block FROM "_demo_notes:fts_data" ORDER BY id"#)?;
        statement.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<Vec<_>>>()
    })
    .expect("writer")
    .expect("blocks")
}

#[test]
fn an_update_of_another_field_writes_nothing_to_the_index() {
    let (_dir, db) = search_db(notes_schema(Analyzer::Words), Options::default());
    let id = one_note(&db, "n1", "quick fox");
    let before = index_blocks(&db);
    db.write(&alice(), vec![Op::Update { collection: notes(), id: id.clone().into(), set: row(&[("state", text("done"))]) }])
        .expect("state");
    assert_eq!(index_blocks(&db), before, "an update of state wrote to the index");
    db.write(&alice(), vec![Op::Update { collection: notes(), id: id.into(), set: row(&[("title", text("slow dog"))]) }]).expect("title");
    assert_ne!(index_blocks(&db), before, "the read sees a write of the index");
    assert!(integrity(&db, NOTES));
}

#[test]
fn a_commit_holds_only_the_row_changes() {
    let commits: Arc<Mutex<Vec<Arc<Commit>>>> = Arc::default();
    let recorded = commits.clone();
    let options = Options { on_commit: Box::new(move |commit| recorded.lock().expect("lock").push(commit)), ..Options::default() };
    let (_dir, db) = search_db(notes_schema(Analyzer::Words), options);
    let id = one_note(&db, "n1", "quick fox");
    let commits = commits.lock().expect("lock");
    let last = commits.last().expect("a commit");
    assert_eq!(last.changes.len(), 1, "{last:?}");
    assert_eq!(last.changes[0].collection, notes());
    assert_eq!(last.changes[0].new.as_ref().and_then(|r| r.get("id")), Some(&text(&id)));
}

#[test]
fn the_horizon_does_not_count_the_shadow_tables() {
    let (_dir, db) = search_db(notes_schema(Analyzer::Words), Options::default());
    one_note(&db, "n1", "quick fox");
    let before = db.horizon().expect("horizon");
    let fill = engine().names(NOTES).fill;
    db.with_writer(move |conn| conn.execute_batch(&fill)).expect("writer").expect("fill");
    assert_eq!(db.horizon().expect("horizon"), before, "a fill of the index moved the horizon");
    db.with_writer(move |conn| conn.execute(r#"INSERT INTO "demo_notes" ("id", "title") VALUES (?1, 'raw')"#, [test_id("n2")]))
        .expect("writer")
        .expect("insert");
    assert!(db.horizon().expect("horizon") > before, "a row written by raw SQL moves the horizon");
}

#[test]
fn a_transaction_that_did_not_commit_before_a_crash_leaves_the_index_equal() {
    let (dir, db) = search_db(notes_schema(Analyzer::Words), Options::default());
    one_note(&db, "n0", "kept note");
    let file = dir.path().join("data").join("data.sqlite");
    let mut other = ferrobase_data::connection::open(&file).expect("second connection");
    let tx = other.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).expect("begin");
    let ids: Vec<String> = (0..50).map(|n| test_id(&format!("c{n}"))).collect();
    for id in &ids {
        tx.execute(r#"INSERT INTO "demo_notes" ("id", "title") VALUES (?1, 'crash word')"#, [id]).expect("insert");
    }
    let image = |name: &str| {
        let copy = tempfile::tempdir().expect("dir");
        let data = copy.path().join("data");
        std::fs::create_dir_all(&data).expect("data dir");
        for suffix in ["", "-wal"] {
            let source = dir.path().join("data").join(format!("data.sqlite{suffix}"));
            if source.exists() {
                std::fs::copy(&source, data.join(format!("data.sqlite{suffix}"))).unwrap_or_else(|e| panic!("{name}: {e}"));
            }
        }
        let copied = Database::open(&data, notes_schema(Analyzer::Words), Options::default()).expect("open the copy");
        (copy, copied)
    };
    let (_first_dir, first) = image("before the commit");
    assert!(integrity(&first, NOTES));
    assert_eq!(stored_ids(&first), [test_id("n0")], "no row of the open transaction");
    tx.commit().expect("commit");
    let (_second_dir, second) = image("after the commit");
    assert!(integrity(&second, NOTES));
    assert_eq!(stored_ids(&second).len(), 51);
    assert_eq!(search(&second, "crash").len(), 50);
    drop(db);
}

#[test]
fn a_duplicate_id_is_a_conflict_in_the_doc_layout() {
    let (_dir, db) = search_db(notes_schema(Analyzer::Words), Options::default());
    let id = one_note(&db, "n1", "quick fox");
    let again = db.write(&alice(), vec![Op::Insert { collection: notes(), row: note(&id, "other", "x", None, None) }]);
    assert!(matches!(again, Err(WriteError::Conflict { .. })), "{again:?}");
    assert!(integrity(&db, NOTES));
}

/// The functions of `data reindex` (spec 7.4): the indexed tables are found, a wrong index is found, and the
/// rebuild makes it equal to its rows again. The rebuild runs on a connection of its own, as `data reindex` does: the
/// writer has `SQLITE_DBCONFIG_DEFENSIVE`, which refuses the drops of the shadow tables (`search_write.rs`).
#[test]
fn index_is_intact_is_false_for_a_wrong_index_and_true_after_rebuild_index() {
    let (dir, db) = search_db(notes_schema(Analyzer::Words), Options::default());
    one_note(&db, "n1", "quick fox");
    let index = notes_schema(Analyzer::Words).collections[&notes()].search.clone().expect("index");
    let au = engine().names(NOTES).triggers[2].clone();
    // The engine's own statement that drops the update trigger.
    let damage = engine().names(NOTES).drop[2].clone();
    let (tables, good, wrong) = db
        .with_writer(move |conn| -> rusqlite::Result<(Vec<String>, bool, bool)> {
            let tables = indexed_tables(conn)?;
            let good = index_is_intact(conn, NOTES)?;
            conn.execute_batch(&damage)?;
            conn.execute_batch(r#"UPDATE "demo_notes" SET "title" = 'zebra';"#)?;
            let wrong = index_is_intact(conn, NOTES)?;
            Ok((tables, good, wrong))
        })
        .expect("the writer runs the closure")
        .expect("the statements run");
    assert_eq!(tables, [NOTES], "demo_projects and users have no index");
    assert!(good, "a fresh index is intact");
    assert!(!wrong, "a title changed with no update trigger");
    drop(db);
    let conn = ferrobase_data::connection::open(dir.path().join("data").join("data.sqlite")).expect("open");
    rebuild_index(&conn, NOTES, &index).expect("the rebuild runs");
    assert!(index_is_intact(&conn, NOTES).expect("the check runs"), "the rebuild makes the index equal to its rows");
    let trigger_back = conn
        .prepare("SELECT 1 FROM sqlite_schema WHERE type = 'trigger' AND name = ?1")
        .and_then(|mut statement| statement.exists([&au]))
        .expect("the catalog reads");
    assert!(trigger_back, "the rebuild makes the dropped trigger again");
    drop(conn);
    let db = Database::open(&dir.path().join("data"), notes_schema(Analyzer::Words), Options::default()).expect("open");
    assert_eq!(search(&db, "zebra").len(), 1);
    assert!(search(&db, "quick").is_empty());
}

/// Any shadow table of the engine can go (another tool, a damaged file): `rebuild_index` makes the index again, also
/// when the engine can no longer open its table.
#[test]
fn rebuild_index_makes_the_index_again_after_any_shadow_table_is_dropped() {
    let names = engine().names(NOTES);
    assert!(!names.shadow_tables.is_empty(), "the engine names its shadow tables");
    let index = notes_schema(Analyzer::Words).collections[&notes()].search.clone().expect("index");
    for shadow in names.shadow_tables {
        // The engine's own statement that drops this shadow table (its `reset` list ends with them).
        let drop_shadow = names.reset.iter().rev().find(|statement| statement.contains(&shadow)).expect("a drop of the shadow table");
        let (dir, db) = search_db(notes_schema(Analyzer::Words), Options::default());
        one_note(&db, "n1", "quick fox");
        drop(db);
        let file = dir.path().join("data").join("data.sqlite");
        ferrobase_data::connection::open(&file).expect("open").execute_batch(drop_shadow).unwrap_or_else(|e| panic!("{shadow}: {e}"));
        // A new connection: the engine opens its table from the stored objects, as `data reindex` does.
        let conn = ferrobase_data::connection::open(&file).expect("open");
        rebuild_index(&conn, NOTES, &index).unwrap_or_else(|e| panic!("{shadow}: {e}"));
        assert!(index_is_intact(&conn, NOTES).unwrap_or_else(|e| panic!("{shadow}: {e}")), "{shadow}");
        drop(conn);
        let db = Database::open(&dir.path().join("data"), notes_schema(Analyzer::Words), Options::default()).expect("open");
        assert_eq!(search(&db, "quick").len(), 1, "{shadow}");
    }
}
