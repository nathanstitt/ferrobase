//! The read rule of the audit log in the data layer (design `docs/specs/2026-12-22-audit-core-design.md`, section 5):
//! the node `{"_auditTarget": {}}`, its SQL compile from the audit set, its dependencies, and its refusal in any other
//! place.
//!
//! `demo/shared` is the model of fbtest `shared`: a member of the group (`_exists` on `group_members`) reads a row; its
//! parent is `group_id` (into `user_groups`, which each user but a guest reads). `demo/chain` reads the same membership
//! through a join step (`_through`). `demo/memo` (each user reads it) has no parent. Carol is in the group `g1`, bob is
//! not, dave is a superuser. `demo/sealed` is read by no user (the read rule `{"_or": []}`). Ann has the role `admin`, the
//! manager role of the sets with managers ([`managed`]), and is in no group.
//!
//! Test rules: no sleep, no time bound, no random input. Each data directory is a private (0700) tempdir.
use crate::support;

use std::collections::BTreeSet;

use ferrobase_data::{
    AuditEntry, AuditInstall, AuditReaders, AuditRegistration, AuditSet, Authority, CollectionName, Database, Exists, Op, Operand, Options,
    PackageName, Row, RowId, RowRule, RuleTree, Schema, SchemaError, SessionKindValue, SessionValues, User, Value, condition_from_str,
    test_id,
};

/// The core: `users` (with `superuser`), `user_groups`, `group_members` and `audit` with its read rule.
const CORE: &str = r#"{"formatVersion":7,"collections":{
    "users":{"fields":{"name":{"type":"text","required":false},"superuser":{"type":"bool","required":true,"default":false}},"indexes":[],"rules":{"read":{},"create":null,"update":null,"delete":null}},
    "user_groups":{"fields":{"name":{"type":"text","required":false}},"indexes":[],"rules":{"read":{"_user":{"role":{"_neq":"guest"}}},"create":null,"update":null,"delete":null}},
    "group_members":{"fields":{"group_id":{"type":"relation","target":"user_groups","onDelete":"cascade","required":true},"user":{"type":"relation","target":"users","onDelete":"cascade","required":true}},"indexes":[],"rules":{"read":{"_user":{"role":{"_neq":"guest"}}},"create":null,"update":null,"delete":null}},
    "audit":{"fields":{"at":{"type":"date","required":true},"op":{"type":"enum","values":["create","update","delete","event"],"required":true},"collection":{"type":"text","required":false},"record":{"type":"text","required":false},"parent":{"type":"text","required":false},"actor_kind":{"type":"enum","values":["user","system","cli","job"],"required":true},"actor":{"type":"text","required":false},"changes":{"type":"json","required":false},"kind":{"type":"text","required":false},"detail":{"type":"json","required":false},"package":{"type":"text","required":false}},"indexes":[{"fields":["collection","record","at"],"unique":false},{"fields":["collection","parent","at"],"unique":false},{"fields":["at","_seq","collection","op"],"unique":false},{"fields":["collection","at","_seq","id","op"],"unique":false},{"fields":["actor","at","_seq","collection"],"unique":false},{"fields":["kind","at","_seq"],"unique":false}],"rules":{"read":{"_auditTarget":{}},"create":null,"update":null,"delete":null}}}}"#;

const MEMBER: &str =
    r#"{"_exists":{"_collection":"ferrobase/group_members","_on":{"group_id":{"_field":"group_id"},"user":{"_user":"id"}}}}"#;

const THROUGH: &str = r#"{"_exists":{"_collection":"ferrobase/user_groups","_on":{"id":{"_field":"group_id"}},"_through":{"_collection":"ferrobase/group_members","_on":{"group_id":{"_other":"id"},"user":{"_user":"id"}}}}}"#;

fn demo() -> String {
    let collection = |read: &str| {
        format!(
            r#"{{"fields":{{"title":{{"type":"text","required":false}},"group_id":{{"type":"relation","target":"user_groups","required":true,"onDelete":"cascade"}}}},"indexes":[],"rules":{{"read":{read},"create":null,"update":null,"delete":null}}}}"#
        )
    };
    format!(
        r#"{{"formatVersion":7,"collections":{{"shared":{},"chain":{},"memo":{},"loose":{},"sealed":{}}}}}"#,
        collection(MEMBER),
        collection(THROUGH),
        collection("{}"),
        collection("{}"),
        collection(r#"{"_or":[]}"#)
    )
}

fn name(address: &str) -> CollectionName {
    CollectionName::parse(address).unwrap()
}

fn entry(parent: Option<&str>) -> AuditEntry {
    AuditEntry { fields: vec!["title".into()], redact: Vec::new(), parent: parent.map(str::to_string), readers: AuditReaders::Rule }
}

/// The set of the tests: `shared` and `chain` (parent `group_id`) and `memo` (no parent). `loose` is not registered.
pub(crate) fn set() -> AuditSet {
    AuditSet::new([
        (name("demo/shared"), entry(Some("group_id"))),
        (name("demo/chain"), entry(Some("group_id"))),
        (name("demo/memo"), entry(None)),
    ])
}

pub(crate) fn schema_with(audit: AuditSet) -> Schema {
    let mut schema = Schema::from_compiled(&PackageName::builtin(), CORE).unwrap();
    schema.merge(Schema::from_compiled(&PackageName::parse("demo").unwrap(), &demo()).unwrap()).unwrap();
    schema.set_audit(audit);
    schema.validate().unwrap();
    schema
}

pub(crate) fn user(short: &str) -> User {
    ferrobase_data::test_user(test_id(short), "member")
}

fn row(pairs: &[(&str, Value)], id: &str) -> Row {
    let mut row: Row = pairs.iter().map(|(key, value)| ((*key).to_string(), value.clone())).collect();
    row.insert("id".into(), Value::Text(test_id(id)));
    row
}

fn text(value: &str) -> Value {
    Value::Text(value.into())
}

fn insert(collection: &str, id: &str, pairs: &[(&str, Value)]) -> Op {
    Op::Insert { collection: name(collection), row: row(pairs, id) }
}

/// The database of the module doc, with the set `audit`: the group `g1` with carol, dave a superuser, the rows `s1` of
/// `shared`, `c1` of `chain` and `o1` of `memo`, each written with full authority.
pub(crate) fn open(audit: AuditSet) -> (Database, tempfile::TempDir) {
    let dir = ferrobase_testlog::private_tempdir();
    let options = Options { durability: ferrobase_data::Durability::Off, ..Options::default() };
    let db = Database::open(&dir.path().join("data"), schema_with(audit.clone()), options).unwrap();
    let ddl = support::ddl(&schema_with(audit));
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    let ops = vec![
        insert("users", "carol", &[]),
        insert("users", "bob", &[]),
        insert("users", "dave", &[("superuser", Value::Bool(true))]),
        insert("users", "ann", &[]),
        insert("user_groups", "g1", &[("name", text("one"))]),
        insert("group_members", "m1", &[("group_id", text(&test_id("g1"))), ("user", text(&test_id("carol")))]),
    ];
    db.write_as(&Authority::Full, ops).unwrap();
    let group = || ("group_id", text(&test_id("g1")));
    let ops = vec![
        insert("demo/shared", "s1", &[("title", text("s")), group()]),
        insert("demo/chain", "c1", &[("title", text("c")), group()]),
        insert("demo/memo", "o1", &[("title", text("o")), group()]),
        insert("demo/sealed", "x1", &[("title", text("x")), group()]),
    ];
    db.write_as(&Authority::Full, ops).unwrap();
    (db, dir)
}

/// The records of the audit rows of `collection` that `user` reads, by a sync query, sorted.
fn read(db: &Database, user: &User, collection: &str) -> Vec<String> {
    let filter = condition_from_str(&format!(r#"{{"collection":{{"_eq":"{collection}"}}}}"#)).unwrap();
    let mut records: Vec<String> = db.query(user, &name("audit"), Some(&filter)).unwrap().rows.iter().map(record).collect();
    records.sort();
    records
}

fn record(row: &Row) -> String {
    match row.get("record") {
        Some(Value::Text(record)) => record.clone(),
        other => panic!("an audit row has a record: {other:?}"),
    }
}

/// The records of the stored audit rows (full authority), sorted, for a check that a row exists.
fn all(db: &Database, collection: &str) -> Vec<String> {
    let filter = condition_from_str(&format!(r#"{{"collection":{{"_eq":"{collection}"}}}}"#)).unwrap();
    let mut records: Vec<String> =
        db.find_records(&Authority::Full, &name("audit"), Some(&filter), &[], None).unwrap().iter().map(record).collect();
    records.sort();
    records
}

/// A member of the group (through `_exists`) reads the rows of a record of the group; a user outside it does not; a
/// superuser reads all.
#[test]
fn the_rows_of_a_record_follow_its_read_rule_and_a_superuser_reads_all() {
    let (db, _dir) = open(set());
    assert_eq!(all(&db, "demo/shared"), [test_id("s1")], "the row exists");
    assert_eq!(read(&db, &user("carol"), "demo/shared"), [test_id("s1")]);
    assert_eq!(read(&db, &user("bob"), "demo/shared"), Vec::<String>::new());
    assert_eq!(read(&db, &user("dave"), "demo/shared"), [test_id("s1")]);
}

/// The read rule of a registered collection with a join step (`_through`) compiles inside the branch.
#[test]
fn a_target_rule_with_a_join_step_compiles_in_its_branch() {
    let (db, _dir) = open(set());
    assert_eq!(read(&db, &user("carol"), "demo/chain"), [test_id("c1")]);
    assert_eq!(read(&db, &user("bob"), "demo/chain"), Vec::<String>::new());
}

/// A deleted record with a parent: each reader of the parent row reads its rows (bob too). With no parent: only a
/// superuser.
#[test]
fn the_rows_of_a_deleted_record_follow_the_parent_or_only_a_superuser_reads_them() {
    let (db, _dir) = open(set());
    let delete = |collection: &str, id: &str| Op::Delete { collection: name(collection), id: RowId::from(test_id(id).as_str()) };
    db.write_as(&Authority::Full, vec![delete("demo/shared", "s1"), delete("demo/memo", "o1")]).unwrap();
    let twice = |id: &str| vec![test_id(id), test_id(id)];
    assert_eq!(read(&db, &user("bob"), "demo/shared"), twice("s1"), "the parent group is read by each member");
    assert_eq!(read(&db, &user("bob"), "demo/memo"), Vec::<String>::new(), "no parent: a superuser only");
    assert_eq!(read(&db, &user("dave"), "demo/memo"), twice("o1"));
}

/// A collection that is no longer registered has no branch: only a superuser reads its rows. `loose` is provided (as by a
/// JS package) while `l1` is written, then the next install drops it.
#[test]
fn a_collection_that_is_no_longer_registered_is_read_by_a_superuser_only() {
    let (db, _dir) = open(set());
    let loose = AuditRegistration {
        package: PackageName::parse("demo").unwrap(),
        collection: "loose".into(),
        fields: vec!["title".into()],
        redact: Vec::new(),
        parent: None,
        readers: AuditReaders::Rule,
    };
    assert_eq!(db.install_audit(vec![loose], 1).unwrap(), AuditInstall::Installed);
    db.write_as(&Authority::Full, vec![insert("demo/loose", "l1", &[("title", text("l")), ("group_id", text(&test_id("g1")))])]).unwrap();
    assert_eq!(read(&db, &user("bob"), "demo/loose"), [test_id("l1")], "registered: each user reads loose");

    assert_eq!(db.install_audit(Vec::new(), 2).unwrap(), AuditInstall::Installed);

    assert_eq!(all(&db, "demo/loose"), [test_id("l1")], "the row stays");
    assert_eq!(read(&db, &user("bob"), "demo/loose"), Vec::<String>::new());
    assert_eq!(read(&db, &user("dave"), "demo/loose"), [test_id("l1")]);
}

/// A server read with the authority of a user (`db.as(user)` of server code) applies the same rule.
#[test]
fn a_server_read_as_a_user_applies_the_rule() {
    let (db, _dir) = open(set());
    let shared = condition_from_str(r#"{"collection":{"_eq":"demo/shared"}}"#).unwrap();
    let server_read = |who: &str| -> Vec<String> {
        let authority = Authority::User(user(who));
        db.find_records(&authority, &name("audit"), Some(&shared), &[], None).unwrap().iter().map(record).collect()
    };
    assert_eq!(server_read("carol"), [test_id("s1")]);
    assert_eq!(server_read("bob"), Vec::<String>::new());
    let stored = db.find_records(&Authority::Full, &name("audit"), Some(&shared), &[], None).unwrap();
    let id = match stored[0].get("id") {
        Some(Value::Text(id)) => RowId::from(id.as_str()),
        other => panic!("an audit row has an id: {other:?}"),
    };
    assert!(db.get_record(&Authority::User(user("carol")), &name("audit"), &id).unwrap().is_some());
    assert!(db.get_record(&Authority::User(user("bob")), &name("audit"), &id).unwrap().is_none(), "a get as bob");
}

/// The compiled SQL binds each value (no collection address in the text) and gives each `exists` alias once: the
/// superuser branch and the `exists` of each target rule take their own numbers.
#[test]
fn the_compiled_rule_binds_each_value_and_gives_each_alias_once() {
    let schema = schema_with(set());
    let rule = schema.collections[&name("audit")].rules.read.clone().unwrap();
    let (sql, params) = rule.to_sql(&schema, &name("audit"), &user("carol"));
    for address in ["demo/shared", "demo/chain", "demo/memo"] {
        assert!(!sql.contains(address), "{sql}");
        assert!(params.contains(&ferrobase_data::Scalar::Text(address.into())), "{params:?}");
    }
    assert!(!sql.contains(&test_id("carol")), "{sql}");
    let aliases: Vec<&str> =
        sql.split(" AS ").skip(1).filter_map(|rest| rest.split([' ', ')']).next()).filter(|a| a.starts_with('o')).collect();
    let unique: BTreeSet<&str> = aliases.iter().copied().collect();
    assert_eq!(aliases.len(), unique.len(), "each alias once: {aliases:?} in {sql}");
    // The superuser branch (1), the rule of chain (2: a join step) and the rule of shared (1); the parent rules are pure.
    assert_eq!(aliases.len(), 4, "{aliases:?} in {sql}");
}

/// A target rule that does not compile gives no branch for its collection: the rule of `shared` names a collection that
/// the schema does not have (as a schema that changed under a set would). The superuser branch and the branches of the
/// other collections stay.
#[test]
fn a_target_rule_that_does_not_compile_gives_no_branch() {
    let schema = schema_with(set());
    let audit = schema.collections[&name("audit")].rules.read.clone().unwrap();
    let (twin, _) = audit.to_sql(&schema, &name("audit"), &user("carol"));
    assert!(twin.contains("\"demo_shared\""), "the twin: a rule that compiles has its branch: {twin}");

    let mut broken = schema.clone();
    let gone = Exists { collection: name("demo/gone"), pairs: vec![("id".into(), Operand::Field("id".into()))], through: None };
    broken.collections.get_mut(&name("demo/shared")).unwrap().rules.read = Some(RowRule::new(RuleTree::Exists(gone)));
    let (sql, _) = audit.to_sql(&broken, &name("audit"), &user("carol"));
    assert!(!sql.contains("\"demo_shared\""), "no branch reads shared: {sql}");
    assert!(sql.contains("\"demo_chain\"") && sql.contains("\"users\""), "the other branches stay: {sql}");
}

/// `_auditTarget` is refused in a package schema, on a core collection other than `audit`, in a rule other than the
/// read rule, with a body other than `{}`, and in a filter.
#[test]
fn the_audit_target_node_is_refused_outside_the_read_rule_of_audit() {
    let place = "\"_auditTarget\" is allowed only in the read rule of the built-in collection audit";
    let package = r#"{"formatVersion":7,"collections":{"notes":{"fields":{},"indexes":[],"rules":{"read":{"_auditTarget":{}},"create":null,"update":null,"delete":null}}}}"#;
    let message = |error: SchemaError| error.to_string();
    let error = Schema::from_compiled(&PackageName::parse("demo").unwrap(), package).unwrap_err();
    assert!(message(error).contains(place), "a package schema");
    let nested = package.replace(r#"{"_auditTarget":{}}"#, r#"{"_or":[{"_auditTarget":{}},{}]}"#);
    let error = Schema::from_compiled(&PackageName::parse("demo").unwrap(), &nested).unwrap_err();
    assert!(message(error).contains(place), "nested in a package rule");
    let core_other = CORE.replace(
        r#""rules":{"read":{"_user":{"role":{"_neq":"guest"}}},"create":null,"update":null,"delete":null}},
    "group_members""#,
        r#""rules":{"read":{"_auditTarget":{}},"create":null,"update":null,"delete":null}},
    "group_members""#,
    );
    assert_ne!(core_other, CORE);
    let error = Schema::from_compiled(&PackageName::builtin(), &core_other).unwrap_err();
    assert!(message(error).contains(place), "a core collection other than audit");
    let other_rule = CORE.replace(
        r#""rules":{"read":{"_auditTarget":{}},"create":null"#,
        r#""rules":{"read":{"_auditTarget":{}},"create":{"_auditTarget":{}}"#,
    );
    assert_ne!(other_rule, CORE);
    let error = Schema::from_compiled(&PackageName::builtin(), &other_rule).unwrap_err();
    assert!(message(error).contains(place), "a create rule of audit");
    let body = CORE.replace(r#"{"_auditTarget":{}}"#, r#"{"_auditTarget":{"a":1}}"#);
    let error = Schema::from_compiled(&PackageName::builtin(), &body).unwrap_err();
    assert!(message(error).contains("\"_auditTarget\" takes {}"), "a body other than {{}}");
    assert_eq!(condition_from_str(r#"{"_auditTarget":{}}"#).unwrap_err(), "a filter or a field rule cannot use \"_auditTarget\"");
    // The twin: the read rule of the built-in `audit` takes it.
    assert!(Schema::from_compiled(&PackageName::builtin(), CORE).is_ok());
}

/// The dependencies of the rule: `users` and, for each registered collection, its table, the table of its parent and
/// the tables of their rules. `audit` is a dependent of each of them, and of none other.
#[test]
fn the_dependencies_of_the_rule_come_from_the_set_and_users() {
    let schema = schema_with(set());
    let audit = name("audit");
    let expected: BTreeSet<CollectionName> =
        ["users", "demo/shared", "demo/chain", "demo/memo", "user_groups", "group_members"].into_iter().map(name).collect();
    assert_eq!(schema.read_dependencies(&audit), expected);
    assert!(schema.dependents_of(&name("demo/memo")).contains(&audit));
    assert!(!schema.dependents_of(&name("demo/loose")).contains(&audit), "loose is not registered");
    assert!(schema.is_dependent(&audit));
    let scope: BTreeSet<CollectionName> = ["users", "demo/shared", "user_groups", "group_members"].into_iter().map(name).collect();
    assert_eq!(schema.audit_scope("demo/shared"), scope);
    let memo: BTreeSet<CollectionName> = ["users", "demo/memo"].into_iter().map(name).collect();
    assert_eq!(schema.audit_scope("demo/memo"), memo);
    let unknown: BTreeSet<CollectionName> = ["users"].into_iter().map(name).collect();
    assert_eq!(schema.audit_scope("demo/loose"), unknown, "not registered: only the superuser branch");
    assert_eq!(schema.audit_scope("not an address"), unknown);
}

/// The sets with managers (audit-read Task 1): `shared` (parent `group_id`) and `sealed` (no parent) with
/// `readers: managers`, `chain` and `memo` with the default `rule`, and `managers` as the roles of a manager.
fn managed(managers: &[&str]) -> AuditSet {
    let with = |readers, parent: Option<&str>| AuditEntry { readers, ..entry(parent) };
    AuditSet::new([
        (name("demo/shared"), with(AuditReaders::Managers, Some("group_id"))),
        (name("demo/sealed"), with(AuditReaders::Managers, None)),
        (name("demo/chain"), entry(Some("group_id"))),
        (name("demo/memo"), entry(None)),
    ])
    .with_managers(managers.iter().map(ToString::to_string).collect())
}

/// Ann: the role `admin`, in no group.
fn ann() -> User {
    ferrobase_data::test_user(test_id("ann"), "admin")
}

fn delete(collection: &str, id: &str) -> Op {
    Op::Delete { collection: name(collection), id: RowId::from(test_id(id).as_str()) }
}

/// M1: a manager reads each row of a `managers` collection whose record the manager cannot read (ann is not in the
/// group of `s1`; nobody reads `x1`), and still after the delete of the record, with a parent (`shared`) and with none
/// (`sealed`).
#[test]
fn a_manager_reads_the_rows_of_a_managers_collection_also_after_the_delete() {
    let (db, _dir) = open(managed(&["admin"]));
    assert_eq!(read(&db, &ann(), "demo/shared"), [test_id("s1")]);
    assert_eq!(read(&db, &ann(), "demo/sealed"), [test_id("x1")]);
    db.write_as(&Authority::Full, vec![delete("demo/shared", "s1"), delete("demo/sealed", "x1")]).unwrap();
    let twice = |id: &str| vec![test_id(id), test_id(id)];
    assert_eq!(read(&db, &ann(), "demo/shared"), twice("s1"));
    assert_eq!(read(&db, &ann(), "demo/sealed"), twice("x1"), "no parent and no record: the manager branch alone");
    assert_eq!(read(&db, &user("bob"), "demo/sealed"), Vec::<String>::new(), "no parent: a member reads none");
}

/// M2: a manager reads no row of a `rule` collection whose record the manager cannot read.
#[test]
fn a_manager_reads_nothing_of_a_rule_collection_that_the_manager_cannot_read() {
    let (db, _dir) = open(managed(&["admin"]));
    assert_eq!(all(&db, "demo/chain"), [test_id("c1")], "the row exists");
    assert_eq!(read(&db, &ann(), "demo/chain"), Vec::<String>::new());
    assert_eq!(read(&db, &user("carol"), "demo/chain"), [test_id("c1")], "the twin: a member of the group reads it");
}

/// M3: a user who is not a manager reads a row of a `managers` collection by the record rule only; with no manager
/// role in the set, an `admin` is no manager either.
#[test]
fn a_user_who_is_not_a_manager_reads_by_the_record_rule_only() {
    let (db, _dir) = open(managed(&["admin"]));
    assert_eq!(read(&db, &user("bob"), "demo/shared"), Vec::<String>::new(), "bob is not in the group");
    assert_eq!(read(&db, &user("carol"), "demo/shared"), [test_id("s1")], "carol is in the group");
    assert_eq!(read(&db, &user("bob"), "demo/sealed"), Vec::<String>::new());
    let owner = ferrobase_data::test_user(test_id("bob"), "owner");
    assert_eq!(read(&db, &owner, "demo/sealed"), Vec::<String>::new(), "a role that is not a manager role");

    let (db, _dir) = open(managed(&[]));
    assert_eq!(read(&db, &ann(), "demo/shared"), Vec::<String>::new(), "no manager roles: no manager branch");
    assert_eq!(read(&db, &ann(), "demo/sealed"), Vec::<String>::new());
}

/// M4: the manager branch binds the address and the roles (one JSON list, `json_each`); with no manager role there is
/// no branch, and a collection with `rule` has none.
#[test]
fn the_manager_branch_binds_its_values_and_is_absent_with_no_roles() {
    let schema = schema_with(managed(&["admin", "boss"]));
    let rule = schema.collections[&name("audit")].rules.read.clone().unwrap();
    let (sql, params) = rule.to_sql(&schema, &name("audit"), &ann());
    assert!(!sql.contains("admin") && !sql.contains("boss"), "{sql}");
    assert!(params.contains(&ferrobase_data::Scalar::Text(r#"["admin","boss"]"#.into())), "{params:?}");
    assert_eq!(sql.matches("json_each(?)").count(), 3, "shared, sealed and the events with no collection: {sql}");
    let schema = schema_with(managed(&[]));
    let (sql, _) = rule.to_sql(&schema, &name("audit"), &ann());
    assert!(!sql.contains("json_each"), "{sql}");
}

/// `who` with the role `role` in a session of `kind`.
fn of_kind(who: &str, role: &str, kind: SessionKindValue) -> User {
    User { id: test_id(who).into(), role: role.into(), session: SessionValues::of(kind, false) }
}

/// The label of an audit row: `<op>:<record>`, or `<op>:<kind>` for an event with no record.
fn label(op: Option<&str>, record: Option<&str>, kind: Option<&str>) -> String {
    format!("{}:{}", op.unwrap_or_default(), record.or(kind).unwrap_or_default())
}

fn text_of<'a>(row: &'a Row, key: &str) -> Option<&'a str> {
    match row.get(key) {
        Some(Value::Text(text)) => Some(text),
        _ => None,
    }
}

fn row_labels<'a>(rows: impl Iterator<Item = &'a Row>) -> Vec<String> {
    let mut labels: Vec<String> = rows.map(|row| label(text_of(row, "op"), text_of(row, "record"), text_of(row, "kind"))).collect();
    labels.sort();
    labels
}

fn sql_labels(rows: Vec<ferrobase_data::SqlRow>) -> Vec<String> {
    let mut labels: Vec<String> = rows.iter().map(|row| label(row["op"].as_str(), row["record"].as_str(), row["kind"].as_str())).collect();
    labels.sort();
    labels
}

/// The audit rows that `user` reads by each read path of a user, which must agree: the query of a sync `sub`, the find of
/// server code as the user (`ctx.db.find`), and the fragment and a read statement of `ctx.db.read`.
fn every_path(db: &Database, user: &User) -> Vec<String> {
    let audit = name("audit");
    let by_sub = row_labels(db.query(user, &audit, None).unwrap().rows.iter());
    let found = db.find_records(&Authority::User(user.clone()), &audit, None, &[], None).unwrap();
    assert_eq!(row_labels(found.iter()), by_sub, "the find as {user:?}");
    assert_eq!(sql_labels(db.fragment_rows_for_tests(user, &audit).unwrap()), by_sub, "the fragment as {user:?}");
    let demo = PackageName::parse("demo").unwrap();
    let scope =
        ferrobase_data::SqlScope { package: demo.clone(), access: std::sync::Arc::new(ferrobase_data::PackageAccess::single(demo)) };
    let pieces = [ferrobase_data::Piece::Text("SELECT * FROM ".into()), ferrobase_data::Piece::Table(audit)];
    assert_eq!(sql_labels(db.read_once_for_tests(user, &scope, &pieces, &[]).unwrap()), by_sub, "a read statement as {user:?}");
    by_sub
}

/// The database of [`managed`] with the manager role `admin`, and one event of `demo` with no collection.
fn open_with_event() -> (Database, tempfile::TempDir) {
    let (db, dir) = open(managed(&["admin"]));
    let event =
        ferrobase_data::AuditEvent::new(&PackageName::parse("demo").unwrap(), "demo.seen", None, None, serde_json::json!({})).unwrap();
    db.write_events(ferrobase_data::Origin::new("events".into(), None), vec![event], None).unwrap();
    (db, dir)
}

fn labels(items: &[&str]) -> Vec<String> {
    let mut labels: Vec<String> = items
        .iter()
        .map(|item| item.split_once(':').map_or_else(|| (*item).to_string(), |(op, rest)| format!("{op}:{}", short(rest))))
        .collect();
    labels.sort();
    labels
}

/// The test id of a short record name; an event kind (with a dot) stays as it is.
fn short(rest: &str) -> String {
    if rest.contains('.') { rest.to_string() } else { test_id(rest) }
}

/// Final review I1: the manager branches of `_auditTarget` (each `managers` collection, and the events with no
/// collection) read the session kind, on each read path of a user. Ann (a manager) reads the manager view in a sign-in
/// session, in an impersonation session, and as server code (`db.as`, the kind `server`, as `db.as(user).auditLog`
/// reads). An API token of ann reads only what the record rules give (`memo`, which each user reads), as `db.auditLog`
/// refuses the token. Bob (not a manager) reads the same.
#[test]
fn an_api_token_of_a_manager_reads_no_row_by_the_manager_branches() {
    let (db, _dir) = open_with_event();
    let manager_view = labels(&["create:s1", "create:x1", "create:o1", "event:demo.seen"]);
    assert_eq!(every_path(&db, &of_kind("ann", "admin", SessionKindValue::User)), manager_view, "a sign-in session");
    assert_eq!(every_path(&db, &of_kind("ann", "admin", SessionKindValue::Impersonation)), manager_view, "impersonation");
    assert_eq!(every_path(&db, &of_kind("ann", "admin", SessionKindValue::Server)), manager_view, "server code as ann");
    assert_eq!(every_path(&db, &of_kind("ann", "admin", SessionKindValue::ApiToken)), labels(&["create:o1"]), "an API token");
    assert_eq!(every_path(&db, &of_kind("bob", "member", SessionKindValue::User)), labels(&["create:o1"]), "not a manager");
}

/// Final review I1 (the superuser branch, ruled into this PR): dave (a superuser, in no group) reads each row in a
/// sign-in session and as server code; an API token of dave reads only what the record rules give.
#[test]
fn an_api_token_of_a_superuser_reads_no_row_by_the_superuser_branch() {
    let (db, _dir) = open_with_event();
    let all = labels(&["create:s1", "create:c1", "create:o1", "create:x1", "event:demo.seen"]);
    assert_eq!(every_path(&db, &of_kind("dave", "member", SessionKindValue::User)), all, "a sign-in session");
    assert_eq!(every_path(&db, &of_kind("dave", "member", SessionKindValue::Server)), all, "server code as dave");
    assert_eq!(every_path(&db, &of_kind("dave", "member", SessionKindValue::ApiToken)), labels(&["create:o1"]), "an API token");
}
