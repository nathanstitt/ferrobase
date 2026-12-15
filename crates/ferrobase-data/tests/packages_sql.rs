//! Raw SQL and triggers by package (plan 4a-2, Task 4, a security task): a statement of the code of a package reaches the
//! tables of the package itself, of its peers and of core, and a trigger cannot cross that line, nor can the trigger of a
//! table that a record write fires (ruling 24).
//!
//! Test rules: no sleep, no poll, no time bound, no random input.
#[path = "support/scripted.rs"]
#[allow(dead_code, reason = "this binary uses a part of the scripted session")]
mod scripted;
#[allow(dead_code, reason = "this binary uses the DDL of the support module")]
mod support;

use std::sync::Arc;

use ferrobase_data::{
    Authority, CollectionName, Database, DbError, HookTable, Op, Options, Origin, PackageAccess, PackageName, Peers, Schema, SqlScope,
    SqlValue, TxReply, TxRequest, Value, WriteClaim, WriteError, test_id,
};
use scripted::Scripted;

const SCHEMA: &str = r#"{
    "formatVersion": 6,
    "collections": {
        "items": {
            "fields": { "title": { "type": "text", "required": false } },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        }
    }
}"#;

fn name(text: &str) -> PackageName {
    PackageName::parse(text).unwrap()
}

fn schema() -> Schema {
    let mut schema = Schema::from_compiled(&name("notes"), SCHEMA).unwrap();
    schema.merge(Schema::from_compiled(&name("crm"), SCHEMA).unwrap()).unwrap();
    schema
}

/// `notes` has no peer; `crm` requires `notes`.
fn access() -> Arc<PackageAccess> {
    let crm = Peers { required: [name("notes")].into(), optional: Default::default() };
    Arc::new(PackageAccess::new([(name("notes"), Peers::default()), (name("crm"), crm)].into()))
}

fn scope(package: &str) -> SqlScope {
    SqlScope { package: name(package), access: access() }
}

fn origin() -> Origin {
    Origin { request_id: "sql".into(), caller: None, depth: 0, chain: Vec::new(), mark: None }
}

/// The trigger of `notes_items` that writes `crm_items`: a package that cannot address `crm` cannot make it write there.
const LEAK: &str = "CREATE TRIGGER notes_items_leak AFTER INSERT ON notes_items BEGIN
    INSERT INTO crm_items (id, title) VALUES ('7' || substr(NEW.id, 2), NEW.title);
END;";

struct Fx {
    db: Arc<Database>,
    _dir: tempfile::TempDir,
}

fn open(with_trigger: bool) -> Fx {
    let dir = tempfile::tempdir().unwrap();
    let options = Options { durability: ferrobase_data::Durability::Off, packages: Some(access()), ..Options::default() };
    let db = Database::open(&dir.path().join("data"), schema(), options).unwrap();
    let ddl = format!("{}{}", support::ddl(&schema()), if with_trigger { LEAK } else { "" });
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    Fx { db: Arc::new(db), _dir: dir }
}

impl Fx {
    /// The statement `text` of `package` in a transaction, which holds the writer.
    fn in_transaction(&self, package: &str, text: &str, params: Vec<SqlValue>) -> Result<(), DbError> {
        let tx = self.db.transaction(origin(), Scripted::boxed(HookTable::default(), Vec::new()).0).unwrap();
        let answer = tx.request(TxRequest::Sql { text: text.into(), params, scope: Some(scope(package)) });
        match answer {
            TxReply::SqlRows(_) => Ok(()),
            TxReply::Failed(error) => Err(error),
            other => panic!("{text}: {other:?}"),
        }
    }

    /// The statement `text` of `package` outside a transaction.
    fn outside(&self, package: &str, text: &str, params: &[SqlValue]) -> Result<(), DbError> {
        self.db.sql_unless_gone(origin(), (text, params), WriteClaim::new(), Some(scope(package))).map(|_| ())
    }

    fn count(&self, table: &'static str) -> i64 {
        self.db.read_for_tests(move |conn| conn.query_row(&format!("SELECT count(*) FROM {table}"), [], |row| row.get(0))).unwrap()
    }
}

fn code_of(result: Result<(), DbError>) -> String {
    match result {
        Ok(()) => "ok".to_string(),
        Err(error) if error.code == "sql_not_a_peer" => error.code.to_string(),
        Err(error) => format!("{}: {}", error.code, error.message),
    }
}

fn id(short: &str) -> SqlValue {
    SqlValue::Text(test_id(short))
}

/// A2. A package reads and writes the tables of itself and of its peers, and its statement on the table of another package
/// is `sql_not_a_peer`, outside a transaction and in one, for a read and for each kind of write.
#[test]
fn raw_sql_reaches_only_peers() {
    let fx = open(false);
    let refused = [
        "SELECT * FROM crm_items",
        "SELECT * FROM CRM_ITEMS",
        "INSERT INTO crm_items (id, title) VALUES (?, 'x')",
        "UPDATE crm_items SET title = 'x'",
        "DELETE FROM crm_items",
        "SELECT * FROM notes_items WHERE id IN (SELECT id FROM crm_items)",
    ];
    for text in refused {
        let params: Vec<SqlValue> = if text.contains('?') { vec![id("a")] } else { Vec::new() };
        assert_eq!(code_of(fx.outside("notes", text, &params)), "sql_not_a_peer", "outside: {text}");
        assert_eq!(code_of(fx.in_transaction("notes", text, params)), "sql_not_a_peer", "in a transaction: {text}");
    }
    assert_eq!(fx.count("crm_items"), 0);

    // Its own tables, and for `crm` the tables of its peer `notes`: they work.
    assert_eq!(code_of(fx.outside("notes", "INSERT INTO notes_items (id, title) VALUES (?, 'own')", &[id("a")])), "ok");
    assert_eq!(code_of(fx.in_transaction("crm", "INSERT INTO notes_items (id, title) VALUES (?, 'peer')", vec![id("b")])), "ok");
    assert_eq!(code_of(fx.outside("crm", "SELECT notes_items.id FROM notes_items JOIN crm_items ON 1 = 1", &[])), "ok");
    assert_eq!(fx.count("notes_items"), 1, "the transaction of the peer was not committed");
}

/// A3. A trigger cannot cross the line: the statement of `notes` on its table fires a trigger that writes a table of
/// `crm`, and is refused with the row of its own table not written; the same statement of `crm`, which can address both
/// tables, writes both.
#[test]
fn a_trigger_cannot_cross() {
    let fx = open(true);
    let insert = "INSERT INTO notes_items (id, title) VALUES (?, 'a')";
    assert_eq!(code_of(fx.outside("notes", insert, &[id("a")])), "sql_not_a_peer");
    assert_eq!(code_of(fx.in_transaction("notes", insert, vec![id("a")])), "sql_not_a_peer");
    assert_eq!((fx.count("notes_items"), fx.count("crm_items")), (0, 0));
    assert_eq!(code_of(fx.outside("crm", insert, &[id("b")])), "ok");
    assert_eq!((fx.count("notes_items"), fx.count("crm_items")), (1, 1));
}

/// A4. The same trigger fired by a record write of `notes/items` is refused: the write fails with `sql_not_a_peer` and
/// leaves no row, in either table.
#[test]
fn a_trigger_of_a_record_write_cannot_cross() {
    let fx = open(true);
    let row = [("id".to_string(), Value::Text(test_id("a"))), ("title".to_string(), Value::Text("a".into()))].into();
    let insert = Op::Insert { collection: CollectionName::parse("notes/items").unwrap(), row };
    match fx.db.write_as(&Authority::Full, vec![insert]) {
        Err(error @ WriteError::NotAPeer(_)) => assert_eq!(error.code(), "sql_not_a_peer"),
        other => panic!("the write must be refused with sql_not_a_peer: {other:?}"),
    }
    assert_eq!((fx.count("notes_items"), fx.count("crm_items")), (0, 0));
}
