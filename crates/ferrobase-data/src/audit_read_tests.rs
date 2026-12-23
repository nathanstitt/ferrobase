//! The query plan of each statement of the read API, on the table and the indexes of the core migration `0008_audit`.
use rusqlite::Connection;

/// The core migration of `audit`, as the server applies it.
const MIGRATION: &str = include_str!("../../ferrobase/core/migrations/0008_audit.sql");

fn audit_table() -> Connection {
    let conn = crate::connection::open_in_memory().unwrap();
    let up = MIGRATION.split("-- down").next().unwrap();
    conn.execute_batch(up).unwrap();
    conn
}

/// The detail of each step of the plan of `explain` (an `EXPLAIN QUERY PLAN` statement); its parameters stay unbound.
fn plan(conn: &Connection, explain: &str) -> Vec<String> {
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
        ("all", plan(&conn, concat!("EXPLAIN QUERY PLAN ", read_all!())), "ix_audit:at,_seq"),
        ("actor", plan(&conn, concat!("EXPLAIN QUERY PLAN ", read_actor!())), "ix_audit:actor,at,_seq"),
        ("collection", plan(&conn, concat!("EXPLAIN QUERY PLAN ", read_collection!())), "ix_audit:collection,at,_seq"),
        ("record", plan(&conn, concat!("EXPLAIN QUERY PLAN ", read_record!())), "ix_audit:collection,record,at"),
        ("kind", plan(&conn, concat!("EXPLAIN QUERY PLAN ", read_kind!())), "ix_audit:kind,at,_seq"),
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
