//! The cost of a page of the read API of the audit log (`Database::audit_log`; design
//! `docs/specs/2026-12-22-audit-core-design.md`, section 12).
//!
//! The database holds 1 000 000 rows of `audit`: 950 000 record rows over 20 collections (`bench/c00` to `bench/c19`;
//! `c15` to `c19` have the readers `managers`) and 50 000 events (half with no collection, half on a collection), from
//! 200 actors and the system. One actor (`hot`) and one record (`c00`/`hot`) have 6 000 rows each, so a page 100 exists.
//! Four rows share each `at`, two share each `_seq`. The rows go in through a plain connection with no authorizer, as
//! the tests of the read API put them in.
//!
//! For each filter form it measures page 1 and page 100 (the page after 99 pages, through the cursor of each page), each
//! `RUNS` times after `WARM` reads. The target is a mean of at most 10 ms for each page.
//!
//! Run it in release mode: `cargo run --release -p ferrobase-data --example audit_read_bench`.
use std::time::{Duration, Instant};

use ferrobase_data::{
    AuditEntry, AuditOp, AuditQuery, AuditReader, AuditReaders, AuditSet, CollectionName, Database, Options, PackageName, Schema, new_ulid,
};

const CORE: &str = r#"{"formatVersion":6,"collections":{"audit":{"fields":{"at":{"type":"date","required":true},"op":{"type":"enum","values":["create","update","delete","event"],"required":true},"collection":{"type":"text","required":false},"record":{"type":"text","required":false},"parent":{"type":"text","required":false},"actor_kind":{"type":"enum","values":["user","system","cli","job"],"required":true},"actor":{"type":"text","required":false},"changes":{"type":"json","required":false},"kind":{"type":"text","required":false},"detail":{"type":"json","required":false},"package":{"type":"text","required":false}},"indexes":[{"fields":["collection","record","at"],"unique":false},{"fields":["collection","parent","at"],"unique":false},{"fields":["at","_seq"],"unique":false},{"fields":["collection","at","_seq"],"unique":false},{"fields":["actor","at","_seq"],"unique":false},{"fields":["kind","at","_seq"],"unique":false}],"rules":{"read":{"_or":[]},"create":null,"update":null,"delete":null}}}}"#;

const ROWS: usize = 1_000_000;
const COLLECTIONS: usize = 20;
/// The first collection of the readers `managers`.
const MANAGED_FROM: usize = 15;
const ACTORS: usize = 200;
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

fn schema() -> Result<Schema, Failure> {
    let collection =
        r#"{"fields":{"title":{"type":"text","required":false}},"indexes":[],"rules":{"read":{},"create":{},"update":{},"delete":{}}}"#;
    let collections: Vec<String> = (0..COLLECTIONS).map(|n| format!(r#""c{n:02}":{collection}"#)).collect();
    let bench = format!(r#"{{"formatVersion":6,"collections":{{{}}}}}"#, collections.join(","));
    let mut schema = Schema::from_compiled(&PackageName::builtin(), CORE)?;
    schema.merge(Schema::from_compiled(&PackageName::parse("bench")?, &bench)?)?;
    let mut entries = Vec::new();
    for n in 0..COLLECTIONS {
        let readers = if n >= MANAGED_FROM { AuditReaders::Managers } else { AuditReaders::Rule };
        entries.push((CollectionName::parse(&address(n))?, AuditEntry { fields: vec!["title".into()], parent: None, readers }));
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

fn fill(dir: &std::path::Path) -> Result<(), Failure> {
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
                Some(address(n % COLLECTIONS))
            } else if (nth / KINDS.len()).is_multiple_of(2) {
                None
            } else {
                Some(address((nth / KINDS.len() / 2) % COLLECTIONS))
            };
            let hot_record = !event && n.is_multiple_of(HOT_EVERY);
            let collection = if hot_record { Some(address(0)) } else { collection };
            let record = if event {
                None
            } else if hot_record {
                Some("hot".to_string())
            } else {
                Some(format!("r{}", (n / COLLECTIONS) % 2_500))
            };
            let actor = match n % HOT_EVERY {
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
    Ok(())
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

/// The times of `RUNS` reads of `query`, after `WARM` reads; each read must give a full page, but the last page.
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
        if page.rows.is_empty() || (page.rows.len() != limit && page.next.is_some()) {
            return Err(format!("a page of {} rows, not {limit}", page.rows.len()).into());
        }
    }
    Ok(stats(times))
}

fn collection(n: usize) -> Result<CollectionName, Failure> {
    Ok(CollectionName::parse(&address(n))?)
}

fn forms() -> Result<Vec<(&'static str, AuditReader, AuditQuery)>, Failure> {
    let base = AuditQuery::default();
    let all = AuditReader::All;
    let middle = at_of(ROWS / 2);
    Ok(vec![
        ("no filter", all, base.clone()),
        ("actor", all, AuditQuery { actor: Some("hot".into()), ..base.clone() }),
        ("1 collection", all, AuditQuery { collections: vec![collection(3)?], ..base.clone() }),
        ("3 collections", all, AuditQuery { collections: vec![collection(1)?, collection(2)?, collection(3)?], ..base.clone() }),
        ("20 collections", all, AuditQuery { collections: (0..COLLECTIONS).map(collection).collect::<Result<_, _>>()?, ..base.clone() }),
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
    ])
}

fn main() -> Result<(), Failure> {
    let tmp = ferrobase_testlog::private_tempdir();
    let dir = tmp.path().join("data");
    let schema = schema()?;
    let ddl = ddl(&schema)?;
    let db = Database::open(&dir, schema, Options::default())?;
    db.with_writer(move |conn| conn.execute_batch(&ddl))??;
    let start = Instant::now();
    fill(&dir)?;
    println!(
        "rows: {ROWS} ({COLLECTIONS} collections, {ACTORS} actors, 1 in {EVENT_EVERY} an event) in {:.1} s",
        start.elapsed().as_secs_f64()
    );
    println!("page size 50; {RUNS} reads of each page after {WARM}; target: mean <= {TARGET_MS} ms");
    println!("{:<24} {:>6} {:>9} {:>9} {:>9}", "form", "page", "mean ms", "p99 ms", "max ms");
    let mut missed = Vec::new();
    for (label, reader, query) in forms()? {
        for page in [1, 100] {
            let Some(query) = at_page(&db, reader, &query, page)? else {
                println!("{label:<24} {page:>6}   (fewer than {page} pages)");
                continue;
            };
            let stats = time(&db, reader, &query)?;
            println!("{label:<24} {page:>6} {:>9.3} {:>9.3} {:>9.3}", ms(stats.mean), ms(stats.p99), ms(stats.max));
            if ms(stats.mean) > TARGET_MS {
                missed.push(format!("{label} page {page}"));
            }
        }
    }
    if missed.is_empty() {
        println!("each form meets the target");
    } else {
        println!("missed the target: {}", missed.join(", "));
    }
    Ok(())
}
