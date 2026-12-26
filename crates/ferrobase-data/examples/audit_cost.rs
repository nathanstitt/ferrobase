//! The cost of the record audit log (design `docs/specs/2026-12-22-audit-core-design.md`, section 8).
//!
//! It measures 10 000 updates of one bool field of a 12-field collection (`bench/items`) through
//! [`Database::system_write`], in three modes: with no audit registration; with a registration of 7 fields of
//! `bench/items` (the bool field is one of them, so each update writes an audit row); and with the same registration on
//! `bench/peers`, a second collection of the same 12 fields, so the updated collection has no registration in a
//! database where another collection has one. Each mode has its own file database in a temp dir, with the WAL and
//! `synchronous = NORMAL`, as the server. Warm-up updates run first. Then it measures one step of the retention trim
//! (`audit::trim_step` with the age cut, 1000 deletes) through the same `system_write` as the trim timer of the server.
//!
//! Run it in release mode: `cargo run --release -p ferrobase-data --example audit_cost`.
use std::time::{Duration, Instant};

use ferrobase_data::{
    AuditEntry, AuditSet, CollectionName, Database, Op, Options, PackageName, Row, RowId, Schema, Value,
    audit::{TrimCut, trim_step},
    new_ulid,
};

const CORE: &str = r#"{"formatVersion":7,"collections":{"audit":{"fields":{"at":{"type":"date","required":true},"op":{"type":"enum","values":["create","update","delete","event"],"required":true},"collection":{"type":"text","required":false},"record":{"type":"text","required":false},"parent":{"type":"text","required":false},"actor_kind":{"type":"enum","values":["user","system","cli","job"],"required":true},"actor":{"type":"text","required":false},"changes":{"type":"json","required":false},"kind":{"type":"text","required":false},"detail":{"type":"json","required":false},"package":{"type":"text","required":false}},"indexes":[{"fields":["collection","record","at"],"unique":false},{"fields":["collection","parent","at"],"unique":false},{"fields":["at","_seq","collection","op"],"unique":false},{"fields":["collection","at","_seq","id","op"],"unique":false},{"fields":["actor","at","_seq","collection"],"unique":false},{"fields":["kind","at","_seq"],"unique":false}],"rules":{"read":{"_or":[]},"create":null,"update":null,"delete":null}}}}"#;

/// The 12 fields of `bench/items` and of `bench/peers`.
const FIELDS: &str = r#"{
    "seen":{"type":"bool","required":true,"default":false},
    "flagged":{"type":"bool","required":true,"default":false},
    "answered":{"type":"bool","required":true,"default":false},
    "deleted":{"type":"bool","required":true,"default":false},
    "draft":{"type":"bool","required":true,"default":false},
    "keywords":{"type":"text","required":false},
    "folder":{"type":"text","required":false},
    "subject":{"type":"text","required":false},
    "sender":{"type":"text","required":false},
    "size":{"type":"int","required":false},
    "received":{"type":"date","required":false},
    "note":{"type":"text","required":false}
}"#;

/// The compiled schema of the package `bench`: `items` and `peers`, each with [`FIELDS`].
fn bench() -> String {
    let collection = format!(r#"{{"fields":{FIELDS},"indexes":[],"rules":{{"read":{{}},"create":{{}},"update":{{}},"delete":{{}}}}}}"#);
    format!(r#"{{"formatVersion":7,"collections":{{"items":{collection},"peers":{collection}}}}}"#)
}

/// What the audit log records in a run.
#[derive(Clone, Copy)]
enum Mode {
    /// No registration.
    Off,
    /// A registration on `bench/items`, the collection that the run updates.
    Updated,
    /// A registration on `bench/peers` only: the run updates a collection with no registration.
    Other,
}

const RECORDS: usize = 1000;
const WARM: usize = 2000;
const UPDATES: usize = 10_000;
const TRIM_ROWS: u32 = 1000;

type Failure = Box<dyn std::error::Error>;

fn items() -> Result<CollectionName, Failure> {
    Ok(CollectionName::parse("bench/items")?)
}

fn schema(mode: Mode) -> Result<Schema, Failure> {
    let mut schema = Schema::from_compiled(&PackageName::builtin(), CORE)?;
    schema.merge(Schema::from_compiled(&PackageName::parse("bench")?, &bench())?)?;
    let registered = match mode {
        Mode::Off => None,
        Mode::Updated => Some(items()?),
        Mode::Other => Some(CollectionName::parse("bench/peers")?),
    };
    if let Some(registered) = registered {
        let fields = ["seen", "flagged", "answered", "deleted", "draft", "keywords", "folder"];
        let entry = AuditEntry {
            fields: fields.iter().map(|field| (*field).to_string()).collect(),
            redact: Vec::new(),
            parent: None,
            readers: ferrobase_data::AuditReaders::Rule,
        };
        schema.set_audit(AuditSet::new([(registered, entry)]));
    }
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

fn id(n: usize) -> String {
    let mut random = [0u8; 10];
    random[2..].copy_from_slice(&u64::try_from(n).unwrap_or(u64::MAX).to_be_bytes());
    new_ulid(1_700_000_000_000, random)
}

fn open(dir: &std::path::Path, mode: Mode) -> Result<Database, Failure> {
    let schema = schema(mode)?;
    let ddl = ddl(&schema)?;
    let db = Database::open(&dir.join("data"), schema, Options::default())?;
    db.with_writer(move |conn| conn.execute_batch(&ddl))??;
    let collection = items()?;
    let rows: Vec<Op> = (0..RECORDS)
        .map(|n| {
            let row: Row = [
                ("id".to_string(), Value::Text(id(n))),
                ("subject".to_string(), Value::Text(format!("message {n}"))),
                ("sender".to_string(), Value::Text("someone@example.com".into())),
                ("folder".to_string(), Value::Text("inbox".into())),
            ]
            .into();
            Op::Insert { collection: collection.clone(), row }
        })
        .collect();
    db.system_write(rows, |_| Ok(()))?;
    Ok(db)
}

/// One update: record `n % RECORDS` gets `seen` = the parity of `n / RECORDS`, so each update changes the value.
fn update(db: &Database, collection: &CollectionName, n: usize) -> Result<Duration, Failure> {
    let set: Row = [("seen".to_string(), Value::Bool((n / RECORDS).is_multiple_of(2)))].into();
    let op = Op::Update { collection: collection.clone(), id: RowId::from(id(n % RECORDS)), set };
    let start = Instant::now();
    db.system_write(vec![op], |_| Ok(()))?;
    Ok(start.elapsed())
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

fn audit_rows(db: &Database) -> Result<i64, Failure> {
    Ok(db.with_writer(|conn| conn.query_row("SELECT count(*) FROM audit", [], |r| r.get(0)))??)
}

fn run(mode: Mode) -> Result<(Stats, Database, tempfile::TempDir), Failure> {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path(), mode)?;
    let collection = items()?;
    for n in 0..WARM {
        update(&db, &collection, n)?;
    }
    let mut times = Vec::with_capacity(UPDATES);
    for n in WARM..WARM + UPDATES {
        times.push(update(&db, &collection, n)?);
    }
    Ok((stats(times), db, dir))
}

fn micros(duration: Duration) -> f64 {
    duration.as_secs_f64() * 1e6
}

fn main() -> Result<(), Failure> {
    let (off, _off_db, _off_dir) = run(Mode::Off)?;
    let (on, on_db, _on_dir) = run(Mode::Updated)?;
    let (other, other_db, _other_dir) = run(Mode::Other)?;
    if audit_rows(&other_db)? != 0 {
        return Err("an update of a collection with no registration wrote an audit row".into());
    }
    println!("updates: {UPDATES} (after {WARM} warm-up), {RECORDS} records, 12 fields, system_write, WAL, synchronous=NORMAL");
    let line = |label: &str, stats: &Stats| {
        println!("{label:<26} mean {:8.1} us  p99 {:8.1} us  max {:8.1} us", micros(stats.mean), micros(stats.p99), micros(stats.max));
    };
    line("no audit:", &off);
    line("audit 7 fields:", &on);
    line("other collection audited:", &other);
    let difference = |label: &str, stats: &Stats| {
        println!(
            "{label:<26} mean {:+8.1} us ({:+.1} %)  p99 {:+8.1} us",
            micros(stats.mean) - micros(off.mean),
            (stats.mean.as_secs_f64() / off.mean.as_secs_f64() - 1.0) * 100.0,
            micros(stats.p99) - micros(off.p99)
        );
    };
    difference("difference, audit:", &on);
    difference("difference, other:", &other);

    // Each audit row is older than `before`: each age step deletes TRIM_ROWS rows until fewer are left.
    let rows = audit_rows(&on_db)?;
    let before = on_db.clock().now_ms().saturating_add(1);
    let mut steps = Vec::new();
    loop {
        let start = Instant::now();
        let (_, step) = on_db.system_write(Vec::new(), move |tx| trim_step(tx, TrimCut::Age { before }, TRIM_ROWS))?;
        let elapsed = start.elapsed();
        if step.deleted == usize::try_from(TRIM_ROWS)? {
            steps.push(elapsed);
        }
        if !step.more {
            break;
        }
    }
    let count = steps.len();
    let trim = stats(steps);
    println!(
        "trim: {count} full steps of {TRIM_ROWS} deletes from {rows} rows: mean {:.2} ms  max {:.2} ms",
        trim.mean.as_secs_f64() * 1e3,
        trim.max.as_secs_f64() * 1e3
    );
    Ok(())
}
