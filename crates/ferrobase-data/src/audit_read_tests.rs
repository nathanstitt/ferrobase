//! The query plan of each statement of the read API, on the table and the indexes of the core migration `0008_audit`.
use rusqlite::Connection;

use super::{AuditOp, AuditQuery, AuditReader, MERGE_MAX, Plan, page_capped, plan};
use crate::audit::{AuditEntry, AuditReaders, AuditSet};
use crate::names::{CollectionName, PackageName};
use crate::schema::Schema;

/// The core migration of `audit`, as the server applies it.
const MIGRATION: &str = include_str!("../../ferrobase/core/migrations/0008_audit.sql");

fn audit_table() -> Connection {
    let conn = crate::connection::open_in_memory().unwrap();
    let up = MIGRATION.split("-- down").next().unwrap();
    conn.execute_batch(up).unwrap();
    conn
}

/// The detail of each step of the plan of `explain` (an `EXPLAIN QUERY PLAN` statement); its parameters stay unbound.
fn steps_of(conn: &Connection, explain: &str) -> Vec<String> {
    let mut statement = conn.prepare(explain).unwrap();
    let mut rows = statement.raw_query();
    let mut steps = Vec::new();
    while let Some(row) = rows.next().unwrap() {
        steps.push(row.get::<_, String>(3).unwrap());
    }
    steps
}

/// Each form reads `audit` through its index (no plain `SCAN audit`), and sorts at most the rows of one place of its index
/// (`RIGHT PART` or `LAST TERM` of the order), never the whole result.
#[test]
fn each_form_reads_audit_through_its_index() {
    let conn = audit_table();
    let forms = [
        ("all", steps_of(&conn, concat!("EXPLAIN QUERY PLAN ", read_all!())), "ix_audit:at,_seq,collection,op"),
        ("actor", steps_of(&conn, concat!("EXPLAIN QUERY PLAN ", read_actor!())), "ix_audit:actor,at,_seq,collection"),
        ("collection", steps_of(&conn, concat!("EXPLAIN QUERY PLAN ", read_collection!())), "ix_audit:collection,at,_seq,id,op"),
        ("record", steps_of(&conn, concat!("EXPLAIN QUERY PLAN ", read_record!())), "ix_audit:collection,record,at"),
        ("kind", steps_of(&conn, concat!("EXPLAIN QUERY PLAN ", read_kind!())), "ix_audit:kind,at,_seq"),
    ];
    for (form, steps, index) in forms {
        let reads: Vec<&String> = steps.iter().filter(|step| step.contains(" audit")).collect();
        assert!(!reads.is_empty(), "{form}: {steps:?}");
        for step in &reads {
            assert!(step.contains(&format!("USING INDEX {index}")), "{form}: {step} (plan {steps:?})");
        }
        assert!(!steps.iter().any(|step| step == "USE TEMP B-TREE FOR ORDER BY"), "{form}: a full sort: {steps:?}");
        assert!(
            steps.iter().any(|step| step.starts_with("SEARCH audit")),
            "{form}: the index term bounds the read (SEARCH, not SCAN): {steps:?}"
        );
    }
}

/// The count of a long list reads only the index of the time, in its order (no sort). The read of all the rows of the
/// list seeks each collection of the list in `(collection, at, _seq, id, op)`.
#[test]
fn the_statements_of_a_long_list_read_only_their_index() {
    let conn = audit_table();
    let count = steps_of(&conn, &format!("EXPLAIN QUERY PLAN {}", super::COUNT_TOP));
    assert!(count.iter().any(|step| step.contains("USING COVERING INDEX ix_audit:at,_seq,collection,op (at>? AND at<?)")), "{count:?}");
    assert!(!count.iter().any(|step| step.contains("TEMP B-TREE")), "{count:?}");
    let index = "ix_audit:collection,at,_seq,id,op (collection=?";
    let read = steps_of(&conn, concat!("EXPLAIN QUERY PLAN ", read_in!()));
    assert!(read.iter().any(|step| step.contains(&format!("SEARCH audit USING INDEX {index}"))), "{read:?}");
    assert!(!read.iter().any(|step| step.starts_with("SCAN audit")), "{read:?}");
}

/// 600 rows over the collections `demo/c0` to `demo/c11` and the events with no collection, of 7 actors, with a few
/// `at` and `_seq` that repeat. The rows go in with no authorizer, as the writer of the audit log puts them in.
fn seeded() -> Connection {
    let conn = audit_table();
    conn.authorizer(None::<fn(rusqlite::hooks::AuthContext<'_>) -> rusqlite::hooks::Authorization>);
    let mut insert = conn
        .prepare(
            "INSERT INTO audit (id, at, op, collection, record, actor_kind, actor, kind, _seq, _version) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 1)",
        )
        .unwrap();
    for n in 0..600_i64 {
        let collection = (n % 13 != 0).then(|| format!("demo/c{}", n % 12));
        let event = collection.is_none() || n % 5 == 0;
        let op = if event { "event" } else { ["create", "update", "delete"][usize::try_from(n % 3).unwrap()] };
        let record = (!event).then(|| format!("r{}", n % 9));
        let actor = (n % 11 != 0).then(|| format!("u{}", n % 7));
        let kind = event.then(|| ["sign.in", "export"][usize::try_from(n % 2).unwrap()]);
        let actor_kind = if actor.is_some() { "user" } else { "system" };
        let id = format!("01J{n:023}");
        insert.execute(rusqlite::params![id, 1_000 + n / 3, op, collection, record, actor_kind, actor, kind, n / 2]).unwrap();
    }
    drop(insert);
    conn
}

/// Each page of `plan` for `query`, through the cursor of each page.
fn pages(conn: &Connection, plan: &Plan, query: &AuditQuery) -> Vec<Vec<String>> {
    capped_pages(conn, plan, query, super::WIDE_SCAN)
}

/// [`pages`], with `scan` for [`Plan::Wide`].
fn capped_pages(conn: &Connection, plan: &Plan, query: &AuditQuery, scan: i64) -> Vec<Vec<String>> {
    let mut query = query.clone();
    let mut all = Vec::new();
    loop {
        let page = page_capped(conn, plan, &query, scan).unwrap();
        all.push(page.rows.iter().map(|row| row.id.clone()).collect());
        match page.next {
            Some(next) => query.before = Some(next),
            None => return all,
        }
    }
}

/// The forms that let a list of collections pass give the same pages: one statement for each collection
/// ([`Plan::Collections`]), a long list ([`Plan::Wide`]) with each of its two statements (a scan of 1 row finds no
/// page and reads all the rows of the list, a scan of each row reads through the time when a page passes), and, for an
/// actor, one statement through the actor ([`Plan::Actor`]). This holds for lists with and with no events of no
/// collection, for an empty list, with the other filters, and across pages that end inside a run of equal `at` and
/// `_seq`.
#[test]
fn the_forms_of_a_list_of_collections_give_the_same_pages() {
    let conn = seeded();
    let named = |range: std::ops::Range<usize>| -> Vec<Option<String>> { range.map(|n| Some(format!("demo/c{n}"))).collect() };
    let mut with_null = named(0..12);
    with_null.push(None);
    let lists = [named(0..1), named(2..5), named(0..12), with_null, vec![None], vec![Some("demo/c3".into()), None], Vec::new()];
    let queries = [
        AuditQuery { limit: 7, ..AuditQuery::default() },
        AuditQuery { limit: 3, ops: vec![AuditOp::Delete, AuditOp::Event], ..AuditQuery::default() },
        AuditQuery { limit: 5, from: Some(1_020), to: Some(1_150), ..AuditQuery::default() },
        AuditQuery { limit: 4, actor: Some("u3".into()), ..AuditQuery::default() },
    ];
    for list in &lists {
        for query in &queries {
            let merged = pages(&conn, &Plan::Collections(list.clone()), query);
            let rows: usize = merged.iter().map(Vec::len).sum();
            assert!(list.is_empty() || rows > 0, "{list:?} {query:?}: the case has rows");
            if query.actor.is_some() {
                assert_eq!(pages(&conn, &Plan::Actor(Some(list.clone())), query), merged, "actor: {list:?} {query:?}");
                continue;
            }
            let wide = Plan::Wide { collections: list.iter().flatten().cloned().collect(), nulls: list.contains(&None) };
            for scan in [1, i64::MAX] {
                assert_eq!(capped_pages(&conn, &wide, query, scan), merged, "wide, scan {scan}: {list:?} {query:?}");
            }
        }
    }
}

/// The plan of a query: an actor goes through the index of the actor, with the collections as a term, also for a
/// manager; more than [`MERGE_MAX`] collections are a long list ([`Plan::Wide`]); fewer go in one statement each.
#[test]
fn an_actor_and_a_long_list_of_collections_have_one_statement() {
    let names: Vec<String> = (0..=MERGE_MAX).map(|n| format!("c{n}")).collect();
    let fields =
        r#"{"fields":{"title":{"type":"text","required":false}},"indexes":[],"rules":{"read":{},"create":{},"update":{},"delete":{}}}"#;
    let collections: Vec<String> = names.iter().map(|name| format!(r#""{name}":{fields}"#)).collect();
    let demo = format!(r#"{{"formatVersion":7,"collections":{{{}}}}}"#, collections.join(","));
    let mut schema = Schema::from_compiled(&PackageName::parse("demo").unwrap(), &demo).unwrap();
    let entries = names.iter().enumerate().map(|(n, name)| {
        let readers = if n == 0 { AuditReaders::Rule } else { AuditReaders::Managers };
        (
            CollectionName::parse(&format!("demo/{name}")).unwrap(),
            AuditEntry { fields: vec!["title".into()], redact: Vec::new(), parent: None, readers },
        )
    });
    schema.set_audit(AuditSet::new(entries.collect::<Vec<_>>()).with_managers(vec!["admin".into()]));
    let address = |n: usize| CollectionName::parse(&format!("demo/c{n}")).unwrap();
    // A list goes in the order of the names, as text.
    let sorted = |range: std::ops::RangeInclusive<usize>| {
        let mut names: Vec<String> = range.map(|n| format!("demo/c{n}")).collect();
        names.sort();
        names.into_iter().map(Some).collect::<Vec<_>>()
    };
    let managed: Vec<Option<String>> = sorted(1..=MERGE_MAX).into_iter().chain([None]).collect();
    let actor = AuditQuery { actor: Some("u1".into()), ..AuditQuery::default() };
    let all = AuditReader::All;
    let managers = AuditReader::Managers;
    assert_eq!(plan(&schema, managers, &actor).unwrap(), Plan::Actor(Some(managed.clone())));
    assert_eq!(plan(&schema, all, &actor).unwrap(), Plan::Actor(None));
    let two = AuditQuery { collections: vec![address(0), address(1)], ..actor.clone() };
    assert_eq!(plan(&schema, all, &two).unwrap(), Plan::Actor(Some(vec![Some("demo/c0".into()), Some("demo/c1".into())])));
    let names = |list: Vec<Option<String>>| list.into_iter().flatten().collect::<Vec<_>>();
    assert_eq!(plan(&schema, managers, &AuditQuery::default()).unwrap(), Plan::Wide { collections: names(managed), nulls: true });
    let wide = AuditQuery { collections: (0..=MERGE_MAX).map(address).collect(), ..AuditQuery::default() };
    assert_eq!(plan(&schema, all, &wide).unwrap(), Plan::Wide { collections: names(sorted(0..=MERGE_MAX)), nulls: false });
    let narrow = AuditQuery { collections: (0..MERGE_MAX).map(address).collect(), ..AuditQuery::default() };
    assert!(matches!(plan(&schema, all, &narrow).unwrap(), Plan::Collections(list) if list.len() == MERGE_MAX));
    assert_eq!(plan(&schema, all, &AuditQuery::default()).unwrap(), Plan::All);
}
