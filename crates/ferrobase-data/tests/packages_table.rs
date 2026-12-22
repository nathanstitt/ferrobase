//! The table of the installed packages (plan 4a-1, Task 9): `record_packages` inserts a new row, updates a row whose version,
//! manifest, schema, source or grants changed, and writes nothing for an equal row. The clock is a `TestClock` that only the test
//! moves.
use std::{sync::Arc, time::Duration};

use ferrobase_data::{Database, Grants, Options, PackageName, PackageRow, Schema, TestClock};

const NOW: i64 = 1_796_860_800_000;

fn schema() -> Schema {
    Schema::from_compiled(
        &PackageName::builtin(),
        r#"{"formatVersion":6,"collections":{"users":{"fields":{},"indexes":[],"rules":{"read":null,"create":null,"update":null,"delete":null}}}}"#,
    )
    .unwrap()
}

fn row(name: &str, version: &str) -> PackageRow {
    PackageRow {
        name: name.to_string(),
        kind: "js".to_string(),
        origin: "app".to_string(),
        version: version.to_string(),
        source: format!(r#"{{"local":"packages/{name}"}}"#),
        manifest: format!(r#"{{"name":"{name}","version":"{version}"}}"#),
        schema: None,
        grants: "{}".to_string(),
        installed_at: 0,
        updated_at: 0,
    }
}

struct Fx {
    db: Database,
    clock: Arc<TestClock>,
    _dir: tempfile::TempDir,
}

fn open() -> Fx {
    let dir = ferrobase_testlog::private_tempdir();
    let clock = Arc::new(TestClock::at(NOW));
    let options = Options { clock: clock.clone(), durability: ferrobase_data::Durability::Off, ..Options::default() };
    let db = Database::open(&dir.path().join("data"), schema(), options).unwrap();
    Fx { db, clock, _dir: dir }
}

/// P1: a new row is inserted; the same rows again write nothing; a new version updates the row and keeps `installed_at`.
#[test]
fn record_inserts_updates_and_keeps() {
    let fx = open();
    assert!(fx.db.package_rows().unwrap().is_empty(), "a new database has an empty _packages");

    assert_eq!(fx.db.record_packages(vec![row("notes", "1.0.0")]).unwrap(), ["notes"]);
    let first = fx.db.package_rows().unwrap();
    assert_eq!(first.len(), 1, "{first:?}");
    assert_eq!((first[0].installed_at, first[0].updated_at), (NOW, NOW));
    assert_eq!(first[0].version, "1.0.0");

    fx.clock.advance(Duration::from_secs(60));
    assert_eq!(fx.db.record_packages(vec![row("notes", "1.0.0")]).unwrap(), Vec::<String>::new());
    assert_eq!(fx.db.package_rows().unwrap(), first, "an equal row is not written");

    assert_eq!(fx.db.record_packages(vec![row("notes", "1.1.0")]).unwrap(), ["notes"]);
    let updated = fx.db.package_rows().unwrap();
    assert_eq!(updated.len(), 1);
    assert_eq!(updated[0].version, "1.1.0");
    assert_eq!(updated[0].installed_at, NOW);
    assert_eq!(updated[0].updated_at, NOW + 60_000);
}

/// G7: a change of `grants` alone is recorded by `record_on` and by `set_grants`; an equal row is not written; a name with
/// no row is not added.
#[test]
fn a_grant_change_is_recorded() {
    let fx = open();
    fx.db.record_packages(vec![row("notes", "1.0.0")]).unwrap();

    fx.clock.advance(Duration::from_secs(1));
    let mut sql = row("notes", "1.0.0");
    sql.grants = r#"{"fetch":[],"sql":true,"listen":[]}"#.to_string();
    assert_eq!(fx.db.record_packages(vec![sql.clone()]).unwrap(), ["notes"]);
    assert_eq!(fx.db.package_rows().unwrap()[0].grants, sql.grants);
    assert_eq!(fx.db.record_packages(vec![sql]).unwrap(), Vec::<String>::new());

    fx.clock.advance(Duration::from_secs(60));
    let fetch = Grants { fetch: vec!["api.example.com".to_string()], sql: false, listen: Vec::new() };
    assert!(fx.db.set_grants("notes", &fetch).unwrap());
    let rows = fx.db.package_rows().unwrap();
    assert_eq!(rows[0].grants, fetch.to_json());
    assert_eq!(rows[0].updated_at, NOW + 61_000);

    assert!(!fx.db.set_grants("ghost", &fetch).unwrap());
    assert_eq!(fx.db.package_rows().unwrap().len(), 1, "no row was added");
}

/// A change of the manifest, of the schema or of the source alone also updates; a stored row that the call lacks stays.
#[test]
fn each_changed_column_updates_and_a_row_that_is_not_given_stays() {
    let fx = open();
    fx.db.record_packages(vec![row("crm", "1.0.0"), row("notes", "1.0.0")]).unwrap();
    fx.clock.advance(Duration::from_secs(1));

    let mut manifest = row("notes", "1.0.0");
    manifest.manifest = r#"{"name":"notes","version":"1.0.0","description":"x"}"#.to_string();
    let mut schema = row("notes", "1.0.0");
    schema.schema = Some("{}".to_string());
    let mut source = row("notes", "1.0.0");
    source.source = r#"{"local":"elsewhere"}"#.to_string();
    for changed in [manifest, schema, source] {
        assert_eq!(fx.db.record_packages(vec![changed.clone()]).unwrap(), ["notes"], "{changed:?}");
    }

    let rows = fx.db.package_rows().unwrap();
    let names: Vec<&str> = rows.iter().map(|row| row.name.as_str()).collect();
    assert_eq!(names, ["crm", "notes"]);
    assert_eq!(rows[0].updated_at, NOW, "the row that was not given did not change");
}
