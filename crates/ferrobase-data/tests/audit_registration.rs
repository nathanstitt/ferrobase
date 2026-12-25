//! The registrations of the audit log in the data layer (design `docs/specs/2026-12-22-audit-core-design.md`, section 3.3
//! and 5.2): the checks of a registration (`audit_registration`), the cheap check of a parent (controller ruling R-P1), and
//! the install of the provided part of the set on the writer (`Database::install_audit`, plan risk R3).
//!
//! Test rules: no sleep, no time bound, no random input. Each data directory is a private (0700) tempdir.
use crate::support;

use std::collections::BTreeSet;

use ferrobase_data::{
    AuditEntry, AuditInstall, AuditRegistration, AuditSet, Authority, CollectionName, Database, Op, Options, PackageName, Peers, Row,
    Schema, Value, test_id,
};

/// The core: `users` (each signed-in user reads it), `user_groups` (each user but a guest reads it) and `audit`.
const CORE: &str = r#"{"formatVersion":6,"collections":{
    "users":{"fields":{"name":{"type":"text","required":false}},"indexes":[],"rules":{"read":{},"create":null,"update":null,"delete":null}},
    "user_groups":{"fields":{"name":{"type":"text","required":false}},"indexes":[],"rules":{"read":{"_user":{"role":{"_neq":"guest"}}},"create":null,"update":null,"delete":null}},
    "audit":{"fields":{"at":{"type":"date","required":true},"op":{"type":"enum","values":["create","update","delete","event"],"required":true},"collection":{"type":"text","required":false},"record":{"type":"text","required":false},"parent":{"type":"text","required":false},"actor_kind":{"type":"enum","values":["user","system","cli","job"],"required":true},"actor":{"type":"text","required":false},"changes":{"type":"json","required":false},"kind":{"type":"text","required":false},"detail":{"type":"json","required":false},"package":{"type":"text","required":false}},"indexes":[{"fields":["collection","record","at"],"unique":false},{"fields":["collection","parent","at"],"unique":false},{"fields":["at","_seq","collection","op"],"unique":false},{"fields":["collection","at","_seq","id","op"],"unique":false},{"fields":["actor","at","_seq","collection"],"unique":false},{"fields":["kind","at","_seq"],"unique":false}],"rules":{"read":{"_or":[]},"create":null,"update":null,"delete":null}}}}"#;

/// `other/things`, of a peer of `demo`.
const OTHER: &str = r#"{"formatVersion":6,"collections":{
    "things":{"fields":{"name":{"type":"text","required":false}},"indexes":[],"rules":{"read":{"_user":{"role":{"_eq":"member"}}},"create":null,"update":null,"delete":null}}}}"#;

/// `demo/notes` has a narrow read rule (its owner) and a relation of each kind; `demo/open_notes` is read by each user.
/// `demo/projects` (`{}`) and `demo/boards` (`{"_and": []}`) are read by each user, `demo/teams` by a member only.
const DEMO: &str = r#"{"formatVersion":6,"collections":{
    "projects":{"fields":{"name":{"type":"text","required":false}},"indexes":[],"rules":{"read":{},"create":{},"update":{},"delete":{}}},
    "boards":{"fields":{"name":{"type":"text","required":false}},"indexes":[],"rules":{"read":{"_and":[]},"create":null,"update":null,"delete":null}},
    "teams":{"fields":{"name":{"type":"text","required":false}},"indexes":[],"rules":{"read":{"_user":{"role":{"_eq":"member"}}},"create":{},"update":{},"delete":{}}},
    "notes":{"fields":{
        "title":{"type":"text","required":false},
        "secret":{"type":"text","required":false,"read":{"_user":{"role":{"_eq":"admin"}}}},
        "owner":{"type":"relation","target":"users","required":true,"onDelete":"cascade"},
        "group_id":{"type":"relation","target":"user_groups","required":true,"onDelete":"cascade"},
        "project":{"type":"relation","target":"projects","required":true,"onDelete":"cascade"},
        "board":{"type":"relation","target":"boards","required":true,"onDelete":"cascade"},
        "team":{"type":"relation","target":"teams","required":true,"onDelete":"cascade"},
        "loose":{"type":"relation","target":"teams","required":false,"onDelete":"setNull"},
        "guarded":{"type":"relation","target":"teams","required":true,"onDelete":"cascade","read":{"_user":{"role":{"_eq":"admin"}}}},
        "thing":{"type":"relation","target":"other/things","required":true,"onDelete":"cascade"}
    },"indexes":[],"rules":{"read":{"owner":{"_eq":{"_user":"id"}}},"create":null,"update":null,"delete":null}},
    "open_notes":{"fields":{
        "title":{"type":"text","required":false},
        "owner":{"type":"relation","target":"users","required":true,"onDelete":"cascade"}
    },"indexes":[],"rules":{"read":{},"create":null,"update":null,"delete":null}}}}"#;

fn package(name: &str) -> PackageName {
    PackageName::parse(name).unwrap()
}

fn collection(address: &str) -> CollectionName {
    CollectionName::parse(address).unwrap()
}

/// The merged schema of core, `other` and `demo`, with `declared` as the declared audit set.
fn schema_with(declared: AuditSet) -> Schema {
    let mut schema = Schema::from_compiled(&PackageName::builtin(), CORE).unwrap();
    schema.merge(Schema::from_compiled(&package("other"), OTHER).unwrap()).unwrap();
    let peers = Peers { required: BTreeSet::from([package("other")]), optional: BTreeSet::new() };
    schema.merge(Schema::from_compiled_with_peers(&package("demo"), DEMO, &peers).unwrap()).unwrap();
    schema.set_audit(declared);
    schema.validate().unwrap();
    schema
}

fn schema() -> Schema {
    schema_with(AuditSet::default())
}

/// A registration of `demo`.
fn reg(collection: &str, fields: &[&str], parent: Option<&str>) -> AuditRegistration {
    AuditRegistration {
        package: package("demo"),
        collection: collection.to_string(),
        fields: fields.iter().map(|field| (*field).to_string()).collect(),
        redact: Vec::new(),
        parent: parent.map(str::to_string),
        readers: ferrobase_data::AuditReaders::Rule,
    }
}

/// The reason of the refusal of `registrations`, checked as the declared set of `schema()`.
fn refused(registrations: &[AuditRegistration]) -> String {
    match AuditSet::checked(&schema(), registrations) {
        Err(error) => {
            assert_eq!(error.code(), "audit_registration", "{error}");
            error.reason
        }
        Ok(set) => panic!("the registrations were accepted: {set:?}"),
    }
}

/// R1 (spec 3.3, first item): a collection of another package, a built-in collection and a name that is no collection
/// name are refused.
#[test]
fn a_collection_that_the_package_does_not_own_is_refused() {
    assert_eq!(refused(&[reg("things", &["name"], None)]), "the collection \"things\" is not a collection of the package demo");
    assert_eq!(refused(&[reg("users", &["name"], None)]), "the collection \"users\" is not a collection of the package demo");
    assert_eq!(refused(&[reg("other/things", &["name"], None)]), "the collection \"other/things\" is not a collection of the package demo");
    let other = AuditRegistration { package: PackageName::builtin(), ..reg("users", &["name"], None) };
    assert!(refused(&[other]).contains("is not a collection of the package"));
    // The twin: a collection of the package is accepted.
    assert!(AuditSet::checked(&schema(), &[reg("projects", &["name"], None)]).is_ok());
}

/// R2 (spec 3.3, second item): a collection registered two times is refused.
#[test]
fn a_collection_registered_two_times_is_refused() {
    let reason = refused(&[reg("projects", &["name"], None), reg("projects", &["name"], None)]);
    assert_eq!(reason, "the collection demo/projects is registered two times");
}

/// R3 (spec 3.3, third and fourth items): a field that the collection does not have, a system column, a field given two
/// times, a field with a read rule, and a count of fields out of 1 to 64 are refused.
#[test]
fn a_field_that_cannot_be_recorded_is_refused() {
    let one = |fields: &[&str]| refused(&[reg("notes", fields, None)]);
    assert_eq!(one(&["nope"]), "the collection demo/notes has no field \"nope\"");
    assert_eq!(one(&["id"]), "the field \"id\" of demo/notes is a system column");
    assert_eq!(one(&["_seq"]), "the field \"_seq\" of demo/notes is a system column");
    assert_eq!(one(&["_version"]), "the field \"_version\" of demo/notes is a system column");
    assert_eq!(one(&["_doc"]), "the field \"_doc\" of demo/notes is a system column");
    assert_eq!(one(&["title", "title"]), "the field \"title\" of demo/notes is given two times");
    assert_eq!(
        one(&["title", "secret"]),
        "the field \"secret\" of demo/notes has a read rule: an audit row has one read rule for all its values"
    );
    assert_eq!(one(&[]), "the registration of demo/notes names 0 fields; it names 1 to 64");
    let many: Vec<String> = (0..65).map(|index| format!("f{index}")).collect();
    let many: Vec<&str> = many.iter().map(String::as_str).collect();
    assert_eq!(one(&many), "the registration of demo/notes names 65 fields; it names 1 to 64");
    // A control character of a name of server code is escaped in the reason.
    assert_eq!(one(&["a\nb"]), "the collection demo/notes has no field \"a\\nb\"");
    // The twin: the fields that it can record are accepted, in their order.
    let set = AuditSet::checked(&schema(), &[reg("notes", &["title", "owner"], None)]).unwrap();
    assert_eq!(set.get(&collection("demo/notes")).unwrap().fields, ["title", "owner"]);
}

/// X3 (audit-read Task 4): a redacted field that is also recorded, a system column, a field that the collection does
/// not have, a field given two times, and a count of recorded and redacted fields together out of 1 to 64 are refused.
/// A redacted field may have a field read rule, and `fields` may be empty when `redact` is not.
#[test]
fn a_redacted_field_is_checked() {
    let one = |fields: &[&str], redact: &[&str]| {
        let redact = redact.iter().map(|field| (*field).to_string()).collect();
        refused(&[AuditRegistration { redact, ..reg("notes", fields, None) }])
    };
    assert_eq!(one(&["title"], &["title"]), "the field \"title\" of demo/notes is both recorded and redacted");
    assert_eq!(one(&["title"], &["id"]), "the field \"id\" of demo/notes is a system column");
    assert_eq!(one(&["title"], &["_seq"]), "the field \"_seq\" of demo/notes is a system column");
    assert_eq!(one(&["title"], &["nope"]), "the collection demo/notes has no field \"nope\"");
    assert_eq!(one(&["title"], &["secret", "secret"]), "the field \"secret\" of demo/notes is given two times");
    assert_eq!(one(&[], &[]), "the registration of demo/notes names 0 fields; it names 1 to 64");
    let many: Vec<String> = (0..64).map(|index| format!("f{index}")).collect();
    let many: Vec<&str> = many.iter().map(String::as_str).collect();
    assert_eq!(one(&["title"], &many), "the registration of demo/notes names 65 fields; it names 1 to 64");
    // The twins: a redacted field with a read rule, also with no recorded field, is accepted, in its order.
    for fields in [&["title"][..], &[]] {
        let registration = AuditRegistration { redact: vec!["secret".into(), "owner".into()], ..reg("notes", fields, None) };
        let set = AuditSet::checked(&schema(), &[registration]).unwrap();
        let entry = set.get(&collection("demo/notes")).unwrap();
        assert_eq!(entry.fields, fields);
        assert_eq!(entry.redact, ["secret", "owner"]);
    }
}

/// X4 (audit-read Task 4, fix round 1): each reader of a row reads its `parent` column, so a parent that is redacted or
/// that has a field read rule is refused.
#[test]
fn a_parent_that_hides_its_value_is_refused() {
    let redacted = AuditRegistration { redact: vec!["team".into()], ..reg("notes", &["title"], Some("team")) };
    assert_eq!(refused(&[redacted]), "the parent \"team\" of demo/notes is redacted: each reader of a row reads its parent");
    assert_eq!(
        refused(&[reg("notes", &["title"], Some("guarded"))]),
        "the parent \"guarded\" of demo/notes has a read rule: each reader of a row reads its parent"
    );
    // The twins: the same parent with no redact, and a redacted field that is not the parent, are accepted.
    assert!(AuditSet::checked(&schema(), &[reg("notes", &["title"], Some("team"))]).is_ok());
    let other = AuditRegistration { redact: vec!["guarded".into()], ..reg("notes", &["title"], Some("team")) };
    assert!(AuditSet::checked(&schema(), &[other]).is_ok());
}

/// R4 (spec 3.3, fifth item): a parent that is not a field, not a relation, not required, or that points to a collection
/// of another package is refused.
#[test]
fn a_parent_that_is_not_a_required_relation_of_the_package_or_core_is_refused() {
    let parent = |field: &str| refused(&[reg("notes", &["title"], Some(field))]);
    let not = |field: &str| format!("the parent \"{field}\" of demo/notes is not a required relation field");
    assert_eq!(parent("nope"), not("nope"));
    assert_eq!(parent("title"), not("title"));
    assert_eq!(parent("loose"), not("loose"));
    assert_eq!(
        parent("thing"),
        "the parent \"thing\" of demo/notes points to other/things of another package; a parent points to its own package or the core"
    );
}

/// R5 (controller ruling R-P1, refused side): a parent whose target each signed-in user reads (`{}`, `{"_and": []}`), on
/// a collection with a narrower read rule, is refused: a target of the same package and a built-in one.
#[test]
fn a_parent_wider_than_its_record_by_the_cheap_check_is_refused() {
    let wider = |field: &str, target: &str| {
        format!("the parent \"{field}\" of demo/notes is wider than the record: each signed-in user reads {target}")
    };
    assert_eq!(refused(&[reg("notes", &["title"], Some("project"))]), wider("project", "demo/projects"));
    assert_eq!(refused(&[reg("notes", &["title"], Some("board"))]), wider("board", "demo/boards"));
    assert_eq!(refused(&[reg("notes", &["title"], Some("owner"))]), wider("owner", "users"));
}

/// R6 (controller ruling R-P1, accepted side): a parent whose target has a conditional read rule is accepted (the cheap
/// check proves nothing), and so is a parent of a collection that each user reads, as its target.
#[test]
fn a_parent_that_the_cheap_check_does_not_prove_wider_is_accepted() {
    let set = AuditSet::checked(
        &schema(),
        &[
            reg("notes", &["title"], Some("group_id")),
            AuditRegistration { collection: "open_notes".into(), ..reg("x", &["title"], Some("owner")) },
        ],
    )
    .unwrap();
    assert_eq!(
        set.get(&collection("demo/notes")),
        Some(&AuditEntry {
            fields: vec!["title".into()],
            redact: Vec::new(),
            parent: Some("group_id".into()),
            readers: ferrobase_data::AuditReaders::Rule
        })
    );
    assert_eq!(set.get(&collection("demo/open_notes")).and_then(|entry| entry.parent.clone()), Some("owner".into()));
    assert!(AuditSet::checked(&schema(), &[reg("notes", &["title"], Some("team"))]).is_ok());
}

/// R7: the provided part (`Schema::audit_with`) keeps the declared part, refuses a collection of the declared part, and
/// leaves out the provided part of the schema that it starts from.
#[test]
fn audit_with_replaces_the_provided_part_only() {
    let declared = AuditSet::checked(&schema(), &[reg("teams", &["name"], None)]).unwrap();
    let mut schema = schema_with(declared.clone());
    let first = schema.audit_with(&[reg("projects", &["name"], None)], 1).unwrap();
    assert_eq!(addresses(&first), ["demo/projects", "demo/teams"]);
    assert_eq!((first.declared(), first.stamp()), (declared, 1));
    schema.set_audit(first);
    let second = schema.audit_with(&[reg("boards", &["name"], None)], 2).unwrap();
    assert_eq!((addresses(&second), second.stamp()), (vec!["demo/boards".to_string(), "demo/teams".to_string()], 2));
    let error = schema.audit_with(&[reg("teams", &["name"], None)], 3).unwrap_err();
    assert_eq!(error.reason, "the collection demo/teams is registered two times");
}

fn addresses(set: &AuditSet) -> Vec<String> {
    set.iter().map(|(name, _)| name.to_string()).collect()
}

/// The database of the install tests: `demo/teams` is declared (as by a Rust package), nothing is provided.
fn open() -> (Database, tempfile::TempDir) {
    let dir = ferrobase_testlog::private_tempdir();
    let declared = AuditSet::checked(&schema(), &[reg("teams", &["name"], None)]).unwrap();
    let options = Options { durability: ferrobase_data::Durability::Off, ..Options::default() };
    let db = Database::open(&dir.path().join("data"), schema_with(declared.clone()), options).unwrap();
    let ddl = support::ddl(&schema_with(declared));
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    (db, dir)
}

/// Inserts the row `short` of `address` with a name and gives the count of the audit rows of that record.
fn insert_and_count(db: &Database, address: &str, short: &str) -> i64 {
    let row: Row = [("id".to_string(), Value::Text(test_id(short))), ("name".to_string(), Value::Text("n".into()))].into();
    db.write_as(&Authority::Full, vec![Op::Insert { collection: collection(address), row }]).unwrap();
    let record = test_id(short);
    db.with_writer(move |conn| conn.query_row("SELECT count(*) FROM audit WHERE record = ?1", [record], |r| r.get(0)).unwrap()).unwrap()
}

/// R8 (plan risk R3): the writer reads the set of its own schema at each batch. A write before the install of an entry
/// uses the old set (no row); after it, the new one (a row). After an install that drops the entry, a write writes no
/// row. The declared part stays through each install, and the served schema has the set of the writer.
#[test]
fn an_install_changes_the_set_of_the_next_batches_only() {
    let (db, _dir) = open();
    assert_eq!(insert_and_count(&db, "demo/projects", "p1"), 0, "before the install, projects is not recorded");

    assert_eq!(db.install_audit(vec![reg("projects", &["name"], None)], 1).unwrap(), AuditInstall::Installed);
    assert_eq!(addresses(db.schema().audit()), ["demo/projects", "demo/teams"]);
    assert_eq!(insert_and_count(&db, "demo/projects", "p2"), 1, "after the install, a write of projects writes its row");

    assert_eq!(db.install_audit(Vec::new(), 2).unwrap(), AuditInstall::Installed);
    assert_eq!(addresses(db.schema().audit()), ["demo/teams"]);
    assert_eq!(insert_and_count(&db, "demo/projects", "p3"), 0, "after the install that drops it, no row");
    assert_eq!(insert_and_count(&db, "demo/teams", "t1"), 1, "the declared part stays");
}

/// R9: an install with an entry that the writer refuses changes nothing: `audit_registration`, and the set stays.
#[test]
fn a_refused_install_keeps_the_set() {
    let (db, _dir) = open();
    db.install_audit(vec![reg("projects", &["name"], None)], 1).unwrap();

    let error = db.install_audit(vec![reg("boards", &["name"], None), reg("projects", &["nope"], None)], 2).unwrap_err();

    assert_eq!(
        (error.code, error.message.as_str()),
        ("audit_registration", "audit_registration: the collection demo/projects has no field \"nope\"")
    );
    assert_eq!(addresses(db.schema().audit()), ["demo/projects", "demo/teams"]);
    assert_eq!(insert_and_count(&db, "demo/boards", "b1"), 0);
    assert_eq!(insert_and_count(&db, "demo/projects", "p1"), 1);
}

/// R10 (fix round 1 of Task 4): installs can arrive out of order. A follower that read an old pool can queue its install
/// behind the hold of an operation that installed the set of a newer generation. An install with an older stamp changes
/// nothing and answers `false`: the newer set stays. An install with the same stamp, or a newer one, replaces it.
#[test]
fn an_install_of_an_older_generation_keeps_the_newer_set() {
    let (db, _dir) = open();
    assert_eq!(db.install_audit(vec![reg("projects", &["name"], None)], 2).unwrap(), AuditInstall::Installed);

    let installed = db.install_audit(vec![reg("boards", &["name"], None)], 1).unwrap();

    assert_eq!(installed, AuditInstall::Stale, "an older install is stale");
    assert_eq!(
        (addresses(db.schema().audit()), db.schema().audit().stamp()),
        (vec!["demo/projects".to_string(), "demo/teams".to_string()], 2)
    );
    assert_eq!(insert_and_count(&db, "demo/boards", "b1"), 0, "the older set is not installed");
    assert_eq!(insert_and_count(&db, "demo/projects", "p1"), 1, "the newer set stays");

    assert_eq!(db.install_audit(vec![reg("boards", &["name"], None)], 2).unwrap(), AuditInstall::Installed, "the same stamp installs");
    assert_eq!(addresses(db.schema().audit()), ["demo/boards", "demo/teams"]);
}

/// R11 (CI fix 5): an install that reaches the writer after its orderly stop (a stop of the server at once after a swap)
/// answers `Stopped`, not `server_busy`: no batch reads a set any more. A writer that died still refuses with
/// `server_busy`.
#[test]
fn an_install_after_the_stop_of_the_writer_answers_stopped() {
    let (db, _dir) = open();
    db.close().unwrap();
    assert_eq!(db.install_audit(vec![reg("projects", &["name"], None)], 1).unwrap(), AuditInstall::Stopped);

    let (died, _dir) = open();
    died.kill_writer_for_tests();
    let error = died.install_audit(vec![reg("projects", &["name"], None)], 1).unwrap_err();
    assert_eq!(error.code, "server_busy", "{error:?}");
}
