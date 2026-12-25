//! The registry `ferrobase.audit` of a JS package (design `docs/specs/2026-12-22-audit-core-design.md`, sections 3.2 and
//! 3.3): the shape of a value, the checks against the schema at load (a refused entry refuses the bundle before a swap,
//! `audit_registration`), the rows of a registered collection, and the set after a swap (plan risk R3).
//!
//! Test rules: no sleep, no time bound. A test waits on the load, the swap, and the watch of the installs of the follower
//! (`HANG_GUARD` is a failure path only).
use crate::data_support;
use crate::support;

use std::sync::Arc;

use ferrobase_data::{
    AuditEntry, AuditInstall, AuditReaders, AuditSet, Authority, CollectionName, Database, Durability, Op, Options, PackageName, Row,
    Schema, Value, test_id,
};
use ferrobase_js::audit::{AUDIT_DECL, CurrentPool, follow, install, provided};
use ferrobase_js::{Catalogue, LoadError, Pool, PoolError, PoolSettings};
use support::{HANG_GUARD, TestTimer, bundle};

/// The core collections `users` (each signed-in user reads it) and `audit`.
const CORE: &str = r#"{"formatVersion":6,"collections":{
    "users":{"fields":{"name":{"type":"text","required":false}},"indexes":[],"rules":{"read":{},"create":null,"update":null,"delete":null}},
    "audit":{"fields":{"at":{"type":"date","required":true},"op":{"type":"enum","values":["create","update","delete","event"],"required":true},"collection":{"type":"text","required":false},"record":{"type":"text","required":false},"parent":{"type":"text","required":false},"actor_kind":{"type":"enum","values":["user","system","cli","job"],"required":true},"actor":{"type":"text","required":false},"changes":{"type":"json","required":false},"kind":{"type":"text","required":false},"detail":{"type":"json","required":false},"package":{"type":"text","required":false}},"indexes":[{"fields":["collection","record","at"],"unique":false},{"fields":["collection","parent","at"],"unique":false},{"fields":["at","_seq","collection","op"],"unique":false},{"fields":["collection","at","_seq","id","op"],"unique":false},{"fields":["actor","at","_seq","collection"],"unique":false},{"fields":["kind","at","_seq"],"unique":false}],"rules":{"read":{"_or":[]},"create":null,"update":null,"delete":null}}}}"#;

/// `notes/results` and `notes/extras` (each user reads them), `notes/locked` (declared for the audit log, as by a Rust
/// package), and `notes/private` (its owner reads it; `secret` has a read rule).
const NOTES: &str = r#"{"formatVersion":6,"collections":{
    "results":{"fields":{"name":{"type":"text","required":true}},"indexes":[],"rules":{"read":{},"create":{},"update":{},"delete":{}}},
    "extras":{"fields":{"name":{"type":"text","required":true}},"indexes":[],"rules":{"read":{},"create":{},"update":{},"delete":{}}},
    "locked":{"fields":{"name":{"type":"text","required":true}},"indexes":[],"rules":{"read":{},"create":null,"update":null,"delete":null}},
    "private":{"fields":{
        "name":{"type":"text","required":true},
        "secret":{"type":"text","required":false,"read":{"_user":{"role":{"_eq":"admin"}}}},
        "owner":{"type":"relation","target":"users","required":true,"onDelete":"cascade"},
        "guard":{"type":"relation","target":"users","required":true,"onDelete":"cascade","read":{"_user":{"role":{"_eq":"admin"}}}}
    },"indexes":[],"rules":{"read":{"owner":{"_eq":{"_user":"id"}}},"create":null,"update":null,"delete":null}}}}"#;

const PRELUDE: &str = "import { registries } from 'ferrobase:server'\n";

/// The entry of `results` with its field `name`.
const RESULTS: &str = "registries.provide('ferrobase.audit', { collection: 'results', fields: ['name'] })\n";

fn collection(address: &str) -> CollectionName {
    CollectionName::parse(address).unwrap()
}

fn schema() -> Schema {
    let mut schema = Schema::from_compiled(&PackageName::builtin(), CORE).unwrap();
    schema.merge(Schema::from_compiled(&PackageName::parse("notes").unwrap(), NOTES).unwrap()).unwrap();
    schema.set_audit(AuditSet::new([(
        collection("notes/locked"),
        AuditEntry { fields: vec!["name".into()], redact: Vec::new(), parent: None, readers: AuditReaders::Rule },
    )]));
    schema.validate().unwrap();
    schema
}

fn settings() -> PoolSettings {
    PoolSettings { registries: Catalogue::new(&[AUDIT_DECL]).unwrap(), ..support::shared_settings(1, 4) }
}

fn start(code: &str) -> Result<Arc<Pool>, PoolError> {
    Pool::start_with_timer(bundle(&format!("{PRELUDE}{code}")), Arc::new(schema()), settings(), TestTimer::held())
}

/// The refusal of the bundle of `code`: its code, message and position.
fn refusal(code: &str) -> (&'static str, String, String) {
    match start(code) {
        Err(PoolError::Load(LoadError::Registration { code, message, position })) => (code, message, position),
        Err(PoolError::Load(LoadError::Registry { refusal, message, position })) => (refusal.code(), message, position),
        Err(other) => panic!("expected a registration refusal, got {other}"),
        Ok(_) => panic!("the bundle loaded"),
    }
}

/// JR1 (spec 3.2): a value of another shape is refused by the value check of the registry (`registry_value`), with the
/// path of its fault.
#[test]
fn a_value_of_another_shape_refuses_the_bundle() {
    let cases = [
        ("'results'", "$", "is not an object with collection, fields, redact, parent and readers"),
        ("{ fields: ['name'] }", "$.collection", "is missing"),
        ("{ collection: 7, fields: ['name'] }", "$.collection", "is not a text"),
        ("{ collection: 'results' }", "$.fields", "is missing"),
        ("{ collection: 'results', fields: 'name' }", "$.fields", "is not a list"),
        ("{ collection: 'results', fields: ['name', 3] }", "$.fields[1]", "is not a text"),
        ("{ collection: 'results', fields: ['name'], parent: null }", "$.parent", "is not a text"),
        (
            "{ collection: 'results', fields: ['name'], extra: 1 }",
            "$.extra",
            "is not a member: an entry has collection, fields, redact, parent and readers",
        ),
        ("{ collection: 'results', fields: ['name'], redact: 'secret' }", "$.redact", "is not a list"),
        ("{ collection: 'results', fields: ['name'], redact: null }", "$.redact", "is not a list"),
        ("{ collection: 'results', fields: ['name'], redact: ['name', 3] }", "$.redact[1]", "is not a text"),
        ("{ collection: 'results', fields: ['name'], readers: 'bad' }", "$.readers", "is not 'rule' or 'managers'"),
        ("{ collection: 'results', fields: ['name'], readers: 'Managers' }", "$.readers", "is not 'rule' or 'managers'"),
        ("{ collection: 'results', fields: ['name'], readers: 1 }", "$.readers", "is not 'rule' or 'managers'"),
        ("{ collection: 'results', fields: ['name'], readers: null }", "$.readers", "is not 'rule' or 'managers'"),
    ];
    for (value, path, why) in cases {
        let (code, message, _) = refusal(&format!("registries.provide('ferrobase.audit', {value})\n"));
        assert_eq!(code, "registry_value", "{value}");
        assert_eq!(
            message,
            format!("registries.provide: the value of the registry `ferrobase.audit` is not valid at `{path}`: {why}"),
            "{value}"
        );
    }
    // The twin: the shape with no parent loads.
    assert!(start(RESULTS).is_ok());
}

/// JR2 (spec 3.3): each check against the schema refuses the bundle at load with `audit_registration`, the reason and
/// the position of the call.
#[test]
fn an_entry_that_the_schema_checks_refuse_refuses_the_bundle() {
    let provide = |value: &str| format!("registries.provide('ferrobase.audit', {value})\n");
    let cases = [
        (provide("{ collection: 'users', fields: ['name'] }"), "the collection \"users\" is not a collection of the package notes"),
        (RESULTS.repeat(2), "the collection notes/results is registered two times"),
        (provide("{ collection: 'locked', fields: ['name'] }"), "the collection notes/locked is registered two times"),
        (provide("{ collection: 'results', fields: ['nope'] }"), "the collection notes/results has no field \"nope\""),
        (provide("{ collection: 'results', fields: ['id'] }"), "the field \"id\" of notes/results is a system column"),
        (
            provide("{ collection: 'private', fields: ['secret'] }"),
            "the field \"secret\" of notes/private has a read rule: an audit row has one read rule for all its values",
        ),
        (
            provide("{ collection: 'private', fields: ['name'], redact: ['name'] }"),
            "the field \"name\" of notes/private is both recorded and redacted",
        ),
        (
            provide("{ collection: 'private', fields: ['name'], redact: ['_doc'] }"),
            "the field \"_doc\" of notes/private is a system column",
        ),
        (
            provide("{ collection: 'private', fields: ['name'], redact: ['owner'], parent: 'owner' }"),
            "the parent \"owner\" of notes/private is redacted: each reader of a row reads its parent",
        ),
        (
            provide("{ collection: 'private', fields: ['name'], parent: 'guard' }"),
            "the parent \"guard\" of notes/private has a read rule: each reader of a row reads its parent",
        ),
        (
            provide("{ collection: 'results', fields: ['name'], parent: 'name' }"),
            "the parent \"name\" of notes/results is not a required relation field",
        ),
        (
            provide("{ collection: 'private', fields: ['name'], parent: 'owner' }"),
            "the parent \"owner\" of notes/private is wider than the record: each signed-in user reads users",
        ),
    ];
    for (code, reason) in cases {
        let (refused, message, position) = refusal(&code);
        assert_eq!(refused, "audit_registration", "{code}");
        assert_eq!(message, format!("registries.provide: the entry of the registry `ferrobase.audit` is refused: {reason}"), "{code}");
        assert!(position.starts_with("server/notes.js:"), "{position}");
    }
}

/// The server of a test: a database of `schema()` and the pool of `code`, whose entries the start installed.
struct Server {
    _dir: tempfile::TempDir,
    db: Arc<Database>,
    pool: Arc<Pool>,
}

fn server(code: &str) -> Server {
    let pool = start(code).unwrap_or_else(|error| panic!("the pool did not start: {error}"));
    let dir = ferrobase_testlog::private_tempdir();
    let options = Options { durability: Durability::Off, ..Options::default() };
    let db = Database::open(&dir.path().join("data"), schema(), options).unwrap();
    let ddl = data_support::ddl(&schema());
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    let db = Arc::new(db);
    assert_eq!(install(&pool, &db, pool.generation().0).unwrap(), AuditInstall::Installed);
    Server { _dir: dir, db, pool }
}

impl Server {
    /// Creates the row `short` of `address` with full authority and gives the count of the audit rows of that record.
    fn create(&self, address: &str, short: &str) -> i64 {
        let row: Row = [("id".to_string(), Value::Text(test_id(short))), ("name".to_string(), Value::Text("n".into()))].into();
        self.db.write_as(&Authority::Full, vec![Op::Insert { collection: collection(address), row }]).unwrap();
        let record = test_id(short);
        self.db.read_for_tests(move |conn| conn.query_row("SELECT count(*) FROM audit WHERE record = ?1", [record], |r| r.get(0))).unwrap()
    }

    fn registered(&self) -> Vec<String> {
        self.db.schema().audit().iter().map(|(name, _)| name.to_string()).collect()
    }
}

/// JR3 (spec 3.2): the entry of a JS package registers its collection: after the install of the start, a write of it
/// writes its row, beside the declared collection; a collection with no entry writes none.
#[test]
fn an_entry_registers_its_collection_and_a_write_writes_its_row() {
    let server = server(RESULTS);
    assert_eq!(provided(&server.pool).unwrap().iter().map(|entry| entry.collection.clone()).collect::<Vec<_>>(), ["results"]);
    assert_eq!(server.registered(), ["notes/locked", "notes/results"]);
    assert_eq!(server.create("notes/results", "r1"), 1);
    assert_eq!(server.create("notes/locked", "l1"), 1);
    assert_eq!(server.create("notes/extras", "o1"), 0);
}

/// JR3b (audit-read Task 1): `readers` is `rule` when the entry does not give it, and `'managers'` gives
/// `AuditReaders::Managers` to the installed entry.
#[test]
fn the_readers_of_an_entry_reach_the_installed_set() {
    let code = "registries.provide('ferrobase.audit', { collection: 'results', fields: ['name'], readers: 'managers' })\n\
                registries.provide('ferrobase.audit', { collection: 'extras', fields: ['name'], readers: 'rule' })\n";
    let server = server(&format!("{code}registries.provide('ferrobase.audit', {{ collection: 'private', fields: ['name'] }})\n"));
    let readers = |address: &str| server.db.schema().audit().get(&collection(address)).map(|entry| entry.readers);
    assert_eq!(readers("notes/results"), Some(AuditReaders::Managers));
    assert_eq!(readers("notes/extras"), Some(AuditReaders::Rule));
    assert_eq!(readers("notes/private"), Some(AuditReaders::Rule), "no readers: rule");
}

/// JR3c (audit-read Task 4): `redact` is empty when the entry does not give it, and its fields reach the installed
/// entry; a redacted field may have a field read rule, and `fields` may then be empty.
#[test]
fn the_redacted_fields_of_an_entry_reach_the_installed_set() {
    let code = "registries.provide('ferrobase.audit', { collection: 'private', fields: [], redact: ['secret', 'name'] })\n";
    let server = server(&format!("{code}{RESULTS}"));
    let redact = |address: &str| server.db.schema().audit().get(&collection(address)).map(|entry| entry.redact.clone());
    assert_eq!(redact("notes/private"), Some(vec!["secret".to_string(), "name".to_string()]));
    assert_eq!(redact("notes/results"), Some(Vec::new()), "no redact: none");
}

/// JR4 (plan risk R3): a refused bundle does not swap and its entries are not installed; after a swap that drops the
/// entry, a write before the install still uses the old set, and after the install no write of the collection writes a
/// row. The set follows the generation.
#[test]
fn after_a_swap_that_drops_the_entry_the_install_stops_the_rows() {
    let server = server(RESULTS);
    let before = server.pool.generation().0;
    let refused = server
        .pool
        .swap(bundle(&format!("{PRELUDE}registries.provide('ferrobase.audit', {{ collection: 'extras', fields: ['nope'] }})\n")));
    assert!(matches!(refused, Err(PoolError::Load(LoadError::Registration { code: "audit_registration", .. }))), "{refused:?}");
    assert_eq!(server.pool.generation().0, before, "a refused bundle does not swap");

    server
        .pool
        .swap(bundle(&format!("{PRELUDE}registries.provide('ferrobase.audit', {{ collection: 'extras', fields: ['name'] }})\n")))
        .unwrap();
    assert_eq!(server.create("notes/results", "r1"), 1, "between the swap and the install, the old set records results");
    assert_eq!(server.create("notes/extras", "o1"), 0, "between the swap and the install, extras is not recorded yet");
    assert_eq!(install(&server.pool, &server.db, server.pool.generation().0).unwrap(), AuditInstall::Installed);
    assert_eq!(server.registered(), ["notes/extras", "notes/locked"]);
    assert_eq!(server.create("notes/results", "r2"), 0, "after the install, the dropped entry writes no row");
    assert_eq!(server.create("notes/extras", "o2"), 1);
}

/// The source of the follower in a test: the number of the generation of `pool` and the pool. Production reads the number
/// and the pool of the live generation together.
fn current(pool: &Arc<Pool>) -> CurrentPool {
    let pool = pool.clone();
    Arc::new(move || Some((pool.generation().0, pool.clone())))
}

/// JR5: the follower installs the entries of each swap: after the watch of its installs moves, the dropped entry writes
/// no row and the new one writes its row. Here the watch is the swap watch of the pool; production drives `follow` with
/// `live.replaced()`, and the reload test (`reload::a_reload_that_drops_an_audit_entry_stops_its_rows_after_the_install`
/// of the `ferrobase` crate) covers that wiring.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_follower_installs_the_entries_of_each_swap() {
    let server = server(RESULTS);
    let follower = follow(current(&server.pool), server.pool.swapped(), Arc::downgrade(&server.db)).unwrap();
    let mut installs = follower.installs();
    installs.borrow_and_update();

    server
        .pool
        .swap(bundle(&format!("{PRELUDE}registries.provide('ferrobase.audit', {{ collection: 'extras', fields: ['name'] }})\n")))
        .unwrap();
    if tokio::time::timeout(HANG_GUARD, installs.changed()).await.is_err() {
        panic!("the follower did not install in {HANG_GUARD:?}");
    }

    assert_eq!(server.registered(), ["notes/extras", "notes/locked"]);
    assert_eq!(server.create("notes/results", "r1"), 0);
    assert_eq!(server.create("notes/extras", "o1"), 1);
}

/// JR6 (fix round 1 of Task 4): the follower gives the number of the generation as the stamp. When the writer has the set
/// of a newer generation (as after the hold of an operation), the install of the follower changes nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_follower_does_not_replace_a_newer_set() {
    let server = server(RESULTS);
    let newer = server.pool.generation().0 + 10;
    assert_eq!(install(&server.pool, &server.db, newer).unwrap(), AuditInstall::Installed);
    let follower = follow(current(&server.pool), server.pool.swapped(), Arc::downgrade(&server.db)).unwrap();
    let mut installs = follower.installs();
    installs.borrow_and_update();

    server
        .pool
        .swap(bundle(&format!("{PRELUDE}registries.provide('ferrobase.audit', {{ collection: 'extras', fields: ['name'] }})\n")))
        .unwrap();
    if tokio::time::timeout(HANG_GUARD, installs.changed()).await.is_err() {
        panic!("the follower did not install in {HANG_GUARD:?}");
    }

    assert_eq!(
        (server.registered(), server.db.schema().audit().stamp()),
        (vec!["notes/locked".to_string(), "notes/results".to_string()], newer)
    );
    assert_eq!(server.create("notes/results", "r1"), 1, "the newer set stays");
    assert_eq!(server.create("notes/extras", "o1"), 0);
}

/// JR7 (CI fix 5): a swap whose install reaches the writer after the orderly stop of the database (a server that stops
/// right after its start or a reload) loses nothing: no batch reads a set any more. The follower says so at the level
/// info, with no error, and ends. The close of the writer is the seam: it ends before the swap, so the install always
/// finds the writer stopped.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_install_after_the_stop_of_the_writer_is_no_error() {
    let server = server(RESULTS);
    let (logs, ()) = ferrobase_testlog::capture_async(async {
        let follower = follow(current(&server.pool), server.pool.swapped(), Arc::downgrade(&server.db)).unwrap();
        let mut installs = follower.installs();
        installs.borrow_and_update();
        server.db.close().unwrap();

        server
            .pool
            .swap(bundle(&format!("{PRELUDE}registries.provide('ferrobase.audit', {{ collection: 'extras', fields: ['name'] }})\n")))
            .unwrap();
        if tokio::time::timeout(HANG_GUARD, installs.changed()).await.is_err() {
            panic!("the follower did not install in {HANG_GUARD:?}");
        }
    })
    .await;

    let errors: Vec<_> = logs.events.iter().filter(|event| event.level == tracing::Level::ERROR).collect();
    assert!(errors.is_empty(), "{errors:?}");
    let stopped = logs.events_named("audit_install_after_stop");
    assert_eq!(stopped.iter().map(|event| event.level).collect::<Vec<_>>(), [tracing::Level::INFO], "{:?}", logs.events);
}
