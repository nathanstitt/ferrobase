//! The rules proof of a search (spec sections 9 and 16, "Rules"): for random read rules (also with `exists`), random
//! field read rules on fields outside the index, users, rows and searches, the rows of a search equal the rows of
//! `Database::query` for that user and filter that the model matcher keeps: the same ids and the same projected rows.
//! So no row outside the read rule and no hidden field is in a search.
#[path = "support/search_fixture.rs"]
mod search_fixture;
#[path = "support/search_model.rs"]
mod search_model;
mod support;

use std::{cell::RefCell, collections::BTreeMap};

use ferrobase_data::{
    Analyzer, CollectionName, Database, Direction, Expr, MAX_SEARCH_OPS, Nulls, Options, OrderTerm, PackageName, QueryError, Row, RowId,
    Scalar, Schema, SearchSpec, User, Value, Window, WindowEnd, condition_from_str, read_text, test_id,
};
use proptest::{
    prelude::*,
    test_runner::{Config, FileFailurePersistence, RngAlgorithm, TestCaseError, TestRng, TestRunner},
};
use search_fixture::{integrity, notes_schema, search_db};
use search_model::matches;
use serde_json::json;

const USERS: usize = 3;
const PROJECTS: usize = 3;
const MAX_NOTES: usize = 30;

fn notes() -> CollectionName {
    CollectionName::parse("app/notes").expect("notes")
}

fn id_asc() -> Vec<OrderTerm> {
    vec![OrderTerm { field: "id".into(), direction: Direction::Asc, nulls: Nulls::Last }]
}

fn user_id(i: usize) -> String {
    test_id(&format!("u{i}"))
}

fn project_id(i: usize) -> String {
    test_id(&format!("p{i}"))
}

fn note_id(i: usize) -> String {
    test_id(&format!("n{i:02}"))
}

// ---- The case ----

/// One condition of a read rule.
#[derive(Debug, Clone, Copy)]
enum Atom {
    Public,
    Own,
    Admin,
    Member,
}

impl Atom {
    fn json(self) -> serde_json::Value {
        match self {
            Atom::Public => json!({ "private": { "_eq": false } }),
            Atom::Own => json!({ "owner": { "_eq": { "_user": "id" } } }),
            Atom::Admin => json!({ "_user": { "role": { "_eq": "admin" } } }),
            Atom::Member => {
                json!({ "_exists": { "_collection": "members", "_on": { "project": { "_field": "project" }, "user": { "_user": "id" } } } })
            }
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum RuleSpec {
    One(Atom),
    Or(Atom, Atom),
    And(Atom, Atom),
    Not(Atom),
}

impl RuleSpec {
    fn json(self) -> serde_json::Value {
        match self {
            RuleSpec::One(a) => a.json(),
            RuleSpec::Or(a, b) => json!({ "_or": [a.json(), b.json()] }),
            RuleSpec::And(a, b) => json!({ "_and": [a.json(), b.json()] }),
            RuleSpec::Not(a) => json!({ "_not": a.json() }),
        }
    }

    fn has_exists(self) -> bool {
        let member = |a: Atom| matches!(a, Atom::Member);
        match self {
            RuleSpec::One(a) | RuleSpec::Not(a) => member(a),
            RuleSpec::Or(a, b) | RuleSpec::And(a, b) => member(a) || member(b),
        }
    }
}

/// A field read rule: none, the owner, or an admin.
fn field_rule(kind: usize) -> Option<serde_json::Value> {
    match kind {
        1 => Some(json!({ "owner": { "_eq": { "_user": "id" } } })),
        2 => Some(json!({ "_user": { "role": { "_eq": "admin" } } })),
        _ => None,
    }
}

#[derive(Debug, Clone)]
struct NoteSpec {
    title: Vec<usize>,
    body: Option<Vec<usize>>,
    state: usize,
    secret: Option<usize>,
    private: bool,
    owner: Option<usize>,
    project: Option<usize>,
}

#[derive(Debug, Clone, Copy)]
enum FilterSpec {
    State(usize),
    Secret(usize),
    Private,
}

#[derive(Debug, Clone)]
struct Case {
    rule: RuleSpec,
    state_rule: usize,
    secret_rule: usize,
    admins: Vec<bool>,
    pool: Vec<String>,
    notes: Vec<NoteSpec>,
    members: Vec<(usize, usize)>,
    terms: Vec<usize>,
    excluded: Vec<usize>,
    prefix: bool,
    snippets: bool,
    filter: Option<FilterSpec>,
    subset: Vec<bool>,
}

fn atom() -> impl Strategy<Value = Atom> {
    prop_oneof![Just(Atom::Public), Just(Atom::Own), Just(Atom::Admin), Just(Atom::Member)]
}

fn rule() -> impl Strategy<Value = RuleSpec> {
    prop_oneof![
        3 => atom().prop_map(RuleSpec::One),
        2 => (atom(), atom()).prop_map(|(a, b)| RuleSpec::Or(a, b)),
        2 => (atom(), atom()).prop_map(|(a, b)| RuleSpec::And(a, b)),
        1 => atom().prop_map(RuleSpec::Not),
    ]
}

fn note() -> impl Strategy<Value = NoteSpec> {
    let words = || prop::collection::vec(0..6_usize, 0..=5);
    (
        words(),
        prop::option::weighted(0.8, words()),
        0..6_usize,
        prop::option::weighted(0.8, 0..6_usize),
        any::<bool>(),
        prop::option::weighted(0.9, 0..USERS),
        prop::option::weighted(0.8, 0..PROJECTS),
    )
        .prop_map(|(title, body, state, secret, private, owner, project)| NoteSpec {
            title,
            body,
            state,
            secret,
            private,
            owner,
            project,
        })
}

fn filter() -> impl Strategy<Value = FilterSpec> {
    prop_oneof![(0..6_usize).prop_map(FilterSpec::State), (0..6_usize).prop_map(FilterSpec::Secret), Just(FilterSpec::Private)]
}

fn case() -> impl Strategy<Value = Case> {
    let word = (1..=3_usize)
        .prop_flat_map(|length| prop::collection::vec(prop::sample::select(vec!['a', 'b', 'c', 'd', 'e', 'f']), length))
        .prop_map(|letters| letters.into_iter().collect::<String>());
    (
        (rule(), 0..3_usize, 0..3_usize, prop::collection::vec(any::<bool>(), USERS)),
        prop::collection::vec(word, 6),
        prop::collection::vec(note(), 0..=MAX_NOTES),
        prop::collection::vec((0..PROJECTS, 0..USERS), 0..=10),
        (prop::collection::vec(0..6_usize, 1..=2), prop::collection::vec(0..6_usize, 0..=1), any::<bool>()),
        any::<bool>(),
        prop::option::of(filter()),
        prop::collection::vec(any::<bool>(), MAX_NOTES),
    )
        .prop_map(
            |((rule, state_rule, secret_rule, admins), pool, notes, members, (terms, excluded, prefix), snippets, filter, subset)| Case {
                rule,
                state_rule,
                secret_rule,
                admins,
                pool,
                notes,
                members,
                terms,
                excluded,
                prefix,
                snippets,
                filter,
                subset,
            },
        )
}

impl Case {
    fn words(&self, words: &[usize]) -> String {
        words.iter().map(|&w| self.pool[w].as_str()).collect::<Vec<_>>().join(" ")
    }

    /// The text that the user types: the excluded terms, then the terms.
    fn text(&self) -> String {
        let excluded = self.excluded.iter().map(|&w| format!("-{}", self.pool[w]));
        excluded.chain(self.terms.iter().map(|&w| self.pool[w].clone())).collect::<Vec<_>>().join(" ")
    }

    fn filter_json(&self) -> Option<String> {
        self.filter.map(|filter| match filter {
            FilterSpec::State(w) => json!({ "state": { "_eq": self.pool[w] } }).to_string(),
            FilterSpec::Secret(w) => json!({ "secret": { "_eq": self.pool[w] } }).to_string(),
            FilterSpec::Private => json!({ "private": { "_eq": true } }).to_string(),
        })
    }

    /// True when the filter names a field that has a read rule.
    fn filter_on_hidden_field(&self) -> bool {
        match self.filter {
            Some(FilterSpec::State(_)) => self.state_rule != 0,
            Some(FilterSpec::Secret(_)) => self.secret_rule != 0,
            _ => false,
        }
    }

    fn schema(&self) -> Schema {
        let mut state = json!({ "type": "text", "required": true });
        if let Some(rule) = field_rule(self.state_rule) {
            state["read"] = rule;
        }
        let mut secret = json!({ "type": "text", "required": false });
        if let Some(rule) = field_rule(self.secret_rule) {
            secret["read"] = rule;
        }
        let allow = json!({ "read": {}, "create": {}, "update": {}, "delete": {} });
        let core = json!({ "formatVersion": 5, "collections": { "users": { "fields": {}, "indexes": [], "rules": allow } } });
        let app = json!({ "formatVersion": 5, "collections": {
            "projects": { "fields": { "name": { "type": "text", "required": false } }, "indexes": [], "rules": allow },
            "members": {
                "fields": {
                    "project": { "type": "relation", "target": "projects", "onDelete": "cascade", "required": true },
                    "user": { "type": "relation", "target": "users", "onDelete": "cascade", "required": true }
                },
                "indexes": [], "rules": allow
            },
            "notes": {
                "fields": {
                    "title": { "type": "text", "required": true },
                    "body": { "type": "text", "required": false },
                    "state": state,
                    "secret": secret,
                    "private": { "type": "bool", "required": true },
                    "owner": { "type": "relation", "target": "users", "onDelete": "setNull", "required": false },
                    "project": { "type": "relation", "target": "projects", "onDelete": "setNull", "required": false }
                },
                "indexes": [],
                "rules": { "read": self.rule.json(), "create": {}, "update": {}, "delete": {} },
                "search": { "fields": ["title", "body"], "analyzer": "words", "prefixIndex": true }
            }
        } });
        let mut schema = Schema::from_compiled(&PackageName::core(), &core.to_string()).expect("core schema");
        let own = Schema::from_compiled(&PackageName::parse("app").expect("package"), &app.to_string()).expect("app schema");
        schema.merge(own).expect("merge");
        schema.validate().expect("valid");
        schema
    }
}

#[derive(Default)]
struct Stats(RefCell<BTreeMap<&'static str, usize>>);

impl Stats {
    fn add(&self, counter: &'static str) {
        *self.0.borrow_mut().entry(counter).or_default() += 1;
    }
}

fn without_snippets(row: &Row) -> Row {
    let mut row = row.clone();
    row.remove("_snippets");
    row
}

fn row_ids(rows: &[Row]) -> Vec<String> {
    rows.iter()
        .map(|row| match &row["id"] {
            Value::Text(id) => id.clone(),
            other => panic!("an id that is not text: {other:?}"),
        })
        .collect()
}

fn insert_rows(db: &Database, case: &Case) -> Result<(), String> {
    type Note = (String, String, Option<String>, String, Option<String>, bool, Option<String>, Option<String>);
    let notes: Vec<Note> = case
        .notes
        .iter()
        .enumerate()
        .map(|(i, n)| {
            (
                note_id(i),
                case.words(&n.title),
                n.body.as_ref().map(|b| case.words(b)),
                case.pool[n.state].clone(),
                n.secret.map(|w| case.pool[w].clone()),
                n.private,
                n.owner.map(user_id),
                n.project.map(project_id),
            )
        })
        .collect();
    let members: Vec<(String, String, String)> =
        case.members.iter().enumerate().map(|(i, (p, u))| (test_id(&format!("m{i:02}")), project_id(*p), user_id(*u))).collect();
    db.with_writer(move |conn| -> rusqlite::Result<()> {
        let tx = conn.transaction()?;
        for i in 0..USERS {
            tx.execute(r#"INSERT INTO "users" ("id") VALUES (?1)"#, [user_id(i)])?;
        }
        for i in 0..PROJECTS {
            tx.execute(r#"INSERT INTO "app_projects" ("id", "name") VALUES (?1, 'p')"#, [project_id(i)])?;
        }
        for (id, project, user) in members {
            tx.execute(r#"INSERT INTO "app_members" ("id", "project", "user") VALUES (?1, ?2, ?3)"#, [id, project, user])?;
        }
        for (id, title, body, state, secret, private, owner, project) in notes {
            tx.execute(
                r#"INSERT INTO "app_notes" ("id", "title", "body", "state", "secret", "private", "owner", "project") VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)"#,
                rusqlite::params![id, title, body, state, secret, private, owner, project],
            )?;
        }
        tx.commit()
    })
    .map_err(|e| format!("writer: {e}"))?
    .map_err(|e| format!("rows: {e}"))
}

fn one_case(case: &Case, stats: &Stats) -> Result<(), String> {
    let schema = case.schema();
    let index = schema.collections[&notes()].search.clone().ok_or("no index")?;
    // The index of the case is that of the fixture of Task 11 with `words`: the model knows it.
    if notes_schema(Analyzer::Words).collections[&notes()].search.as_ref() != Some(&index) {
        return Err("the index of the case is not the fixture's".into());
    }
    let (_dir, db) = search_db(schema, Options::default());
    insert_rows(&db, case)?;
    if !integrity(&db, "app_notes") {
        return Err("the index differs from the rows".into());
    }
    let collection = &db.schema().collections[&notes()];
    let text = case.text();
    let mut request = json!({ "text": text, "prefix": case.prefix });
    if case.snippets {
        request["snippets"] = json!([{ "field": "body", "tokens": 8 }, { "field": "title", "tokens": 4 }]);
    }
    let spec: SearchSpec = serde_json::from_value(request).map_err(|e| format!("spec: {e}"))?;
    let search = collection.checked_search(&notes(), &spec).map_err(|e| format!("{text:?}: {e}"))?;
    let query = read_text(&text, case.prefix).map_err(|e| format!("{text:?}: {e}"))?;
    let filter: Option<Expr> = case.filter_json().map(|f| condition_from_str(&f)).transpose().map_err(|e| format!("filter: {e}"))?;
    // The model's text match of each stored note, by id.
    let text_match: BTreeMap<String, bool> = case
        .notes
        .iter()
        .enumerate()
        .map(|(i, n)| {
            let fields = BTreeMap::from([
                ("title".to_owned(), Some(case.words(&n.title))),
                ("body".to_owned(), n.body.as_ref().map(|b| case.words(b))),
            ]);
            (note_id(i), matches(&fields, &index, &query))
        })
        .collect();
    let all_ids: Vec<String> = (0..case.notes.len()).map(note_id).collect();
    let subset: Vec<RowId> = all_ids.iter().zip(&case.subset).filter(|(_, keep)| **keep).map(|(id, _)| RowId::from(id.as_str())).collect();
    let allowed: Vec<&str> = collection.fields.keys().map(String::as_str).chain(["_version", "_snippets"]).collect();

    for (u, admin) in case.admins.iter().enumerate() {
        let user = User { id: user_id(u).into(), role: if *admin { "admin" } else { "member" }.into() };
        let answer = db.search(&user, &notes(), filter.as_ref(), &search, &id_asc(), 1000, MAX_SEARCH_OPS);
        let expected = db.query(&user, &notes(), filter.as_ref());
        // 4. A filter that `query` refuses is refused by `search` with the same error.
        let expected = match (expected, &answer) {
            (Err(QueryError::InvalidExpression(refusal)), Err(QueryError::InvalidExpression(found))) if &refusal == found => {
                stats.add("a filter that both refuse");
                continue;
            }
            (Err(error), _) => return Err(format!("user {u}: query gives {error}, search gives {answer:?}")),
            (Ok(snapshot), _) => snapshot,
        };
        let answer = answer.map_err(|e| format!("user {u}: query passes, search gives {e}"))?;
        // 1. The rows of `query` that the model keeps, with the same projection.
        let kept: Vec<Row> = expected
            .rows
            .iter()
            .filter(|row| row_ids(std::slice::from_ref(*row)).first().is_some_and(|id| text_match[id]))
            .cloned()
            .collect();
        let found: Vec<Row> = answer.rows.iter().map(without_snippets).collect();
        if found != kept {
            return Err(format!("user {u}, {text:?}: search gives {:?}, query and the model keep {:?}", row_ids(&found), row_ids(&kept)));
        }
        // 2. The id form for a subset of the table's ids.
        let window = Window { order: id_asc(), end: answer.end.clone() };
        let by_ids = db
            .search_window_ids(&user, &notes(), filter.as_ref(), &search, &window, &subset, MAX_SEARCH_OPS)
            .map_err(|e| format!("user {u}: search_window_ids: {e}"))?;
        let in_subset: Vec<Row> =
            answer.rows.iter().filter(|row| subset.iter().any(|id| row["id"] == Value::Text(id.to_string()))).cloned().collect();
        if by_ids.rows != in_subset {
            return Err(format!(
                "user {u}: search_window_ids gives {:?}, the subset of search is {:?}",
                row_ids(&by_ids.rows),
                row_ids(&in_subset)
            ));
        }
        // 5. The two forms of the live feed against `query` and the model, with no help from `search`: an open window, and
        // a window that ends at a kept row (id order).
        let middle = kept.get(kept.len() / 2).and_then(|row| match &row["id"] {
            Value::Text(id) => Some(WindowEnd::Until(Scalar::Text(id.clone()))),
            _ => None,
        });
        for end in std::iter::once(WindowEnd::Open).chain(middle) {
            let in_window: Vec<Row> = kept
                .iter()
                .filter(|row| match (&end, &row["id"]) {
                    (WindowEnd::Until(Scalar::Text(last)), Value::Text(id)) => id <= last,
                    _ => true,
                })
                .cloned()
                .collect();
            if end != WindowEnd::Open {
                stats.add("a closed live window");
            }
            let window = Window { order: id_asc(), end: end.clone() };
            let live = db
                .search_window(&user, &notes(), filter.as_ref(), &search, &window, MAX_SEARCH_OPS)
                .map_err(|e| format!("user {u}: search_window: {e}"))?;
            let live_rows: Vec<Row> = live.rows.iter().map(without_snippets).collect();
            if live_rows != in_window {
                return Err(format!(
                    "user {u}, {text:?}, {end:?}: search_window gives {:?}, query and the model keep {:?}",
                    row_ids(&live_rows),
                    row_ids(&in_window)
                ));
            }
            let by_ids = db
                .search_window_ids(&user, &notes(), filter.as_ref(), &search, &window, &subset, MAX_SEARCH_OPS)
                .map_err(|e| format!("user {u}: search_window_ids: {e}"))?;
            let id_rows: Vec<Row> = by_ids.rows.iter().map(without_snippets).collect();
            let wanted: Vec<Row> =
                in_window.iter().filter(|row| subset.iter().any(|id| row["id"] == Value::Text(id.to_string()))).cloned().collect();
            if id_rows != wanted {
                return Err(format!(
                    "user {u}, {text:?}, {end:?}: search_window_ids gives {:?}, query and the model keep {:?}",
                    row_ids(&id_rows),
                    row_ids(&wanted)
                ));
            }
        }
        // 3. No other key; `_snippets` has only keys of index fields.
        for row in answer.rows.iter().chain(&by_ids.rows) {
            if let Some(key) = row.keys().find(|key| !allowed.contains(&key.as_str())) {
                return Err(format!("user {u}: a row has the key {key}"));
            }
            match row.get("_snippets") {
                None => {}
                Some(Value::Json(serde_json::Value::Object(snippets))) => {
                    if let Some(key) = snippets.keys().find(|key| !index.fields.contains(key)) {
                        return Err(format!("user {u}: _snippets has the key {key}"));
                    }
                    stats.add("a row with snippets");
                }
                Some(other) => return Err(format!("user {u}: _snippets is {other:?}")),
            }
        }

        let readable = db.query(&user, &notes(), None).map_err(|e| format!("query: {e}"))?;
        let visible = row_ids(&readable.rows);
        if text_match.iter().any(|(id, matched)| *matched && !visible.contains(id)) {
            stats.add("a row that matches and that the rule hides");
        }
        if answer.rows.iter().any(|row| !row.contains_key("state") || !row.contains_key("secret")) {
            stats.add("a hidden field in a row of the answer");
        }
    }
    if case.rule.has_exists() {
        stats.add("a rule with exists");
    }
    if case.filter_on_hidden_field() {
        stats.add("a filter on a field with a read rule");
    }
    Ok(())
}

fn run(runner: &mut TestRunner) -> Stats {
    let stats = Stats::default();
    runner.run(&case(), |case| one_case(&case, &stats).map_err(TestCaseError::fail)).unwrap_or_else(|e| panic!("{e}"));
    stats
}

#[test]
fn a_search_gives_exactly_the_readable_rows_that_match() {
    let config = Config {
        cases: 500,
        source_file: Some(file!()),
        failure_persistence: Some(Box::new(FileFailurePersistence::WithSource("proptest-regressions"))),
        ..Config::default()
    };
    run(&mut TestRunner::new(config));
}

#[test]
fn the_strategy_reaches_every_kind_of_case_on_a_fixed_seed() {
    let config = Config { cases: 150, failure_persistence: None, max_shrink_iters: 0, ..Config::default() };
    let stats = run(&mut TestRunner::new_with_rng(config, TestRng::deterministic_rng(RngAlgorithm::ChaCha)));
    let counts = stats.0.borrow();
    for counter in [
        "a row that matches and that the rule hides",
        "a hidden field in a row of the answer",
        "a rule with exists",
        "a filter on a field with a read rule",
        "a row with snippets",
        "a filter that both refuse",
        "a closed live window",
    ] {
        assert!(counts.get(counter).copied().unwrap_or(0) > 0, "no case reaches '{counter}': {counts:?}");
    }
}
