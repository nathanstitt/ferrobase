//! Bar B2 of G118: a user delete that reassigns 40 rows, each with 1 MiB of `json` text, adds less than 500 MiB of peak
//! heap. A stored json value stays its text, so the reassign builds no value of it.
//!
//! This file is its own test binary: it holds the counting global allocator. A global allocator is test-only state of
//! this one binary (ruling R4), and the binary has one test only, so no other test allocates beside it. The allocator
//! counts Rust heap only: SQLite's own `malloc` and the work of `on_commit` listeners on other threads are not in it
//! (ruling R11). The workspace forbids unsafe code, so the allocator is the `peak_alloc` crate; a dependency keeps its
//! unsafe code there.
//!
//! Test rules: no sleep, no poll, no time bound, no random input.
#[path = "support/mod.rs"]
mod support;

use std::path::Path;

use ferrobase_data::{
    AuthGuard, CollectionName, Database, Durability, OffboardParties, OffboardPlan, OffboardTarget, OffboardUser, Op, Options, PackageName,
    Row, Schema, Value, test_id,
};
use peak_alloc::PeakAlloc;

#[global_allocator]
static HEAP: PeakAlloc = PeakAlloc;

/// The peak of the heap now becomes its current size, which this returns.
fn reset_peak() -> usize {
    HEAP.reset_peak_usage();
    HEAP.current_usage()
}

/// The private tables of auth and the guarded `users` columns, as in `tests/offboard.rs`.
const GUARD: AuthGuard = AuthGuard {
    private_tables: &["_credentials", "_changes", "_marks"],
    users_columns: &["role", "deleted", "email", "disabled", "superuser"],
    changes_table: "_changes",
    trigger_insert_tables: &[],
    marks_table: "_marks",
    triggers: &[],
    trigger_tables: &[],
    trigger_columns: &[],
};

const CORE: &str = r#"{
    "formatVersion": 6,
    "collections": {
        "users": {
            "fields": {
                "name": { "type": "text", "required": true, "default": "" },
                "role": { "type": "text", "required": true, "default": "member" },
                "email": { "type": "text", "required": false },
                "deleted": { "type": "bool", "required": true, "default": false },
                "disabled": { "type": "bool", "required": true, "default": false },
                "superuser": { "type": "bool", "required": true, "default": false }
            },
            "indexes": [],
            "rules": { "read": {}, "create": null, "update": null, "delete": null }
        }
    }
}"#;

/// The `notes` collection of `tests/offboard.rs`, with the json field `data`.
const NOTES: &str = r#"{
    "formatVersion": 6,
    "collections": {
        "notes": {
            "fields": {
                "title": { "type": "text", "required": false },
                "owner": { "type": "relation", "target": "users", "onDelete": "restrict", "required": false, "offboard": "reassign" },
                "data": { "type": "json", "required": false }
            },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        }
    }
}"#;

const PRIVATE_DDL: &str = r#"
    CREATE TABLE "_credentials" ("user" TEXT NOT NULL, "value" TEXT NOT NULL) STRICT;
    CREATE TABLE "_changes" ("n" INTEGER PRIMARY KEY AUTOINCREMENT, "user" TEXT NOT NULL, "kind" TEXT NOT NULL) STRICT;
    CREATE TABLE "_marks" ("seq" INTEGER PRIMARY KEY NOT NULL, "session" TEXT NOT NULL, "actor" TEXT NOT NULL,
        "user" TEXT NOT NULL, "at" INTEGER NOT NULL) STRICT;
"#;

/// The rows of `leaver` that the delete reassigns.
const ROWS: usize = 40;

/// The least length of the json text of each row.
const TEXT_BYTES: usize = 1_048_576;

/// The most heap that the delete may add (bar B2).
const MAX_ADDED: usize = 500 * 1024 * 1024;

fn notes() -> CollectionName {
    CollectionName::parse("notes/notes").unwrap()
}

fn text(value: &str) -> Value {
    Value::Text(value.into())
}

fn row(fields: &[(&str, Value)]) -> Row {
    fields.iter().map(|(field, value)| ((*field).to_string(), value.clone())).collect()
}

fn open_at(dir: &Path, schema: Schema, options: Options) -> Database {
    let db = Database::open(&dir.join("db"), schema.clone(), options).unwrap();
    let ddl = support::ddl(&schema);
    db.with_writer(move |conn| conn.execute_batch(&ddl).and_then(|()| conn.execute_batch(PRIVATE_DDL))).unwrap().unwrap();
    db.guard_auth(GUARD).unwrap();
    db
}

/// The parties of a delete of `leaver`, with `to` as the new owner.
fn parties(to: Option<&str>) -> OffboardParties {
    OffboardParties {
        leaver: OffboardUser { id: test_id("leaver").into(), name: "Leaver".into(), email: None, username: None, role: "member".into() },
        to: to.map(|to| OffboardTarget { id: test_id(to).into(), name: to.into(), role: "member".into() }),
        actor: None,
        options: serde_json::Map::new(),
        dry_run: false,
        self_delete: false,
    }
}

/// `[{"a":1},{"a":1},...]` of at least [`TEXT_BYTES`] bytes.
fn large_json() -> String {
    let items = TEXT_BYTES.div_ceil(8);
    let mut json = String::with_capacity(items * 8 + 2);
    json.push('[');
    for item in 0..items {
        if item > 0 {
            json.push(',');
        }
        json.push_str(r#"{"a":1}"#);
    }
    json.push(']');
    json
}

/// The peak resident size of the process (`VmHWM`), where the system gives it (Linux). It is printed only: SQLite's
/// page cache is in it, and the bar is the heap count.
fn peak_resident() -> Option<String> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    status.lines().find(|line| line.starts_with("VmHWM:")).map(|line| line.trim_start_matches("VmHWM:").trim().to_string())
}

#[test]
fn a_reassign_of_large_json_rows_adds_little_heap() {
    let mut schema = Schema::from_compiled(&PackageName::builtin(), CORE).unwrap();
    schema.merge(Schema::from_compiled(&PackageName::parse("notes").unwrap(), NOTES).unwrap()).unwrap();
    let dir = ferrobase_testlog::private_tempdir();
    // No client follows the collection: each commit is dropped at once.
    let options = Options { on_commit: Box::new(|_| {}), durability: Durability::Off, ..Options::default() };
    let db = open_at(dir.path(), schema, options);

    let mut ops: Vec<Op> = ["leaver", "heir"]
        .into_iter()
        .map(|user| Op::Insert { collection: CollectionName::parse("users").unwrap(), row: row(&[("id", text(&test_id(user)))]) })
        .collect();
    let ids: Vec<String> = (0..ROWS).map(|n| test_id(&format!("n{n}"))).collect();
    ops.extend(ids.iter().map(|id| Op::Insert { collection: notes(), row: row(&[("id", text(id)), ("owner", text(&test_id("leaver")))]) }));
    ops.push(Op::Insert { collection: notes(), row: row(&[("id", text(&test_id("spare"))), ("title", text("a"))]) });
    db.system_write(ops, |_| Ok(())).unwrap();

    // Raw SQL writes the json text, so no parse of the seed is in the count.
    let json = large_json();
    assert!(json.len() >= TEXT_BYTES);
    let seeded = ids.clone();
    db.with_writer(move |conn| -> rusqlite::Result<()> {
        for id in &seeded {
            conn.execute("UPDATE notes_notes SET data = ?1 WHERE id = ?2", [json.as_str(), id.as_str()])?;
        }
        Ok(())
    })
    .unwrap()
    .unwrap();

    if let Some(resident) = peak_resident() {
        eprintln!("VmHWM before the delete: {resident}");
    }
    let base = reset_peak();
    let (_, report) =
        db.offboard_write(move |_| Ok(parties(Some("heir"))), OffboardPlan::default(), Vec::new(), |_, report| Ok(report.clone())).unwrap();
    let spare = Op::Update { collection: notes(), id: test_id("spare").into(), set: row(&[("title", text("b"))]) };
    db.system_write(vec![spare], |_| Ok(())).unwrap();
    let added = HEAP.peak_usage().saturating_sub(base);
    eprintln!("the reassign added {added} bytes of heap");
    if let Some(resident) = peak_resident() {
        eprintln!("VmHWM after the delete: {resident}");
    }

    assert_eq!(report.reassigned.get("notes/notes.owner"), Some(&u64::try_from(ROWS).unwrap()));
    let heir = test_id("heir");
    let owned: i64 = db
        .with_writer(move |conn| conn.query_row("SELECT count(*) FROM notes_notes WHERE owner = ?1", [heir], |r| r.get(0)))
        .unwrap()
        .unwrap();
    assert_eq!(owned, i64::try_from(ROWS).unwrap());
    assert!(added < MAX_ADDED, "the reassign added {added} bytes of heap");
}
