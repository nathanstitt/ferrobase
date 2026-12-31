//! The core part of an uninstall (plan 4c, Task 4, rulings 13 and 14): what a package owns, the delete of its core rows,
//! and the row count by `dbstat`. The tests use packages `demo`, `extra` (with a file field and a search index) and `ex`
//! (a prefix of `extra`).
//!
//! Test rules: no sleep, no poll, no time bound, no random input. Each statement is a static text with bound values.
use crate::support;

use std::{sync::Arc, time::Duration};

use ferrobase_data::departures::Watch;
use ferrobase_data::uninstall::{UninstallError, count_rows_on, file_blobs_on, owned_names_on, owned_on, uninstall_on};
use ferrobase_data::{
    AuthGuard, Authority, CollectionName, Database, Durability, Op, Options, PackageName, PackageRow, Resume, ResumeRefusal, Schema,
    SearchIndex, TestClock, Value, engine,
};
use rusqlite::{Connection, params};

const NOW: i64 = 1_796_860_800_000;

const ALLOW: &str = r#""rules": { "read": {}, "create": {}, "update": {}, "delete": {} }"#;
const FILE: &str = r#"{ "type": "file", "required": false, "public": false, "maxBytes": null, "types": [], "thumbs": [] }"#;

/// The private tables of the fixture, in the form of the auth crate's `_secrets`, and the columns of the core collection
/// `audit` that the uninstall reads (its delete of audit rows is tested in `audit_uninstall.rs`).
const PRIVATE_DDL: &str = r#"
    CREATE TABLE "_secrets" (
        "key" TEXT PRIMARY KEY NOT NULL, "value" BLOB NOT NULL, "updated_at" INTEGER NOT NULL, "updated_by" TEXT NOT NULL
    ) STRICT;
    CREATE TABLE "_changes" ("n" INTEGER PRIMARY KEY AUTOINCREMENT, "user" TEXT NOT NULL, "kind" TEXT NOT NULL) STRICT;
    CREATE TABLE "_marks" ("seq" INTEGER PRIMARY KEY NOT NULL, "session" TEXT NOT NULL, "actor" TEXT NOT NULL,
        "user" TEXT NOT NULL, "at" INTEGER NOT NULL) STRICT;
    CREATE TABLE "audit" ("id" TEXT PRIMARY KEY NOT NULL, "collection" TEXT, "package" TEXT) STRICT;
"#;

const GUARD: AuthGuard = AuthGuard {
    private_tables: &["_secrets", "_changes", "_marks"],
    users_columns: &[],
    changes_table: "_changes",
    trigger_insert_tables: &[],
    marks_table: "_marks",
    triggers: &[],
    trigger_tables: &[],
    trigger_columns: &[],
};

fn name(text: &str) -> PackageName {
    PackageName::parse(text).unwrap()
}

fn address(text: &str) -> CollectionName {
    CollectionName::parse(text).unwrap()
}

fn package_schema(package: &str, collections: &str) -> Schema {
    let text = format!(r#"{{ "formatVersion": 7, "collections": {{ {collections} }} }}"#);
    Schema::from_compiled(&name(package), &text).unwrap()
}

fn schema() -> Schema {
    let demo = format!(
        r#""notes": {{ "fields": {{ "title": {{ "type": "text", "required": false }}, "doc": {FILE} }}, "indexes": [], {ALLOW} }}"#
    );
    let extra = format!(
        r#""items": {{ "fields": {{ "title": {{ "type": "text", "required": false }}, "body": {{ "type": "text", "required": false }}, "doc": {FILE} }}, "indexes": [], {ALLOW} }}"#
    );
    let ex = format!(r#""things": {{ "fields": {{ "label": {{ "type": "text", "required": false }} }}, "indexes": [], {ALLOW} }}"#);
    let mut schema = package_schema("demo", &demo);
    let mut own = package_schema("extra", &extra);
    let items = own.collections.iter_mut().find(|(collection, _)| collection.table() == "extra_items").unwrap().1;
    items.search =
        Some(SearchIndex { fields: vec!["title".into(), "body".into()], analyzer: ferrobase_data::Analyzer::Words, prefix_index: true });
    schema.merge(own).unwrap();
    schema.merge(package_schema("ex", &ex)).unwrap();
    schema.validate().unwrap();
    schema
}

struct Fx {
    db: Database,
    _dir: tempfile::TempDir,
}

fn open_with(sql: &'static str, guard: bool) -> Fx {
    let dir = ferrobase_testlog::private_tempdir();
    let schema = schema();
    let options = Options { clock: Arc::new(TestClock::at(NOW)), durability: Durability::Off, ..Options::default() };
    let db = Database::open(&dir.path().join("data"), schema.clone(), options).unwrap();
    let ddl = support::ddl(&schema);
    db.with_writer(move |conn| {
        conn.execute_batch(&ddl)?;
        conn.execute_batch(PRIVATE_DDL)?;
        conn.execute_batch(sql)
    })
    .unwrap()
    .unwrap();
    if guard {
        db.guard_auth(GUARD).unwrap();
    }
    Fx { db, _dir: dir }
}

fn hash(letter: char) -> String {
    letter.to_string().repeat(64)
}

fn package_row(package: &str) -> PackageRow {
    PackageRow {
        name: package.to_string(),
        kind: "js".to_string(),
        origin: "app".to_string(),
        version: "1.0.0".to_string(),
        source: format!(r#"{{"local":"packages/{package}"}}"#),
        manifest: format!(r#"{{"name":"{package}"}}"#),
        schema: None,
        grants: "{}".to_string(),
        installed_at: 0,
        updated_at: 0,
    }
}

/// Rows of each kind for `demo`, `extra`, `ex` and `extras`. The secret `pkg.extras.key` and the KV row of `extras` are
/// the twins of `extra` that the delete must keep.
fn fill(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO extra_items (id, title, body, doc) VALUES ('i1', 'one', 'first', ?1), ('i2', 'two', 'second', NULL), ('i3', 'three', 'third', NULL)",
        params![F1],
    )?;
    conn.execute("INSERT INTO demo_notes (id, title, doc) VALUES ('n1', 'note', ?1), ('n2', 'note', ?2)", params![F2, F3])?;
    conn.execute("INSERT INTO ex_things (id, label) VALUES ('t1', 'thing')", [])?;
    let (one, two) = (hash('1'), hash('2'));
    // `F3` has the hash of `F1`: a file that another package's row still holds.
    for (id, file_hash) in [(F1, &one), (F2, &two), (F3, &one)] {
        conn.execute(
            "INSERT INTO _files (id, hash, size, type, name, created_at) VALUES (?1, ?2, 1, 'text/plain', 'a.txt', 0)",
            params![id, file_hash],
        )?;
    }
    for (file, collection, record) in [(F1, "extra/items", "i1"), (F2, "demo/notes", "n1"), (F3, "demo/notes", "n2")] {
        conn.execute(
            "INSERT INTO _file_refs (file, collection, record, field) VALUES (?1, ?2, ?3, 'doc')",
            params![file, collection, record],
        )?;
    }
    for package in ["extra", "extras", "demo"] {
        conn.execute("INSERT INTO _kv (package, key, value, updated_at) VALUES (?1, 'k', 'v', 0)", params![package])?;
        conn.execute("INSERT INTO _kv_limits (package, key, count, window_end) VALUES (?1, 'k', 1, 0)", params![package])?;
        conn.execute("INSERT INTO _package_builds(package, build_id, done_at) VALUES (?1, 'b', 0)", params![package])?;
        conn.execute(
            "INSERT INTO _cron (package, name, spec, job, payload, next_at, updated_at) VALUES (?1, 'c', '* * * * *', 'j', '{}', 0, 0)",
            params![package],
        )?;
        conn.execute(
            "INSERT INTO _route_codes (package, id, purpose, subject, mac, expires_at, tries, created_at) VALUES (?1, 'r', 'p', 's', x'00', 0, 0, 0)",
            params![package],
        )?;
        for state in ["waiting", "running", "failed", "replaced"] {
            let id = format!("{package}-{state}");
            conn.execute(
                "INSERT INTO _jobs (id, kind, package, name, payload, state, attempts, run_at, created_at, updated_at) \
                 VALUES (?1, 'job', ?2, 'j', '{}', ?3, 0, 0, 0, 0)",
                params![id, package, state],
            )?;
        }
        // A queued run of an `after` hook of the package: it goes with the package's jobs.
        conn.execute(
            "INSERT INTO _jobs (id, kind, package, name, payload, state, attempts, run_at, created_at, updated_at) \
             VALUES (?1, 'after', ?2, 'notes:create:0', '{}', 'waiting', 0, 0, 0, 0)",
            params![format!("{package}-after"), package],
        )?;
        conn.execute(
            "INSERT INTO _seeded (package, env, collection, id, run) VALUES (?1, 'dev', ?2, 'own', 1)",
            params![package, format!("{package}/own")],
        )?;
    }
    conn.execute("INSERT INTO _seeded (package, env, collection, id, run) VALUES ('demo', 'dev', 'extra/items', 'i2', 1)", [])?;
    for (collection, id) in [("extra/items", "gone1"), ("extra/items", "gone2"), ("demo/notes", "gone3")] {
        conn.execute("INSERT INTO _tombstones (collection, id, seq, at, version) VALUES (?1, ?2, 1, 0, 1)", params![collection, id])?;
    }
    // A reference whose `_files` row is missing (an orphan): the uninstall still deletes it.
    conn.execute(
        "INSERT INTO _file_refs (file, collection, record, field) VALUES ('00000000000000000000000F09', 'extra/items', 'i2', 'doc')",
        [],
    )?;
    for key in ["pkg.extra.apiKey", "pkg.extras.key", "pkg.demo.key"] {
        conn.execute("INSERT INTO _secrets (key, value, updated_at, updated_by) VALUES (?1, x'00', 0, 'test')", params![key])?;
    }
    Ok(())
}

/// File ids: a ULID is 26 characters.
const F1: &str = "00000000000000000000000F01";
const F2: &str = "00000000000000000000000F02";
const F3: &str = "00000000000000000000000F03";

const INDEX_DDL: &str = "CREATE INDEX extra_items_title ON extra_items (title);";

fn full() -> Fx {
    let fx = open_with(INDEX_DDL, false);
    fx.db.with_writer(|conn| fill(conn)).unwrap().unwrap();
    fx.db.record_packages(vec![package_row("demo"), package_row("extra"), package_row("ex")]).unwrap();
    fx
}

fn collections() -> Vec<CollectionName> {
    vec![address("extra/items")]
}

fn file_fields() -> Vec<(CollectionName, String)> {
    vec![(address("extra/items"), "doc".to_string())]
}

/// The rows of `demo` (and of its collections) in each core table, as text, in a fixed order. Each query is a static text.
fn demo_dump(conn: &Connection) -> Vec<String> {
    const QUERIES: &[&str] = &[
        "SELECT * FROM _kv WHERE package = 'demo' ORDER BY key",
        "SELECT * FROM _package_builds WHERE package = 'demo'",
        "SELECT * FROM _cron WHERE package = 'demo' ORDER BY name",
        "SELECT * FROM _route_codes WHERE package = 'demo' ORDER BY id",
        "SELECT * FROM _jobs WHERE package = 'demo' ORDER BY id",
        "SELECT * FROM _tombstones WHERE collection = 'demo/notes' ORDER BY id",
        // The row of `demo` in a collection of `extra` goes with that collection, so it is not in this dump.
        "SELECT * FROM _seeded WHERE package = 'demo' AND collection LIKE 'demo/%' ORDER BY collection, id",
        "SELECT * FROM _secrets WHERE key LIKE 'pkg.demo.%' ORDER BY key",
        "SELECT * FROM _packages WHERE name = 'demo'",
        "SELECT * FROM _files WHERE id IN (SELECT file FROM _file_refs WHERE collection = 'demo/notes') ORDER BY id",
        "SELECT * FROM _file_refs WHERE collection = 'demo/notes' ORDER BY file",
    ];
    let mut dump = Vec::new();
    for query in QUERIES {
        let mut statement = conn.prepare(query).unwrap();
        let columns = statement.column_count();
        let rows = statement
            .query_map([], |row| {
                (0..columns).map(|index| row.get_ref(index).map(|value| format!("{value:?}"))).collect::<rusqlite::Result<Vec<_>>>()
            })
            .unwrap();
        for row in rows {
            dump.push(format!("{query} => {}", row.unwrap().join("|")));
        }
    }
    dump
}

fn schema_rows(conn: &Connection) -> Vec<(String, String, String, Option<String>)> {
    let mut statement = conn.prepare("SELECT type, name, tbl_name, sql FROM sqlite_schema ORDER BY name").unwrap();
    statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))).unwrap().collect::<Result<_, _>>().unwrap()
}

fn count(conn: &Connection, sql: &'static str) -> i64 {
    conn.query_row(sql, [], |row| row.get(0)).unwrap()
}

fn count_where(conn: &Connection, sql: &'static str, bound: &str) -> i64 {
    conn.query_row(sql, [bound], |row| row.get(0)).unwrap()
}

/// Q10 (fact B10): `dbstat` counts the rows of a rowid table, of a `WITHOUT ROWID` table and of a table with overflow
/// pages, on a reader after the guard of the auth tables.
#[test]
fn dbstat_counts_the_rows() {
    let fx = open_with(
        "CREATE TABLE demo_plain (id TEXT PRIMARY KEY, v TEXT) STRICT;
         CREATE TABLE demo_keyed (id TEXT PRIMARY KEY, v TEXT) STRICT, WITHOUT ROWID;
         CREATE TABLE demo_wide (id INTEGER PRIMARY KEY, v TEXT) STRICT;",
        true,
    );
    fx.db
        .with_writer(|conn| -> rusqlite::Result<()> {
            for id in ["a", "b", "c"] {
                conn.execute("INSERT INTO demo_plain (id, v) VALUES (?1, 'x')", params![id])?;
                conn.execute("INSERT INTO demo_keyed (id, v) VALUES (?1, 'x')", params![id])?;
            }
            let wide = "w".repeat(10_000);
            conn.execute("INSERT INTO demo_wide (id, v) VALUES (1, ?1), (2, ?1)", params![wide])?;
            Ok(())
        })
        .unwrap()
        .unwrap();
    let demo = name("demo");
    let counts = fx
        .db
        .read_for_tests(|conn| Ok(["demo_plain", "demo_keyed", "demo_wide"].map(|table| count_rows_on(conn, &demo, table).unwrap())))
        .unwrap();
    assert_eq!(counts, [3, 3, 2]);
}

/// U1: each object of the package and each core row is listed with its count.
#[test]
fn owned_lists_each_object_and_count() {
    let fx = full();
    let extra = name("extra");
    let owned = fx.db.read_for_tests(|conn| Ok(owned_on(conn, &extra, &collections()))).unwrap().unwrap();
    assert_eq!(owned.package, "extra");
    let rows = |table: &str| owned.tables.iter().find(|candidate| candidate.name == table).map(|found| found.rows);
    assert_eq!(rows("extra_items"), Some(3), "{:?}", owned.tables);
    let names = engine().names("extra_items");
    assert!(owned.tables.iter().any(|table| table.name == names.index), "the FTS table: {:?}", owned.tables);
    assert!(owned.tables.iter().all(|table| !table.name.starts_with("demo") && !table.name.starts_with("ex_")), "{:?}", owned.tables);
    assert_eq!(owned.indexes, ["extra_items_title"]);
    let mut triggers = owned.triggers.clone();
    triggers.sort();
    let mut expected = names.triggers.to_vec();
    expected.sort();
    assert_eq!(triggers, expected, "the FTS triggers");
    let tables = [
        "_kv",
        "_kv_limits",
        "_cron",
        "_route_codes",
        "_jobs",
        "_package_builds",
        "_tombstones",
        "_seeded",
        "_secrets",
        "_packages",
        "_file_refs",
    ];
    for table in tables {
        assert!(owned.core_rows.get(table).is_some_and(|rows| *rows > 0), "{table}: {:?}", owned.core_rows);
    }
    assert_eq!(owned.core_rows["_jobs"], 5, "a job in each state, and an after row");
    assert_eq!(owned.core_rows["_tombstones"], 2);
    assert_eq!(owned.core_rows["_seeded"], 1 + 1, "its own row, and the row of `demo` in its collection");
    assert_eq!(owned.core_rows["_secrets"], 1, "`pkg.extras.key` is another package's");
}

/// U2: the uninstall deletes the core rows of the package and no other row, and makes no DDL.
#[test]
fn uninstall_removes_only_the_core_rows_of_the_package() {
    let fx = full();
    let (extra, collections, fields) = (name("extra"), collections(), file_fields());
    let (schema_before, dump_before) = fx.db.with_writer(|conn| (schema_rows(conn), demo_dump(conn))).unwrap();
    assert!(!dump_before.is_empty());
    let report = fx
        .db
        .with_writer(move |conn| {
            let tx = conn.transaction().unwrap();
            let report = uninstall_on(&tx, &extra, &collections, &fields, NOW).unwrap();
            tx.commit().unwrap();
            report
        })
        .unwrap();
    assert_eq!(report.files_freed, 1);
    assert_eq!(report.deleted["_files"], 1, "the files freed have their own key");
    assert_eq!(report.deleted["_file_refs"], 2, "M4: each ref of the package, the ref of a missing file included");
    assert_eq!(report.deleted["_jobs"], 5, "a job in each state, and an after row");
    fx.db
        .with_writer(move |conn| {
            for sql in [
                "SELECT count(*) FROM _kv WHERE package = 'extra'",
                "SELECT count(*) FROM _kv_limits WHERE package = 'extra'",
                "SELECT count(*) FROM _cron WHERE package = 'extra'",
                "SELECT count(*) FROM _route_codes WHERE package = 'extra'",
                "SELECT count(*) FROM _jobs WHERE package = 'extra'",
                "SELECT count(*) FROM _package_builds WHERE package = 'extra'",
                "SELECT count(*) FROM _tombstones WHERE collection = 'extra/items'",
                "SELECT count(*) FROM _seeded WHERE package = 'extra' OR collection = 'extra/items'",
                "SELECT count(*) FROM _secrets WHERE key = 'pkg.extra.apiKey'",
                "SELECT count(*) FROM _packages WHERE name = 'extra'",
                "SELECT count(*) FROM _file_refs WHERE collection = 'extra/items'",
            ] {
                assert_eq!(count(conn, sql), 0, "{sql}");
            }
            assert_eq!(count_where(conn, "SELECT count(*) FROM _files WHERE id = ?1", F1), 0, "the file of `extra`");
            assert_eq!(count(conn, "SELECT count(*) FROM _secrets WHERE key = 'pkg.extras.key'"), 1, "a longer name is another package");
            assert_eq!(count(conn, "SELECT count(*) FROM _kv WHERE package = 'extras'"), 1);
            assert_eq!(count(conn, "SELECT count(*) FROM _kv_limits WHERE package = 'extras'"), 1);
            assert_eq!(count(conn, "SELECT count(*) FROM _jobs WHERE package = 'extra' AND kind = 'after'"), 0, "the after row of `extra`");
            assert_eq!(
                count(conn, "SELECT count(*) FROM _jobs WHERE package = 'extras' AND kind = 'after'"),
                1,
                "another package's after row"
            );
            let trashed: i64 = conn.query_row("SELECT count(*) FROM _file_trash WHERE hash = ?1", [hash('1')], |row| row.get(0)).unwrap();
            assert_eq!(trashed, 1, "the hash of the freed file");
            assert_eq!(schema_rows(conn), schema_before, "no DDL");
            assert_eq!(demo_dump(conn), dump_before, "the rows of `demo` are as before");
        })
        .unwrap();
}

/// Fix A: an uninstall changes only `_` tables (no row change that the closure path counts) and drops its own
/// tombstones, so it raises the number and the horizon itself: a cursor from before it gets a full read. The fixture
/// keeps the tables, so the collection still reads: this stands for a reinstall of the same version.
#[test]
fn an_uninstall_refuses_a_delta_from_before_it() {
    let fx = full();
    let item = Op::Insert {
        collection: address("extra/items"),
        row: [("id".to_string(), Value::Text(ferrobase_data::test_id("fresh"))), ("title".to_string(), Value::Text("t".into()))]
            .into_iter()
            .collect(),
    };
    let s = fx.db.write_as(&Authority::Full, vec![item]).unwrap();
    let (extra, collections, fields) = (name("extra"), collections(), file_fields());
    fx.db
        .with_writer(move |conn| {
            let tx = conn.transaction().unwrap();
            uninstall_on(&tx, &extra, &collections, &fields, NOW).unwrap();
            tx.commit().unwrap();
        })
        .unwrap();
    let reader = ferrobase_data::test_user(ferrobase_data::test_id("alice"), "member");
    let delta = fx.db.query_delta(&reader, &address("extra/items"), None, s).unwrap();
    assert!(matches!(delta, Resume::Refused(ResumeRefusal::BelowHorizon)), "a cursor from before the uninstall: {delta:?}");
    assert_eq!((fx.db.seq().unwrap(), fx.db.horizon().unwrap()), (s + 1, s + 1));
}

/// U3: a package whose name is the prefix of another touches no object and no row of the other.
#[test]
fn a_package_that_is_a_prefix_is_not_touched() {
    let fx = full();
    let (ex, extra) = (name("ex"), name("extra"));
    let names = |package: &PackageName| {
        let package = package.clone();
        fx.db.read_for_tests(move |conn| owned_names_on(conn, &package)).unwrap().into_iter().map(|(_, found, _)| found).collect::<Vec<_>>()
    };
    let ex_names = names(&ex);
    assert_eq!(ex_names, ["ex_things"], "{ex_names:?}");
    let extra_names = names(&extra);
    assert!(extra_names.iter().any(|found| found == "extra_items"), "the twin lists its own: {extra_names:?}");
    assert!(extra_names.iter().all(|found| !found.starts_with("ex_")), "{extra_names:?}");

    let (schema_before, kv_before) = fx
        .db
        .with_writer(|conn| (schema_rows(conn), count(conn, "SELECT count(*) FROM _kv WHERE package IN ('extra', 'extras')")))
        .unwrap();
    fx.db
        .with_writer(move |conn| {
            let tx = conn.transaction().unwrap();
            uninstall_on(&tx, &ex, &[address("ex/things")], &[], NOW).unwrap();
            tx.commit().unwrap();
            assert_eq!(schema_rows(conn), schema_before);
            assert_eq!(count(conn, "SELECT count(*) FROM _kv WHERE package IN ('extra', 'extras')"), kv_before);
            assert_eq!(count(conn, "SELECT count(*) FROM _jobs WHERE package = 'extra'"), 5);
            assert_eq!(count(conn, "SELECT count(*) FROM _secrets WHERE key LIKE 'pkg.extra%'"), 2);
            assert_eq!(count(conn, "SELECT count(*) FROM _packages WHERE name = 'extra'"), 1);
            assert_eq!(count(conn, "SELECT count(*) FROM _packages WHERE name = 'ex'"), 0, "the twin: its own row goes");
        })
        .unwrap();
}

/// U4: a file that another row holds with the same bytes keeps its `_files` row and its reference.
#[test]
fn a_file_with_another_ref_is_kept() {
    let fx = full();
    let (extra, collections, fields) = (name("extra"), collections(), file_fields());
    let blobs = fx.db.read_for_tests(|conn| file_blobs_on(conn, &file_fields())).unwrap();
    assert_eq!(blobs, [(F1.to_string(), hash('1'))]);
    fx.db
        .with_writer(move |conn| {
            let tx = conn.transaction().unwrap();
            uninstall_on(&tx, &extra, &collections, &fields, NOW).unwrap();
            tx.commit().unwrap();
            assert_eq!(count_where(conn, "SELECT count(*) FROM _files WHERE id = ?1", F3), 1, "the file of `demo` with the same hash");
            assert_eq!(count_where(conn, "SELECT count(*) FROM _file_refs WHERE file = ?1", F3), 1);
            assert_eq!(count_where(conn, "SELECT count(*) FROM _files WHERE id = ?1", F1), 0);
        })
        .unwrap();
}

/// U5: the count refuses a table that the package does not own; the twin counts its own.
#[test]
fn count_rows_refuses_a_foreign_table() {
    let fx = full();
    let (ex, extra) = (name("ex"), name("extra"));
    let (refused, own, twin) = fx
        .db
        .read_for_tests(|conn| {
            Ok((count_rows_on(conn, &ex, "extra_items"), count_rows_on(conn, &ex, "ex_things"), count_rows_on(conn, &extra, "extra_items")))
        })
        .unwrap();
    assert!(matches!(&refused, Err(UninstallError::NotOwned { package, .. }) if package == "ex"), "{refused:?}");
    assert_eq!(refused.unwrap_err().code(), "uninstall_not_owned");
    assert_eq!(own.unwrap(), 1);
    assert_eq!(twin.unwrap(), 3);
}

/// I2: a collection or a file field of another package, or of the core, is refused before any write; the twin with the
/// package's own passes (U2).
#[test]
fn a_collection_of_another_package_is_refused() {
    let fx = full();
    let extra = name("extra");
    type Case = (Vec<CollectionName>, Vec<(CollectionName, String)>);
    let foreign: [Case; 4] = [
        (vec![address("extra/items"), address("demo/notes")], vec![]),
        (vec![address("extra/items")], vec![(address("demo/notes"), "doc".to_string())]),
        (vec![address("users")], vec![]),
        (vec![], vec![(address("ex/things"), "doc".to_string())]),
    ];
    let (schema_before, dump_before) = fx.db.with_writer(|conn| (schema_rows(conn), demo_dump(conn))).unwrap();
    for (collections, fields) in foreign {
        let package = extra.clone();
        let (refused_owned, refused_uninstall) = fx
            .db
            .with_writer({
                let (collections, fields) = (collections.clone(), fields.clone());
                move |conn| {
                    let owned = owned_on(conn, &package, &collections).map(drop);
                    let tx = conn.transaction().unwrap();
                    let report = uninstall_on(&tx, &package, &collections, &fields, NOW).map(drop);
                    tx.commit().unwrap();
                    (owned, report)
                }
            })
            .unwrap();
        // `owned_on` takes no file fields: it refuses only a collection.
        let own_collections = collections.iter().all(|collection| collection.package() == Some(&extra));
        assert_eq!(refused_owned.is_err(), !own_collections, "{collections:?}: {refused_owned:?}");
        assert!(matches!(refused_uninstall, Err(UninstallError::NotOwned { .. })), "{collections:?} {fields:?}: {refused_uninstall:?}");
    }
    fx.db
        .with_writer(move |conn| {
            assert_eq!(schema_rows(conn), schema_before);
            assert_eq!(demo_dump(conn), dump_before, "nothing of `demo` was deleted");
            assert_eq!(count(conn, "SELECT count(*) FROM _jobs WHERE package = 'extra'"), 5, "nothing of `extra` was deleted");
            assert_eq!(count(conn, "SELECT count(*) FROM _tombstones WHERE collection = 'extra/items'"), 2);
            assert_eq!(count(conn, "SELECT count(*) FROM _file_refs"), 4);
        })
        .unwrap();
}

/// Departures and horizons of `extra/items` (two columns) and of `demo/notes`, as the stamping pass and `watch` write
/// them (plan dav-1b, rulings 14 and 15).
fn fill_watches(conn: &Connection) -> rusqlite::Result<()> {
    for (collection, column, package) in
        [("extra/items", "title", "extra"), ("extra/items", "body", "extra"), ("demo/notes", "title", "demo")]
    {
        conn.execute(
            "INSERT INTO _departures (collection, scope_column, scope, id, seq, at) VALUES (?1, ?2, 's', 'gone', 1, 0)",
            params![collection, column],
        )?;
        conn.execute(
            "INSERT INTO _horizons (collection, scope_column, seq, package, retention_ms, live) VALUES (?1, ?2, 1, ?3, 86400000, 1)",
            params![collection, column, package],
        )?;
    }
    Ok(())
}

fn watch(collection: &str, column: &str) -> Watch {
    Watch { collection: address(collection), scope_column: column.into(), retention: Duration::from_secs(30 * 24 * 3600) }
}

fn retitle(collection: &str, id: &str, title: &str) -> Op {
    let set = [("title".to_string(), Value::Text(title.into()))].into_iter().collect();
    Op::Update { collection: address(collection), id: id.into(), set }
}

/// The departures of `collection`.
fn departures_of(db: &Database, collection: &'static str) -> i64 {
    db.read_for_tests(move |conn| conn.query_row("SELECT count(*) FROM _departures WHERE collection = ?1", [collection], |r| r.get(0)))
        .unwrap()
}

/// The stored `seq` and `live` of the `_horizons` rows of `collection` by `column`, live or ended.
fn stored_horizons(db: &Database, collection: &'static str, column: &'static str) -> Vec<(i64, i64)> {
    db.read_for_tests(move |conn| {
        let mut statement = conn.prepare("SELECT seq, live FROM _horizons WHERE collection = ?1 AND scope_column = ?2")?;
        statement.query_map(params![collection, column], |r| Ok((r.get(0)?, r.get(1)?)))?.collect()
    })
    .unwrap()
}

/// T5 (plan dav-1b, ruling 20): `owned_on` counts the departures and the horizons of the package's collections, and
/// `uninstall_on` deletes them; the rows of another package stay.
#[test]
fn an_uninstall_removes_departures_and_horizons() {
    let fx = full();
    fx.db.with_writer(|conn| fill_watches(conn)).unwrap().unwrap();
    let extra = name("extra");
    let owned = fx.db.read_for_tests(|conn| Ok(owned_on(conn, &extra, &collections()))).unwrap().unwrap();
    assert_eq!(owned.core_rows.get("_departures"), Some(&2), "{:?}", owned.core_rows);
    assert_eq!(owned.core_rows.get("_horizons"), Some(&2), "{:?}", owned.core_rows);
    let collections = collections();
    let report = fx
        .db
        .with_writer(move |conn| {
            let tx = conn.transaction().unwrap();
            let report = uninstall_on(&tx, &extra, &collections, &[], NOW).unwrap();
            tx.commit().unwrap();
            report
        })
        .unwrap();
    assert_eq!(report.deleted.get("_departures"), Some(&2), "{:?}", report.deleted);
    assert_eq!(report.deleted.get("_horizons"), Some(&2), "{:?}", report.deleted);
    fx.db
        .with_writer(|conn| {
            assert_eq!(count(conn, "SELECT count(*) FROM _departures WHERE collection = 'extra/items'"), 0);
            assert_eq!(count(conn, "SELECT count(*) FROM _horizons WHERE collection = 'extra/items'"), 0);
            assert_eq!(count(conn, "SELECT count(*) FROM _departures WHERE collection = 'demo/notes'"), 1, "a row of `demo` stays");
            assert_eq!(count(conn, "SELECT count(*) FROM _horizons WHERE collection = 'demo/notes'"), 1, "a row of `demo` stays");
        })
        .unwrap();
}

/// After an uninstall deletes the horizons of a package, the writer holds the watch set of the table: a stale set does
/// not keep making departures of the removed watch.
#[test]
fn the_writer_forgets_the_watches_of_an_uninstall() {
    let fx = full();
    let extra = name("extra");
    fx.db.watch(&extra, vec![watch("extra/items", "title")], &|_| true).unwrap();
    fx.db.write_as(&Authority::Full, vec![retitle("extra/items", "i1", "uno")]).unwrap();
    assert_eq!(departures_of(&fx.db, "extra/items"), 1, "the twin: the live watch makes a departure");
    let collections = collections();
    fx.db
        .with_writer(move |conn| {
            let tx = conn.transaction().unwrap();
            uninstall_on(&tx, &extra, &collections, &[], NOW).unwrap();
            tx.commit().unwrap();
        })
        .unwrap();
    assert!(fx.db.watches().unwrap().is_empty());
    fx.db.write_as(&Authority::Full, vec![retitle("extra/items", "i1", "eins")]).unwrap();
    assert_eq!(departures_of(&fx.db, "extra/items"), 0, "no departure of a removed watch");
}

/// An operation uninstalls in the migration transaction, with foreign keys off: no cascade runs, so the uninstall
/// deletes the values of the package's after rows itself.
#[test]
fn an_uninstall_with_foreign_keys_off_removes_the_after_values_of_the_package() {
    let fx = full();
    let (extra, collections, fields) = (name("extra"), collections(), file_fields());
    fx.db
        .with_writer(move |conn| {
            for job in ["extra-after", "extras-after", "demo-after"] {
                for part in ["record", "old"] {
                    conn.execute("INSERT INTO _jobs_after_values (job, part, piece, text) VALUES (?1, ?2, 0, '{}')", params![job, part])
                        .unwrap();
                }
            }
            conn.execute_batch("PRAGMA foreign_keys = OFF").unwrap();
            let tx = conn.transaction().unwrap();
            uninstall_on(&tx, &extra, &collections, &fields, NOW).unwrap();
            tx.commit().unwrap();
            conn.execute_batch("PRAGMA foreign_keys = ON").unwrap();
            let left: Vec<String> = conn
                .prepare("SELECT job FROM _jobs_after_values ORDER BY job, part")
                .unwrap()
                .query_map([], |row| row.get(0))
                .unwrap()
                .collect::<Result<_, _>>()
                .unwrap();
            assert_eq!(left, ["demo-after", "demo-after", "extras-after", "extras-after"]);
            assert_eq!(count(conn, "SELECT count(*) FROM pragma_foreign_key_check('_jobs_after_values')"), 0);
        })
        .unwrap();
}

/// The uninstall ends each live watch of the package on a collection of another package; the watch keeps its stored
/// horizon, answers none, and makes no more departures.
#[test]
fn an_uninstall_ends_the_watches_of_the_package() {
    let fx = full();
    let extra = name("extra");
    fx.db.watch(&extra, vec![watch("demo/notes", "title")], &|_| true).unwrap();
    let horizon = fx.db.horizon_of(&address("demo/notes"), "title").unwrap();
    assert!(horizon.is_some(), "the watch has a horizon");
    fx.db.write_as(&Authority::Full, vec![retitle("demo/notes", "n1", "one")]).unwrap();
    assert_eq!(departures_of(&fx.db, "demo/notes"), 1, "the twin: the live watch makes a departure");
    let collections = collections();
    fx.db
        .with_writer(move |conn| {
            let tx = conn.transaction().unwrap();
            uninstall_on(&tx, &extra, &collections, &[], NOW).unwrap();
            tx.commit().unwrap();
        })
        .unwrap();
    assert!(fx.db.watches().unwrap().is_empty(), "the watch ended");
    // The closure of the uninstall can raise each horizon (ruling 16); an ended watch keeps its row, and no horizon goes down.
    let before = i64::try_from(horizon.unwrap()).unwrap();
    let after = stored_horizons(&fx.db, "demo/notes", "title");
    assert!(matches!(after.as_slice(), [(seq, 0)] if *seq >= before), "an ended watch keeps its horizon: {horizon:?} then {after:?}");
    assert_eq!(fx.db.horizon_of(&address("demo/notes"), "title").unwrap(), None, "an ended watch answers no horizon");
    assert_eq!(departures_of(&fx.db, "demo/notes"), 1, "the departure of `demo/notes` stays");
    fx.db.write_as(&Authority::Full, vec![retitle("demo/notes", "n1", "two")]).unwrap();
    assert_eq!(departures_of(&fx.db, "demo/notes"), 1, "no departure of an ended watch");
}

/// Lane D: the stored settings of the package go with its secrets. The other tests use a database with no `_settings`.
#[test]
fn an_uninstall_deletes_the_stored_rows_of_the_package() {
    let fx = full();
    fx.db
        .with_writer(|conn| {
            conn.execute_batch(
                r#"CREATE TABLE "_settings" ("key" TEXT PRIMARY KEY NOT NULL, "value" TEXT NOT NULL,
                    "updated_at" INTEGER NOT NULL, "updated_by" TEXT) STRICT;"#,
            )?;
            for key in ["pkg.crm.region", "pkg.crmx.region", "backup.keep"] {
                conn.execute("INSERT INTO _settings (key, value, updated_at) VALUES (?1, '1', 0)", params![key])?;
            }
            Ok::<_, rusqlite::Error>(())
        })
        .unwrap()
        .unwrap();
    let crm = name("crm");
    let owned = fx.db.read_for_tests(|conn| Ok(owned_on(conn, &name("crm"), &[]))).unwrap().unwrap();
    let report = fx
        .db
        .with_writer(move |conn| {
            let tx = conn.transaction().unwrap();
            let report = uninstall_on(&tx, &crm, &[], &[], NOW).unwrap();
            tx.commit().unwrap();
            report
        })
        .unwrap();
    let left: Vec<String> = fx
        .db
        .with_writer(|conn| {
            let mut statement = conn.prepare("SELECT key FROM _settings ORDER BY key").unwrap();
            statement.query_map([], |row| row.get(0)).unwrap().collect::<Result<_, _>>().unwrap()
        })
        .unwrap();
    assert_eq!(left, ["backup.keep", "pkg.crmx.region"]);
    assert_eq!(report.deleted.get("_settings"), Some(&1));
    assert_eq!(owned.core_rows.get("_settings"), Some(&1), "the plan of the uninstall counts it");
}
