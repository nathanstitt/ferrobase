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

fn crm_peers() -> Peers {
    Peers { required: [name("notes")].into(), optional: Default::default() }
}

fn schema() -> Schema {
    let mut schema = Schema::from_compiled(&name("notes"), SCHEMA).unwrap();
    schema.merge(Schema::from_compiled_with_peers(&name("crm"), SCHEMA, &crm_peers()).unwrap()).unwrap();
    schema
}

/// `crm` has a collection `lines` whose field `note` points to `notes/items`, with the action `on_delete`.
fn fk_schema(on_delete: &str) -> Schema {
    let crm = format!(
        r#"{{
    "formatVersion": 6,
    "collections": {{
        "items": {{
            "fields": {{ "title": {{ "type": "text", "required": false }} }},
            "indexes": [],
            "rules": {{ "read": {{}}, "create": {{}}, "update": {{}}, "delete": {{}} }}
        }},
        "lines": {{
            "fields": {{ "note": {{ "type": "relation", "target": "notes/items", "required": false, "onDelete": "{on_delete}" }} }},
            "indexes": [],
            "rules": {{ "read": {{}}, "create": {{}}, "update": {{}}, "delete": {{}} }}
        }}
    }}
}}"#
    );
    let mut schema = Schema::from_compiled(&name("notes"), SCHEMA).unwrap();
    schema.merge(Schema::from_compiled_with_peers(&name("crm"), &crm, &crm_peers()).unwrap()).unwrap();
    schema
}

/// `notes` has no peer; `crm` requires `notes`.
fn access_of(schema: &Schema) -> Arc<PackageAccess> {
    Arc::new(PackageAccess::new([(name("notes"), Peers::default()), (name("crm"), crm_peers())].into()).with_relations_of(schema))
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
    access: Arc<PackageAccess>,
    _dir: tempfile::TempDir,
}

fn open(with_trigger: bool) -> Fx {
    open_with(schema(), if with_trigger { LEAK } else { "" })
}

/// A database of `schema` with the SQL `extra` (triggers) after its tables.
fn open_with(schema: Schema, extra: &'static str) -> Fx {
    let dir = tempfile::tempdir().unwrap();
    let access = access_of(&schema);
    let options = Options { durability: ferrobase_data::Durability::Off, packages: Some(access.clone()), ..Options::default() };
    let ddl = support::ddl(&schema);
    let db = Database::open(&dir.path().join("data"), schema, options).unwrap();
    db.with_writer(move |conn| conn.execute_batch(&ddl).and_then(|()| conn.execute_batch(extra))).unwrap().unwrap();
    Fx { db: Arc::new(db), access, _dir: dir }
}

impl Fx {
    fn scope(&self, package: &str) -> SqlScope {
        SqlScope { package: name(package), access: self.access.clone() }
    }

    /// The statement `text` of `package` in a transaction, which holds the writer.
    fn in_transaction(&self, package: &str, text: &str, params: Vec<SqlValue>) -> Result<(), DbError> {
        let tx = self.db.transaction(origin(), Scripted::boxed(HookTable::default(), Vec::new()).0).unwrap();
        let answer = tx.request(TxRequest::Sql { text: text.into(), params, scope: Some(self.scope(package)) });
        match answer {
            TxReply::SqlRows(_) => Ok(()),
            TxReply::Failed(error) => Err(error),
            other => panic!("{text}: {other:?}"),
        }
    }

    /// The statement `text` of `package` outside a transaction.
    fn outside(&self, package: &str, text: &str, params: &[SqlValue]) -> Result<(), DbError> {
        self.db.sql_unless_gone(origin(), (text, params), WriteClaim::new(), Some(self.scope(package))).map(|_| ())
    }

    fn count(&self, table: &'static str) -> i64 {
        let sql = match table {
            "notes_items" => "SELECT count(*) FROM notes_items",
            "crm_items" => "SELECT count(*) FROM crm_items",
            "crm_lines" => "SELECT count(*) FROM crm_lines",
            "sales_deals" => "SELECT count(*) FROM sales_deals",
            other => panic!("no count statement for {other}"),
        };
        self.db.read_for_tests(move |conn| conn.query_row(sql, [], |row| row.get(0))).unwrap()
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

/// A raw write that changes a row gives the number of its commit, which is the number of the database after it; a read
/// and a statement that changes no row give none (no change, no commit).
#[test]
fn a_raw_write_gives_the_number_of_its_commit() {
    let fx = open(false);
    let seq_of = |text: &str, params: &[SqlValue]| {
        fx.db.sql_unless_gone_with_seq(origin(), (text, params), WriteClaim::new(), Some(fx.scope("notes"))).unwrap().0
    };
    let before = fx.db.seq().unwrap();
    let written = seq_of("INSERT INTO notes_items (id, title) VALUES (?, 'x')", &[id("a")]);
    assert_eq!(written, Some(before + 1));
    assert_eq!(fx.db.seq().unwrap(), before + 1);
    assert_eq!(seq_of("UPDATE notes_items SET title = 'x' WHERE id = 'nothing'", &[]), None, "no row changed");
    assert_eq!(seq_of("SELECT id FROM notes_items", &[]), None, "a read");
    assert_eq!(fx.db.seq().unwrap(), before + 1);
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
/// `crm`, and is refused with the row of its own table not written. The trigger is code of `notes`, so it stays refused
/// when the statement of `crm`, which can address both tables, fires it (fix round 3: a write inside a trigger is judged
/// by the package that owns the trigger).
#[test]
fn a_trigger_cannot_cross() {
    let fx = open(true);
    let insert = "INSERT INTO notes_items (id, title) VALUES (?, 'a')";
    assert_eq!(code_of(fx.outside("notes", insert, &[id("a")])), "sql_not_a_peer");
    assert_eq!(code_of(fx.in_transaction("notes", insert, vec![id("a")])), "sql_not_a_peer");
    assert_eq!(code_of(fx.outside("crm", insert, &[id("b")])), "sql_not_a_peer");
    assert_eq!((fx.count("notes_items"), fx.count("crm_items")), (0, 0));
}

/// A4. The same trigger fired by a record write of `notes/items` is refused: the write fails with `sql_not_a_peer` and
/// leaves no row, in either table.
#[test]
fn a_trigger_of_a_record_write_cannot_cross() {
    let fx = open(true);
    let row = [("id".to_string(), Value::Text(test_id("a"))), ("title".to_string(), Value::Text("a".into()))].into();
    let insert = Op::Insert { collection: CollectionName::parse("notes/items").unwrap(), row };
    match fx.db.write_as(&Authority::Full, vec![insert]) {
        Err(error @ WriteError::NotAPeer(_)) => {
            assert_eq!(error.code(), "sql_not_a_peer");
            assert!(error.to_string().contains("record write") && !error.to_string().contains("raw SQL"), "{error}");
        }
        other => panic!("the write must be refused with sql_not_a_peer: {other:?}"),
    }
    assert_eq!((fx.count("notes_items"), fx.count("crm_items")), (0, 0));
    // The client write of a user takes the same path.
    let client = Op::Insert { collection: CollectionName::parse("notes/items").unwrap(), row: item_row("a", "a") };
    match fx.db.write(&alice(), vec![client]) {
        Err(error @ WriteError::NotAPeer(_)) => assert_eq!(error.code(), "sql_not_a_peer"),
        other => panic!("the client write must be refused with sql_not_a_peer: {other:?}"),
    }
    assert_eq!((fx.count("notes_items"), fx.count("crm_items")), (0, 0));
}

fn alice() -> ferrobase_data::User {
    ferrobase_data::test_user(test_id("alice"), "member")
}

fn item_row(short: &str, title: &str) -> ferrobase_data::Row {
    [("id".to_string(), Value::Text(test_id(short))), ("title".to_string(), Value::Text(title.into()))].into()
}

/// A4 twin. A trigger of `crm` that a record write of `crm/items` fires may write the table of its peer `notes`.
#[test]
fn a_trigger_of_a_record_write_may_reach_a_peer() {
    let copy = "CREATE TRIGGER crm_items_copy AFTER INSERT ON crm_items BEGIN
        INSERT INTO notes_items (id, title) VALUES ('7' || substr(NEW.id, 2), NEW.title);
    END;";
    let fx = open_with(schema(), copy);
    let insert = Op::Insert { collection: CollectionName::parse("crm/items").unwrap(), row: item_row("a", "a") };
    fx.db.write_as(&Authority::Full, vec![insert]).unwrap();
    assert_eq!((fx.count("notes_items"), fx.count("crm_items")), (1, 1));
    let client = Op::Insert { collection: CollectionName::parse("crm/items").unwrap(), row: item_row("b", "b") };
    fx.db.write(&alice(), vec![client]).unwrap();
    assert_eq!((fx.count("notes_items"), fx.count("crm_items")), (2, 2));
}

/// How a delete of the `notes/items` row `n1` is made.
#[derive(Debug, Clone, Copy)]
enum Path {
    Record,
    Client,
    Raw,
    RawInTransaction,
}

const FK_ACTIONS: [&str; 3] = ["cascade", "setNull", "restrict"];

fn lines_of(fx: &Fx) -> (i64, i64) {
    let rows = fx.count("crm_lines");
    let with_note =
        fx.db.read_for_tests(|conn| conn.query_row("SELECT count(*) FROM crm_lines WHERE note IS NOT NULL", [], |row| row.get(0))).unwrap();
    (rows, with_note)
}

/// F1 (ruling of fix round 1). `crm` requires `notes` and has a relation to `notes/items`: the delete of a `notes/items`
/// row works for each action of the relation, with and without a child row, by the record API, by a client write and by
/// raw SQL of `notes`, and the action runs (cascade deletes the child, set-null clears it, restrict refuses the delete
/// with a child and passes with none).
#[test]
fn a_delete_of_a_row_that_a_dependant_relates_to_works() {
    for action in FK_ACTIONS {
        for with_child in [false, true] {
            for path in [Path::Record, Path::Client, Path::Raw, Path::RawInTransaction] {
                let fx = open_with(fk_schema(action), "");
                let note =
                    |short: &str| Op::Insert { collection: CollectionName::parse("notes/items").unwrap(), row: item_row(short, "n") };
                fx.db.write_as(&Authority::Full, vec![note("n1")]).unwrap();
                if with_child {
                    let row = [("id".to_string(), Value::Text(test_id("l1"))), ("note".to_string(), Value::Text(test_id("n1")))].into();
                    fx.db
                        .write_as(&Authority::Full, vec![Op::Insert { collection: CollectionName::parse("crm/lines").unwrap(), row }])
                        .unwrap();
                }
                let delete = Op::Delete { collection: CollectionName::parse("notes/items").unwrap(), id: test_id("n1").into() };
                let sql = "DELETE FROM notes_items WHERE id = ?";
                let code = match path {
                    Path::Record => fx.db.write_as(&Authority::Full, vec![delete]).err().map(|error| error.code().to_string()),
                    Path::Client => fx.db.write(&alice(), vec![delete]).err().map(|error| error.code().to_string()),
                    Path::Raw => fx.outside("notes", sql, &[id("n1")]).err().map(|error| error.code.to_string()),
                    Path::RawInTransaction => fx.in_transaction("notes", sql, vec![id("n1")]).err().map(|error| error.code.to_string()),
                };
                let context = format!("{action}, child {with_child}, {path:?}");
                if action == "restrict" && with_child {
                    let code = code.unwrap_or_else(|| panic!("a restrict with a child must refuse the delete: {context}"));
                    assert_ne!(code, "sql_not_a_peer", "{context}");
                    continue;
                }
                assert_eq!(code, None, "{context}");
                if matches!(path, Path::RawInTransaction) {
                    continue;
                }
                assert_eq!(fx.count("notes_items"), 0, "{context}");
                let expected = match (action, with_child) {
                    ("cascade", _) | (_, false) => (0, 0),
                    _ => (1, 0),
                };
                assert_eq!(lines_of(&fx), expected, "{context}");
            }
        }
    }
}

/// F2. The foreign-key rule is narrow: a direct write or read of the table of the dependant is refused, and so is the
/// write of a trigger of `notes` to it, also when the table has a foreign key to the table that the statement writes.
#[test]
fn a_direct_write_to_a_dependant_is_refused() {
    let trigger = "CREATE TRIGGER notes_items_cut AFTER DELETE ON notes_items BEGIN
        DELETE FROM crm_lines WHERE note = OLD.id;
    END;";
    let fx = open_with(fk_schema("cascade"), "");
    for text in [
        "DELETE FROM crm_lines",
        "UPDATE crm_lines SET note = NULL",
        "INSERT INTO crm_lines (id, note) VALUES (?, NULL)",
        "SELECT * FROM crm_lines",
        "INSERT INTO crm_items (id, title) VALUES (?, 'x')",
    ] {
        let params: Vec<SqlValue> = if text.contains('?') { vec![id("a")] } else { Vec::new() };
        assert_eq!(code_of(fx.outside("notes", text, &params)), "sql_not_a_peer", "outside: {text}");
        assert_eq!(code_of(fx.in_transaction("notes", text, params)), "sql_not_a_peer", "in a transaction: {text}");
    }
    // A dependant is no peer of its own peer: `crm` cannot write `notes` rows through this rule, and it keeps its own.
    assert_eq!(code_of(fx.outside("crm", "DELETE FROM crm_lines", &[])), "ok");

    let fx = open_with(fk_schema("restrict"), trigger);
    let note = Op::Insert { collection: CollectionName::parse("notes/items").unwrap(), row: item_row("n1", "n") };
    fx.db.write_as(&Authority::Full, vec![note]).unwrap();
    assert_eq!(code_of(fx.outside("notes", "DELETE FROM notes_items WHERE id = ?", &[id("n1")])), "sql_not_a_peer");
    let delete = Op::Delete { collection: CollectionName::parse("notes/items").unwrap(), id: test_id("n1").into() };
    match fx.db.write_as(&Authority::Full, vec![delete]) {
        Err(error @ WriteError::NotAPeer(_)) => assert_eq!(error.code(), "sql_not_a_peer"),
        other => panic!("a trigger of notes must not write crm_lines: {other:?}"),
    }
    assert_eq!(fx.count("notes_items"), 1);
}

/// `notes` <- `crm` <- `sales`: `sales` requires `crm` only (not `notes`). `crm/lines` points to `notes/items` and
/// `sales/deals` points to `crm/lines`, both with cascade. `search` gives `crm/lines` a full-text index.
fn chain_schema(search: bool) -> Schema {
    let search = if search { r#","search": { "fields": ["title"], "analyzer": "words", "prefixIndex": true }"# } else { "" };
    let crm = format!(
        r#"{{
    "formatVersion": 6,
    "collections": {{
        "items": {{
            "fields": {{ "title": {{ "type": "text", "required": false }} }},
            "indexes": [],
            "rules": {{ "read": {{}}, "create": {{}}, "update": {{}}, "delete": {{}} }}
        }},
        "lines": {{
            "fields": {{
                "title": {{ "type": "text", "required": false }},
                "note": {{ "type": "relation", "target": "notes/items", "required": false, "onDelete": "cascade" }}
            }},
            "indexes": [],
            "rules": {{ "read": {{}}, "create": {{}}, "update": {{}}, "delete": {{}} }}{search}
        }}
    }}
}}"#
    );
    let sales = r#"{
    "formatVersion": 6,
    "collections": {
        "deals": {
            "fields": { "line": { "type": "relation", "target": "crm/lines", "required": false, "onDelete": "cascade" } },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        }
    }
}"#;
    let mut schema = Schema::from_compiled(&name("notes"), SCHEMA).unwrap();
    schema.merge(Schema::from_compiled_with_peers(&name("crm"), &crm, &crm_peers()).unwrap()).unwrap();
    schema.merge(Schema::from_compiled_with_peers(&name("sales"), sales, &sales_peers()).unwrap()).unwrap();
    schema
}

fn sales_peers() -> Peers {
    Peers { required: [name("crm")].into(), optional: Default::default() }
}

fn chain_fixture(search: bool, extra: &'static str) -> Fx {
    let schema = chain_schema(search);
    let packages = [(name("notes"), Peers::default()), (name("crm"), crm_peers()), (name("sales"), sales_peers())];
    let access = Arc::new(PackageAccess::new(packages.into()).with_relations_of(&schema));
    let dir = tempfile::tempdir().unwrap();
    let options = Options { durability: ferrobase_data::Durability::Off, packages: Some(access.clone()), ..Options::default() };
    let ddl = support::ddl(&schema);
    let db = Database::open(&dir.path().join("data"), schema, options).unwrap();
    db.with_writer(move |conn| conn.execute_batch(&ddl).and_then(|()| conn.execute_batch(extra))).unwrap().unwrap();
    Fx { db: Arc::new(db), access, _dir: dir }
}

/// A `notes/items` row `n1`, a `crm/lines` row `l1` that points to it, and a `sales/deals` row `d1` that points to `l1`.
fn fill_chain(fx: &Fx) {
    let insert = |collection: &str, row: ferrobase_data::Row| Op::Insert { collection: CollectionName::parse(collection).unwrap(), row };
    let line = [
        ("id".to_string(), Value::Text(test_id("l1"))),
        ("title".to_string(), Value::Text("fox".into())),
        ("note".to_string(), Value::Text(test_id("n1"))),
    ]
    .into();
    let deal = [("id".to_string(), Value::Text(test_id("d1"))), ("line".to_string(), Value::Text(test_id("l1")))].into();
    let ops = vec![insert("notes/items", item_row("n1", "n")), insert("crm/lines", line), insert("sales/deals", deal)];
    fx.db.write_as(&Authority::Full, ops).unwrap();
}

fn delete_n1(fx: &Fx, path: Path) -> Option<String> {
    let delete = Op::Delete { collection: CollectionName::parse("notes/items").unwrap(), id: test_id("n1").into() };
    let sql = "DELETE FROM notes_items WHERE id = ?";
    match path {
        Path::Record => fx.db.write_as(&Authority::Full, vec![delete]).err().map(|error| format!("{}: {error}", error.code())),
        Path::Client => fx.db.write(&alice(), vec![delete]).err().map(|error| format!("{}: {error}", error.code())),
        Path::Raw => fx.outside("notes", sql, &[id("n1")]).err().map(|error| format!("{}: {}", error.code, error.message)),
        Path::RawInTransaction => {
            fx.in_transaction("notes", sql, vec![id("n1")]).err().map(|error| format!("{}: {}", error.code, error.message))
        }
    }
}

const PATHS: [Path; 4] = [Path::Record, Path::Client, Path::Raw, Path::RawInTransaction];

/// F3 (ruling of fix round 3). A foreign-key action is declared by the relation of the dependant's schema, so it passes
/// at any depth: the delete of a `notes/items` row cascades through `crm/lines` into `sales/deals`, which requires `crm`
/// only, by each of the four paths.
#[test]
fn a_cascade_passes_through_a_chain_of_dependants() {
    for path in PATHS {
        let fx = chain_fixture(false, "");
        fill_chain(&fx);
        assert_eq!(delete_n1(&fx, path), None, "{path:?}");
        if !matches!(path, Path::RawInTransaction) {
            assert_eq!((fx.count("notes_items"), fx.count("crm_lines"), fx.count("sales_deals")), (0, 0, 0), "{path:?}");
        }
    }
}

/// F4. The trigger of the search index of a dependant belongs to the dependant: a cascade into `crm/lines`, which has a
/// search index, passes by each path.
#[test]
fn a_cascade_into_a_dependant_with_a_search_index_passes() {
    for path in PATHS {
        let fx = chain_fixture(true, "");
        fill_chain(&fx);
        assert_eq!(delete_n1(&fx, path), None, "{path:?}");
        if !matches!(path, Path::RawInTransaction) {
            assert_eq!((fx.count("notes_items"), fx.count("crm_lines"), fx.count("sales_deals")), (0, 0, 0), "{path:?}");
        }
    }
}

/// F5. An app trigger of the dependant, fired by the cascade, works as its owner: it may write the tables of `crm` and
/// of its peer `notes`.
#[test]
fn an_app_trigger_of_a_dependant_fires_by_a_cascade() {
    let trigger = "CREATE TRIGGER crm_lines_gone AFTER DELETE ON crm_lines BEGIN
        INSERT INTO crm_items (id, title) VALUES ('7' || substr(OLD.id, 2), 'gone');
        INSERT INTO notes_items (id, title) VALUES ('7' || substr(OLD.id, 2), 'gone');
    END;";
    for path in PATHS {
        let fx = chain_fixture(false, trigger);
        fill_chain(&fx);
        assert_eq!(delete_n1(&fx, path), None, "{path:?}");
        if !matches!(path, Path::RawInTransaction) {
            assert_eq!((fx.count("crm_items"), fx.count("notes_items")), (1, 1), "{path:?}");
        }
    }
}

/// The insert of the `notes/items` row `short` with the title `title`, by `path`.
fn insert_note(fx: &Fx, path: Path, short: &str, title: &str) -> Option<String> {
    let insert = Op::Insert { collection: CollectionName::parse("notes/items").unwrap(), row: item_row(short, title) };
    let sql = "INSERT INTO notes_items (id, title) VALUES (?, ?)";
    let params = vec![id(short), SqlValue::Text(title.into())];
    match path {
        Path::Record => fx.db.write_as(&Authority::Full, vec![insert]).err().map(|error| format!("{}: {error}", error.code())),
        Path::Client => fx.db.write(&alice(), vec![insert]).err().map(|error| format!("{}: {error}", error.code())),
        Path::Raw => fx.outside("notes", sql, &params).err().map(|error| format!("{}: {}", error.code, error.message)),
        Path::RawInTransaction => fx.in_transaction("notes", sql, params).err().map(|error| format!("{}: {}", error.code, error.message)),
    }
}

/// Q1 (fix round 4). A trigger of `notes` that inserts a row of its own table `notes_items`, which `crm/lines` relates
/// to: SQLite reads `crm_lines` for the foreign-key check inside the trigger, and that read is a step of the foreign-key
/// rule, not code of `notes`. The insert works by each path.
#[test]
fn a_trigger_that_writes_a_table_that_a_dependant_relates_to_inserts() {
    let copy = "CREATE TRIGGER notes_items_copy AFTER INSERT ON notes_items WHEN NEW.title <> 'copy' BEGIN
        INSERT INTO notes_items (id, title) VALUES ('7' || substr(NEW.id, 2), 'copy');
    END;";
    for path in PATHS {
        let fx = open_with(fk_schema("cascade"), copy);
        assert_eq!(insert_note(&fx, path, "n1", "n"), None, "{path:?}");
        if !matches!(path, Path::RawInTransaction) {
            assert_eq!(fx.count("notes_items"), 2, "{path:?}");
        }
    }
}

/// Q2 and Q2b (fix round 4). A trigger of `notes` that deletes another `notes_items` row, which a `crm/lines` row
/// relates to (Q2) or which no row relates to (Q2b): the delete works by each path, and the cascade runs.
#[test]
fn a_trigger_that_deletes_a_row_that_a_dependant_relates_to_deletes() {
    let pair = "CREATE TRIGGER notes_items_pair AFTER DELETE ON notes_items WHEN OLD.title <> 'pair' BEGIN
        DELETE FROM notes_items WHERE title = 'pair';
    END;";
    for with_child in [false, true] {
        for path in PATHS {
            let fx = open_with(fk_schema("cascade"), pair);
            let note = |short: &str, title: &str| Op::Insert {
                collection: CollectionName::parse("notes/items").unwrap(),
                row: item_row(short, title),
            };
            let mut ops = vec![note("n1", "n"), note("n2", "pair")];
            if with_child {
                let row = [("id".to_string(), Value::Text(test_id("l1"))), ("note".to_string(), Value::Text(test_id("n2")))].into();
                ops.push(Op::Insert { collection: CollectionName::parse("crm/lines").unwrap(), row });
            }
            fx.db.write_as(&Authority::Full, ops).unwrap();
            let context = format!("child {with_child}, {path:?}");
            assert_eq!(delete_n1(&fx, path), None, "{context}");
            if !matches!(path, Path::RawInTransaction) {
                assert_eq!((fx.count("notes_items"), fx.count("crm_lines")), (0, 0), "{context}");
            }
        }
    }
}

/// C1 (fix round 4). The map of triggers is kept for each connection while the schema stays the same: a trigger made
/// after statements ran on each path (and filled the map) is seen by the next statement of each path. The trigger is
/// the app trigger of F5: with an old map its owner is unknown, it is judged as `notes`, and the cascade is refused.
#[test]
fn a_trigger_made_after_statements_ran_is_seen() {
    let trigger = "CREATE TRIGGER crm_lines_gone AFTER DELETE ON crm_lines BEGIN
        INSERT INTO crm_items (id, title) VALUES ('7' || substr(OLD.id, 2), 'gone');
    END;";
    for path in PATHS {
        let fx = chain_fixture(false, "");
        fill_chain(&fx);
        assert_eq!(insert_note(&fx, path, "a", "a"), None, "{path:?}");
        fx.db.with_writer(move |conn| conn.execute_batch(trigger)).unwrap().unwrap();
        assert_eq!(delete_n1(&fx, path), None, "the new trigger must be seen: {path:?}");
        if !matches!(path, Path::RawInTransaction) {
            assert_eq!((fx.count("crm_lines"), fx.count("crm_items")), (0, 1), "{path:?}");
        }
    }
}

/// S1. Item 8 of the fix round: the SQLite table words are not package names.
#[test]
fn sqlite_is_not_a_package_name() {
    assert!(PackageName::parse("sqlite").is_err());
}
