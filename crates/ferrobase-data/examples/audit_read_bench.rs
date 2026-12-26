//! The cost of a page of the read API of the audit log (`Database::audit_log`; design
//! `docs/specs/2026-12-22-audit-core-design.md`, section 12).
//!
//! The first database holds 1 000 000 rows of `audit`: 950 000 record rows over 20 collections (`bench/c00` to
//! `bench/c19`; `c15` to `c19` have the readers `managers`) and 50 000 events (half with no collection, half on a
//! collection), from 200 actors and the system. One actor (`hot`) and one record (`c00`/`hot`) have 6 000 rows each, so
//! a page 100 exists. One actor (`rare`) has about 100 rows. Four rows share each `at`, two share each `_seq`. The second
//! database has the same rows over 128 collections, of which `c64` to `c127` (64) have the readers `managers`: the
//! widest lists. The third to the fifth databases have the rows of the first over 20 collections of the readers `rule`,
//! and rare collections of the readers `managers` after them: 300 with few rows, then 64 a bit under and a bit over the
//! density at which a long list reads through the time (a page in the `WIDE_SCAN` newest rows of `audit_read`). The
//! rows go in through a plain connection with no authorizer, as the tests of the read API put them in.
//!
//! For each filter form it measures page 1 and page 100 (the page after 99 pages, through the cursor of each page), each
//! `RUNS` times after `WARM` reads. The target is a mean of at most 10 ms for each page.
//!
//! Run it in release mode: `cargo run --release -p ferrobase-data --example audit_read_bench`.
use std::time::{Duration, Instant};

use ferrobase_data::{
    AuditEntry, AuditOp, AuditQuery, AuditReader, AuditReaders, AuditSet, CollectionName, Database, Options, PackageName, Schema, new_ulid,
};

const CORE: &str = r#"{"formatVersion":7,"collections":{"audit":{"fields":{"at":{"type":"date","required":true},"op":{"type":"enum","values":["create","update","delete","event"],"required":true},"collection":{"type":"text","required":false},"record":{"type":"text","required":false},"parent":{"type":"text","required":false},"actor_kind":{"type":"enum","values":["user","system","cli","job"],"required":true},"actor":{"type":"text","required":false},"changes":{"type":"json","required":false},"kind":{"type":"text","required":false},"detail":{"type":"json","required":false},"package":{"type":"text","required":false}},"indexes":[{"fields":["collection","record","at"],"unique":false},{"fields":["collection","parent","at"],"unique":false},{"fields":["at","_seq","collection","op"],"unique":false},{"fields":["collection","at","_seq","id","op"],"unique":false},{"fields":["actor","at","_seq","collection"],"unique":false},{"fields":["kind","at","_seq"],"unique":false}],"rules":{"read":{"_or":[]},"create":null,"update":null,"delete":null}}}}"#;

const ROWS: usize = 1_000_000;

/// The collections of a database of the bench.
#[derive(Clone, Copy)]
struct Shape {
    collections: usize,
    /// The first collection of the readers `managers`; each one after it has them too.
    managed_from: usize,
    /// The count of rare collections after the others, each of the readers `managers`: one row in `rare_every` goes
    /// round them.
    rare: usize,
    rare_every: usize,
}

const NARROW: Shape = Shape { collections: 20, managed_from: 15, rare: 0, rare_every: 1 };
const WIDE: Shape = Shape { collections: 128, managed_from: 64, rare: 0, rare_every: 1 };
/// 20 collections of the readers `rule`, and 300 rare collections of the readers `managers`, with few rows in all (the
/// bench prints the count), so a long list of them reads all of them.
const MANY: Shape = Shape { collections: 20, managed_from: 20, rare: 300, rare_every: 503 };
/// 64 rare collections with one row in 90: a page of them is in the 5 000 newest rows (`WIDE_SCAN`), so a list of
/// the 64 reads through the time. 90 is a multiple of 10, so each rare row is a `create`: the form with the op
/// `delete` has no row in the rare collections, the worst case of a filter on a long list.
const MANY_ABOVE: Shape = Shape { collections: 20, managed_from: 20, rare: 64, rare_every: 90 };
/// As [`MANY_ABOVE`], with one row in 110: no page in the 5 000 newest rows, so a list of the 64 reads all of its rows
/// (about 9 000), the most of a list that reads them all at this count of rows.
const MANY_BELOW: Shape = Shape { collections: 20, managed_from: 20, rare: 64, rare_every: 110 };
const ACTORS: usize = 200;
/// One row in this many is of the actor `rare`.
const RARE_EVERY: usize = 9_973;
/// One row in this many is an event.
const EVENT_EVERY: usize = 20;
/// One row in this many is of the actor `hot`, and one in this many of the record `c00`/`hot`.
const HOT_EVERY: usize = 166;
const KINDS: [&str; 10] = ["sign.in", "sign.out", "export", "import", "share", "unshare", "invite", "remove", "rename", "move"];
const WARM: usize = 20;
const RUNS: usize = 200;
const TARGET_MS: f64 = 10.0;

type Failure = Box<dyn std::error::Error>;

fn address(n: usize) -> String {
    format!("bench/c{n:02}")
}

fn schema(shape: Shape) -> Result<Schema, Failure> {
    let collection =
        r#"{"fields":{"title":{"type":"text","required":false}},"indexes":[],"rules":{"read":{},"create":{},"update":{},"delete":{}}}"#;
    let all = shape.collections + shape.rare;
    let collections: Vec<String> = (0..all).map(|n| format!(r#""c{n:02}":{collection}"#)).collect();
    let bench = format!(r#"{{"formatVersion":7,"collections":{{{}}}}}"#, collections.join(","));
    let mut schema = Schema::from_compiled(&PackageName::builtin(), CORE)?;
    schema.merge(Schema::from_compiled(&PackageName::parse("bench")?, &bench)?)?;
    let mut entries = Vec::new();
    for n in 0..all {
        let readers = if n >= shape.managed_from { AuditReaders::Managers } else { AuditReaders::Rule };
        entries.push((
            CollectionName::parse(&address(n))?,
            AuditEntry { fields: vec!["title".into()], redact: Vec::new(), parent: None, readers },
        ));
    }
    schema.set_audit(AuditSet::new(entries).with_managers(vec!["admin".into()]));
    schema.validate()?;
    Ok(schema)
}

fn ddl(schema: &Schema) -> Result<String, Failure> {
    let mut all = Vec::new();
    for name in schema.collections.keys() {
        all.extend(ferrobase_migrate::create_statements(schema, &name.table())?);
    }
    Ok(all.join("\n"))
}

/// The id of row `n`: a ULID of its `at` with `n` in the random part.
fn id(n: usize, at: i64) -> String {
    let mut random = [0u8; 10];
    random[2..].copy_from_slice(&u64::try_from(n).unwrap_or(u64::MAX).to_be_bytes());
    new_ulid(u64::try_from(at).unwrap_or(0), random)
}

const START_AT: i64 = 1_700_000_000_000;

/// The `at` of row `n`: four rows share each ms.
fn at_of(n: usize) -> i64 {
    START_AT + i64::try_from(n / 4).unwrap_or(i64::MAX)
}

/// Fills the database; the count of the rows of the rare collections.
fn fill(dir: &std::path::Path, shape: Shape) -> Result<usize, Failure> {
    let collections = shape.collections;
    let mut rare_rows = 0;
    let conn = ferrobase_data::connection::open(ferrobase_data::database_file(dir))?;
    // The rows of the bench stand for the writes of the core writer, which holds the pass of the audit log.
    conn.authorizer(None::<fn(rusqlite::hooks::AuthContext<'_>) -> rusqlite::hooks::Authorization>);
    conn.execute_batch("BEGIN")?;
    {
        let mut insert = conn.prepare(
            "INSERT INTO audit (id, at, op, collection, record, parent, actor_kind, actor, changes, kind, detail, package, _seq, _version) \
             VALUES (?1, ?2, ?3, ?4, ?5, NULL, ?6, ?7, ?8, ?9, ?10, ?11, ?12, 1)",
        )?;
        for n in 0..ROWS {
            let at = at_of(n);
            let seq = i64::try_from(n / 2)?;
            let event = n % EVENT_EVERY == 7;
            // An event: one in two has no collection, the others go round the collections; the kind goes round apart.
            let nth = n / EVENT_EVERY;
            let collection = if !event {
                Some(address(n % collections))
            } else if (nth / KINDS.len()).is_multiple_of(2) {
                None
            } else {
                Some(address((nth / KINDS.len() / 2) % collections))
            };
            let hot_record = !event && n.is_multiple_of(HOT_EVERY);
            let collection = if hot_record { Some(address(0)) } else { collection };
            let rare_row = shape.rare > 0 && !event && !hot_record && n % shape.rare_every == 11;
            rare_rows += usize::from(rare_row);
            let collection = if rare_row { Some(address(collections + (n / shape.rare_every) % shape.rare)) } else { collection };
            let record = if event {
                None
            } else if hot_record {
                Some("hot".to_string())
            } else {
                Some(format!("r{}", (n / collections) % 2_500))
            };
            let actor = match n % HOT_EVERY {
                _ if n % RARE_EVERY == 5 => Some("rare".to_string()),
                1 => Some("hot".to_string()),
                _ if n % 50 == 3 => None,
                _ => Some(format!("u{:03}", n % ACTORS)),
            };
            let actor_kind = if actor.is_some() { "user" } else { "system" };
            let op = if event {
                "event"
            } else {
                match n % 10 {
                    0 => "delete",
                    1..=3 => "create",
                    _ => "update",
                }
            };
            let changes = (!event).then_some(r#"{"title":["a","b"]}"#);
            // One event in 997 has a rare kind: about 50 rows in all.
            let kind = event.then(|| if nth.is_multiple_of(997) { "rare" } else { KINDS[nth % KINDS.len()] });
            let detail = event.then_some(r#"{"n":1}"#);
            let package = event.then_some("bench");
            insert.execute(rusqlite::params![
                id(n, at),
                at,
                op,
                collection,
                record,
                actor_kind,
                actor,
                changes,
                kind,
                detail,
                package,
                seq
            ])?;
        }
    }
    conn.execute_batch("COMMIT; ANALYZE")?;
    Ok(rare_rows)
}

struct Stats {
    mean: Duration,
    p99: Duration,
    max: Duration,
}

fn stats(mut times: Vec<Duration>) -> Stats {
    times.sort();
    let total: Duration = times.iter().sum();
    let count = u32::try_from(times.len()).unwrap_or(u32::MAX).max(1);
    let p99 = times.get((times.len() * 99 / 100).min(times.len().saturating_sub(1))).copied().unwrap_or_default();
    Stats { mean: total / count, p99, max: times.last().copied().unwrap_or_default() }
}

fn ms(duration: Duration) -> f64 {
    duration.as_secs_f64() * 1e3
}

/// The query of page `page` (from 1): the cursor after `page - 1` pages, or `None` when the form has fewer pages.
fn at_page(db: &Database, reader: AuditReader, query: &AuditQuery, page: usize) -> Result<Option<AuditQuery>, Failure> {
    let mut query = query.clone();
    for _ in 1..page {
        match db.audit_log(reader, &query)?.next {
            Some(next) => query.before = Some(next),
            None => return Ok(None),
        }
    }
    Ok(Some(query))
}

/// The times of `RUNS` reads of `query`, after `WARM` reads; each read must give a full page, but the last page (which
/// can be empty: a sparse form can have no row at all, and that read costs the most).
fn time(db: &Database, reader: AuditReader, query: &AuditQuery) -> Result<Stats, Failure> {
    let limit = usize::try_from(query.limit)?;
    for _ in 0..WARM {
        db.audit_log(reader, query)?;
    }
    let mut times = Vec::with_capacity(RUNS);
    for _ in 0..RUNS {
        let start = Instant::now();
        let page = db.audit_log(reader, query)?;
        times.push(start.elapsed());
        if page.rows.len() != limit && page.next.is_some() {
            return Err(format!("a page of {} rows, not {limit}", page.rows.len()).into());
        }
    }
    Ok(stats(times))
}

fn collection(n: usize) -> Result<CollectionName, Failure> {
    Ok(CollectionName::parse(&address(n))?)
}

fn collections(range: std::ops::Range<usize>) -> Result<Vec<CollectionName>, Failure> {
    range.map(collection).collect()
}

type Form = (&'static str, AuditReader, AuditQuery);

/// The forms of the database of 128 collections: the widest merges.
fn wide_forms() -> Result<Vec<Form>, Failure> {
    let base = AuditQuery::default();
    let all = AuditReader::All;
    let managers = AuditReader::Managers;
    Ok(vec![
        ("64 collections", all, AuditQuery { collections: collections(0..64)?, ..base.clone() }),
        ("64 collections + rare actor", all, AuditQuery { collections: collections(0..64)?, actor: Some("rare".into()), ..base.clone() }),
        ("64 collections + kinds", all, AuditQuery { collections: collections(0..64)?, kinds: vec!["export".into()], ..base.clone() }),
        ("managers (64)", managers, base.clone()),
        ("managers (64) + rare actor", managers, AuditQuery { actor: Some("rare".into()), ..base.clone() }),
        ("managers (64) + actor", managers, AuditQuery { actor: Some("u010".into()), ..base.clone() }),
        ("managers (64) + ops", managers, AuditQuery { ops: vec![AuditOp::Delete], ..base.clone() }),
    ])
}

/// The forms of the databases of rare collections: the sparse lists.
fn many_forms() -> Result<Vec<Form>, Failure> {
    let base = AuditQuery::default();
    let all = AuditReader::All;
    let managers = AuditReader::Managers;
    let rare = MANY.collections;
    Ok(vec![
        ("2 rare collections", all, AuditQuery { collections: collections(rare..rare + 2)?, ..base.clone() }),
        ("3 rare collections", all, AuditQuery { collections: collections(rare..rare + 3)?, ..base.clone() }),
        ("16 rare collections", all, AuditQuery { collections: collections(rare..rare + 16)?, ..base.clone() }),
        ("64 rare collections", all, AuditQuery { collections: collections(rare..rare + 64)?, ..base.clone() }),
        (
            "64 rare coll. + actor",
            all,
            AuditQuery { collections: collections(rare..rare + 64)?, actor: Some("u010".into()), ..base.clone() },
        ),
        ("managers (rare)", managers, base.clone()),
        ("managers (rare) + actor", managers, AuditQuery { actor: Some("u010".into()), ..base.clone() }),
        ("managers (rare) + ops", managers, AuditQuery { ops: vec![AuditOp::Delete], ..base.clone() }),
        ("64 rare coll. + ops", all, AuditQuery { collections: collections(rare..rare + 64)?, ops: vec![AuditOp::Delete], ..base.clone() }),
    ])
}

/// The forms of the database of 20 collections.
fn forms() -> Result<Vec<Form>, Failure> {
    let base = AuditQuery::default();
    let all = AuditReader::All;
    let middle = at_of(ROWS / 2);
    Ok(vec![
        ("no filter", all, base.clone()),
        ("actor", all, AuditQuery { actor: Some("hot".into()), ..base.clone() }),
        ("rare actor", all, AuditQuery { actor: Some("rare".into()), ..base.clone() }),
        ("1 collection", all, AuditQuery { collections: vec![collection(3)?], ..base.clone() }),
        ("3 collections", all, AuditQuery { collections: collections(1..4)?, ..base.clone() }),
        ("2 collections", all, AuditQuery { collections: collections(1..3)?, ..base.clone() }),
        ("8 collections", all, AuditQuery { collections: collections(0..8)?, ..base.clone() }),
        ("16 collections", all, AuditQuery { collections: collections(0..16)?, ..base.clone() }),
        ("20 collections", all, AuditQuery { collections: collections(0..NARROW.collections)?, ..base.clone() }),
        ("rare actor + 3 collections", all, AuditQuery { actor: Some("rare".into()), collections: collections(1..4)?, ..base.clone() }),
        // `hot` (6 000 rows, the densest actor) writes only in the odd collections: the worst case of the actor index,
        // which reads each row of the actor to find that none is in `c00`.
        ("dense actor + other coll.", all, AuditQuery { actor: Some("hot".into()), collections: vec![collection(0)?], ..base.clone() }),
        // `u004` writes only in `c04`: this pair has no row, and the read finds that out.
        ("actor + other collection", all, AuditQuery { actor: Some("u004".into()), collections: vec![collection(5)?], ..base.clone() }),
        ("record", all, AuditQuery { collections: vec![collection(0)?], record: Some("hot".into()), ..base.clone() }),
        ("actor + collection", all, AuditQuery { actor: Some("u004".into()), collections: vec![collection(4)?], ..base.clone() }),
        ("ops delete", all, AuditQuery { ops: vec![AuditOp::Delete], ..base.clone() }),
        ("kinds (2)", all, AuditQuery { kinds: vec!["export".into(), "share".into()], ..base.clone() }),
        ("kind (rare)", all, AuditQuery { kinds: vec!["rare".into()], ..base.clone() }),
        ("actor + kind", all, AuditQuery { actor: Some("u007".into()), kinds: vec!["sign.in".into()], ..base.clone() }),
        ("from/to", all, AuditQuery { from: Some(middle - 100_000), to: Some(middle), ..base.clone() }),
        ("managers", AuditReader::Managers, base.clone()),
        ("managers + kinds", AuditReader::Managers, AuditQuery { kinds: vec!["export".into()], ..base.clone() }),
        ("managers + 1 collection", AuditReader::Managers, AuditQuery { collections: vec![collection(16)?], ..base.clone() }),
        ("managers + rare actor", AuditReader::Managers, AuditQuery { actor: Some("rare".into()), ..base.clone() }),
        ("managers + actor", AuditReader::Managers, AuditQuery { actor: Some("u010".into()), ..base.clone() }),
    ])
}

/// Measures each of `forms` on a new database of `shape`; the labels of the forms that miss the target go to `missed`.
fn measure(shape: Shape, forms: Vec<Form>, missed: &mut Vec<String>) -> Result<(), Failure> {
    let tmp = ferrobase_testlog::private_tempdir();
    let dir = tmp.path().join("data");
    let schema = schema(shape)?;
    let ddl = ddl(&schema)?;
    let db = Database::open(&dir, schema, Options::default())?;
    db.with_writer(move |conn| conn.execute_batch(&ddl))??;
    let start = Instant::now();
    let rare_rows = fill(&dir, shape)?;
    println!(
        "rows: {ROWS} ({} collections, {} managed; {} rare and managed collections with {rare_rows} rows; {ACTORS} actors, \
         1 in {EVENT_EVERY} an event) in {:.1} s",
        shape.collections,
        shape.collections - shape.managed_from,
        shape.rare,
        start.elapsed().as_secs_f64()
    );
    println!("page size 50; {RUNS} reads of each page after {WARM}; target: mean <= {TARGET_MS} ms");
    println!("{:<28} {:>6} {:>9} {:>9} {:>9} {:>5}", "form", "page", "mean ms", "p99 ms", "max ms", "rows");
    for (label, reader, query) in forms {
        for page in [1, 100] {
            let Some(query) = at_page(&db, reader, &query, page)? else {
                println!("{label:<28} {page:>6}   (fewer than {page} pages)");
                continue;
            };
            let stats = time(&db, reader, &query)?;
            let rows = db.audit_log(reader, &query)?.rows.len();
            println!("{label:<28} {page:>6} {:>9.3} {:>9.3} {:>9.3} {rows:>5}", ms(stats.mean), ms(stats.p99), ms(stats.max));
            if ms(stats.mean) > TARGET_MS {
                missed.push(format!("{label} page {page}"));
            }
        }
    }
    Ok(())
}

fn main() -> Result<(), Failure> {
    let mut missed = Vec::new();
    measure(NARROW, forms()?, &mut missed)?;
    measure(WIDE, wide_forms()?, &mut missed)?;
    measure(MANY, many_forms()?, &mut missed)?;
    measure(MANY_BELOW, many_forms()?, &mut missed)?;
    measure(MANY_ABOVE, many_forms()?, &mut missed)?;
    if missed.is_empty() {
        println!("each form meets the target");
    } else {
        println!("missed the target: {}", missed.join(", "));
    }
    Ok(())
}
