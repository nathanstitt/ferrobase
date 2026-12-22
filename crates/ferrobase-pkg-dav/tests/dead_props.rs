//! The statements of `_dav_props` on a real database (plan dav-2, Task 7; spec 13.5, spec ruling 13, plan ruling 23): the
//! key has the user, a name of the server is not listed and does not count, and the segment of a collection is found.
//!
//! Test rules: no sleep, no poll, no time bound.
use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt as _;
use std::sync::Arc;

use ferrobase_data::package_scope::{PackageDb, PackageScope};
use ferrobase_data::{Database, Options, PackageAccess, PackageName, Peers, Schema};
use ferrobase_pkg_dav::DECL;
use ferrobase_pkg_dav::dead_props::{DeadProps, MAX_PROPS};
use ferrobase_pkg_dav::xml::{PatchOp, PropName, XmlValue};

/// The database of `dav` with its tables, as the package sees it.
fn db() -> (PackageDb, tempfile::TempDir) {
    let dir = ferrobase_testlog::private_tempdir();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).expect("mode");
    let database = Database::open(&dir.path().join("data"), Schema::default(), Options::default()).expect("open");
    // The binary applies the migration of the package; this test applies its up part on the writer.
    let up = DECL.migrations[0].sql.split("-- down").next().expect("an up part").to_string();
    database.with_writer(move |conn| conn.execute_batch(&up)).expect("writer").expect("the tables of dav");
    let package = PackageName::parse("dav").expect("name");
    let access = Arc::new(PackageAccess::new(BTreeMap::from([(package.clone(), Peers::default())])));
    let scope = PackageScope { package, private_tables: DECL.private_tables.iter().map(|table| (*table).to_string()).collect(), access };
    (PackageDb::new(Arc::new(database), scope), dir)
}

fn set(local: &str, text: &str) -> PatchOp {
    PatchOp::Set(PropName::new("urn:x", local), XmlValue { xml: text.to_string(), lang: None })
}

fn names(props: &[(PropName, XmlValue)]) -> Vec<String> {
    props.iter().map(|(name, _)| name.local.clone()).collect()
}

/// Spec ruling 13: Ann's property is hers; Bob's read of the same resource is empty, and his write is apart.
#[test]
fn a_property_is_private_to_its_user() {
    let (db, _dir) = db();
    assert_eq!(DeadProps::apply(&db, "ann", "drive:r1", &[set("color", "blue")], 1).unwrap()[0].1, 200);
    let ann = DeadProps::get(&db, "ann", "drive:r1").unwrap();
    assert_eq!(ann, [(PropName::new("urn:x", "color"), XmlValue { xml: "blue".to_string(), lang: None })]);
    assert!(DeadProps::get(&db, "bob", "drive:r1").unwrap().is_empty(), "Bob does not see Ann's property");
    assert!(DeadProps::get(&db, "ann", "drive:r2").unwrap().is_empty(), "another resource has none");
    assert_eq!(DeadProps::apply(&db, "bob", "drive:r1", &[set("color", "red")], 2).unwrap()[0].1, 200);
    assert_eq!(DeadProps::get(&db, "ann", "drive:r1").unwrap()[0].1.xml, "blue", "Bob's write does not change Ann's");

    DeadProps::delete_resource(&db, "drive:r1").unwrap();
    assert!(DeadProps::get(&db, "ann", "drive:r1").unwrap().is_empty());
    assert!(DeadProps::get(&db, "bob", "drive:r1").unwrap().is_empty());
}

/// Plan ruling 23: the segment of the server is found, is not listed, and does not count toward the 64; a client cannot
/// set or remove it.
#[test]
fn the_segment_is_the_servers() {
    let (db, _dir) = db();
    DeadProps::set_segment(&db, "ann", "cal:01J", "work-uuid", 1).unwrap();
    assert_eq!(DeadProps::segment_of(&db, "ann", "cal:01J").unwrap().as_deref(), Some("work-uuid"));
    assert_eq!(DeadProps::find_segment(&db, "ann", "cal", "work-uuid").unwrap(), ["cal:01J"]);
    assert!(DeadProps::find_segment(&db, "bob", "cal", "work-uuid").unwrap().is_empty(), "the segment is Ann's");
    assert!(DeadProps::find_segment(&db, "ann", "ca", "work-uuid").unwrap().is_empty(), "the segment is of the entry cal");
    DeadProps::set_segment(&db, "ann", "cal:01K", "work-uuid", 1).unwrap();
    assert_eq!(DeadProps::find_segment(&db, "ann", "cal", "work-uuid").unwrap(), ["cal:01J", "cal:01K"], "each key");
    assert_eq!(DeadProps::segment_of(&db, "bob", "cal:01J").unwrap(), None);
    assert!(DeadProps::get(&db, "ann", "cal:01J").unwrap().is_empty(), "a PROPFIND does not list it");

    let ops: Vec<PatchOp> = (0..MAX_PROPS).map(|index| set(&format!("p{index}"), "v")).collect();
    let statuses = DeadProps::apply(&db, "ann", "cal:01J", &ops, 2).unwrap();
    assert!(statuses.iter().all(|(_, status)| *status == 200), "64 client properties beside the segment: {statuses:?}");
    assert_eq!(names(&DeadProps::get(&db, "ann", "cal:01J").unwrap()).len(), MAX_PROPS);

    let segment = PropName::new("urn:ferrobase:dav", "segment");
    let ops = [PatchOp::Remove(segment.clone()), PatchOp::Set(segment, XmlValue { xml: "x".to_string(), lang: None })];
    let statuses = DeadProps::apply(&db, "ann", "cal:01J", &ops, 3).unwrap();
    assert_eq!(statuses.iter().map(|(_, status)| *status).collect::<Vec<_>>(), [403, 403]);
    assert_eq!(DeadProps::segment_of(&db, "ann", "cal:01J").unwrap().as_deref(), Some("work-uuid"), "it stays");
}

/// Spec 13.5: a failed op writes nothing (all or nothing), and `check` gives the statuses with no write.
#[test]
fn a_failed_request_writes_nothing() {
    let (db, _dir) = db();
    let ops = [set("a", "1"), set("b", &"x".repeat(4097))];
    let checked = DeadProps::check(&db, "ann", "drive:r1", &ops).unwrap();
    assert_eq!(checked.iter().map(|(_, status)| *status).collect::<Vec<_>>(), [424, 507]);
    let applied = DeadProps::apply(&db, "ann", "drive:r1", &ops, 1).unwrap();
    assert_eq!(applied, checked);
    assert!(DeadProps::get(&db, "ann", "drive:r1").unwrap().is_empty());
    let good = [set("a", "1")];
    assert!(DeadProps::check(&db, "ann", "drive:r1", &good).unwrap().iter().all(|(_, status)| *status == 200));
    assert!(DeadProps::get(&db, "ann", "drive:r1").unwrap().is_empty(), "check writes nothing");
}

/// Fix round 1, M6: a name of the server is left out by `get` also when its stored value has the form of a dead value
/// (the segment of a client can be any text).
#[test]
fn a_server_name_with_a_dead_value_form_is_not_listed() {
    let (db, _dir) = db();
    DeadProps::set_segment(&db, "ann", "drive:r1", r#"{"xml":"x","lang":null}"#, 1).unwrap();
    DeadProps::apply(&db, "ann", "drive:r1", &[set("color", "blue")], 1).unwrap();
    assert_eq!(names(&DeadProps::get(&db, "ann", "drive:r1").unwrap()), ["color"]);
}
