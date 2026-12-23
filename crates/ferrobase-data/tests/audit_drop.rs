//! A package migration that drops a collection deletes the audit rows of that collection in its transaction (plan
//! Task 8b, ruling 15): a later version that adds a collection with the same name must not show the old rows under its
//! new read rule. A rename is a drop of the old name. The rows of the other collections of the package and of another
//! package stay.
//!
//! Test rules: no sleep, no time bound, no random input. Each data directory is a private (0700) tempdir.
use crate::audit_fixture;
use crate::support;

use ferrobase_data::{AuditEntry, AuditSet, Authority, CollectionName, Database, Op, Options, PackageName, Row, Schema, Value, test_id};
use ferrobase_migrate::{MigrationFile, PackageMigrations};

/// `items` and `gone`, each with a field `title`; each user may write them.
const ITEMS_AND_GONE: &str = r#"{"formatVersion":6,"collections":{
    "items":{"fields":{"title":{"type":"text","required":false}},"indexes":[],"rules":{"read":{},"create":{},"update":{},"delete":{}}},
    "gone":{"fields":{"title":{"type":"text","required":false}},"indexes":[],"rules":{"read":{},"create":{},"update":{},"delete":{}}}}}"#;

/// One collection `items` with a field `title`; each user may write it.
const ITEMS: &str = r#"{"formatVersion":6,"collections":{
    "items":{"fields":{"title":{"type":"text","required":false}},"indexes":[],"rules":{"read":{},"create":{},"update":{},"delete":{}}}}}"#;

const HEADER: &str = "-- ferrobase migration, format 1\n";

fn address(text: &str) -> CollectionName {
    CollectionName::parse(text).unwrap()
}

struct Fx {
    db: Database,
    _dir: tempfile::TempDir,
}

/// `demo` (`items`, `gone`) and `demox` (`items`), each collection registered with `title`, and one audit row of each.
fn open() -> Fx {
    let mut schema = Schema::from_compiled(&PackageName::builtin(), &audit_fixture::core_audit()).unwrap();
    for (name, compiled) in [("demo", ITEMS_AND_GONE), ("demox", ITEMS)] {
        schema.merge(Schema::from_compiled(&PackageName::parse(name).unwrap(), compiled).unwrap()).unwrap();
    }
    let entry = || AuditEntry { fields: vec!["title".into()], parent: None };
    let audited = ["demo/items", "demo/gone", "demox/items"];
    schema.set_audit(AuditSet::new(audited.iter().map(|collection| (address(collection), entry()))));
    schema.validate().unwrap();
    let dir = ferrobase_testlog::private_tempdir();
    let options = Options { durability: ferrobase_data::Durability::Off, ..Options::default() };
    let ddl = support::ddl(&schema);
    let db = Database::open(&dir.path().join("data"), schema, options).unwrap();
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    let writes = vec![insert("demo/items", "d1", "one"), insert("demo/gone", "g1", "gone"), insert("demox/items", "x1", "ex")];
    db.write_as(&Authority::Full, writes).unwrap();
    Fx { db, _dir: dir }
}

fn insert(collection: &str, short: &str, title: &str) -> Op {
    let row: Row = [("id".to_string(), Value::Text(test_id(short))), ("title".to_string(), Value::Text(title.into()))].into();
    Op::Insert { collection: address(collection), row }
}

/// A migration file of `demo` with the static SQL `up_sql` and no down.
fn file(name: &str, up_sql: &str) -> MigrationFile {
    MigrationFile::new(name, format!("{HEADER}-- up\n{up_sql}\n"))
}

fn demo(files: Vec<MigrationFile>) -> PackageMigrations {
    PackageMigrations { package: PackageName::parse("demo").unwrap(), files, private_tables: None }
}

fn seq(conn: &rusqlite::Connection) -> i64 {
    conn.query_row("SELECT value FROM _meta WHERE key = 'seq'", [], |r| r.get(0)).unwrap()
}

/// The `up` of `packages` in a `with_writer` closure: its result, and `_meta.seq` before and after it. The closure path
/// raises after the closure; the numbers here are of the migration transaction alone.
fn migrate(fx: &Fx, packages: Vec<PackageMigrations>) -> (Result<(), String>, i64, i64) {
    fx.db
        .with_writer(move |conn| {
            let before = seq(conn);
            let result = ferrobase_migrate::up(conn, &packages).map(drop).map_err(|error| error.to_string());
            (result, before, seq(conn))
        })
        .unwrap()
}

impl Fx {
    /// The `(collection, record)` of each stored audit row, sorted.
    fn audit_rows(&self) -> Vec<(String, String)> {
        self.db
            .read_for_tests(|conn| {
                let mut statement = conn.prepare("SELECT collection, record FROM audit ORDER BY collection, record")?;
                statement.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect()
            })
            .unwrap()
    }
}

fn row(collection: &str, short: &str) -> (String, String) {
    (collection.to_string(), test_id(short))
}

/// The drop of `demo_gone` deletes the row of `demo/gone` and raises in the migration transaction; the rows of
/// `demo/items` and of `demox/items` (a package whose name starts with `demo`) stay.
#[test]
fn a_migration_that_drops_a_collection_deletes_its_audit_rows_and_raises() {
    let fx = open();
    let all = vec![row("demo/gone", "g1"), row("demo/items", "d1"), row("demox/items", "x1")];
    assert_eq!(fx.audit_rows(), all, "the rows before the migration");
    let (result, before, after) = migrate(&fx, vec![demo(vec![file("0001_drop.sql", "DROP TABLE demo_gone;")])]);
    result.unwrap();
    assert_eq!(fx.audit_rows(), [row("demo/items", "d1"), row("demox/items", "x1")], "only the row of `demo/gone` goes");
    assert!(after > before, "the number moves up in the migration transaction: {before} then {after}");
}

/// The delete is in the migration transaction: a later file that fails rolls back the drop and the delete.
#[test]
fn a_rolled_back_migration_keeps_the_audit_rows() {
    let fx = open();
    let before_rows = fx.audit_rows();
    let files = vec![file("0001_drop.sql", "DROP TABLE demo_gone;"), file("0002_bad.sql", "INSERT INTO demo_missing (id) VALUES ('a');")];
    let (result, before, after) = migrate(&fx, vec![demo(files)]);
    assert!(result.is_err(), "the second file fails");
    assert_eq!(fx.audit_rows(), before_rows, "the rollback keeps each row");
    assert_eq!(after, before, "no raise commits");
}

/// A rename of a collection is a drop of the old name: its rows go (they are not moved to the new name).
#[test]
fn a_migration_that_renames_a_collection_deletes_the_rows_of_the_old_name() {
    let fx = open();
    let (result, ..) = migrate(&fx, vec![demo(vec![file("0001_rename.sql", "ALTER TABLE demo_gone RENAME TO demo_moved;")])]);
    result.unwrap();
    assert_eq!(fx.audit_rows(), [row("demo/items", "d1"), row("demox/items", "x1")]);
}

/// A migration that drops no collection deletes no row and does not raise.
#[test]
fn a_migration_that_drops_no_collection_keeps_the_rows() {
    let fx = open();
    let before_rows = fx.audit_rows();
    let (result, before, after) = migrate(&fx, vec![demo(vec![file("0001_add.sql", "ALTER TABLE demo_items ADD COLUMN extra TEXT;")])]);
    result.unwrap();
    assert_eq!(fx.audit_rows(), before_rows);
    assert_eq!(after, before, "no raise in the migration transaction");
}
