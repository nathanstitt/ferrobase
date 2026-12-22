//! Property test of the generator (spec section 10): for random pairs of schemas A and B (B is A
//! plus one to five random edits) and random rows valid for A, the decisions that the generator asks
//! for are chosen at random, and then:
//!
//! 1. `up`, applied to a database at A with the rows, gives the shape of B, and the database enforces B;
//! 2. `down` (when the migration has one) gives the shape of A again; when it has none, the reason is
//!    one of the documented ones, and an independent model agrees that the down needs a value;
//! 3. the values after `up` and after `down` match an independent model (`property::model`); after
//!    `up` then `down`, every value of a field in both schemas that neither direction lists as lost
//!    is the original value; after `up`, rows that the app writes with B's nulls (probe rows) keep, in
//!    `down`, the value of every field of the same kind that `down` does not list as lost; rows are
//!    never lost or duplicated; a row of a table that has `_doc` (a collection with search) before
//!    and after keeps its `_doc`, and a table that gains `_doc` has a distinct integer key in each row;
//!    after `up` and after `down`, each search index passes its check, and a search for a word of one
//!    row's first index field gives that row; `fills` names exactly the tables whose index `up` fills;
//! 4. `generate` on the result is `Ok(None)`, `generate` is deterministic, and `render` then `parse`
//!    gives the same statements.
//!
//! A migration may fail at run time only where the model predicts it, through a named arm with a
//! counter: (i) `foreign_key_check` (a cast into a relation or a new target leaves values with no
//! row), (ii) a unique index on rows that collide, (iii) a `CHECK`. A failed migration must leave
//! the database as it was. The counters are printed with the case count; an arm above 15% of the
//! cases fails the test (the strategy would be too weak there).
//!
//! The second property starts from tables made by hand-written DDL (`property::hand`): the
//! migration from hand-written A to canonical A must be `Ok(None)`, and the same properties hold.
use crate::property;

use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet},
};

use ferrobase_data::{FieldType, Schema, engine};
use ferrobase_migrate::{
    Decisions, Down, GenerateError, Migration, Needed, Shape, compare, generate, parse, read_shape, render, wanted_shape,
};
use property::{
    db, hand,
    model::{self, Cell, Expected, Kind, Mapping, Prediction},
    pick::Picker,
    rows::{Rows, rows_for, text_of},
    schemas::{self, EDITS, EditSpec, package},
};
use proptest::{
    prelude::*,
    test_runner::{Config, FileFailurePersistence, TestCaseError, TestRunner},
};
use rusqlite::{Connection, types::Value as Sql};

/// The input of one case.
#[derive(Debug, Clone)]
struct Case {
    collections: usize,
    schema_seed: u64,
    edits: Vec<EditSpec>,
    rows_seed: u64,
    decision_seed: u64,
}

fn case() -> impl Strategy<Value = Case> {
    (1usize..=4, any::<u64>(), proptest::collection::vec((0..EDITS, any::<u64>()), 1..=5), any::<u64>(), any::<u64>()).prop_map(
        |(collections, schema_seed, edits, rows_seed, decision_seed)| Case { collections, schema_seed, edits, rows_seed, decision_seed },
    )
}

/// The counters of one property.
#[derive(Default)]
struct Stats(RefCell<BTreeMap<String, usize>>);

impl Stats {
    fn add(&self, name: &str) {
        *self.0.borrow_mut().entry(name.to_string()).or_default() += 1;
    }

    fn get(&self, name: &str) -> usize {
        self.0.borrow().get(name).copied().unwrap_or(0)
    }
}

/// The accepted-failure arms; each may take at most 15% of the cases.
const ARMS: [&str; 9] = [
    "arm (i) up fails foreign_key_check",
    "arm (ii) up fails a unique index",
    "arm (iii) up fails a CHECK",
    "arm (i) down fails foreign_key_check",
    "arm (ii) down fails a unique index",
    "arm (iii) down fails a CHECK",
    "arm (i) down fails foreign_key_check (after probe rows)",
    "arm (ii) down fails a unique index (after probe rows)",
    "arm (iii) down fails a CHECK (after probe rows)",
];

/// Runs the cases with the given runner; returns the counters.
fn run_with(name: &str, mut runner: TestRunner, hand: bool) -> Stats {
    let stats = Stats::default();
    let result = runner.run(&case(), |input| {
        stats.add("cases run (with shrinking)");
        one_case(&input, hand, &stats).map_err(TestCaseError::fail)
    });
    if let Err(error) = result {
        panic!("{name}: {error}");
    }
    stats
}

/// A random seed: asserts the property only.
fn run(name: &str, cases: u32, hand: bool, regressions: &'static str) {
    let config = Config { cases, failure_persistence: Some(Box::new(FileFailurePersistence::Direct(regressions))), ..Config::default() };
    run_with(name, TestRunner::new(config), hand);
}

/// A fixed seed, so that a strategy that is too weak at an arm fails every run and never by chance.
fn run_fixed(name: &str, cases: u32, hand: bool) {
    let config = Config { cases, failure_persistence: None, max_shrink_iters: 0, ..Config::default() };
    let runner =
        TestRunner::new_with_rng(config, proptest::test_runner::TestRng::deterministic_rng(proptest::test_runner::RngAlgorithm::ChaCha));
    let stats = run_with(name, runner, hand);
    let counts = stats.0.borrow().clone();
    println!("{name}: {cases} cases");
    for (counter, count) in &counts {
        println!("  {counter}: {count}");
    }
    for arm in ARMS {
        let count = stats.get(arm);
        assert!(
            count * 100 <= usize::try_from(cases).expect("cases") * 15,
            "{name}: {arm} takes {count} of {cases} cases: the strategy is too weak there"
        );
    }
    for counter in SEARCH_COUNTERS {
        assert!(stats.get(counter) > 0, "{name}: no case reaches '{counter}'");
    }
    // Each kind of search edit takes at least `SEARCH_EDIT_PERCENT` % of the cases.
    for counter in SEARCH_EDITS {
        let count = stats.get(counter);
        assert!(
            count * 100 >= usize::try_from(cases).expect("cases") * SEARCH_EDIT_PERCENT,
            "{name}: '{counter}' takes {count} of {cases} cases, less than {SEARCH_EDIT_PERCENT} %: the strategy is too weak there"
        );
    }
}

/// The search edits, each of which must take at least `SEARCH_EDIT_PERCENT` % of the fixed-seed cases.
const SEARCH_EDITS: [&str; 3] = ["cases with search added", "cases with search removed", "cases with search changed"];
const SEARCH_EDIT_PERCENT: usize = 4;

/// The changes of the table layout with `_doc` and of the search index that the fixed-seed runs must reach.
const SEARCH_COUNTERS: [&str; 9] = [
    "cases where down fills an index",
    "cases with search added",
    "cases with search removed",
    "cases with a rebuild that keeps _doc",
    "cases with search changed",
    "cases with an index checked after up",
    "cases with an index checked after down",
    "cases with search and another change of the table",
    "cases with a row found by a word of its first index field",
];

#[test]
fn a_generated_migration_reaches_the_new_schema_keeps_the_values_and_reverses() {
    run("canonical A", 500, false, concat!(env!("CARGO_MANIFEST_DIR"), "/tests/generate_property.proptest-regressions"));
}

#[test]
fn a_migration_from_hand_written_tables_behaves_as_from_canonical_tables() {
    run("hand-written A", 200, true, concat!(env!("CARGO_MANIFEST_DIR"), "/tests/generate_property_hand.proptest-regressions"));
}

#[test]
fn the_strategy_reaches_every_arm_of_the_canonical_property_on_a_fixed_seed() {
    run_fixed("canonical A", 500, false);
}

#[test]
fn the_strategy_reaches_every_arm_of_the_hand_written_property_on_a_fixed_seed() {
    run_fixed("hand-written A", 200, true);
}

/// The table of a collection's short name.
fn table(collection: &str) -> String {
    format!("{}_{collection}", schemas::PACKAGE)
}

fn collection_of<'s>(schema: &'s Schema, table_name: &str) -> Option<&'s ferrobase_data::Collection> {
    schema.collections.iter().find(|(n, _)| n.table() == table_name).map(|(_, c)| c)
}

/// The database at A with the rows, by canonical or hand-written DDL.
fn database_at(a: &Schema, rows: Option<&Rows>, hand: bool) -> Connection {
    let conn = if hand { hand::database(a) } else { db::canonical(a) };
    if let Some(rows) = rows {
        property::rows::insert(&conn, rows);
    }
    conn
}

fn package_shape(shape: &Shape, schema: &Schema) -> Shape {
    shape.for_package(schema, &package())
}

/// The differences between the database and the canonical shape of `schema`, for the package.
fn shape_differences(conn: &Connection, schema: &Schema) -> Vec<String> {
    let current = package_shape(&read_shape(conn).expect("read"), schema);
    let wanted = package_shape(&wanted_shape(schema).expect("wanted"), schema);
    compare(&current, &wanted).iter().map(ToString::to_string).collect()
}

/// Where each table and column of B comes from in A, by the decisions.
fn up_mapping(a: &Schema, b: &Schema, decisions: &Decisions) -> Mapping {
    let mut mapping = Mapping::default();
    for name in b.collections.keys() {
        let t = name.table();
        if collection_of(a, &t).is_some() {
            mapping.tables.insert(t.clone(), t);
        } else if let Some((from, _)) = decisions.renames.iter().find(|(from, to)| from.field.is_none() && table(&to.collection) == t) {
            mapping.tables.insert(t, table(&from.collection));
        }
    }
    for (from, to) in &decisions.renames {
        if let (Some(from_field), Some(to_field)) = (&from.field, &to.field) {
            mapping.columns.insert((table(&to.collection), to_field.clone()), from_field.clone());
        }
    }
    mapping
}

/// A backfill value for a field of B, as the JSON text of the flag, and its cell.
fn backfill_for(b: &Schema, a_rows: &Rows, mapping: &Mapping, path: &str, p: &mut Picker) -> (String, Cell) {
    let (collection, field_name) = path.split_once('.').expect("a field path");
    let field = &collection_of(b, &table(collection)).expect("collection of B").fields[field_name];
    let json = |v: serde_json::Value| v.to_string();
    let text = match &field.field_type {
        FieldType::Text => json(format!("bf{}", p.pick(&schemas::TEXTS)).into()),
        FieldType::Int => p.pick(&schemas::INTS).to_string(),
        FieldType::Real => format!("{:?}", p.pick(&schemas::REALS)),
        FieldType::Bool => p.chance(1, 2).to_string(),
        FieldType::Date => p.pick(&schemas::DATES).to_string(),
        FieldType::Enum(values) => json(p.pick(values).clone().into()),
        FieldType::File(_) | FieldType::Yjs(_) => json(ferrobase_data::test_id("file").into()),
        FieldType::Json => loop {
            let candidate = *p.pick(&schemas::JSONS);
            if candidate != "null" {
                break candidate.to_string();
            }
        },
        FieldType::Relation { target, .. } => {
            let source = mapping.tables.get(&target.table()).cloned().unwrap_or_else(|| target.table());
            let ids: Vec<String> =
                a_rows.get(&source).map(|rows| rows.iter().map(|r| text_of(&r["id"]).to_string()).collect()).unwrap_or_default();
            json(if ids.is_empty() { "missing".to_string() } else { p.pick(&ids).clone() }.into())
        }
    };
    let json_value: serde_json::Value = serde_json::from_str(&text).expect("json");
    let cell = match &field.field_type {
        FieldType::Json => Cell::Json(json_value),
        other => model::value_cell(other, &ferrobase_data::Value::from_json(json_value)),
    };
    (text, cell)
}

/// The decisions that the generator asks for, chosen at random, and the backfill cells.
struct Decided {
    decisions: Decisions,
    backfill: BTreeMap<(String, String), Cell>,
    result: Result<Option<Migration>, GenerateError>,
    rounds: usize,
}

fn decide(current: &Shape, a: &Schema, b: &Schema, rows: &Rows, seed: u64, stats: &Stats) -> Result<Decided, String> {
    let mut p = Picker::new(seed);
    let mut decisions = Decisions::default();
    let mut backfill = BTreeMap::new();
    let mut claimed: BTreeSet<String> = BTreeSet::new();
    for round in 0..20 {
        let needed = match generate(current, b, &package(), &decisions) {
            Err(GenerateError::NeedsDecision(needed)) => needed,
            result => return Ok(Decided { decisions, backfill, result, rounds: round }),
        };
        for Needed { alternatives, path, .. } in &needed {
            let allowed: Vec<&Vec<String>> = alternatives
                .iter()
                .map(|alternative| &alternative.flags)
                .filter(|flags| {
                    flags.iter().all(|flag| match flag.strip_prefix("--rename ") {
                        Some(pair) => pair.split(':').all(|side| !claimed.contains(side)),
                        None => true,
                    })
                })
                .collect();
            if allowed.is_empty() {
                return Err(format!("no alternative of {path} is open: {alternatives:?}"));
            }
            let drops: Vec<&&Vec<String>> = allowed.iter().filter(|flags| flags.iter().any(|f| f.starts_with("--allow-drop"))).collect();
            let flags = if !drops.is_empty() && p.chance(1, 2) { **p.pick(&drops) } else { *p.pick(&allowed) };
            for flag in flags {
                let (name, value) = flag.split_once(' ').expect("flag and value");
                let value = if name == "--backfill" {
                    let target = value.strip_suffix("=<value>").ok_or_else(|| format!("a backfill flag with a value: {flag}"))?;
                    let mapping = up_mapping(a, b, &decisions);
                    let (text, cell) = backfill_for(b, rows, &mapping, target, &mut p);
                    let (collection, field) = target.split_once('.').expect("path");
                    backfill.insert((table(collection), field.to_string()), cell);
                    format!("{target}={text}")
                } else {
                    value.to_string()
                };
                if name == "--rename" {
                    claimed.extend(value.split(':').map(str::to_string));
                    stats.add(if value.contains('.') { "decision: rename a field" } else { "decision: rename a collection" });
                } else {
                    stats.add(&format!("decision: {}{}", name.trim_start_matches("--"), if value.contains('.') { " (field)" } else { "" }));
                }
                decisions.add(name, &value).map_err(|e| format!("the generator asked again for a decision it has: {e}"))?;
            }
        }
    }
    Err(format!("the generator keeps asking after 20 rounds; decisions {decisions:?}"))
}

/// The differences between expected and actual rows of every table of `schema`.
fn row_differences(schema: &Schema, expected: &Expected, actual: &Rows) -> Vec<String> {
    let mut out = Vec::new();
    for name in schema.collections.keys() {
        let t = name.table();
        let (want, got) = (&expected.tables[&t], &actual[&t]);
        if want.len() != got.len() {
            out.push(format!("{t}: {} rows expected, {} found", want.len(), got.len()));
            continue;
        }
        for (want_row, got_row) in want.iter().zip(got) {
            for (column, cell) in want_row {
                let value = got_row.get(column).unwrap_or(&Sql::Null);
                if !cell.matches(value) {
                    out.push(format!("{t}.{column} of {:?}: expected {cell:?}, found {value:?}", got_row["id"]));
                }
            }
            if got_row.len() != want_row.len() {
                out.push(format!(
                    "{t}: columns {:?} expected, {:?} found",
                    want_row.keys().collect::<Vec<_>>(),
                    got_row.keys().collect::<Vec<_>>()
                ));
            }
        }
    }
    out
}

/// The kind of an error of a migration, if one of the accepted arms names it.
fn arm_of(error: &str, prediction: Prediction) -> Option<&'static str> {
    let possible = |p: Option<bool>| p != Some(false);
    if error.contains("foreign_key_check reports") && possible(prediction.foreign_key) {
        Some("(i)")
    } else if error.contains("UNIQUE constraint failed") && possible(prediction.unique) {
        Some("(ii)")
    } else if error.contains("CHECK constraint failed") && possible(prediction.check) {
        Some("(iii)")
    } else {
        None
    }
}

/// The tables of `schema` with search whose `_doc` is null or not distinct in the rows.
fn doc_problems(schema: &Schema, rows: &Rows) -> Vec<String> {
    let mut out = Vec::new();
    for (name, collection) in schema.collections.iter().filter(|(_, c)| c.search.is_some()) {
        let t = name.table();
        let mut seen = BTreeSet::new();
        for row in &rows[&t] {
            match row.get("_doc") {
                Some(Sql::Integer(doc)) if seen.insert(*doc) => {}
                other => out.push(format!("{t} {:?}: _doc {other:?} (a key of another row, or not an integer)", row["id"])),
            }
        }
        if collection.fields.contains_key("_doc") {
            out.push(format!("{t}: a field named _doc"));
        }
    }
    out
}

/// Counts the cases where a table of A gets search in B, loses it, or keeps it through a rebuild that
/// copies `_doc`.
fn count_search_changes(a: &Schema, b: &Schema, up: &Mapping, migration: &Migration, stats: &Stats) {
    let (mut added, mut removed, mut kept, mut changed, mut with_another) = (false, false, false, false, false);
    for (name, collection) in &b.collections {
        let t = name.table();
        let Some(source_table) = up.tables.get(&t) else { continue };
        let Some(source) = collection_of(a, source_table) else { continue };
        // Allowed text built from a variable (here and in this file): the property test searches the migration that the
        // generator under test made, and runs its output on random schemas, so no statement can be static.
        let copy = format!("INSERT INTO \"_new_{t}\"");
        match (&source.search, &collection.search) {
            (None, Some(_)) => added = true,
            (Some(_), None) => removed = true,
            (Some(old), Some(new)) => {
                kept |= migration.up.iter().any(|statement| statement.starts_with(&copy) && statement.contains("\"_doc\""));
                changed |= old != new;
            }
            (None, None) => {}
        }
        let other_change = source_table != &t || source.fields != collection.fields || source.indexes != collection.indexes;
        with_another |= source.search != collection.search && other_change;
    }
    for (flag, counter) in [
        (added, "cases with search added"),
        (removed, "cases with search removed"),
        (kept, "cases with a rebuild that keeps _doc"),
        (changed, "cases with search changed"),
        (with_another, "cases with search and another change of the table"),
    ] {
        if flag {
            stats.add(counter);
        }
    }
}

/// A word of a value that every analyzer finds as itself: a run of 3 or more ASCII letters and digits whose
/// neighbours are ASCII characters that are not letters or digits (or the ends of the value). A neighbour
/// that is not ASCII could be part of the token for `unicode61`.
fn a_word(value: &str) -> Option<&str> {
    let bytes = value.as_bytes();
    let mut start = 0;
    while start < bytes.len() {
        if !bytes[start].is_ascii_alphanumeric() {
            start += 1;
            continue;
        }
        let mut end = start;
        while end < bytes.len() && bytes[end].is_ascii_alphanumeric() {
            end += 1;
        }
        let before_ok = start == 0 || bytes[start - 1].is_ascii();
        let after_ok = end == bytes.len() || bytes[end].is_ascii();
        if end - start >= 3 && before_ok && after_ok {
            return value.get(start..end);
        }
        start = end;
    }
    None
}

/// For each table of `schema` with a search index: the index passes its check, and one row (from `seed`)
/// whose first index field holds a word is found by a search for that word. `step` names the counters.
fn check_indexes(conn: &Connection, schema: &Schema, seed: u64, step: &str, stats: &Stats) -> Result<(), String> {
    let (mut checked, mut found) = (false, false);
    for (name, collection) in &schema.collections {
        let Some(index) = &collection.search else { continue };
        let t = name.table();
        conn.execute_batch(&engine().names(&t).check).map_err(|e| format!("the index of {t} fails its check after {step}: {e}"))?;
        checked = true;
        let field = ferrobase_migrate::sql::ident(&index.fields[0]);
        let mut statement = conn.prepare(&format!(r#"SELECT "id", {field} FROM "{t}" ORDER BY "id""#)).map_err(|e| e.to_string())?;
        let values: Vec<(String, Option<String>)> =
            statement.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).and_then(Iterator::collect).map_err(|e| e.to_string())?;
        let count = values.len();
        let start = usize::try_from(seed % u64::try_from(count.max(1)).expect("count")).expect("start");
        let pick = (0..count)
            .map(|offset| &values[(start + offset) % count])
            .find_map(|(id, value)| value.as_deref().and_then(a_word).map(|word| (id.clone(), word.to_string())));
        let Some((id, word)) = pick else { continue };
        let query = ferrobase_data::read_text(&word, false).map_err(|e| format!("{word:?}: {e}"))?;
        let condition = engine().condition(&t, index, &query, ferrobase_data::Scope::All);
        let mut search = conn.prepare(&format!(r#"SELECT r."id" FROM "{t}" AS r WHERE {}"#, condition.text)).map_err(|e| e.to_string())?;
        let ids: Vec<String> = search
            .query_map(rusqlite::params_from_iter(&condition.params), |r| r.get(0))
            .and_then(Iterator::collect)
            .map_err(|e| format!("the search of {word:?} in {t} after {step}: {e}"))?;
        if !ids.contains(&id) {
            return Err(format!("after {step}, a search of {word:?} in {t} ({:?}) does not give the row {id}: {ids:?}", index.analyzer));
        }
        found = true;
    }
    if checked {
        stats.add(&format!("cases with an index checked after {step}"));
    }
    if found {
        stats.add("cases with a row found by a word of its first index field");
    }
    Ok(())
}

fn arm_name(arm: &str, step: &str) -> String {
    let what = match arm {
        "(i)" => "fails foreign_key_check",
        "(ii)" => "fails a unique index",
        _ => "fails a CHECK",
    };
    format!("arm {arm} {step} {what}")
}

fn predicted_failure(prediction: Prediction) -> bool {
    prediction.foreign_key == Some(true) || prediction.unique == Some(true) || prediction.check == Some(true)
}

/// True when a loss list names the table or the column.
fn listed(loses: &[String], table_name: &str, column: &str) -> bool {
    loses.iter().any(|entry| entry == table_name || *entry == format!("{table_name}.{column}"))
}

/// The value of a column of A for a down that needs one: A's default.
fn a_default(a: &Schema) -> impl Fn(&str, &str) -> Option<Cell> + '_ {
    move |t, c| {
        let field = collection_of(a, t)?.fields.get(c)?;
        field.default.as_ref().map(|d| model::value_cell(&field.field_type, d))
    }
}

fn one_case(input: &Case, hand: bool, stats: &Stats) -> Result<(), String> {
    let a = schemas::schema_a(input.collections, input.schema_seed);
    let (b, notes) = schemas::schema_b(&a, &input.edits);
    let rows = rows_for(&a, input.rows_seed);
    let context = |m: Option<&Migration>, decisions: Option<&Decisions>| {
        format!(
            "\nA = {a:#?}\nedits = {notes:#?}\nrows = {rows:?}\ndecisions = {decisions:?}\nup = {:#?}\ndown = {:#?}\nloses = {:?} / {:?}",
            m.map(|m| &m.up),
            m.map(|m| &m.down),
            m.map(|m| &m.loses_on_up),
            m.map(|m| &m.loses_on_down)
        )
    };
    stats.add(&format!("edits applied: {}", notes.len()));
    if wanted_shape(&a).is_err() {
        stats.add("refused: A has no wanted shape");
        return Err(format!("the wanted shape of A cannot be made: {:?}{}", wanted_shape(&a).err(), context(None, None)));
    }
    let conn = database_at(&a, Some(&rows), hand);
    // The rows as the database holds them: with the `_doc` that SQLite assigned to a table with search.
    let rows = db::read_rows(&conn, &a);
    if hand {
        match generate(&read_shape(&conn).expect("read"), &a, &package(), &Decisions::default()) {
            Ok(None) => {}
            other => return Err(format!("hand-written A does not read as A: {other:?}{}", context(None, None))),
        }
    }
    let current = read_shape(&conn).expect("read");
    let decided = decide(&current, &a, &b, &rows, input.decision_seed, stats).map_err(|e| format!("{e}{}", context(None, None)))?;
    stats.add(&format!("decision rounds: {}", decided.rounds));
    let decisions = &decided.decisions;
    let migration = match decided.result {
        Ok(Some(migration)) => migration,
        Ok(None) => {
            stats.add("no change");
            let differences = shape_differences(&conn, &b);
            if !differences.is_empty() {
                return Err(format!("generate says no change, and the shapes differ: {differences:?}{}", context(None, Some(decisions))));
            }
            return Ok(());
        }
        Err(error) => return Err(format!("generate refuses: {error}{}", context(None, Some(decisions)))),
    };
    stats.add("migrations");
    let ctx = |extra: String| format!("{extra}{}", context(Some(&migration), Some(decisions)));

    // Property 4: deterministic, and the file reads back.
    let again = generate(&current, &b, &package(), decisions).map_err(|e| ctx(format!("second generate: {e}")))?;
    if again.as_ref() != Some(&migration) {
        return Err(ctx("generate is not deterministic".into()));
    }
    let parsed = parse(&render(&migration)).map_err(|e| ctx(format!("parse of the rendered file: {e}")))?;
    let down_statements = match &migration.down {
        Down::Statements(statements) => Some(statements.clone()),
        Down::Omitted(_) => None,
    };
    if parsed.up != migration.up || parsed.down != down_statements {
        return Err(ctx(format!("render then parse differs: {parsed:?}")));
    }

    // `fills` names each table whose index `up` fills, and no other.
    let mut filled: Vec<String> = b
        .collections
        .keys()
        .map(ferrobase_data::CollectionName::table)
        .filter(|t| migration.up.contains(&engine().names(t).fill))
        .collect();
    filled.sort();
    let mut fills = migration.fills.clone();
    fills.sort();
    if fills != filled {
        return Err(ctx(format!("fills {:?}, and up fills {filled:?}", migration.fills)));
    }
    // `down_fills` names each table whose index `down` fills, and no other (a table of A: down goes back to A).
    let down = down_statements.clone().unwrap_or_default();
    let mut down_filled: Vec<String> =
        a.collections.keys().map(ferrobase_data::CollectionName::table).filter(|t| down.contains(&engine().names(t).fill)).collect();
    down_filled.sort();
    let mut down_fills = migration.down_fills.clone();
    down_fills.sort();
    if down_fills != down_filled {
        return Err(ctx(format!("down_fills {:?}, and down fills {down_filled:?}", migration.down_fills)));
    }
    if !down_fills.is_empty() {
        stats.add("cases where down fills an index");
    }

    // Property 3, the model of up.
    let up_map = up_mapping(&a, &b, decisions);
    let fill_up = |t: &str, c: &str| decided.backfill.get(&(t.to_string(), c.to_string())).cloned();
    let expected_up = model::migrate(&a, &rows, &b, &up_map, &fill_up, false);
    for cast in &expected_up.casts {
        stats.add(&format!("cast {cast}"));
    }
    if !expected_up.needs.is_empty() {
        return Err(ctx(format!("the model needs values that the generator did not ask for: {:?}", expected_up.needs)));
    }
    let prediction = model::predict(&b, &expected_up);

    // Property 1 and 3 on up.
    if let Err(error) = db::apply(&conn, &migration.up) {
        let arm = arm_of(&error, prediction).ok_or_else(|| ctx(format!("up fails: {error}; the model predicts {prediction:?}")))?;
        stats.add(&arm_name(arm, "up"));
        let differences = shape_differences(&conn, &a);
        if !differences.is_empty() || db::read_rows(&conn, &a) != rows {
            return Err(ctx(format!("a failed up leaves the database changed: {differences:?}")));
        }
        // The rows were in the way: the statements still run on a database at A with no rows.
        return statements_without_rows(&a, &b, &migration, hand, stats).map_err(ctx);
    }
    if predicted_failure(prediction) {
        return Err(ctx(format!("up passes, and the model predicts a failure: {prediction:?}")));
    }
    let differences = shape_differences(&conn, &b);
    if !differences.is_empty() {
        return Err(ctx(format!("the shape after up is not B: {differences:?}")));
    }
    let after_up = db::read_rows(&conn, &b);
    let wrong = row_differences(&b, &expected_up, &after_up);
    if !wrong.is_empty() {
        return Err(ctx(format!("the values after up are not the model's: {wrong:#?}")));
    }
    let wrong = doc_problems(&b, &after_up);
    if !wrong.is_empty() {
        return Err(ctx(format!("the document keys after up are wrong: {wrong:#?}")));
    }
    stats.add("cases with values checked after up");
    count_search_changes(&a, &b, &up_map, &migration, stats);
    check_indexes(&conn, &b, input.rows_seed, "up", stats).map_err(ctx)?;
    match generate(&read_shape(&conn).expect("read"), &b, &package(), &Decisions::default()) {
        Ok(None) => {}
        other => return Err(ctx(format!("generate after up is not Ok(None): {other:?}"))),
    }

    // Property 1: the database enforces B (on a database with no rows, so that no row is in the way).
    let empty = database_at(&a, None, hand);
    db::apply(&empty, &migration.up).map_err(|e| ctx(format!("up fails on a database with no rows: {e}")))?;
    db::enforces(&empty, &b).map_err(|e| ctx(format!("after up, the database does not enforce B: {e}")))?;

    // Property 2 and 3 on down.
    let down_map = up_map.reversed();
    let fill_down = a_default(&a);
    let expected_down = model::migrate(&b, &after_up, &a, &down_map, &fill_down, true);
    let Down::Statements(down) = &migration.down else {
        let Down::Omitted(reason) = &migration.down else { unreachable!() };
        stats.add("down omitted");
        if !(reason.starts_with("the down would") || reason.starts_with("the down cannot write")) {
            return Err(ctx(format!("the down is omitted for a reason that is not documented: {reason}")));
        }
        if expected_down.needs.is_empty() {
            return Err(ctx(format!("the down is omitted ({reason}), and the model needs no value for it")));
        }
        return Ok(());
    };
    stats.add("down written");
    if !expected_down.needs.is_empty() {
        return Err(ctx(format!("the down is written, and the model needs values for {:?}", expected_down.needs)));
    }
    let prediction_down = model::predict(&a, &expected_down);
    let any_loss = !migration.loses_on_up.is_empty() || !migration.loses_on_down.is_empty();
    match db::apply(&conn, down) {
        Err(error) => {
            let arm = arm_of(&error, prediction_down)
                .ok_or_else(|| ctx(format!("down fails: {error}; the model predicts {prediction_down:?}")))?;
            if !any_loss {
                return Err(ctx(format!("down fails ({error}), and neither direction lists a loss")));
            }
            stats.add(&arm_name(arm, "down"));
            let differences = shape_differences(&conn, &b);
            if !differences.is_empty() || db::read_rows(&conn, &b) != after_up {
                return Err(ctx(format!("a failed down leaves the database changed: {differences:?}")));
            }
        }
        Ok(()) => {
            if predicted_failure(prediction_down) {
                return Err(ctx(format!("down passes, and the model predicts a failure: {prediction_down:?}")));
            }
            let differences = shape_differences(&conn, &a);
            if !differences.is_empty() {
                return Err(ctx(format!("the shape after down is not A: {differences:?}")));
            }
            let after_down = db::read_rows(&conn, &a);
            let wrong = row_differences(&a, &expected_down, &after_down);
            if !wrong.is_empty() {
                return Err(ctx(format!("the values after down are not the model's: {wrong:#?}")));
            }
            let wrong = doc_problems(&a, &after_down);
            if !wrong.is_empty() {
                return Err(ctx(format!("the document keys after down are wrong: {wrong:#?}")));
            }
            let wrong = round_trip(&a, &b, &up_map, &migration, &rows, &after_down);
            if !wrong.is_empty() {
                return Err(ctx(format!("up then down changes values that neither direction lists as lost: {wrong:#?}")));
            }
            stats.add("cases with values checked after down");
            check_indexes(&conn, &a, input.rows_seed, "down", stats).map_err(ctx)?;
        }
    }

    // Property 3 for rows written with B: probe rows with null where B allows it.
    let probed = database_at(&a, Some(&rows), hand);
    db::apply(&probed, &migration.up).map_err(|e| ctx(format!("up fails on a second database at A: {e}")))?;
    let probes = db::insert_probes(&probed, &b);
    stats.add(&format!("probe rows: {}", probes.min(3)));
    let before = db::read_rows(&probed, &b);
    let expected = model::migrate(&b, &before, &a, &down_map, &fill_down, true);
    let prediction = model::predict(&a, &expected);
    match db::apply(&probed, down) {
        Err(error) => {
            let arm = arm_of(&error, prediction)
                .ok_or_else(|| ctx(format!("down after probes fails: {error}; the model predicts {prediction:?}")))?;
            stats.add(&format!("{} (after probe rows)", arm_name(arm, "down")));
            if !shape_differences(&probed, &b).is_empty() || db::read_rows(&probed, &b) != before {
                return Err(ctx("a failed down after probe rows leaves the database changed".into()));
            }
        }
        Ok(()) => {
            if predicted_failure(prediction) {
                return Err(ctx(format!("down after probes passes, and the model predicts a failure: {prediction:?}")));
            }
            let after = db::read_rows(&probed, &a);
            let wrong = row_differences(&a, &expected, &after);
            if !wrong.is_empty() {
                return Err(ctx(format!("the values after the down of probe rows are not the model's: {wrong:#?}")));
            }
            let wrong = kept_by_down(&a, &b, &down_map, &migration, &before, &after);
            if !wrong.is_empty() {
                return Err(ctx(format!("down changes values of the same kind that it does not list as lost: {wrong:#?}")));
            }
        }
    }
    Ok(())
}

/// After an accepted failure of `up` on the rows: the same migration on a database at A with no rows
/// gives B, `generate` there is `Ok(None)`, and the down (when there is one) gives A again.
fn statements_without_rows(a: &Schema, b: &Schema, migration: &Migration, hand: bool, stats: &Stats) -> Result<(), String> {
    let empty = database_at(a, None, hand);
    db::apply(&empty, &migration.up).map_err(|e| format!("up fails on a database with no rows: {e}"))?;
    let differences = shape_differences(&empty, b);
    if !differences.is_empty() {
        return Err(format!("with no rows, the shape after up is not B: {differences:?}"));
    }
    match generate(&read_shape(&empty).expect("read"), b, &package(), &Decisions::default()) {
        Ok(None) => {}
        other => return Err(format!("with no rows, generate after up is not Ok(None): {other:?}")),
    }
    if let Down::Statements(down) = &migration.down {
        db::apply(&empty, down).map_err(|e| format!("with no rows, down fails: {e}"))?;
        let differences = shape_differences(&empty, a);
        if !differences.is_empty() {
            return Err(format!("with no rows, the shape after down is not A: {differences:?}"));
        }
    }
    stats.add("failed up checked again with no rows");
    Ok(())
}

/// After up then down: each value of a field in both A and B that neither direction lists as lost is
/// the original value, and each table of A that B keeps has its rows.
fn round_trip(a: &Schema, b: &Schema, up: &Mapping, migration: &Migration, original: &Rows, after: &Rows) -> Vec<String> {
    let mut out = Vec::new();
    for (b_table, a_table) in &up.tables {
        let (before, now) = (&original[a_table], &after[a_table]);
        if before.len() != now.len() {
            out.push(format!("{a_table}: {} rows before, {} after", before.len(), now.len()));
            continue;
        }
        let b_fields = &collection_of(b, b_table).expect("b").fields;
        for b_field in b_fields.keys() {
            let Some((_, a_field)) = up.source_column(a, b_table, b_field) else { continue };
            let lost = listed(&migration.loses_on_up, b_table, b_field)
                || listed(&migration.loses_on_up, a_table, &a_field)
                || listed(&migration.loses_on_down, a_table, &a_field)
                || listed(&migration.loses_on_down, b_table, b_field);
            if lost {
                continue;
            }
            for (old, new) in before.iter().zip(now) {
                if old.get(&a_field) != new.get(&a_field) {
                    out.push(format!("{a_table}.{a_field} of {:?}: {:?} became {:?}", old["id"], old.get(&a_field), new.get(&a_field)));
                }
            }
        }
    }
    out
}

/// Down keeps each value of a field whose kind it does not change, unless it lists the field as lost.
fn kept_by_down(a: &Schema, b: &Schema, down: &Mapping, migration: &Migration, before: &Rows, after: &Rows) -> Vec<String> {
    let mut out = Vec::new();
    for (a_table, b_table) in &down.tables {
        let (old_rows, new_rows) = (&before[b_table], &after[a_table]);
        let a_fields = &collection_of(a, a_table).expect("a").fields;
        let b_fields = &collection_of(b, b_table).expect("b").fields;
        for (a_field, field) in a_fields {
            let Some((_, b_field)) = down.source_column(b, a_table, a_field) else { continue };
            if !Kind::of(field).same(&Kind::of(&b_fields[&b_field]))
                || listed(&migration.loses_on_down, a_table, a_field)
                || listed(&migration.loses_on_down, b_table, &b_field)
            {
                continue;
            }
            for (old, new) in old_rows.iter().zip(new_rows) {
                if old.get(&b_field) != new.get(a_field) {
                    out.push(format!("{a_table}.{a_field} of {:?}: {:?} became {:?}", old["id"], old.get(&b_field), new.get(a_field)));
                }
            }
        }
    }
    out
}
