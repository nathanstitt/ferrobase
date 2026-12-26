//! The data handles of a Rust package (plan dav-1b, Task 6; rulings 2-11 and 22): `as_user` and `system` read and write
//! through the rules of the core, the checks dry-run them, a version makes a write exact, and each call checks that the
//! package may address the collection (ruling 9), also the calls of `changes`.
//!
//! Test rules: no sleep, no poll, no time bound, no random input. Each statement is static with bound values.
use std::any::Any;
use std::collections::{BTreeMap, BTreeSet};
use std::os::unix::fs::PermissionsExt as _;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ferrobase_data::departures::WatchError;
use ferrobase_data::package_scope::{PackageDb, PackageScope};
use ferrobase_data::{
    Authority, Busy, ByteStop, CollectionName, Database, Durability, HookCall, HookDeadline, HookOutcome, HookReply, HookSession,
    HookTable, NoServerCode, Op, Options, PackageAccess, PackageName, Peers, QueryError, Row, RowId, Schema, ServerCode, TxServer, User,
    Value, WriteError, test_id, test_user,
};
use ferrobase_js::{Cardinality, PackageSecretError, PackageSecrets, RegistryDecl, RegistryForm, RegistryValue, ValueFault};
use ferrobase_packages::package_data::{
    CodeSource, DataError, DataOp, DataParts, EntryOwner, EntryReader, EntrySource, EntryValues, PackageData, decl_values,
};
use ferrobase_packages::rust_package::PackageContext;
use serde_json::json;
use zeroize::Zeroizing;

const CORE: &str = r#"{"formatVersion":7,"collections":{"users":{"fields":{},"indexes":[],"rules":{"read":null,"create":null,"update":null,"delete":null}}}}"#;

/// `crm/deals`: a user reads, creates, updates and deletes the deals that they own.
const CRM: &str = r#"{"formatVersion":7,"collections":{"deals":{
    "fields":{"owner":{"type":"text","required":true},"title":{"type":"text","required":true,"maxBytes":2000}},
    "indexes":[{"fields":["owner"],"unique":false}],
    "rules":{
        "read":{"owner":{"_eq":{"_user":"id"}}},
        "create":{"owner":{"_eq":{"_user":"id"}}},
        "update":{"owner":{"_eq":{"_user":"id"}}},
        "delete":{"owner":{"_eq":{"_user":"id"}}}
    }}}}"#;

const NOTES: &str =
    r#"{"formatVersion":7,"collections":{"notes":{"fields":{"title":{"type":"text","required":false}},"indexes":[],"rules":{}}}}"#;

const OTHER: &str = r#"{"formatVersion":7,"collections":{"things":{
    "fields":{"owner":{"type":"text","required":true},"title":{"type":"text","required":false}},
    "indexes":[],"rules":{}}}}"#;

const DAY: Duration = Duration::from_secs(24 * 3600);

fn package(name: &str) -> PackageName {
    PackageName::parse(name).unwrap()
}

fn schema() -> Schema {
    let mut schema = Schema::from_compiled(&PackageName::builtin(), CORE).unwrap();
    for (name, text) in [("crm", CRM), ("notes", NOTES), ("other", OTHER)] {
        schema.merge(Schema::from_compiled(&package(name), text).unwrap()).unwrap();
    }
    schema.validate().unwrap();
    schema
}

/// `crm` names `dav` as a required peer; `notes` and `other` name no peer.
fn access() -> Arc<PackageAccess> {
    let dav_peer = Peers { required: BTreeSet::from([package("dav")]), optional: BTreeSet::new() };
    Arc::new(PackageAccess::new(BTreeMap::from([
        (package("crm"), dav_peer),
        (package("dav"), Peers::default()),
        (package("notes"), Peers::default()),
        (package("other"), Peers::default()),
    ])))
}

fn alice() -> User {
    test_user(test_id("alice"), "member")
}

fn bob() -> User {
    test_user(test_id("bob"), "member")
}

fn text(value: &str) -> Value {
    Value::Text(value.into())
}

fn row(pairs: &[(&str, Value)]) -> Row {
    pairs.iter().map(|(key, value)| ((*key).to_string(), value.clone())).collect()
}

fn deal(name: &str, owner: &User) -> Row {
    row(&[("id", text(&test_id(name))), ("owner", text(owner.id.as_str())), ("title", text(name))])
}

struct Fx {
    db: Arc<Database>,
    _dir: tempfile::TempDir,
}

/// A database with alice's deal `d-alice` and bob's deal `d-bob`.
fn open() -> Fx {
    let dir = ferrobase_testlog::private_tempdir();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let schema = schema();
    let db =
        Database::open(&dir.path().join("data"), schema.clone(), Options { durability: Durability::Off, ..Options::default() }).unwrap();
    let mut ddl = Vec::new();
    for name in schema.collections.keys() {
        ddl.extend(ferrobase_migrate::create_statements(&schema, &name.table()).unwrap());
    }
    let ddl = ddl.join("\n");
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    let deals = CollectionName::parse("crm/deals").unwrap();
    let ops =
        [deal("d-alice", &alice()), deal("d-bob", &bob())].into_iter().map(|row| Op::Insert { collection: deals.clone(), row }).collect();
    db.write_as(&Authority::Full, ops).unwrap();
    Fx { db: Arc::new(db), _dir: dir }
}

struct NoSecrets;

impl PackageSecrets for NoSecrets {
    fn get(&self, _package: &PackageName, _key: &str) -> Result<Option<Zeroizing<String>>, PackageSecretError> {
        Ok(None)
    }
}

fn no_server_code() -> CodeSource {
    Arc::new(|| Some(Arc::new(NoServerCode) as Arc<dyn ServerCode>))
}

fn no_entries() -> EntrySource {
    Arc::new(|| None)
}

/// A new pool identity: no other owner of the test has its address.
fn new_owner() -> Arc<dyn Any + Send + Sync> {
    Arc::new(())
}

/// The entry values of `owner` at `generation` with `access`, whose reader gives `values`.
fn owned_values(
    owner: &Arc<dyn Any + Send + Sync>,
    generation: u64,
    access: Arc<PackageAccess>,
    values: Vec<RegistryValue>,
) -> EntryValues {
    EntryValues { owner: Arc::downgrade(owner) as EntryOwner, generation, access, values: Arc::new(move || values.clone()) }
}

/// The entry values of `generation` of a new pool with `access`, whose reader gives `values`.
fn entry_values(generation: u64, access: Arc<PackageAccess>, values: Vec<RegistryValue>) -> EntryValues {
    owned_values(&new_owner(), generation, access, values)
}

fn fixed_entries(generation: u64, values: Vec<RegistryValue>) -> EntrySource {
    let given = entry_values(generation, access(), values);
    Arc::new(move || Some(given.clone()))
}

fn scope(name: &str) -> PackageScope {
    PackageScope { package: package(name), private_tables: BTreeSet::new(), access: access() }
}

fn bare_context(fx: &Fx, name: &str) -> PackageContext {
    PackageContext::new(
        package(name),
        PackageDb::new(fx.db.clone(), scope(name)),
        Arc::new(|| None),
        BTreeMap::new(),
        Arc::new(NoSecrets),
        BTreeMap::new(),
    )
}

fn context_with(fx: &Fx, name: &str, code: CodeSource, entries: EntrySource) -> PackageContext {
    bare_context(fx, name).with_data(DataParts { database: fx.db.clone(), access: access(), code, entries, files: None })
}

/// A context of `crm`, which addresses its own collections by rule (a).
fn crm_context(fx: &Fx) -> PackageContext {
    context_with(fx, "crm", no_server_code(), no_entries())
}

fn address(collection: &str) -> DataError {
    DataError::Address { collection: collection.to_string() }
}

fn titles(rows: &[Row]) -> Vec<String> {
    rows.iter()
        .map(|row| match row.get("title") {
            Some(Value::Text(title)) => title.clone(),
            other => format!("{other:?}"),
        })
        .collect()
}

#[test]
fn p1_reads_follow_the_read_rule() {
    let fx = open();
    let cx = crm_context(&fx);
    let data = cx.as_user(alice()).unwrap();
    let rows = data.find("crm/deals", None, &[], None).unwrap();
    assert_eq!(titles(&rows), ["d-alice"], "alice reads her own deals only");
    assert_eq!(data.get("crm/deals", &test_id("d-alice")).unwrap().map(|row| titles(&[row])), Some(vec!["d-alice".to_string()]));
    assert_eq!(data.get("crm/deals", &test_id("d-bob")).unwrap(), None, "bob's deal is hidden from alice");
    let system = cx.system().unwrap();
    assert!(system.get("crm/deals", &test_id("d-bob")).unwrap().is_some(), "the system reads each row");
    assert_eq!(titles(&system.find("crm/deals", None, &[], None).unwrap()).len(), 2);
}

#[test]
fn p2_writes_follow_the_write_rules() {
    let fx = open();
    let cx = crm_context(&fx);
    let data = cx.as_user(alice()).unwrap();
    assert_eq!(data.insert("crm/deals", deal("d-2", &bob())).err(), Some(DataError::Rule), "alice cannot give a deal to bob");
    assert_eq!(fx.db.get_record(&Authority::Full, &CollectionName::parse("crm/deals").unwrap(), &test_id("d-2").into()).unwrap(), None);
    let written = data.insert("crm/deals", deal("d-3", &alice())).unwrap();
    assert_eq!(written.get("owner"), Some(&text(alice().id.as_str())));
    let written = cx.system().unwrap().insert("crm/deals", deal("d-4", &bob())).unwrap();
    assert_eq!(written.get("owner"), Some(&text(bob().id.as_str())), "the system writes with no rule");
}

#[test]
fn p3_the_checks_dry_run_the_rules() {
    let fx = open();
    let cx = crm_context(&fx);
    let data = cx.as_user(alice()).unwrap();
    let before = fx.db.seq().unwrap();
    let (mine, bobs) = (test_id("d-alice"), test_id("d-bob"));
    let to_bob = row(&[("owner", text(bob().id.as_str()))]);
    let retitle = row(&[("title", text("new"))]);
    assert!(data.can_create("crm/deals", &deal("d-5", &alice())).unwrap());
    assert!(!data.can_create("crm/deals", &deal("d-5", &bob())).unwrap());
    assert!(!data.can_update("crm/deals", &bobs, &retitle).unwrap(), "bob's row is hidden");
    assert!(!data.can_update("crm/deals", &mine, &to_bob).unwrap(), "alice cannot give her row away");
    assert!(data.can_update("crm/deals", &mine, &retitle).unwrap());
    assert!(data.can_delete("crm/deals", &mine).unwrap());
    assert!(!data.can_delete("crm/deals", &bobs).unwrap());
    assert!(data.can_read("crm/deals", &mine).unwrap());
    assert!(!data.can_read("crm/deals", &bobs).unwrap());
    assert_eq!(fx.db.seq().unwrap(), before, "a check writes nothing");
    assert_eq!(
        fx.db
            .get_record(&Authority::Full, &CollectionName::parse("crm/deals").unwrap(), &mine.clone().into())
            .unwrap()
            .map(|r| titles(&[r])),
        Some(vec!["d-alice".to_string()])
    );

    // The system passes each rule and reads no row: a row that does not exist, and a collection that the schema lacks,
    // are true too.
    let system = cx.system().unwrap();
    let nothing = test_id("nothing");
    assert!(system.can_read("crm/deals", &nothing).unwrap());
    assert!(system.can_create("crm/deals", &deal("d-6", &bob())).unwrap());
    assert!(system.can_update("crm/deals", &nothing, &to_bob).unwrap());
    assert!(system.can_delete("crm/absent", &nothing).unwrap());
    assert_eq!(fx.db.seq().unwrap(), before);
}

/// P9 (plan dav-2, ruling 10): `collection_def` gives the fields and the indexes of a collection that the package may
/// address, `Address` for one that it may not, and `None` for one that the schema lacks.
#[test]
fn p9_collection_def_follows_the_address_check() {
    let fx = open();
    let cx = crm_context(&fx);
    let data = cx.as_user(alice()).unwrap();
    let def = data.collection_def("crm/deals").unwrap().expect("crm/deals is in the schema");
    assert_eq!(def.fields.keys().map(String::as_str).collect::<Vec<_>>(), ["id", "owner", "title"]);
    assert_eq!(def.indexes, [ferrobase_data::Index { fields: vec!["owner".to_string()], unique: false }]);
    assert_eq!(data.collection_def("other/things").err(), Some(address("other/things")), "crm may not address other/things");
    assert_eq!(data.collection_def("crm/absent"), Ok(None), "crm owns crm/absent by rule (a), and the schema lacks it");
}

#[test]
fn p4_a_version_makes_a_write_exact() {
    let fx = open();
    let cx = crm_context(&fx);
    let data = cx.as_user(alice()).unwrap();
    let mine = test_id("d-alice");
    let Some(Value::Int(old)) = data.get("crm/deals", &mine).unwrap().and_then(|row| row.get("_version").cloned()) else {
        panic!("alice's deal has a version")
    };
    cx.system().unwrap().update("crm/deals", &mine, row(&[("title", text("web"))]), None).unwrap();
    let refused = data.update("crm/deals", &mine, row(&[("title", text("mine"))]), Some(old));
    assert_eq!(refused.err(), Some(DataError::Stale));
    let Some(Value::Int(new)) = data.get("crm/deals", &mine).unwrap().and_then(|row| row.get("_version").cloned()) else {
        panic!("alice's deal has a version")
    };
    assert_ne!(new, old);
    let written = data.update("crm/deals", &mine, row(&[("title", text("mine"))]), Some(new)).unwrap();
    assert_eq!(written.get("title"), Some(&text("mine")));
    assert_eq!(data.delete("crm/deals", &mine, Some(new)).err(), Some(DataError::Stale), "the update raised the version");
    data.delete("crm/deals", &mine, Some(new + 1)).unwrap();
    assert_eq!(data.get("crm/deals", &mine).unwrap(), None);
}

fn value(from: &str, value: serde_json::Value) -> RegistryValue {
    RegistryValue { package: package(from), value }
}

/// The entries of P5: `crm` names its own `crm/deals` (in an object), `other/things` (owned by `other`) and `crm/absent`
/// (not in the schema); `other`, which does not name `dav` as a peer, names its own `other/things`.
fn p5_values() -> Vec<RegistryValue> {
    vec![
        value("crm", json!({"objects": {"collection": "crm/deals"}})),
        value("crm", json!("other/things")),
        value("other", json!("other/things")),
        value("crm", json!(["crm/absent"])),
    ]
}

#[test]
fn p5_an_entry_names_only_its_own_collections() {
    let fx = open();
    let cx = context_with(&fx, "dav", no_server_code(), fixed_entries(1, p5_values()));
    let system = cx.system().unwrap();
    assert!(system.get("crm/deals", &test_id("d-bob")).unwrap().is_some(), "crm named its own collection, and dav is its peer");
    assert_eq!(cx.as_user(alice()).unwrap().find("crm/deals", None, &[], None).map(|rows| titles(&rows)), Ok(vec!["d-alice".to_string()]));
    let refused = Some(address("other/things"));
    assert_eq!(
        system.get("other/things", &test_id("t")).err(),
        refused,
        "crm does not own other/things, and other does not name dav as a peer"
    );
    assert_eq!(system.find("other/things", None, &[], None).err(), refused);
    assert_eq!(system.insert("other/things", row(&[("id", text(&test_id("t")))])).err(), refused);
    assert_eq!(system.can_read("other/things", &test_id("t")).err(), refused);
    assert_eq!(system.get("notes/notes", &test_id("n")).err(), Some(address("notes/notes")), "no entry names notes");
    assert_eq!(system.get("crm/absent", &test_id("a")).err(), Some(address("crm/absent")), "the schema has no crm/absent");
    assert!(system.find("users", None, &[], None).is_ok(), "a core collection is reachable by rule (a)");
    assert_eq!(address("other/things").code(), "collection_not_addressable");

    // The raw SQL of `dav` does not get the entries (ruling 9); the twin: `crm` reads its own table.
    let count = |db: &PackageDb| db.read(|conn| conn.query_row("SELECT count(*) FROM crm_deals", [], |r| r.get::<_, i64>(0)));
    let refused = count(&PackageDb::new(fx.db.clone(), scope("dav")));
    assert_eq!(refused.as_ref().err().map(QueryError::code), Some("package_scope"), "{refused:?}");
    assert_eq!(count(&PackageDb::new(fx.db.clone(), scope("crm"))).unwrap(), 2);
}

fn any_value(_: &serde_json::Value) -> Result<(), ValueFault> {
    Ok(())
}

const fn registry(name: &'static str, form: RegistryForm) -> RegistryDecl {
    RegistryDecl {
        name,
        form,
        cardinality: Cardinality::Many,
        check: any_value,
        limit: Duration::ZERO,
        max_entries: 10,
        failure: "the entry is skipped",
    }
}

/// The values of the decl are the values of its data registries only (ruling 9 (b), "a data registry that the package's
/// own decl declares").
#[test]
fn p5_the_values_are_of_the_data_registries_of_the_decl() {
    let decl = [registry("dav.objects", RegistryForm::Data), registry("dav.calls", RegistryForm::Function)];
    let asked = Mutex::new(Vec::new());
    let values = decl_values(&decl, |name| {
        asked.lock().unwrap().push(name.to_string());
        Ok(vec![value("crm", json!(format!("{name}:crm/deals")))])
    });
    assert_eq!(values, vec![value("crm", json!("dav.objects:crm/deals"))]);
    assert_eq!(*asked.lock().unwrap(), ["dav.objects"], "a function registry is not read as data");
}

/// A value nested `depth` arrays deep around the string `text`.
fn nested(depth: usize, text: &str) -> serde_json::Value {
    (0..depth).fold(json!(text), |inner, _| json!([inner]))
}

#[test]
fn p5_the_walk_has_a_depth_and_a_count() {
    let fx = open();
    // The top value is depth 1: 31 arrays put the string at depth 32, which is walked; 32 arrays put it at 33.
    let reached = |values| {
        let cx = context_with(&fx, "dav", no_server_code(), fixed_entries(1, values));
        cx.system().unwrap().get("crm/deals", &test_id("d-bob")).map(|row| row.is_some())
    };
    assert_eq!(reached(vec![value("crm", nested(31, "crm/deals"))]), Ok(true));
    assert_eq!(reached(vec![value("crm", nested(32, "crm/deals"))]), Err(address("crm/deals")));
    // 10,000 strings are walked; the next one is not, and one line says so.
    let mut filler: Vec<serde_json::Value> = (0..9_999).map(|_| json!("label")).collect();
    filler.push(json!("crm/deals"));
    let (log, answer) = ferrobase_testlog::capture(|| reached(vec![value("crm", serde_json::Value::Array(filler.clone()))]));
    assert_eq!(answer, Ok(true));
    assert!(log.events_named("entry_walk_cut").is_empty());
    filler.insert(0, json!("label"));
    let (log, answer) = ferrobase_testlog::capture(|| reached(vec![value("crm", serde_json::Value::Array(filler))]));
    assert_eq!(answer, Err(address("crm/deals")));
    let cut = log.events_named("entry_walk_cut");
    assert_eq!(cut.len(), 1, "one line for the generation");
    assert_eq!(cut.first().and_then(|event| event.field("package")), Some("dav"));
}

#[test]
fn p5_a_new_generation_computes_the_set_again() {
    let fx = open();
    let given = Arc::new(Mutex::new(entry_values(1, access(), Vec::new())));
    let source = given.clone();
    let entries: EntrySource = Arc::new(move || Some(source.lock().unwrap().clone()));
    let cx = context_with(&fx, "dav", no_server_code(), entries);
    let system = cx.system().unwrap();
    assert_eq!(system.get("crm/deals", &test_id("d-bob")).err(), Some(address("crm/deals")));
    *given.lock().unwrap() = entry_values(2, access(), p5_values());
    let reached = system.get("crm/deals", &test_id("d-bob")).map(|row| row.is_some());
    assert_eq!(reached, Ok(true), "the entries of generation 2 name crm/deals");
}

/// A check in a generation whose entry set is cached reads no registry value; a new generation reads them one time.
#[test]
fn p5_a_cached_generation_reads_no_values() {
    let fx = open();
    let reads = Arc::new(AtomicUsize::new(0));
    let generation = Arc::new(AtomicU64::new(1));
    let (counter, current) = (reads.clone(), generation.clone());
    let pool = new_owner();
    let entries: EntrySource = Arc::new(move || {
        let counter = counter.clone();
        let values: EntryReader = Arc::new(move || {
            counter.fetch_add(1, Ordering::SeqCst);
            p5_values()
        });
        let owner = Arc::downgrade(&pool) as EntryOwner;
        Some(EntryValues { owner, generation: current.load(Ordering::SeqCst), access: access(), values })
    });
    let system = context_with(&fx, "dav", no_server_code(), entries).system().unwrap();
    for _ in 0..3 {
        assert_eq!(system.get("crm/deals", &test_id("d-bob")).map(|row| row.is_some()), Ok(true));
    }
    assert_eq!(reads.load(Ordering::SeqCst), 1, "one read of the values for generation 1");
    // The twin: a new generation reads the values again, one time.
    generation.store(2, Ordering::SeqCst);
    for _ in 0..3 {
        assert_eq!(system.get("crm/deals", &test_id("d-bob")).map(|row| row.is_some()), Ok(true));
    }
    assert_eq!(reads.load(Ordering::SeqCst), 2, "one more read for generation 2");
}

/// Ruling F-key: a new pool counts its generations from 0 again, so a new pool with the same local generation number
/// computes the entry set again. An entry that the new pool no longer has is refused.
#[test]
fn p5_a_new_pool_with_the_same_generation_computes_the_set_again() {
    let fx = open();
    let first = new_owner();
    let given = Arc::new(Mutex::new(owned_values(&first, 0, access(), p5_values())));
    let source = given.clone();
    let entries: EntrySource = Arc::new(move || Some(source.lock().unwrap().clone()));
    let system = context_with(&fx, "dav", no_server_code(), entries).system().unwrap();
    let reached = |system: &PackageData| system.get("crm/deals", &test_id("d-bob")).map(|row| row.is_some());
    assert_eq!(reached(&system), Ok(true), "the entries of the first pool name crm/deals");
    // The twin: the same pool at the same generation keeps its cached set, also when the reader would now give nothing.
    *given.lock().unwrap() = owned_values(&first, 0, access(), Vec::new());
    assert_eq!(reached(&system), Ok(true), "a known (pool, generation) uses its cached set");
    // A new pool at generation 0 has no entry that names crm/deals.
    let second = new_owner();
    *given.lock().unwrap() = owned_values(&second, 0, access(), Vec::new());
    assert_eq!(reached(&system), Err(address("crm/deals")), "the withdrawn entry of the old pool grants nothing");
}

#[test]
fn p6_no_pool_is_busy_for_a_write_only() {
    let fx = open();
    let cx = context_with(&fx, "crm", Arc::new(|| None), no_entries());
    let data = cx.as_user(alice()).unwrap();
    assert_eq!(data.insert("crm/deals", deal("d-7", &alice())).err(), Some(DataError::Busy));
    assert_eq!(cx.system().unwrap().delete("crm/deals", &test_id("d-bob"), None).err(), Some(DataError::Busy));
    assert!(data.get("crm/deals", &test_id("d-alice")).unwrap().is_some(), "a read needs no pool");
    assert_eq!(DataError::Busy.code(), "server_busy");
}

#[test]
fn p7_changes_follow_the_address_check() {
    let fx = open();
    let cx = context_with(&fx, "dav", no_server_code(), fixed_entries(1, p5_values()));
    let changes = cx.changes().unwrap();
    let refused = changes.watch(vec![("other/things".into(), "owner".into(), 30 * DAY)]);
    assert_eq!(refused.as_ref().err().map(WatchError::code), Some("collection_not_addressable"), "{refused:?}");
    assert_eq!(fx.db.watches().unwrap(), Vec::new(), "a refused watch changes no row");
    let refused = changes.watch(vec![("not an address".into(), "owner".into(), 30 * DAY)]);
    assert_eq!(refused.as_ref().err().map(WatchError::code), Some("unknown_collection"), "{refused:?}");

    changes.watch(vec![("crm/deals".into(), "owner".into(), 30 * DAY)]).unwrap();
    assert_eq!(fx.db.watches().unwrap().len(), 1);
    let alice_scope = alice().id.as_str().to_string();
    cx.system().unwrap().delete("crm/deals", &test_id("d-alice"), None).unwrap();
    let departed = changes.departed("crm/deals", "owner", &alice_scope, 0, 10).unwrap();
    assert_eq!(departed.iter().map(|(id, _)| id.to_string()).collect::<Vec<_>>(), [test_id("d-alice")]);
    assert_eq!(departed.first().map(|(_, seq)| *seq), Some(changes.newest_seq().unwrap()));

    // The twin of each read: a collection that `dav` may not address is refused, and an addressable one passes.
    let bob_scope = bob().id.as_str().to_string();
    let refused = Some(address("other/things"));
    assert_eq!(changes.changed("other/things", "owner", &bob_scope, Some(0), 10, None).err(), refused);
    let changed = changes.changed("crm/deals", "owner", &bob_scope, Some(0), 10, None).unwrap();
    assert_eq!(changed.rows.iter().map(|(id, _)| id.to_string()).collect::<Vec<_>>(), [test_id("d-bob")]);
    assert_eq!(changes.departed("other/things", "owner", &bob_scope, 0, 10).err(), refused);
    assert_eq!(changes.newest_in_scope("other/things", "owner", &bob_scope).err(), refused);
    assert!(changes.newest_in_scope("crm/deals", "owner", &alice_scope).unwrap() > 0);
    assert_eq!(changes.horizon("other/things", "owner").err(), refused);
    assert!(changes.horizon("crm/deals", "owner").unwrap().is_some());
    assert!(changes.database_id().is_ok());
}

/// A session with no hooks: its guard is that of `CountedGuard`.
struct EmptySession(HookTable);

impl HookSession for EmptySession {
    fn table(&self) -> &HookTable {
        &self.0
    }

    fn call(&mut self, _: HookCall, _: &mut dyn TxServer, _: HookDeadline) -> HookOutcome {
        HookOutcome { reply: Ok(HookReply::Done), cpu: Duration::ZERO }
    }
}

/// Server code with a session, whose guard counts its calls.
struct CountedGuard(Arc<AtomicUsize>);

impl ServerCode for CountedGuard {
    fn session(&self, _ops: &[Op]) -> Result<Option<Box<dyn HookSession>>, Busy> {
        Ok(Some(Box::new(EmptySession(HookTable::default()))))
    }

    fn guard(&self, _: &mut dyn HookSession, _: &User, _: &ferrobase_data::Origin, _: &[Op], _: &[Option<Row>]) -> Result<(), WriteError> {
        self.0.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }
}

/// A write of a Rust package for a user above `maxBytes` (`title` of `crm/deals`: 2,000 bytes) is refused before the guard
/// gets the value. The write at the limit proves that the guard runs.
#[test]
fn a_user_write_above_max_bytes_runs_no_guard() {
    let fx = open();
    let calls = Arc::new(AtomicUsize::new(0));
    let counted = calls.clone();
    let code: CodeSource = Arc::new(move || Some(Arc::new(CountedGuard(counted.clone())) as Arc<dyn ServerCode>));
    let data = context_with(&fx, "crm", code, no_entries()).as_user(alice()).unwrap();
    let titled = |name: &str, bytes: usize| {
        let mut deal = deal(name, &alice());
        deal.insert("title".into(), text(&"x".repeat(bytes)));
        deal
    };

    let refused = data.insert("crm/deals", titled("d-long", 2001));
    assert!(matches!(refused, Err(DataError::Validation { .. })), "{refused:?}");
    assert_eq!(calls.load(Ordering::Relaxed), 0);
    assert!(data.insert("crm/deals", titled("d-fits", 2000)).is_ok());
    assert_eq!(calls.load(Ordering::Relaxed), 1);
}

/// Server code whose session and guards are of the generation `.0` (as `LiveCode` gives `pinned`).
struct Pinned(u64);

impl ServerCode for Pinned {
    fn session(&self, _ops: &[Op]) -> Result<Option<Box<dyn HookSession>>, Busy> {
        Ok(None)
    }

    fn guard(&self, _: &mut dyn HookSession, _: &User, _: &ferrobase_data::Origin, _: &[Op], _: &[Option<Row>]) -> Result<(), WriteError> {
        Ok(())
    }

    fn pinned(&self) -> Option<(Arc<dyn ServerCode>, u64)> {
        Some((Arc::new(NoServerCode), self.0))
    }
}

fn pinned_code(generation: u64) -> CodeSource {
    Arc::new(move || Some(Arc::new(Pinned(generation)) as Arc<dyn ServerCode>))
}

/// Ruling T6-decided: a write carries the generation of the code that it pinned, as the hub's write does, and the writer
/// refuses it (`server_busy`, as the hub's answer) when that generation is no longer the live one.
#[test]
fn p9_a_write_names_the_generation_of_its_code() {
    let fx = open();
    let live = fx.db.write_generation();
    let before = fx.db.seq().unwrap();
    let older = context_with(&fx, "crm", pinned_code(live + 1), no_entries());
    let refused = older.as_user(alice()).unwrap().insert("crm/deals", deal("d-8", &alice()));
    assert_eq!(refused.err(), Some(DataError::Busy), "the code of the write is not the live generation");
    let refused = older.system().unwrap().delete("crm/deals", &test_id("d-bob"), None);
    assert_eq!(refused.err(), Some(DataError::Busy));
    assert_eq!(fx.db.seq().unwrap(), before, "a refused write writes nothing");
    let deals = CollectionName::parse("crm/deals").unwrap();
    assert_eq!(fx.db.get_record(&Authority::Full, &deals, &test_id("d-8").into()).unwrap(), None);

    // The twin: the code of the live generation writes.
    let current = context_with(&fx, "crm", pinned_code(live), no_entries());
    let written = current.as_user(alice()).unwrap().insert("crm/deals", deal("d-8", &alice()));
    assert_eq!(written.map(|row| row.get("title").cloned()), Ok(Some(text("d-8"))));
}

/// Rule (a) of ruling 9 uses the access of the current pool (`EntryValues::access`), not the access of the start.
#[test]
fn p10_rule_a_uses_the_access_of_the_current_pool() {
    let fx = open();
    let dav_needs_crm = |required: bool| {
        let peers =
            Peers { required: if required { BTreeSet::from([package("crm")]) } else { BTreeSet::new() }, optional: BTreeSet::new() };
        Arc::new(PackageAccess::new(BTreeMap::from([(package("crm"), Peers::default()), (package("dav"), peers)])))
    };
    let context = |start: bool, current: bool| {
        let given = entry_values(1, dav_needs_crm(current), Vec::new());
        let entries: EntrySource = Arc::new(move || Some(given.clone()));
        let parts = DataParts { database: fx.db.clone(), access: dav_needs_crm(start), code: no_server_code(), entries, files: None };
        bare_context(&fx, "dav").with_data(parts)
    };
    let read = |cx: PackageContext| cx.system().unwrap().get("crm/deals", &test_id("d-bob")).map(|row| row.is_some());
    assert_eq!(read(context(false, true)), Ok(true), "the current pool names crm as a peer of dav");
    assert_eq!(read(context(true, false)), Err(address("crm/deals")), "the start access is not used while a pool exists");
    // With no pool, the start access decides.
    let parts =
        DataParts { database: fx.db.clone(), access: dav_needs_crm(true), code: no_server_code(), entries: no_entries(), files: None };
    assert_eq!(read(bare_context(&fx, "dav").with_data(parts)), Ok(true));
}

#[test]
fn p8_a_context_with_no_parts_gives_none() {
    let fx = open();
    let cx = bare_context(&fx, "crm");
    assert!(cx.as_user(alice()).is_none());
    assert!(cx.system().is_none());
    assert!(cx.files().is_none());
    assert!(cx.changes().is_none());
    // The twin: with the parts, each but `files` (the parts have no files service) is there.
    let cx = crm_context(&fx);
    assert!(cx.as_user(alice()).is_some() && cx.system().is_some() && cx.changes().is_some());
    assert!(cx.files().is_none());
}

/// A context of `crm` whose scope has the private table `_crm_notes`, on a database that has it, and the table
/// `_other_notes` of the package `other`.
fn notes_context(fx: &Fx) -> PackageContext {
    fx.db
        .with_writer(|conn| {
            conn.execute_batch(
                "CREATE TABLE _crm_notes (id TEXT PRIMARY KEY NOT NULL, note TEXT NOT NULL) STRICT;\n\
                 CREATE TABLE _other_notes (id TEXT PRIMARY KEY NOT NULL, note TEXT NOT NULL) STRICT;",
            )
        })
        .unwrap()
        .unwrap();
    let scope = PackageScope { package: package("crm"), private_tables: BTreeSet::from(["_crm_notes".to_string()]), access: access() };
    PackageContext::new(
        package("crm"),
        PackageDb::new(fx.db.clone(), scope),
        Arc::new(|| None),
        BTreeMap::new(),
        Arc::new(NoSecrets),
        BTreeMap::new(),
    )
    .with_data(DataParts { database: fx.db.clone(), access: access(), code: no_server_code(), entries: no_entries(), files: None })
}

/// The notes of `_crm_notes`, in id order.
fn notes(fx: &Fx) -> Vec<String> {
    fx.db
        .with_writer(|conn| {
            let mut statement = conn.prepare("SELECT note FROM _crm_notes ORDER BY id")?;
            let rows = statement.query_map([], |row| row.get::<_, String>(0))?;
            rows.collect::<rusqlite::Result<Vec<_>>>()
        })
        .unwrap()
        .unwrap()
}

/// The title of the deal `name`, read with full authority.
fn deal_title(fx: &Fx, name: &str) -> Option<Value> {
    let deals = CollectionName::parse("crm/deals").unwrap();
    fx.db.get_record(&Authority::Full, &deals, &test_id(name).into()).unwrap().and_then(|row| row.get("title").cloned())
}

/// An update of the title of the deal `id`.
fn retitle(id: &str, title: &str) -> DataOp {
    DataOp::Update { collection: "crm/deals".into(), id: test_id(id), set: row(&[("title", text(title))]), version: None }
}

/// An insert of `note` into `_crm_notes` (static text, bound values).
fn add_note(note: &'static str) -> impl FnOnce(&rusqlite::Transaction<'_>) -> Result<Result<usize, String>, WriteError> + Send + 'static {
    move |tx| {
        tx.execute("INSERT INTO _crm_notes (id, note) VALUES (?1, ?1)", [note])
            .map(Ok)
            .map_err(|error| WriteError::Storage(error.to_string()))
    }
}

/// Fix round 2 of Task 7 of plan dav-2: `batch_also` writes the ops as the user and the statements of the package's own
/// private tables in one transaction. The twin of each refusal below: both parts commit together.
#[test]
fn p11_a_user_write_and_private_statements_commit_together() {
    let fx = open();
    let cx = notes_context(&fx);
    let data = cx.as_user(alice()).unwrap();
    let (rows, count) = data.batch_also(vec![retitle("d-alice", "renamed")], add_note("one")).unwrap().unwrap();
    assert_eq!((titles(&rows), count), (vec!["renamed".to_string()], 1));
    assert_eq!(notes(&fx), ["one"]);

    // A refusal of the row write by a rule: the private statement does not stay.
    let refused = data.batch_also(vec![DataOp::Insert { collection: "crm/deals".into(), row: deal("d-x", &bob()) }], add_note("two"));
    assert_eq!(refused.err(), Some(DataError::Rule));
    assert_eq!(notes(&fx), ["one"], "nothing of a refused write stays");

    // A failing private statement: the row write does not stay.
    let failing = |tx: &rusqlite::Transaction<'_>| -> Result<Result<(), String>, WriteError> {
        tx.execute("INSERT INTO _crm_notes (id, note) VALUES (?1, NULL)", ["three"])
            .map(|_| Ok(()))
            .map_err(|error| WriteError::Storage(error.to_string()))
    };
    assert!(matches!(data.batch_also(vec![retitle("d-alice", "again")], failing), Err(DataError::Storage(_))));
    assert_eq!(deal_title(&fx, "d-alice"), Some(text("renamed")), "the row write rolled back");

    // The job refuses with its own reason: the whole write rolls back, and the reason comes back.
    let refusing = |tx: &rusqlite::Transaction<'_>| -> Result<Result<(), String>, WriteError> {
        tx.execute("INSERT INTO _crm_notes (id, note) VALUES (?1, ?1)", ["four"])
            .map_err(|error| WriteError::Storage(error.to_string()))?;
        Ok(Err("over the limit".to_string()))
    };
    assert_eq!(data.batch_also(vec![retitle("d-alice", "again")], refusing), Ok(Err("over the limit".to_string())));
    assert_eq!(deal_title(&fx, "d-alice"), Some(text("renamed")));
    assert_eq!(notes(&fx), ["one"]);
}

/// A job of `batch_also` that runs one statement of fixed text.
fn statement(sql: &'static str) -> impl FnOnce(&rusqlite::Transaction<'_>) -> Result<Result<(), String>, WriteError> + Send + 'static {
    move |tx| tx.execute(sql, []).map(|_| Ok(())).map_err(|error| WriteError::Storage(error.to_string()))
}

/// Fix round 2: the statements of `batch_also` are in the scope of the package: a private table of another package, a
/// table of the core and a collection of a package that `crm` may not address are refused, and the row write rolls back.
#[test]
fn p12_the_private_statements_are_in_the_scope_of_the_package() {
    let fx = open();
    let cx = notes_context(&fx);
    let data = cx.as_user(alice()).unwrap();
    let cases = [
        ("another package's private table", statement("INSERT INTO _other_notes (id, note) VALUES ('x', 'x')")),
        ("a core table", statement("DELETE FROM _meta WHERE key = 'none'")),
        ("a collection of another package", statement("DELETE FROM other_things WHERE id = 'none'")),
        // Fix round 3, M1: the step reaches the package's private tables only. A raw write of a collection would skip the
        // rules and the hooks of the user write, also for the package's own collections and the collections of the core.
        ("the package's own collection", statement("UPDATE crm_deals SET title = 'raw' WHERE id = 'none'")),
        ("a collection of the core", statement("DELETE FROM users WHERE id = 'none'")),
    ];
    for (case, job) in cases {
        let refused = data.batch_also(vec![retitle("d-alice", case)], job);
        assert!(matches!(&refused, Err(DataError::Storage(message)) if message.contains("package_scope")), "{case}: {refused:?}");
        assert_eq!(deal_title(&fx, "d-alice"), Some(text("d-alice")), "{case}: the row write rolled back");
    }
}

/// Fix round 3, M2: a step that ignores the error of a refused statement and then refuses with its own reason gets the
/// refusal of the scope, not its reason: the first refusal wins. The write rolls back.
#[test]
fn p13_a_refusal_of_the_scope_wins_over_the_reason_of_the_step() {
    let fx = open();
    let cx = notes_context(&fx);
    let data = cx.as_user(alice()).unwrap();
    let hiding = |tx: &rusqlite::Transaction<'_>| -> Result<Result<(), String>, WriteError> {
        let _ignored = tx.execute("INSERT INTO _other_notes (id, note) VALUES ('x', 'x')", []);
        Ok(Err("a reason of the step".to_string()))
    };
    let refused = data.batch_also(vec![retitle("d-alice", "hidden")], hiding);
    assert!(matches!(&refused, Err(DataError::Storage(message)) if message.contains("package_scope")), "{refused:?}");
    assert_eq!(deal_title(&fx, "d-alice"), Some(text("d-alice")));
}

#[test]
fn the_codes_of_the_refusals() {
    let cases = [
        (DataError::NotFound, "not_found"),
        (DataError::Rule, "rule_denied"),
        (DataError::Hook { code: "crm_no".into(), field: None }, "crm_no"),
        (DataError::HookFailed { code: "hook_timeout" }, "hook_timeout"),
        (DataError::Conflict, "conflict"),
        (DataError::Validation { field: None, message: "m".into() }, "invalid_row"),
        (DataError::Stale, "stale"),
        (DataError::WriteConflict, "write_conflict"),
        (DataError::Busy, "server_busy"),
        (address("x/y"), "collection_not_addressable"),
        (DataError::Storage("s".into()), "storage"),
        (DataError::UnknownActor, "unknown_actor"),
        (DataError::AuditReadOnly, "audit_read_only"),
        (DataError::TooLarge { message: "m".into() }, "write_too_large"),
    ];
    for (error, code) in cases {
        assert_eq!(error.code(), code, "{error:?}");
    }
}

/// A fixed MAC key of the signed file URLs of the files service of [`temp_files_are_private_and_go_on_drop`].
struct FixedUrlKey;

impl ferrobase_data::files::FileUrlKey for FixedUrlKey {
    fn file_url_mac(&self, _parts: &[&[u8]]) -> Result<[u8; 32], ferrobase_data::DbError> {
        Ok([7; 32])
    }
}

/// `PackageFiles::temp` (plan mail-3, owner answer Q1): the file is in `<files root>/tmp`, has mode 0600 and takes
/// writes; the drop of its guard removes it. Twin: while the guard lives, the file stays.
#[tokio::test]
async fn temp_files_are_private_and_go_on_drop() {
    use tokio::io::AsyncWriteExt as _;
    let fx = open();
    let root = fx._dir.path().join("files");
    let limits = ferrobase_data::files::FileLimits { max_upload_bytes: 1024, url_life: DAY, unattached: DAY };
    let files = ferrobase_data::files::Files::open(&root, fx.db.clone(), Arc::new(FixedUrlKey), limits, "http://localhost".into())
        .expect("the files service");
    let files = ferrobase_packages::package_data::PackageFiles::new(Arc::new(files));
    let made = files.temp().await;
    assert!(made.is_ok(), "a temp file: {made:?}");
    let Ok((guard, mut file)) = made else { return };
    let path = guard.path().map(std::path::Path::to_path_buf).expect("the path of the temp file");
    assert_eq!(path.parent(), Some(root.join("tmp").as_path()), "the file is in the temp area");
    let mode = std::fs::metadata(&path).expect("the file exists").permissions().mode() & 0o777;
    assert_eq!(mode, 0o600, "the mode of the file");
    file.write_all(b"spool").await.expect("a write");
    file.flush().await.expect("a flush");
    drop(file);
    assert_eq!(std::fs::read(&path).expect("the twin: the file stays while the guard lives"), b"spool");
    drop(guard);
    assert!(!path.exists(), "the drop of the guard removes the file");
}

/// The stored bytes of a deal read by the system (every column, and `_version`): the byte length of a text, 8 for an
/// integer, 0 for null.
fn stored_bytes(row: &Row) -> u64 {
    row.values()
        .map(|value| match value {
            Value::Null => 0,
            Value::Int(_) => 8,
            Value::Text(text) => text.len() as u64,
            other => panic!("a deal has text and integer columns only: {other:?}"),
        })
        .sum()
}

/// Y7 (plan dav-3, Task 0): `find_within` reads as the user (bob's deal, between alice's deals in id order, is not read,
/// counted or named) and stops before the byte bound; a collection that the package may not address is `Address`.
#[test]
fn find_within_reads_as_the_user_and_checks_the_address() {
    let fx = open();
    let cx = crm_context(&fx);
    let system = cx.system().unwrap();
    let wide = "y".repeat(1_000);
    for name in ["y1", "y2", "y3"] {
        system
            .insert("crm/deals", row(&[("id", text(&test_id(name))), ("owner", text(alice().id.as_str())), ("title", text(&wide))]))
            .unwrap();
    }
    let bytes = |name: &str| stored_bytes(&system.get("crm/deals", &test_id(name)).unwrap().unwrap_or_else(|| panic!("{name} is stored")));
    let (first, y1, y2) = (bytes("d-alice"), bytes("y1"), bytes("y2"));
    assert!(test_id("d-alice") < test_id("d-bob") && test_id("d-bob") < test_id("y1"), "bob's deal is between alice's deals");
    let data = cx.as_user(alice()).unwrap();
    let max = std::num::NonZeroU64::new(first + y1 + 1).unwrap();
    let read = data.find_within("crm/deals", None, &[], 50, max).unwrap();
    let ids: Vec<Option<Value>> = read.rows.iter().map(|row| row.get("id").cloned()).collect();
    assert_eq!(ids, [Some(text(&test_id("d-alice"))), Some(text(&test_id("y1")))]);
    assert_eq!(read.stop, Some(ByteStop { next: RowId::from(test_id("y2").as_str()), next_bytes: y2 }));
    // Twin of the address check: a collection that crm may not address is refused, and its own collection passes.
    assert_eq!(data.find_within("other/things", None, &[], 50, max).err(), Some(address("other/things")));
    assert!(data.find_within("crm/deals", None, &[], 1, max).is_ok());
}

/// A test guard of `dav` that covers each write and counts its checks.
struct CountingGuard {
    checks: Arc<AtomicUsize>,
}

impl ferrobase_packages::package_guard::RustGuard for CountingGuard {
    fn covers(&self, _collection: &str, _operation: ferrobase_data::Operation) -> bool {
        true
    }

    fn check(
        &self,
        _data: &PackageData,
        _input: &ferrobase_packages::package_guard::GuardInput<'_>,
    ) -> Result<(), ferrobase_packages::package_guard::GuardRefusal> {
        self.checks.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

/// Plan dav-4, Task 3c, fix round 2, item 1 (fail closed with no pool): the guard of `dav` covers `crm/deals`, which a
/// registry entry of the pool maps to `dav`. When the pool is gone, the address cannot be decided (the entries cannot be
/// read): the write is still covered, and the check fails it with `server_error` without a call of the guard. The twins:
/// with the pool, the write is covered and the guard checks it; `other/things` (no entry maps it to `dav`) and the core
/// `users` are never covered.
#[test]
fn a_package_guard_with_no_pool_fails_closed() {
    use ferrobase_data::{GuardedOp, Operation, Origin, WriteGuard};
    use ferrobase_packages::package_guard::PackageGuard;
    let fx = open();
    let pool = Arc::new(Mutex::new(Some(entry_values(1, access(), p5_values()))));
    let source = pool.clone();
    let entries: EntrySource = Arc::new(move || source.lock().unwrap().clone());
    let cx = Arc::new(context_with(&fx, "dav", no_server_code(), entries));
    let checks = Arc::new(AtomicUsize::new(0));
    let guard = PackageGuard::new(cx, Arc::new(CountingGuard { checks: checks.clone() }));
    let collection = |address: &str| CollectionName::parse(address).unwrap();
    let (deals, things, users) = (collection("crm/deals"), collection("other/things"), collection("users"));
    let user = alice();
    let origin = Origin::new("r1".into(), Some(user.clone()));
    let values = row(&[("id", text(&test_id("g1"))), ("owner", text(user.id.as_str())), ("title", text("t"))]);
    let op = GuardedOp { user: &user, origin: &origin, collection: &deals, operation: Operation::Create, values: Some(&values), old: None };

    assert!(guard.covers(&deals, Operation::Create), "the entry maps crm/deals to dav");
    assert_eq!(guard.check(&op), Ok(()));
    assert_eq!(checks.load(Ordering::SeqCst), 1, "the guard checked the write");
    assert!(!guard.covers(&things, Operation::Create), "no entry maps other/things to dav");
    assert!(!guard.covers(&users, Operation::Create), "a core collection is never covered");

    *pool.lock().unwrap() = None;
    assert!(guard.covers(&deals, Operation::Create), "with no pool the address cannot be decided: the write is covered");
    assert!(matches!(guard.check(&op), Err(WriteError::ServerError(_))), "the write fails closed");
    assert_eq!(checks.load(Ordering::SeqCst), 1, "the guard was not called");
    let other = GuardedOp { collection: &things, ..op };
    assert!(guard.covers(&things, Operation::Create), "with no pool no entry can say that other/things is not of dav");
    assert!(matches!(guard.check(&other), Err(WriteError::ServerError(_))), "a write of other/things fails closed too");
    assert_eq!(checks.load(Ordering::SeqCst), 1, "the guard was not called for other/things");
    assert!(!guard.covers(&users, Operation::Create), "a core collection is never covered, also with no pool");
}

/// The longest wait of a test for an event; only a failure waits so long.
const HANG_GUARD: Duration = Duration::from_secs(60);

/// A write guard of the core table that covers each update of `crm/deals` and counts its checks.
struct CountingUpdates(Arc<AtomicUsize>);

impl ferrobase_data::WriteGuard for CountingUpdates {
    fn covers(&self, collection: &CollectionName, operation: ferrobase_data::Operation) -> bool {
        collection.to_string() == "crm/deals" && operation == ferrobase_data::Operation::Update
    }

    fn check(&self, _op: &ferrobase_data::GuardedOp<'_>) -> Result<(), WriteError> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

/// Runs `write` on its own thread and holds it after its guards; then retitles `d-alice` with full authority (a change of
/// the guarded row after the guards read it), lets the write go on, and gives its result.
fn with_one_conflict<T: Send + 'static>(fx: &Fx, write: impl FnOnce() -> T + Send + 'static) -> T {
    let hold = fx.db.hold_after_guards_for_tests(1);
    let writer = ferrobase_spawn::spawn_thread(write);
    hold.reached.recv_timeout(HANG_GUARD).expect("the write reaches the hold after its guards");
    let deals = CollectionName::parse("crm/deals").unwrap();
    let set = row(&[("title", text("between"))]);
    fx.db.write_as(&Authority::Full, vec![Op::Update { collection: deals, id: RowId::from(test_id("d-alice")), set }]).unwrap();
    hold.release.send(()).unwrap();
    writer.join().unwrap()
}

/// Plan dav-4, Task 3d (the Rust user handle): a row that the guards of a write read changes before the writer reaches
/// the write. The writer refuses it with `write_conflict`, and the handle runs the guards again on the new row and
/// writes: the guard checks two times, and the write is stored over the other change. `batch_also` does the same, and
/// its `also` step runs one time and commits with the ops.
#[test]
fn a_user_handle_write_runs_its_guards_again_after_a_conflict() {
    let fx = open();
    let checks = Arc::new(AtomicUsize::new(0));
    fx.db.write_guards().add(&package("counting"), Arc::new(CountingUpdates(checks.clone())));
    let cx = notes_context(&fx);

    let data = cx.as_user(alice()).unwrap();
    let written = with_one_conflict(&fx, move || data.update("crm/deals", &test_id("d-alice"), row(&[("title", text("mine"))]), None));
    assert_eq!(written.map(|row| row.get("title").cloned()), Ok(Some(text("mine"))), "the retry wrote");
    assert_eq!(checks.load(Ordering::SeqCst), 2, "the guard ran again on the new row");
    assert_eq!(deal_title(&fx, "d-alice"), Some(text("mine")));

    let data = cx.as_user(alice()).unwrap();
    let also = with_one_conflict(&fx, move || data.batch_also(vec![retitle("d-alice", "both")], add_note("once")));
    let (rows, count) = also.unwrap().unwrap();
    assert_eq!((titles(&rows), count), (vec!["both".to_string()], 1), "the retry wrote the ops and ran the step");
    assert_eq!(notes(&fx), ["once"], "the also step ran one time");
    assert_eq!(checks.load(Ordering::SeqCst), 4, "the guard of the batch ran again");
    assert_eq!(deal_title(&fx, "d-alice"), Some(text("both")));
}
