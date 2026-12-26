//! The read API of the audit log in the data layer (`Database::audit_log`, `Database::audit_log_as`; design
//! `docs/specs/2026-12-22-audit-core-design.md`, section 12): the filters, the order and the cursor, the checks of a
//! query, the reader `Managers`, and the reader of a user, read in the read transaction of the page.
//!
//! Most tests put rows into `audit` with a plain connection to the file of the database (no authorizer): the rows of an
//! event and rows with a chosen `at`, `_seq` and id cannot come from a write of the data layer. The order of a test of a
//! real write comes from writes. A model of the filters in this file gives the rows that each page must have.
//!
//! The check of the reader of a user here is a stand-in with the semantics of the auth crate (the auth crate attaches the
//! real one; its tests are in `ferrobase-auth`): a superuser reads all, the role `admin` reads as a manager, a disabled
//! or deleted user and each other user read nothing.
//!
//! Test rules: no sleep, no time bound, no random input. Each data directory is a private (0700) tempdir.
use crate::audit_fixture;
use crate::support;

use std::sync::Arc;

use ferrobase_data::{
    AuditCursor, AuditEntry, AuditLogError, AuditOp, AuditPage, AuditQuery, AuditReader, AuditReaderCheck, AuditReaders, AuditSet,
    Authority, CollectionName, Database, Op, Options, PackageName, Row, RowId, Schema, TestClock, Value, new_ulid, test_id,
};
use rusqlite::OptionalExtension as _;

/// The package `demo`: `a`, `b` and `c` (readers `rule`) and `m` (readers `managers`), each with `title`.
const DEMO: &str = r#"{"formatVersion":7,"collections":{
    "a":{"fields":{"title":{"type":"text","required":false}},"indexes":[],"rules":{"read":{},"create":{},"update":{},"delete":{}}},
    "b":{"fields":{"title":{"type":"text","required":false}},"indexes":[],"rules":{"read":{},"create":{},"update":{},"delete":{}}},
    "c":{"fields":{"title":{"type":"text","required":false}},"indexes":[],"rules":{"read":{},"create":{},"update":{},"delete":{}}},
    "m":{"fields":{"title":{"type":"text","required":false}},"indexes":[],"rules":{"read":{},"create":{},"update":{},"delete":{}}}}}"#;

/// The core: `audit` of the compiled core schema, and a `users` with the columns that the reader check reads.
fn core() -> String {
    let mut core: serde_json::Value = serde_json::from_str(&audit_fixture::core_audit()).unwrap();
    core["collections"]["users"] = serde_json::json!({
        "fields": {
            "role": {"type": "text", "required": false},
            "superuser": {"type": "bool", "required": true, "default": false},
            "disabled": {"type": "bool", "required": true, "default": false},
            "deleted": {"type": "bool", "required": true, "default": false}
        },
        "indexes": [],
        "rules": {"read": {}, "create": null, "update": null, "delete": null}
    });
    core.to_string()
}

fn name(address: &str) -> CollectionName {
    CollectionName::parse(address).unwrap()
}

fn schema() -> Schema {
    let mut schema = Schema::from_compiled(&PackageName::builtin(), &core()).unwrap();
    schema.merge(Schema::from_compiled(&PackageName::parse("demo").unwrap(), DEMO).unwrap()).unwrap();
    let entry = |readers| AuditEntry { fields: vec!["title".into()], redact: Vec::new(), parent: None, readers };
    let set = AuditSet::new([
        (name("demo/a"), entry(AuditReaders::Rule)),
        (name("demo/b"), entry(AuditReaders::Rule)),
        (name("demo/c"), entry(AuditReaders::Rule)),
        (name("demo/m"), entry(AuditReaders::Managers)),
    ])
    .with_managers(vec!["admin".into()]);
    schema.set_audit(set);
    schema.validate().unwrap();
    schema
}

/// The time of the test clock, in ms.
const NOW: i64 = 1_800_000_000_000;

struct Fx {
    db: Database,
    dir: tempfile::TempDir,
}

fn open() -> Fx {
    let dir = ferrobase_testlog::private_tempdir();
    let options = Options { clock: Arc::new(TestClock::at(NOW)), durability: ferrobase_data::Durability::Off, ..Options::default() };
    let db = Database::open(&dir.path().join("data"), schema(), options).unwrap();
    let ddl = support::ddl(&schema());
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    Fx { db, dir }
}

/// One row to put into `audit`.
#[derive(Debug, Clone)]
struct Seeded {
    id: String,
    at: i64,
    seq: i64,
    op: &'static str,
    collection: Option<String>,
    record: Option<String>,
    actor: Option<String>,
    kind: Option<String>,
}

impl Fx {
    /// Puts `rows` into `audit` through a plain connection to the file (see the module doc). The connection of the test
    /// has no authorizer: it stands for the core writer of the events, which holds the pass of the audit log.
    fn seed(&self, rows: &[Seeded]) {
        let conn = ferrobase_data::connection::open(ferrobase_data::database_file(&self.dir.path().join("data"))).unwrap();
        conn.authorizer(None::<fn(rusqlite::hooks::AuthContext<'_>) -> rusqlite::hooks::Authorization>);
        let mut insert = conn
            .prepare(
                "INSERT INTO audit (id, at, op, collection, record, parent, actor_kind, actor, changes, kind, detail, package, _seq, _version) \
                 VALUES (?1, ?2, ?3, ?4, ?5, NULL, ?6, ?7, ?8, ?9, ?10, ?11, ?12, 1)",
            )
            .unwrap();
        for row in rows {
            let event = row.op == "event";
            let actor_kind = if row.actor.is_some() { "user" } else { "system" };
            let changes = (!event).then_some(r#"{"title":[null,"t"]}"#);
            let detail = event.then_some(r#"{"n":1}"#);
            let package = event.then_some("demo");
            insert
                .execute(rusqlite::params![
                    row.id,
                    row.at,
                    row.op,
                    row.collection,
                    row.record,
                    actor_kind,
                    row.actor,
                    changes,
                    row.kind,
                    detail,
                    package,
                    row.seq
                ])
                .unwrap();
        }
    }

    /// Each page of `query` for `reader`, through the cursor; the ids of the rows in order.
    fn pages(&self, reader: AuditReader, query: &AuditQuery) -> Vec<String> {
        let mut query = query.clone();
        let limit = usize::try_from(query.limit).unwrap();
        let mut ids = Vec::new();
        for _ in 0..1000 {
            let page = self.db.audit_log(reader, &query).unwrap();
            assert!(page.rows.len() <= limit);
            ids.extend(page.rows.iter().map(|row| row.id.clone()));
            match page.next {
                Some(next) => {
                    assert_eq!(page.rows.len(), limit, "a page before the end is full");
                    query.before = Some(AuditCursor::parse(&next.to_string()).unwrap());
                }
                None => return ids,
            }
        }
        panic!("the pages do not end");
    }
}

/// The id of row `n` of [`model`]: its time part is its `at`, and its random part does not follow `n`, so two rows of one
/// ms and of one commit are not in the order of `n`.
fn id_of(n: u64, at: i64) -> String {
    let mixed = n.wrapping_mul(0x9E37_79B9_7F4A_7C15).rotate_left(17);
    let mut random = [0u8; 10];
    random[2..].copy_from_slice(&mixed.to_be_bytes());
    new_ulid(u64::try_from(at).unwrap(), random)
}

const COLLECTIONS: [Option<&str>; 5] = [Some("demo/a"), Some("demo/b"), Some("demo/c"), Some("demo/m"), None];
const KINDS: [&str; 3] = ["mail.sent", "login", "mail.read"];
const ACTORS: [&str; 3] = ["u1", "u2", "u3"];

/// 150 rows: 4 rows share each `at`, 2 rows each commit (`_seq`). The collections, ops, records, actors and kinds
/// cycle; each fifth row is an event with no collection, and some rows of `m` are events of `m`.
fn model() -> Vec<Seeded> {
    (0..150_usize)
        .map(|n| {
            let at = 1_000 + i64::try_from(n / 4).unwrap();
            let collection = COLLECTIONS[n % 5].map(str::to_string);
            let event = collection.is_none() || (collection.as_deref() == Some("demo/m") && n % 3 == 0);
            let op = if event { "event" } else { ["create", "update", "delete"][n % 3] };
            let record = match (&collection, event) {
                (None, _) => None,
                (Some(_), true) => Some("r1".to_string()),
                (Some(_), false) => Some(format!("r{}", n % 4)),
            };
            Seeded {
                id: id_of(u64::try_from(n).unwrap(), at),
                at,
                seq: i64::try_from(n / 2).unwrap() + 1,
                op,
                collection,
                record,
                actor: (n % 8 != 0).then(|| ACTORS[n % 3].to_string()),
                kind: event.then(|| KINDS[n % 3].to_string()),
            }
        })
        .collect()
}

/// The ids of the rows of `rows` that `reader` reads with the filters of `query`, newest first: the model of the read.
fn expected(rows: &[Seeded], reader: AuditReader, query: &AuditQuery) -> Vec<String> {
    let asked: Vec<String> = query.collections.iter().map(CollectionName::to_string).collect();
    let mut passed: Vec<&Seeded> = rows
        .iter()
        .filter(|row| reader == AuditReader::All || row.collection.as_deref().is_none_or(|c| c == "demo/m"))
        .filter(|row| asked.is_empty() || row.collection.as_ref().is_some_and(|c| asked.contains(c)))
        .filter(|row| query.actor.is_none() || row.actor == query.actor)
        .filter(|row| query.record.is_none() || row.record == query.record)
        .filter(|row| query.from.is_none_or(|from| row.at >= from) && query.to.is_none_or(|to| row.at < to))
        .filter(|row| query.ops.is_empty() || query.ops.iter().any(|op| op.as_str() == row.op))
        .filter(|row| query.kinds.is_empty() || row.kind.as_ref().is_some_and(|kind| query.kinds.contains(kind)))
        .collect();
    passed.sort_by(|a, b| (b.at, b.seq, &b.id).cmp(&(a.at, a.seq, &a.id)));
    passed.iter().map(|row| row.id.clone()).collect()
}

fn query(limit: u32) -> AuditQuery {
    AuditQuery { limit, ..AuditQuery::default() }
}

/// R1: each filter, alone and mixed, for each reader: the pages through the cursor give exactly the rows of the model, in
/// the order (at, _seq, id) newest first, with no row twice and none left out at a page boundary.
#[test]
fn each_filter_gives_the_rows_of_the_model_in_order_across_the_pages() {
    let fx = open();
    let rows = model();
    fx.seed(&rows);
    let names = |list: &[&str]| list.iter().map(|address| name(address)).collect::<Vec<_>>();
    let cases: Vec<(&str, AuditQuery)> = vec![
        ("no filter", query(7)),
        ("actor", AuditQuery { actor: Some("u2".into()), ..query(5) }),
        ("one collection", AuditQuery { collections: names(&["demo/b"]), ..query(4) }),
        ("two collections", AuditQuery { collections: names(&["demo/a", "demo/c"]), ..query(6) }),
        ("a collection twice", AuditQuery { collections: names(&["demo/a", "demo/a"]), ..query(6) }),
        ("collections and actor", AuditQuery { collections: names(&["demo/a", "demo/m"]), actor: Some("u1".into()), ..query(3) }),
        ("record", AuditQuery { collections: names(&["demo/b"]), record: Some("r1".into()), ..query(2) }),
        (
            "record and actor",
            AuditQuery { collections: names(&["demo/c"]), record: Some("r2".into()), actor: Some("u3".into()), ..query(2) },
        ),
        ("from and to", AuditQuery { from: Some(1_005), to: Some(1_020), ..query(9) }),
        ("from only", AuditQuery { from: Some(1_030), ..query(9) }),
        ("to only", AuditQuery { to: Some(1_004), ..query(9) }),
        ("ops", AuditQuery { ops: vec![AuditOp::Delete, AuditOp::Create], ..query(8) }),
        ("events", AuditQuery { ops: vec![AuditOp::Event], ..query(8) }),
        ("kinds", AuditQuery { kinds: vec!["login".into()], ..query(3) }),
        (
            "kinds and collection",
            AuditQuery { kinds: vec!["mail.sent".into(), "mail.read".into()], collections: names(&["demo/m"]), ..query(2) },
        ),
        ("actor and time", AuditQuery { actor: Some("u1".into()), from: Some(1_010), to: Some(1_030), ..query(2) }),
        ("one row a page", query(1)),
        ("the largest page", query(200)),
    ];
    for (label, case) in &cases {
        for reader in [AuditReader::All, AuditReader::Managers] {
            let want = expected(&rows, reader, case);
            assert!(reader == AuditReader::Managers || !want.is_empty(), "{label}: the model has rows");
            assert_eq!(fx.pages(reader, case), want, "{label}, {reader:?}");
        }
    }
}

/// R2: the rows of one commit share `at` and `_seq`: the id orders them, and a page boundary inside the commit leaves no
/// row out and gives none twice. A row of a later commit in the same ms comes first.
#[test]
fn a_page_boundary_inside_one_commit_leaves_no_row_out() {
    let fx = open();
    let mut rows: Vec<Seeded> = (0..9)
        .map(|n| Seeded {
            id: id_of(n, 5_000),
            at: 5_000,
            seq: 40,
            op: "create",
            collection: Some("demo/a".into()),
            record: Some(format!("r{n}")),
            actor: None,
            kind: None,
        })
        .collect();
    rows.push(Seeded { id: id_of(100, 5_000), seq: 41, ..rows[0].clone() });
    rows.push(Seeded { id: id_of(101, 4_999), at: 4_999, seq: 39, ..rows[0].clone() });
    fx.seed(&rows);
    let all = expected(&rows, AuditReader::All, &query(2));
    assert_eq!(all[0], id_of(100, 5_000), "the later commit of the same ms first");
    assert_eq!(all.last(), Some(&id_of(101, 4_999)));
    for limit in [1, 2, 3, 4, 10] {
        assert_eq!(fx.pages(AuditReader::All, &query(limit)), all, "limit {limit}");
        let one = AuditQuery { collections: vec![name("demo/a")], ..query(limit) };
        assert_eq!(fx.pages(AuditReader::All, &one), all, "limit {limit}, one collection");
    }
    let page = fx.db.audit_log(AuditReader::All, &query(11)).unwrap();
    assert_eq!(page.rows.len(), 11);
    assert_eq!(page.next, None, "the last page has no next");
}

fn insert(collection: &str, short: &str) -> Op {
    let row: Row = [("id".to_string(), Value::Text(test_id(short))), ("title".to_string(), Value::Text(short.into()))].into();
    Op::Insert { collection: name(collection), row }
}

/// R3: the rows of real writes, all in one ms (the test clock does not move): the later commit first, then the rows of
/// one commit by id; each column is there, with `changes` as JSON.
#[test]
fn the_rows_of_real_writes_come_newest_first_with_each_column() {
    let fx = open();
    fx.db.write_as(&Authority::Full, vec![insert("demo/a", "x1"), insert("demo/a", "x2"), insert("demo/b", "x3")]).unwrap();
    let set: Row = [("title".to_string(), Value::Text("new".into()))].into();
    fx.db
        .write_as(&Authority::Full, vec![Op::Update { collection: name("demo/a"), id: RowId::from(test_id("x1").as_str()), set }])
        .unwrap();

    let page = fx.db.audit_log(AuditReader::All, &AuditQuery::default()).unwrap();
    let shape: Vec<(String, Option<String>, Option<String>)> =
        page.rows.iter().map(|row| (row.op.clone(), row.collection.clone(), row.record.clone())).collect();
    assert_eq!(shape[0], ("update".to_string(), Some("demo/a".to_string()), Some(test_id("x1"))));
    let mut creates = page.rows[1..].to_vec();
    assert!(creates.iter().all(|row| row.op == "create" && row.at == NOW && row.seq == page.rows[3].seq));
    let ids: Vec<String> = creates.iter().map(|row| row.id.clone()).collect();
    creates.sort_by(|a, b| b.id.cmp(&a.id));
    assert_eq!(ids, creates.iter().map(|row| row.id.clone()).collect::<Vec<_>>(), "one commit: by id, newest first");
    let update = &page.rows[0];
    assert!(update.seq > page.rows[1].seq);
    assert_eq!(update.at, NOW);
    assert_eq!(update.actor_kind, "system");
    assert_eq!(update.changes, Some(serde_json::json!({"title": ["x1", "new"]})));
    assert_eq!((update.kind.clone(), update.detail.clone(), update.package.clone(), update.parent.clone()), (None, None, None, None));
    assert_eq!(page.next, None);
    let json = serde_json::to_value(&page).unwrap();
    let keys: std::collections::BTreeSet<String> = json["rows"][0].as_object().unwrap().keys().cloned().collect();
    let want: std::collections::BTreeSet<String> = [
        "id",
        "at",
        "op",
        "collection",
        "record",
        "parent",
        "actor_kind",
        "actor",
        "changes",
        "kind",
        "detail",
        "package",
        "_seq",
        "_version",
    ]
    .iter()
    .map(|key| (*key).to_string())
    .collect();
    assert_eq!(keys, want);
    assert_eq!(json["next"], serde_json::Value::Null);
}

fn code(result: Result<AuditPage, AuditLogError>) -> &'static str {
    match result {
        Ok(page) => panic!("the read was not refused: {} rows", page.rows.len()),
        Err(error) => error.code(),
    }
}

/// R4: a cursor parses only in the form that the server writes; each other text is `audit_cursor`.
#[test]
fn a_cursor_parses_only_in_the_form_that_the_server_writes() {
    // An id with letters, so that its lower-case form is another text.
    let ulid = "01ARZ3NDEKTSV4RRFFQ69G5FAV";
    let good = format!("1700.12.{ulid}");
    assert_eq!(AuditCursor::parse(&good).unwrap().to_string(), good);
    assert_eq!(AuditCursor::parse(&format!("-5.0.{ulid}")).unwrap().to_string(), format!("-5.0.{ulid}"));
    let bad = [
        String::new(),
        "1.2".into(),
        format!("1.2.{ulid}.3"),
        format!("x.1.{ulid}"),
        format!("01.1.{ulid}"),
        format!("+1.1.{ulid}"),
        format!("-0.1.{ulid}"),
        format!("1.-1.{ulid}"),
        format!("1.01.{ulid}"),
        format!("1..{ulid}"),
        format!(" 1.1.{ulid}"),
        format!("1.1.{ulid}\n"),
        format!("1.1.{}", ulid.to_lowercase()),
        "1.1.not-an-id".into(),
        format!("99999999999999999999.1.{ulid}"),
        format!("1.1.{ulid}'; DROP TABLE audit; --"),
    ];
    for text in &bad {
        let refused = AuditCursor::parse(text).expect_err(text);
        assert_eq!(refused.code(), "audit_cursor", "{text:?}");
    }
}

/// R5: the checks of a query: the limit is 1 to 200, at most 64 collections and 64 kinds, a record needs exactly one
/// collection, a text is 1 to 255 bytes, `from` is before `to`, a kind is a kind, and a collection is in the schema.
#[test]
fn a_query_out_of_its_limits_is_refused() {
    let fx = open();
    let read = |query: AuditQuery| fx.db.audit_log(AuditReader::All, &query);
    assert_eq!(code(read(query(0))), "audit_query");
    assert_eq!(code(read(query(201))), "audit_query");
    assert!(read(query(200)).is_ok());
    assert!(read(query(1)).is_ok());
    assert_eq!(AuditQuery::default().limit, 50);
    assert_eq!(code(read(AuditQuery { collections: vec![name("demo/a"); 65], ..query(5) })), "audit_query");
    assert!(read(AuditQuery { collections: vec![name("demo/a"); 64], ..query(5) }).is_ok());
    assert_eq!(code(read(AuditQuery { record: Some("r1".into()), ..query(5) })), "audit_query", "a record with no collection");
    let two = vec![name("demo/a"), name("demo/b")];
    assert_eq!(code(read(AuditQuery { record: Some("r1".into()), collections: two, ..query(5) })), "audit_query");
    assert_eq!(code(read(AuditQuery { record: Some(String::new()), collections: vec![name("demo/a")], ..query(5) })), "audit_query");
    assert_eq!(code(read(AuditQuery { actor: Some("u".repeat(256)), ..query(5) })), "audit_query");
    assert!(read(AuditQuery { actor: Some("u".repeat(255)), ..query(5) }).is_ok());
    assert_eq!(code(read(AuditQuery { actor: Some(String::new()), ..query(5) })), "audit_query");
    assert_eq!(code(read(AuditQuery { from: Some(10), to: Some(10), ..query(5) })), "audit_query");
    assert!(read(AuditQuery { from: Some(10), to: Some(11), ..query(5) }).is_ok());
    for kind in ["", "Login", "1x", "a b", &"k".repeat(65)] {
        assert_eq!(code(read(AuditQuery { kinds: vec![kind.to_string()], ..query(5) })), "audit_query", "{kind:?}");
    }
    assert!(read(AuditQuery { kinds: vec!["k".repeat(64)], ..query(5) }).is_ok());
    assert_eq!(code(read(AuditQuery { kinds: vec!["k".into(); 65], ..query(5) })), "audit_query");
    assert_eq!(code(read(AuditQuery { collections: vec![name("demo/nope")], ..query(5) })), "unknown_collection");
    // At most 4 ops, as in JS; a repeated op counts. 4 repeats give the page of the one op.
    fx.seed(&model());
    let ops = |ops: Vec<AuditOp>| AuditQuery { ops, ..query(200) };
    assert_eq!(code(read(ops(vec![AuditOp::Delete; 5]))), "audit_query");
    let all_ops = vec![AuditOp::Create, AuditOp::Update, AuditOp::Delete, AuditOp::Event, AuditOp::Create];
    assert_eq!(code(read(ops(all_ops))), "audit_query");
    let once = read(ops(vec![AuditOp::Delete])).unwrap();
    assert!(!once.rows.is_empty());
    assert_eq!(read(ops(vec![AuditOp::Delete; 4])).unwrap(), once);
}

/// R6: a manager reads the rows of `m` (records and its events) and the events with no collection, and nothing of `a`,
/// `b` or `c`: a collection of the query that a manager does not read gives an empty page, not an error.
#[test]
fn a_manager_reads_the_managers_collection_and_the_events_with_no_collection() {
    let fx = open();
    let rows = model();
    fx.seed(&rows);
    let page = fx.db.audit_log(AuditReader::Managers, &query(200)).unwrap();
    assert!(page.rows.iter().all(|row| row.collection.is_none() || row.collection.as_deref() == Some("demo/m")));
    assert!(page.rows.iter().any(|row| row.collection.is_none()), "an event with no collection");
    assert!(page.rows.iter().any(|row| row.collection.as_deref() == Some("demo/m") && row.op == "event"), "an event of m");
    assert!(page.rows.iter().any(|row| row.collection.as_deref() == Some("demo/m") && row.op != "event"), "a record row of m");
    for asked in [vec![name("demo/a")], vec![name("demo/a"), name("demo/b")]] {
        let page = fx.db.audit_log(AuditReader::Managers, &AuditQuery { collections: asked.clone(), ..query(50) }).unwrap();
        assert_eq!(page, AuditPage::default(), "{asked:?}");
    }
    let record = AuditQuery { collections: vec![name("demo/a")], record: Some("r1".into()), ..query(50) };
    assert_eq!(fx.db.audit_log(AuditReader::Managers, &record).unwrap(), AuditPage::default());
    assert!(!fx.db.audit_log(AuditReader::All, &record).unwrap().rows.is_empty());
    let record = AuditQuery { collections: vec![name("demo/m")], record: Some("r1".into()), ..query(50) };
    assert_eq!(fx.pages(AuditReader::Managers, &record), expected(&rows, AuditReader::Managers, &record));
}

/// The stand-in check of the module doc.
fn check() -> AuditReaderCheck {
    Arc::new(|conn, user| {
        let row: Option<(bool, Option<String>, bool, bool)> = conn
            .query_row("SELECT superuser, role, disabled, deleted FROM users WHERE id = ?1", [user], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
            })
            .optional()?;
        Ok(match row {
            Some((_, _, true, _) | (_, _, _, true)) | None => None,
            Some((true, ..)) => Some(AuditReader::All),
            Some((false, Some(role), ..)) if role == "admin" => Some(AuditReader::Managers),
            Some(_) => None,
        })
    })
}

fn user(short: &str, role: &str, superuser: bool) -> Op {
    let row: Row = [
        ("id".to_string(), Value::Text(test_id(short))),
        ("role".to_string(), Value::Text(role.into())),
        ("superuser".to_string(), Value::Bool(superuser)),
    ]
    .into();
    Op::Insert { collection: name("users"), row }
}

fn set_user(short: &str, field: &str, value: Value) -> Op {
    Op::Update { collection: name("users"), id: RowId::from(test_id(short).as_str()), set: [(field.to_string(), value)].into() }
}

/// R7: the reader of a user comes from its row, in the read transaction of the page: a superuser reads all, a manager
/// the manager view, a member and an unknown user are `forbidden`; a disable, a delete and a role change count at the
/// next read. With no check attached each read of a user is `forbidden`.
#[test]
fn the_reader_of_a_user_is_read_live_from_its_row() {
    let fx = open();
    let rows = model();
    fx.seed(&rows);
    fx.db
        .write_as(&Authority::Full, vec![user("dave", "member", true), user("ann", "admin", false), user("bob", "member", false)])
        .unwrap();
    let as_user = |short: &str| fx.db.audit_log_as(&test_id(short), &query(200));
    assert_eq!(code(as_user("ann")), "forbidden", "no check attached");

    fx.db.attach_audit_reader(check());
    let all = fx.db.audit_log(AuditReader::All, &query(200)).unwrap();
    let managers = fx.db.audit_log(AuditReader::Managers, &query(200)).unwrap();
    assert_ne!(all, managers);
    assert_eq!(as_user("dave").unwrap(), all, "a superuser");
    assert_eq!(as_user("ann").unwrap(), managers, "a manager");
    assert_eq!(code(as_user("bob")), "forbidden", "a member");
    assert_eq!(code(as_user("nobody")), "forbidden", "no such user");
    let bad = AuditQuery { limit: 0, ..AuditQuery::default() };
    assert_eq!(code(fx.db.audit_log_as(&test_id("bob"), &bad)), "audit_query", "the checks of the query come first");

    fx.db.write_as(&Authority::Full, vec![set_user("ann", "role", Value::Text("member".into()))]).unwrap();
    assert_eq!(code(as_user("ann")), "forbidden", "a role change counts at once");
    fx.db.write_as(&Authority::Full, vec![set_user("bob", "role", Value::Text("admin".into()))]).unwrap();
    assert_eq!(as_user("bob").unwrap(), managers, "a new manager reads at once");
    fx.db.write_as(&Authority::Full, vec![set_user("bob", "disabled", Value::Bool(true))]).unwrap();
    assert_eq!(code(as_user("bob")), "forbidden", "a disabled manager");
    fx.db.write_as(&Authority::Full, vec![set_user("dave", "deleted", Value::Bool(true))]).unwrap();
    assert_eq!(code(as_user("dave")), "forbidden", "a deleted superuser");
}
