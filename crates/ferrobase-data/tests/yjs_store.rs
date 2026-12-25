//! The four Yjs tables, the life of a document row with its record row, and the store (plan 2d-3 Task 6; spec 10.1,
//! 10.2, 11.2, 11.3, 13.3; rulings 12-14 and 19). Each check that keeps a caller inside its rights has its test here: the
//! update rule of each user of a batch (A4), the share row (A10), the fixed document id (S4), a used document id (S3), and a
//! row that is gone (A5).
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    time::Duration,
};

use ferrobase_data::{
    AppendBatch, AppendRefusal, Appended, Authority, BatchSource, CollectionName, Compacted, DEFAULT_WAL_CEILING, Database, DocTarget,
    DocumentId, HookCall, HookDeadline, HookError, HookKind, HookReply, HookSession, HookTable, Op, Operation, Options, Origin,
    PackageName, QueryError, Row, RowId, Schema, ShareSource, StoreError, TxReply, TxRequest, TxServer, User, Value, VersionKind,
    VersionRow, VersionWrite, WriteError, YjsAppendFault, test_id,
};

use crate::events;
use crate::scripted::{Script, Scripted, record_of};
use crate::search_fixture::search_db;

/// A statement that never ends: only an interrupt or the progress handler stops it.
const FOR_EVER: &str = "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c) SELECT count(*) FROM c";

/// The longest wait for an event that must come; a test that waits longer has hung, and fails.
const HANG_GUARD: Duration = Duration::from_secs(60);

const MIB: u64 = 1024 * 1024;

/// The state of the large compaction of the WAL tests: two times the ceiling of 1 MiB.
const LARGE_STATE: usize = 2 * 1024 * 1024;

/// `demo/docs` as in the plan: the owner reads and updates a row; `demo/shares` holds the share rows of A10.
const SCHEMA: &str = r#"{"formatVersion": 7, "collections": {
    "docs": {"fields": {
        "title": {"type": "text", "required": true},
        "owner": {"type": "text", "required": true},
        "body": {"type": "yjs", "required": true, "protectedKeys": [], "text": {"field": "body_text", "from": "text:t"}},
        "body_text": {"type": "text", "required": false, "derived": true}},
      "indexes": [],
      "rules": {"read": {"owner": {"_eq": {"_user": "id"}}}, "create": {}, "update": {"owner": {"_eq": {"_user": "id"}}}, "delete": {}}},
    "shares": {"fields": {"doc": {"type": "text", "required": true}}, "indexes": [],
      "rules": {"read": {}, "create": {}, "update": {}, "delete": {}}}}}"#;

fn schema() -> Schema {
    Schema::from_compiled(&PackageName::parse("demo").unwrap(), SCHEMA).unwrap()
}

fn docs() -> CollectionName {
    CollectionName::parse("demo/docs").unwrap()
}

fn shares() -> CollectionName {
    CollectionName::parse("demo/shares").unwrap()
}

fn user(name: &str) -> User {
    ferrobase_data::test_user(test_id(name), "member")
}

fn text(value: &str) -> Value {
    Value::Text(value.to_string())
}

fn doc_id(name: &str) -> DocumentId {
    DocumentId::from(test_id(name))
}

/// The insert of the doc `name` of `owner`, with the document `body` when given.
fn insert(name: &str, owner: &str, body: Option<&str>) -> Op {
    let mut row: Row = [("id", text(&test_id(name))), ("title", text("plan")), ("owner", text(&test_id(owner)))]
        .into_iter()
        .map(|(key, value)| (key.to_string(), value))
        .collect();
    if let Some(body) = body {
        row.insert("body".into(), text(&test_id(body)));
    }
    Op::Insert { collection: docs(), row }
}

/// A database of `schema()`, with the commits that `on_commit` got and the notices of `on_yjs_append`.
struct Fx {
    dir: tempfile::TempDir,
    db: Database,
    commits: Arc<AtomicUsize>,
    notices: Arc<Mutex<Vec<Vec<Appended>>>>,
}

fn fx_with(more: impl FnOnce(&mut Options)) -> Fx {
    let commits = Arc::new(AtomicUsize::new(0));
    let notices = Arc::new(Mutex::new(Vec::new()));
    let (counted, noticed) = (commits.clone(), notices.clone());
    let mut options = Options {
        on_commit: Box::new(move |_| {
            counted.fetch_add(1, Ordering::SeqCst);
        }),
        on_yjs_append: Box::new(move |appended: &[Appended]| noticed.lock().unwrap().push(appended.to_vec())),
        ..Options::default()
    };
    more(&mut options);
    let (dir, db) = search_db(schema(), options);
    Fx { dir, db, commits, notices }
}

fn fx() -> Fx {
    fx_with(|_| {})
}

impl Fx {
    /// The doc `name` of `owner` with the document `body`, written by `owner`.
    fn doc(&self, name: &str, owner: &str, body: &str) -> DocumentId {
        self.db.write(&user(owner), vec![insert(name, owner, Some(body))]).unwrap();
        doc_id(body)
    }

    /// One integer of a statement on the writer connection.
    fn count(&self, sql: &'static str, document: &DocumentId) -> i64 {
        let document = document.as_str().to_string();
        self.db.with_writer(move |conn| conn.query_row(sql, [document], |row| row.get(0))).unwrap().unwrap()
    }

    /// The rows of each of the four tables for `document`.
    fn rows(&self, document: &DocumentId) -> [i64; 4] {
        [
            self.count("SELECT COUNT(*) FROM _yjs_documents WHERE id = ?1", document),
            self.count("SELECT COUNT(*) FROM _yjs_updates WHERE document = ?1", document),
            self.count("SELECT COUNT(*) FROM _yjs_checkpoints WHERE document = ?1", document),
            self.count("SELECT COUNT(*) FROM _yjs_versions WHERE document = ?1", document),
        ]
    }

    fn append(&self, batches: Vec<AppendBatch>) -> Vec<Appended> {
        done(self.db.yjs_append(batches))
    }
}

/// A batch of server code with these bytes.
fn server(document: &DocumentId, data: &[u8]) -> AppendBatch {
    AppendBatch {
        document: document.clone(),
        data: data.to_vec(),
        source: BatchSource::Server { notify_from: None },
        expect_seq: None,
        version: None,
        database_id: None,
    }
}

/// A `before_apply` version of the text `before`.
fn before_apply(id: &str) -> Option<VersionWrite> {
    Some(VersionWrite { id: id.to_string(), state: b"before".to_vec(), kind: VersionKind::BeforeApply, label: Some("apply".into()) })
}

/// N-1 (Task 10): a batch that was built for another database id is left out, and writes no version.
#[test]
fn a_batch_of_another_database_id_is_refused() {
    let fx = fx();
    let document = fx.doc("d1", "alice", "b1");
    let id = fx.db.database_id().unwrap();
    let built_for =
        |database_id: u64| AppendBatch { database_id: Some(database_id), version: before_apply("v1"), ..server(&document, b"a") };
    assert_eq!(fx.append(vec![built_for(id ^ 1)]), vec![refused(&document, AppendRefusal::DatabaseChanged)]);
    assert_eq!((fx.db.yjs_load(&document).unwrap().seq, fx.db.yjs_versions(&document).unwrap().len()), (0, 0));
    assert_eq!(fx.append(vec![built_for(id)]), vec![ok(&document, 1)]);
}

fn by_users(document: &DocumentId, data: &[u8], users: Vec<User>) -> AppendBatch {
    AppendBatch { source: BatchSource::Users(users), ..server(document, data) }
}

fn ok(document: &DocumentId, seq: u64) -> Appended {
    Appended { document: document.clone(), outcome: Ok(seq) }
}

fn refused(document: &DocumentId, refusal: AppendRefusal) -> Appended {
    Appended { document: document.clone(), outcome: Err(refusal) }
}

/// The code and the field of a refused write; `None` when the write was not refused.
fn refusal<T>(result: Result<T, WriteError>) -> Option<(&'static str, Option<String>)> {
    result.err().map(|error| (error.code(), error.field().map(str::to_string)))
}

/// The value of a store call that must work; a failed call fails the test by an assertion.
#[track_caller]
fn done<T, E: std::fmt::Debug>(result: Result<T, E>) -> T {
    assert!(result.is_ok(), "the store call failed: {:?}", result.as_ref().err());
    result.unwrap_or_else(|_| unreachable!())
}

fn target(name: &str) -> DocTarget {
    DocTarget { collection: docs(), record: RowId::from(test_id(name)), field: "body".into() }
}

#[test]
fn an_insert_makes_the_document_row() {
    let fx = fx();
    let document = fx.doc("d1", "alice", "b1");
    assert_eq!(fx.rows(&document), [1, 0, 0, 0]);
    let row: (String, String, String, i64) = fx
        .db
        .with_writer(|conn| {
            conn.query_row("SELECT collection, record, field, seq FROM _yjs_documents", [], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
            })
        })
        .unwrap()
        .unwrap();
    assert_eq!(row, ("demo/docs".to_string(), test_id("d1"), "body".to_string(), 0));
    assert_eq!(fx.db.yjs_document_of(&target("d1")).unwrap(), Some(document.clone()));
    assert_eq!(fx.db.yjs_document_of(&target("d2")).unwrap(), None);
    let loaded = fx.db.yjs_load(&document).unwrap();
    assert_eq!((loaded.target, loaded.seq, loaded.checkpoint, loaded.log), (target("d1"), 0, None, Vec::new()));
}

#[test]
fn an_insert_with_no_id_gets_one() {
    let fx = fx();
    fx.db.write(&user("alice"), vec![insert("d1", "alice", None), insert("d2", "alice", None)]).unwrap();
    let body = |name: &str| {
        let row = fx.db.get_record(&Authority::Full, &docs(), &RowId::from(test_id(name))).unwrap().unwrap();
        let Some(Value::Text(body)) = row.get("body").cloned() else { panic!("no document id: {row:?}") };
        body
    };
    let (one, two) = (body("d1"), body("d2"));
    assert!(ferrobase_data::names::is_ulid(&one) && ferrobase_data::names::is_ulid(&two), "{one} {two}");
    assert_ne!(one, two);
    assert_eq!(fx.db.yjs_document_of(&target("d1")).unwrap(), Some(DocumentId::from(one.clone())));
    assert_eq!(fx.rows(&DocumentId::from(one))[0], 1);
    // A check of a create judges the row that the write would make.
    let candidate: Row = [("id", text(&test_id("d3"))), ("title", text("t")), ("owner", text(&test_id("alice")))]
        .into_iter()
        .map(|(key, value)| (key.to_string(), value))
        .collect();
    assert!(fx.db.check(&user("alice"), ferrobase_data::CheckOperation::Create, &docs(), &candidate, None).unwrap());
}

#[test]
fn a_used_id_is_conflict() {
    let fx = fx();
    fx.doc("d1", "alice", "b1");
    assert_eq!(refusal(fx.db.write(&user("alice"), vec![insert("d2", "alice", Some("b1"))])), Some(("conflict", Some("body".into()))));
    assert!(fx.db.get_record(&Authority::Full, &docs(), &RowId::from(test_id("d2"))).unwrap().is_none());
    // Also with full authority.
    assert_eq!(refusal(fx.db.write_as(&Authority::Full, vec![insert("d3", "alice", Some("b1"))])), Some(("conflict", Some("body".into()))));
    // The twin: a new id is taken.
    fx.db.write(&user("alice"), vec![insert("d2", "alice", Some("b2"))]).unwrap();
}

#[test]
fn an_update_of_the_field_is_invalid_row() {
    let fx = fx();
    fx.doc("d1", "alice", "b1");
    let set = |body: &str| Op::Update {
        collection: docs(),
        id: RowId::from(test_id("d1")),
        set: [("body".to_string(), text(&test_id(body)))].into_iter().collect(),
    };
    assert_eq!(refusal(fx.db.write(&user("alice"), vec![set("b2")])), Some(("invalid_row", Some("body".into()))));
    assert_eq!(refusal(fx.db.write_as(&Authority::Full, vec![set("b2")])), Some(("invalid_row", Some("body".into()))));
    // The same value is no change; another field changes.
    fx.db.write(&user("alice"), vec![set("b1")]).unwrap();
    let title =
        Op::Update { collection: docs(), id: RowId::from(test_id("d1")), set: [("title".to_string(), text("new"))].into_iter().collect() };
    fx.db.write(&user("alice"), vec![title]).unwrap();
    assert_eq!(fx.db.yjs_document_of(&target("d1")).unwrap(), Some(doc_id("b1")));
}

#[test]
fn a_delete_removes_the_four_kinds_of_rows() {
    let fx = fx();
    let document = fx.doc("d1", "alice", "b1");
    let other = fx.doc("d2", "alice", "b2");
    for doc in [&document, &other] {
        assert_eq!(fx.append(vec![server(doc, b"a"), server(doc, b"b")]), vec![ok(doc, 1), ok(doc, 2)]);
        done(fx.db.yjs_compact(doc, 1, b"state".to_vec()));
        let version =
            VersionRow { id: format!("v-{doc}"), seq: 2, kind: VersionKind::Manual, label: None, created_by: None, created_at: 1 };
        done(fx.db.yjs_create_version(doc, version, b"full".to_vec()));
    }
    assert_eq!(fx.rows(&document), [1, 1, 1, 1]);
    fx.db.write(&user("alice"), vec![Op::Delete { collection: docs(), id: RowId::from(test_id("d1")) }]).unwrap();
    assert_eq!(fx.rows(&document), [0, 0, 0, 0]);
    assert_eq!(fx.rows(&other), [1, 1, 1, 1]);
    assert_eq!(fx.db.yjs_load(&document).unwrap_err().code(), "unknown_document");
}

#[test]
fn an_append_takes_no_commit_sequence() {
    let fx = fx();
    let document = fx.doc("d1", "alice", "b1");
    let (seq, commits) = (fx.db.seq().unwrap(), fx.commits.load(Ordering::SeqCst));
    assert_eq!(fx.append(vec![server(&document, b"one")]), vec![ok(&document, 1)]);
    assert_eq!(fx.db.seq().unwrap(), seq);
    assert_eq!(fx.commits.load(Ordering::SeqCst), commits);
    assert_eq!(fx.count("SELECT seq FROM _yjs_documents WHERE id = ?1", &document), 1);
    // `yjs_append` gives its result to its caller: the notice is for a transaction.
    assert!(fx.notices.lock().unwrap().is_empty());
}

#[test]
fn the_log_counters_follow() {
    let fx = fx();
    let document = fx.doc("d1", "alice", "b1");
    fx.append(vec![server(&document, b"abc")]);
    fx.append(vec![server(&document, b"defgh"), server(&document, b"ijklmno")]);
    let loaded = done(fx.db.yjs_load(&document));
    assert_eq!((loaded.seq, loaded.log_bytes, loaded.log_rows), (3, 15, 3));
    assert_eq!(loaded.log, vec![(1, b"abc".to_vec()), (2, b"defgh".to_vec()), (3, b"ijklmno".to_vec())]);
    fx.db.yjs_mark_text(&document, 2).unwrap();
    assert_eq!(fx.db.yjs_load(&document).unwrap().text_seq, 2);
}

#[test]
fn expect_seq_is_checked_in_the_transaction() {
    let fx = fx();
    let document = fx.doc("d1", "alice", "b1");
    fx.append(vec![server(&document, b"one")]);
    let expecting = |seq| AppendBatch { expect_seq: Some(seq), ..server(&document, b"two") };
    assert_eq!(fx.append(vec![expecting(0)]), vec![refused(&document, AppendRefusal::Stale { seq: 1 })]);
    assert_eq!(fx.rows(&document)[1], 1);
    // The twin: the expected sequence passes.
    assert_eq!(fx.append(vec![expecting(1)]), vec![ok(&document, 2)]);
    // Two batches of one call: the second expects the sequence that the first made.
    assert_eq!(fx.append(vec![expecting(2), expecting(2)]), vec![ok(&document, 3), refused(&document, AppendRefusal::Stale { seq: 3 })]);
}

#[test]
fn a_batch_of_a_user_who_lost_the_right_is_left_out() {
    let fx = fx();
    let mine = fx.doc("d1", "alice", "b1");
    let theirs = fx.doc("d2", "bob", "b2");
    let answer = fx.append(vec![by_users(&mine, b"a", vec![user("alice")]), by_users(&theirs, b"b", vec![user("alice")])]);
    assert_eq!(answer, vec![ok(&mine, 1), refused(&theirs, AppendRefusal::NotAllowed)]);
    assert_eq!(fx.rows(&theirs)[1], 0);
    assert_eq!(fx.db.yjs_load(&theirs).unwrap().seq, 0);
    // Each user of a batch is checked: one who fails the rule leaves the batch out.
    let answer = fx.append(vec![by_users(&mine, b"c", vec![user("alice"), user("bob")])]);
    assert_eq!(answer, vec![refused(&mine, AppendRefusal::NotAllowed)]);
    // The user lost the right: the owner changed.
    let give = Op::Update {
        collection: docs(),
        id: RowId::from(test_id("d1")),
        set: [("owner".to_string(), text(&test_id("bob")))].into_iter().collect(),
    };
    fx.db.write_as(&Authority::Full, vec![give]).unwrap();
    assert_eq!(fx.append(vec![by_users(&mine, b"d", vec![user("alice")])]), vec![refused(&mine, AppendRefusal::NotAllowed)]);
    assert_eq!(fx.append(vec![by_users(&mine, b"d", vec![user("bob")])]), vec![ok(&mine, 2)]);
}

#[test]
fn a_gone_row_is_gone() {
    let fx = fx();
    let unknown = doc_id("nothing");
    assert_eq!(fx.append(vec![server(&unknown, b"a")]), vec![refused(&unknown, AppendRefusal::Gone)]);
    let document = fx.doc("d1", "alice", "b1");
    // A document row whose record row is gone (raw SQL with no capture): a batch of users is `Gone`.
    let record = test_id("d1");
    fx.db.with_writer(move |conn| conn.execute("DELETE FROM demo_docs WHERE id = ?1", [record])).unwrap().unwrap();
    assert_eq!(fx.append(vec![by_users(&document, b"a", vec![user("alice")])]), vec![refused(&document, AppendRefusal::Gone)]);
    assert_eq!(fx.rows(&document)[1], 0);
    // The twin: a row that exists takes the batch.
    let other = fx.doc("d2", "alice", "b2");
    assert_eq!(fx.append(vec![by_users(&other, b"a", vec![user("alice")])]), vec![ok(&other, 1)]);
    for read in
        [fx.db.yjs_load(&unknown).map(|_| ()), fx.db.yjs_compact(&unknown, 1, Vec::new()).map(|_| ()), fx.db.yjs_mark_notified(&unknown, 1)]
    {
        assert_eq!(read.unwrap_err(), StoreError::UnknownDocument(unknown.clone()));
    }
}

#[test]
fn a_version_with_the_append_is_atomic() {
    let fx = fx();
    let document = fx.doc("d1", "alice", "b1");
    fx.append(vec![server(&document, b"a")]);
    let with_version = |id: &str| AppendBatch { version: before_apply(id), ..server(&document, b"b") };
    assert_eq!(fx.append(vec![with_version("v1")]), vec![ok(&document, 2)]);
    let versions = fx.db.yjs_versions(&document).unwrap();
    assert_eq!(versions.len(), 1);
    assert_eq!(
        (versions[0].id.as_str(), versions[0].seq, versions[0].kind, versions[0].label.as_deref()),
        ("v1", 1, VersionKind::BeforeApply, Some("apply"))
    );
    assert_eq!(fx.db.yjs_version_state(&document, "v1").unwrap(), (1, b"before".to_vec()));
    // A version that cannot be written leaves its update out too, and only its own batch (ruling 13, review M2): the
    // batch before it is appended.
    assert_eq!(
        fx.append(vec![server(&document, b"c"), with_version("v1")]),
        vec![ok(&document, 3), refused(&document, AppendRefusal::VersionTaken)]
    );
    assert_eq!((fx.db.yjs_load(&document).unwrap().seq, fx.rows(&document)[1]), (3, 3));
    assert_eq!(fx.db.yjs_versions(&document).unwrap().len(), 1);
    // The twin: a new version id is taken with its batch.
    assert_eq!(fx.append(vec![with_version("v2")]), vec![ok(&document, 4)]);
}

/// Review M2: in an explicit transaction a used version id is `conflict` for its batch only; the transaction goes on, and
/// its next append and its commit work.
#[test]
fn a_used_version_id_in_a_transaction_is_conflict_for_its_batch() {
    let fx = fx();
    let document = fx.doc("d1", "alice", "b1");
    let with_version = |id: &str| AppendBatch { version: before_apply(id), ..server(&document, b"b") };
    assert_eq!(fx.append(vec![with_version("v1")]), vec![ok(&document, 1)]);
    let tx = fx.db.transaction(origin("yjs-version"), Scripted::boxed(Default::default(), Vec::new()).0).unwrap();
    let taken = tx.request(TxRequest::YjsAppend(with_version("v1")));
    assert!(matches!(&taken, TxReply::Failed(error) if error.code == "conflict"), "{taken:?}");
    // The twin: a new id in the same transaction.
    assert_eq!(tx.request(TxRequest::YjsAppend(with_version("v2"))), TxReply::YjsAppended(ok(&document, 2)));
    assert!(matches!(tx.request(TxRequest::Commit { key: None }), TxReply::Committed(_)));
    assert_eq!((fx.db.yjs_load(&document).unwrap().seq, fx.db.yjs_versions(&document).unwrap().len()), (2, 2));
    assert_eq!(*fx.notices.lock().unwrap(), vec![vec![ok(&document, 2)]]);
}

/// The origin of an explicit transaction of the tests.
fn origin(request_id: &str) -> Origin {
    Origin::new(request_id.into(), None)
}

#[test]
fn append_in_a_db_transaction_commits_with_the_row() {
    let fx = fx();
    let document = fx.doc("d1", "alice", "b1");
    let seq = fx.db.seq().unwrap();
    let tx = fx.db.transaction(origin("yjs-commit"), Scripted::boxed(Default::default(), Vec::new()).0).unwrap();
    let wrote = tx.request(TxRequest::Write { authority: Authority::Full, ops: vec![insert("d2", "alice", Some("b2"))] });
    assert!(matches!(wrote, TxReply::Written(_)), "{wrote:?}");
    let appended = tx.request(TxRequest::YjsAppend(server(&document, b"a")));
    assert_eq!(appended, TxReply::YjsAppended(ok(&document, 1)));
    // Before the commit: no notice, and a reader sees neither.
    assert!(fx.notices.lock().unwrap().is_empty());
    assert_eq!(fx.db.yjs_load(&document).unwrap().seq, 0);
    assert_eq!(tx.request(TxRequest::Commit { key: None }), TxReply::Committed(seq + 1));
    assert_eq!(fx.db.seq().unwrap(), seq + 1);
    assert_eq!(fx.db.yjs_load(&document).unwrap().seq, 1);
    assert_eq!(fx.db.yjs_document_of(&target("d2")).unwrap(), Some(doc_id("b2")));
    assert_eq!(*fx.notices.lock().unwrap(), vec![vec![ok(&document, 1)]]);
    // A rollback leaves neither, and no notice.
    let tx = fx.db.transaction(origin("yjs-rollback"), Scripted::boxed(Default::default(), Vec::new()).0).unwrap();
    tx.request(TxRequest::Write { authority: Authority::Full, ops: vec![insert("d3", "alice", Some("b3"))] });
    assert_eq!(tx.request(TxRequest::YjsAppend(server(&document, b"b"))), TxReply::YjsAppended(ok(&document, 2)));
    assert_eq!(tx.request(TxRequest::Rollback), TxReply::Done);
    assert_eq!(fx.db.yjs_load(&document).unwrap().seq, 1);
    assert!(fx.db.get_record(&Authority::Full, &docs(), &RowId::from(test_id("d3"))).unwrap().is_none());
    assert_eq!(fx.db.yjs_document_of(&target("d3")).unwrap(), None);
    assert_eq!(fx.notices.lock().unwrap().len(), 1);
    // A transaction with only an append commits it.
    let tx = fx.db.transaction(origin("yjs-only"), Scripted::boxed(Default::default(), Vec::new()).0).unwrap();
    tx.request(TxRequest::YjsAppend(server(&document, b"c")));
    assert!(matches!(tx.request(TxRequest::Commit { key: None }), TxReply::Committed(_)));
    assert_eq!(fx.db.yjs_load(&document).unwrap().seq, 2);
    assert_eq!(fx.notices.lock().unwrap().len(), 2);
}

#[test]
fn the_notify_mark_moves_with_a_trigger_append() {
    let fx = fx();
    let document = fx.doc("d1", "alice", "b1");
    let trigger = |from| AppendBatch { source: BatchSource::Server { notify_from: Some(from) }, ..server(&document, b"t") };
    assert_eq!(fx.append(vec![trigger(0)]), vec![ok(&document, 1)]);
    assert_eq!(done(fx.db.yjs_load(&document)).notified_seq, 1);
    // A client append after the trigger read its mark: the trigger's append does not move the mark past it.
    fx.append(vec![server(&document, b"client")]);
    fx.append(vec![trigger(0)]);
    let loaded = fx.db.yjs_load(&document).unwrap();
    assert_eq!((loaded.seq, loaded.notified_seq), (3, 1));
    // An append with no mark does not move it.
    fx.append(vec![server(&document, b"plain")]);
    assert_eq!(fx.db.yjs_load(&document).unwrap().notified_seq, 1);
}

#[test]
fn compaction_is_one_transaction() {
    let fx = fx();
    let document = fx.doc("d1", "alice", "b1");
    fx.append(vec![server(&document, b"aa"), server(&document, b"bbb"), server(&document, b"cccc")]);
    done(fx.db.yjs_compact(&document, 2, b"state-2".to_vec()));
    let loaded = fx.db.yjs_load(&document).unwrap();
    assert_eq!(
        (loaded.seq, loaded.checkpoint_seq, loaded.checkpoint.as_deref(), loaded.log.clone(), loaded.log_bytes, loaded.log_rows),
        (3, 2, Some(&b"state-2"[..]), vec![(3, b"cccc".to_vec())], 4, 1)
    );
    assert_eq!(fx.count("SELECT seq FROM _yjs_checkpoints WHERE document = ?1", &document), 2);
    // A second compaction replaces the checkpoint.
    fx.db.yjs_compact(&document, 3, b"state-3".to_vec()).unwrap();
    let loaded = fx.db.yjs_load(&document).unwrap();
    assert_eq!((loaded.checkpoint_seq, loaded.checkpoint.as_deref(), loaded.log_bytes, loaded.log_rows), (3, Some(&b"state-3"[..]), 0, 0));
    assert_eq!(fx.rows(&document), [1, 0, 1, 0]);
}

#[test]
fn a_compaction_below_the_checkpoint_writes_nothing() {
    let fx = fx();
    let document = fx.doc("d1", "alice", "b1");
    fx.append(vec![server(&document, b"aa"), server(&document, b"bbb"), server(&document, b"cccc")]);
    done(fx.db.yjs_compact(&document, 3, b"state-3".to_vec()));
    // A late compaction at an older seq (a slow park): it must not move the checkpoint back.
    let late = done(fx.db.yjs_compact(&document, 2, b"state-2".to_vec()));
    assert!(!late.written);
    let loaded = fx.db.yjs_load(&document).unwrap();
    assert_eq!((loaded.checkpoint_seq, loaded.checkpoint.as_deref()), (3, Some(&b"state-3"[..])));
    assert_eq!(fx.count("SELECT seq FROM _yjs_checkpoints WHERE document = ?1", &document), 3);
    // The pass twin: a compaction at the checkpoint seq or above writes.
    fx.append(vec![server(&document, b"d")]);
    fx.append(vec![server(&document, b"ee")]);
    let compacted = done(fx.db.yjs_compact(&document, 4, b"state-4".to_vec()));
    // M-5: the answer holds the counters of the log that stays (the row at seq 5).
    assert_eq!(compacted, Compacted { written: true, log_bytes: 2, log_rows: 1 });
    let loaded = fx.db.yjs_load(&document).unwrap();
    assert_eq!((loaded.checkpoint_seq, loaded.checkpoint.as_deref(), loaded.log_rows), (4, Some(&b"state-4"[..]), 1));
}

#[test]
fn state_at_a_seq() {
    let fx = fx();
    let document = fx.doc("d1", "alice", "b1");
    fx.append(vec![server(&document, b"a"), server(&document, b"b"), server(&document, b"c")]);
    assert_eq!(fx.db.yjs_state_at(&document, 2), Ok((None, vec![b"a".to_vec(), b"b".to_vec()])));
    fx.db.yjs_compact(&document, 2, b"s2".to_vec()).unwrap();
    assert_eq!(fx.db.yjs_state_at(&document, 3).unwrap(), (Some(b"s2".to_vec()), vec![b"c".to_vec()]));
    assert_eq!(fx.db.yjs_state_at(&document, 2).unwrap(), (Some(b"s2".to_vec()), Vec::new()));
    assert_eq!(fx.db.yjs_state_at(&document, 1).unwrap_err(), StoreError::NotRetained(1));
    assert_eq!(fx.db.yjs_state_at(&document, 4).unwrap_err().code(), "not_retained");
    let version = VersionRow { id: "v1".into(), seq: 1, kind: VersionKind::Auto, label: None, created_by: None, created_at: 5 };
    fx.db.yjs_create_version(&document, version, b"v-state".to_vec()).unwrap();
    assert_eq!(fx.db.yjs_state_at(&document, 1).unwrap(), (Some(b"v-state".to_vec()), Vec::new()));
}

#[test]
fn versions_list_and_delete() {
    let fx = fx();
    let document = fx.doc("d1", "alice", "b1");
    let alice = user("alice").id;
    let first = VersionRow {
        id: "v1".into(),
        seq: 0,
        kind: VersionKind::Manual,
        label: Some("first".into()),
        created_by: Some(alice),
        created_at: 10,
    };
    let second = VersionRow { id: "v2".into(), seq: 0, kind: VersionKind::BeforeRestore, label: None, created_by: None, created_at: 20 };
    assert_eq!(fx.db.yjs_create_version(&document, second.clone(), b"two".to_vec()), Ok(()));
    done(fx.db.yjs_create_version(&document, first.clone(), b"one".to_vec()));
    assert_eq!(fx.db.yjs_versions(&document).unwrap(), vec![first.clone(), second.clone()]);
    assert_eq!(fx.db.yjs_create_version(&document, first, Vec::new()).unwrap_err().code(), "conflict");
    assert_eq!(fx.db.yjs_version_state(&document, "v1").unwrap(), (0, b"one".to_vec()));
    assert!(fx.db.yjs_delete_version(&document, "v1").unwrap());
    assert!(!fx.db.yjs_delete_version(&document, "v1").unwrap());
    assert_eq!(fx.db.yjs_versions(&document).unwrap(), vec![second]);
    assert_eq!(fx.db.yjs_version_state(&document, "v1").unwrap_err().code(), "not_found");
    let unknown = doc_id("nothing");
    assert_eq!(fx.db.yjs_versions(&unknown).unwrap_err().code(), "unknown_document");
    assert_eq!(fx.db.yjs_delete_version(&unknown, "v2").unwrap_err().code(), "unknown_document");
}

#[test]
fn pending_triggers() {
    let fx = fx();
    let one = fx.doc("d1", "alice", "b1");
    let two = fx.doc("d2", "alice", "b2");
    let fields = vec![(docs(), "body".to_string())];
    assert!(fx.db.yjs_pending_triggers(&fields).unwrap().is_empty());
    fx.append(vec![server(&one, b"a"), server(&one, b"b"), server(&two, b"c")]);
    let mut pending = fx.db.yjs_pending_triggers(&fields).unwrap();
    pending.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(pending, vec![(one.clone(), target("d1"), 2, 0), (two.clone(), target("d2"), 1, 0)]);
    fx.db.yjs_mark_notified(&one, 2).unwrap();
    // The mark never goes down.
    fx.db.yjs_mark_notified(&two, 1).unwrap();
    fx.db.yjs_mark_notified(&two, 0).unwrap();
    assert!(fx.db.yjs_pending_triggers(&fields).unwrap().is_empty());
    assert_eq!(fx.db.yjs_load(&two).unwrap().notified_seq, 1);
    // Another field has none.
    assert!(fx.db.yjs_pending_triggers(&[(docs(), "title".to_string())]).unwrap().is_empty());
}

#[test]
fn a_share_batch_needs_its_share_row() {
    let fx = fx();
    let document = fx.doc("d1", "alice", "b1");
    let share = Op::Insert {
        collection: shares(),
        row: [("id".to_string(), text(&test_id("s1"))), ("doc".to_string(), text(&test_id("d1")))].into_iter().collect(),
    };
    fx.db.write_as(&Authority::Full, vec![share]).unwrap();
    let by_share = |name: &str| AppendBatch {
        source: BatchSource::Share(Box::new(ShareSource {
            collection: shares(),
            id: RowId::from(test_id(name)),
            document: target("d1"),
            edit: true,
        })),
        ..server(&document, b"s")
    };
    assert_eq!(fx.append(vec![by_share("s1")]), vec![ok(&document, 1)]);
    assert_eq!(fx.append(vec![by_share("s2")]), vec![refused(&document, AppendRefusal::NotAllowed)]);
    assert_eq!(fx.rows(&document)[1], 1);
}

/// Task 13 (Task 6 review M6): a share batch binds its share to the document of the batch and to the edit role. A share
/// whose credential names another document, or gives the read role, is refused with `not_allowed`, also when its row
/// exists. The twin: the same share row with this document and the edit role commits.
#[test]
fn a_share_batch_binds_its_document_and_role() {
    let fx = fx();
    let document = fx.doc("d1", "alice", "b1");
    fx.doc("d2", "alice", "b2");
    let share = Op::Insert {
        collection: shares(),
        row: [("id".to_string(), text(&test_id("s1"))), ("doc".to_string(), text(&test_id("d1")))].into_iter().collect(),
    };
    fx.db.write_as(&Authority::Full, vec![share]).unwrap();
    let by_share = |named: &str, edit: bool| AppendBatch {
        source: BatchSource::Share(Box::new(ShareSource {
            collection: shares(),
            id: RowId::from(test_id("s1")),
            document: target(named),
            edit,
        })),
        ..server(&document, b"s")
    };
    assert_eq!(fx.append(vec![by_share("d2", true)]), vec![refused(&document, AppendRefusal::NotAllowed)], "another document");
    assert_eq!(fx.append(vec![by_share("d1", false)]), vec![refused(&document, AppendRefusal::NotAllowed)], "the read role");
    assert_eq!(fx.rows(&document)[1], 0);
    assert_eq!(fx.append(vec![by_share("d1", true)]), vec![ok(&document, 1)], "the twin: this document, the edit role");
}

#[test]
fn the_append_fault_fails_the_nth_append_once() {
    let fx = fx_with(|options| options.yjs_append_fault = Some(YjsAppendFault { nth: 2 }));
    let document = fx.doc("d1", "alice", "b1");
    // Before the mark no append fails.
    for _ in 0..3 {
        fx.append(vec![server(&document, b"x")]);
    }
    fx.db.mark_yjs_append_fault();
    fx.append(vec![server(&document, b"y")]);
    assert_eq!(fx.db.yjs_append(vec![server(&document, b"z")]).map_err(|error| error.code()), Err("storage"));
    assert_eq!(fx.db.yjs_load(&document).unwrap().seq, 4);
    assert_eq!(fx.append(vec![server(&document, b"z")]), vec![ok(&document, 5)]);
}

/// Review I2: a batch of users with no user has no one whose right the rule could check, so it is refused. The twin: one
/// user who passes the rule.
#[test]
fn a_batch_with_no_user_is_not_allowed() {
    let fx = fx();
    let document = fx.doc("d1", "alice", "b1");
    assert_eq!(fx.append(vec![by_users(&document, b"a", Vec::new())]), vec![refused(&document, AppendRefusal::NotAllowed)]);
    assert_eq!(fx.rows(&document)[1], 0);
    assert_eq!(fx.append(vec![by_users(&document, b"a", vec![user("alice")])]), vec![ok(&document, 1)]);
}

/// Review I3a: the delete of a row deletes a document only when the document row names that row and field. A row that
/// raw SQL pointed at the document of another row does not delete it. The twin: the delete of the owner row does.
#[test]
fn a_delete_deletes_only_the_document_of_its_own_row() {
    let fx = fx();
    fx.doc("d1", "alice", "b1");
    let other = fx.doc("d2", "alice", "b2");
    fx.append(vec![server(&other, b"a")]);
    // Raw SQL, with no capture: the row d1 now names the document of d2.
    let (body, record) = (test_id("b2"), test_id("d1"));
    fx.db.with_writer(move |conn| conn.execute("UPDATE demo_docs SET body = ?1 WHERE id = ?2", [body, record])).unwrap().unwrap();
    fx.db.write(&user("alice"), vec![Op::Delete { collection: docs(), id: RowId::from(test_id("d1")) }]).unwrap();
    assert_eq!(fx.rows(&other), [1, 1, 0, 0], "the document of d2 stays");
    assert_eq!(fx.db.yjs_document_of(&target("d2")).unwrap(), Some(other.clone()));
    fx.db.write(&user("alice"), vec![Op::Delete { collection: docs(), id: RowId::from(test_id("d2")) }]).unwrap();
    assert_eq!(fx.rows(&other), [0, 0, 0, 0]);
}

/// Review I1 (fact B1): a commit of the store grows the WAL as a record commit does, so the writer runs the stop round of
/// the WAL ceiling after it. A read that holds the WAL while a large compaction commits above a ceiling of 1 MiB is
/// stopped with `server_busy`. The twin: the same compaction under the default ceiling stops no read.
#[test]
fn a_store_commit_above_the_wal_ceiling_stops_the_reads() {
    events::start();
    let fx = fx_with(|options| options.wal_ceiling = MIB);
    let document = fx.doc("d1", "alice", "b1");
    fx.append(vec![server(&document, b"a")]);
    let db = Arc::new(fx.db);
    let (began, running) = mpsc::channel();
    let (result, ended) = mpsc::channel();
    let reader = db.clone();
    let thread = ferrobase_spawn::spawn_thread(move || {
        let read = reader.read_for_tests(|conn| {
            conn.query_row("SELECT count(*) FROM demo_docs", [], |r| r.get::<_, i64>(0))?;
            began.send(()).unwrap();
            conn.query_row(FOR_EVER, [], |r| r.get::<_, i64>(0))
        });
        result.send(read).unwrap();
    });
    running.recv_timeout(HANG_GUARD).expect("the read began");
    done(db.yjs_compact(&document, 1, vec![7; LARGE_STATE]));
    let read = ended.recv_timeout(HANG_GUARD).expect("the stop round after the store commit ends the read");
    thread.join().unwrap();
    assert_eq!(read, Err(QueryError::Stopped));
    let wal = fx.dir.path().join("data").join("data.sqlite-wal");
    let rounds: Vec<_> = events::with_field("wal", &wal.display().to_string())
        .into_iter()
        .filter(|event| event.fields.get("event").is_some_and(|value| value == "reads_stopped"))
        .collect();
    assert!(!rounds.is_empty(), "a stop round ran");
}

/// The twin of `a_store_commit_above_the_wal_ceiling_stops_the_reads`: under the default ceiling the same compaction
/// leaves the read alone, and it ends with its own view.
#[test]
fn a_store_commit_below_the_wal_ceiling_stops_no_read() {
    events::start();
    let fx = fx_with(|options| options.wal_ceiling = DEFAULT_WAL_CEILING);
    let document = fx.doc("d1", "alice", "b1");
    fx.append(vec![server(&document, b"a")]);
    let db = Arc::new(fx.db);
    let (began, running) = mpsc::channel();
    let (gate, opened) = mpsc::channel::<()>();
    let (result, ended) = mpsc::channel();
    let reader = db.clone();
    let thread = ferrobase_spawn::spawn_thread(move || {
        let read = reader.read_for_tests(|conn| {
            let count = |conn: &rusqlite::Connection| conn.query_row("SELECT count(*) FROM _yjs_checkpoints", [], |r| r.get::<_, i64>(0));
            count(conn)?;
            began.send(()).unwrap();
            opened.recv().unwrap();
            count(conn)
        });
        result.send(read).unwrap();
    });
    running.recv_timeout(HANG_GUARD).expect("the read began");
    done(db.yjs_compact(&document, 1, vec![7; LARGE_STATE]));
    gate.send(()).unwrap();
    let read = ended.recv_timeout(HANG_GUARD).expect("the read ends");
    thread.join().unwrap();
    assert_eq!(read, Ok(0), "the read keeps its view from before the compaction");
    let wal = fx.dir.path().join("data").join("data.sqlite-wal");
    let rounds: Vec<_> = events::with_field("wal", &wal.display().to_string())
        .into_iter()
        .filter(|event| event.fields.get("event").is_some_and(|value| value == "reads_stopped"))
        .collect();
    assert!(rounds.is_empty(), "{rounds:?}");
}

fn script(
    f: impl Fn(&HookCall, &mut dyn TxServer, &mut dyn HookSession, HookDeadline) -> Result<HookReply, HookError> + Send + Sync + 'static,
) -> Script {
    Arc::new(f)
}

/// A `before` hook on the create of a doc that appends one batch of server code to `document` and records the reply.
fn appending_hook(document: &DocumentId, replies: &Arc<Mutex<Vec<TxReply>>>) -> Script {
    let (document, sink) = (document.clone(), replies.clone());
    script(move |call, tx, session, _| {
        sink.lock().unwrap().push(tx.serve(TxRequest::YjsAppend(server(&document, b"h")), session));
        Ok(HookReply::Record(record_of(call).expect("a create hook")))
    })
}

/// A hook table with the hook 0 as a `before` hook of the create of a doc.
fn before_create() -> HookTable {
    let mut table = HookTable::default();
    table.before.insert((docs(), Operation::Create), vec![0]);
    table
}

/// Review I5: a hook of a plain write cannot append: only the commit of an explicit transaction gives the outcomes to
/// `on_yjs_append`, so the room of the document would never get the update. The twin: the same hook in an explicit
/// transaction appends, and the commit gives the notice.
#[test]
fn a_hook_of_a_plain_write_cannot_append() {
    let fx = fx();
    let document = fx.doc("d1", "alice", "b1");
    let replies: Arc<Mutex<Vec<TxReply>>> = Arc::default();
    let (session, _) = Scripted::boxed(before_create(), vec![appending_hook(&document, &replies)]);
    fx.db
        .write_keyed_with(&Authority::User(user("alice")), origin("plain"), None, vec![insert("d2", "alice", None)], Some(session))
        .unwrap();
    {
        let replies = replies.lock().unwrap();
        assert!(matches!(&replies[..], [TxReply::Failed(error)] if error.code == "unavailable_here"), "{replies:?}");
    }
    assert_eq!(fx.db.yjs_load(&document).unwrap().seq, 0);
    assert!(fx.notices.lock().unwrap().is_empty());
    // The twin.
    replies.lock().unwrap().clear();
    let (session, _) = Scripted::boxed(before_create(), vec![appending_hook(&document, &replies)]);
    let tx = fx.db.transaction(origin("explicit"), session).unwrap();
    let wrote = tx.request(TxRequest::Write { authority: Authority::User(user("alice")), ops: vec![insert("d3", "alice", None)] });
    assert!(matches!(wrote, TxReply::Written(_)), "{wrote:?}");
    assert!(matches!(tx.request(TxRequest::Commit { key: None }), TxReply::Committed(_)));
    assert_eq!(*replies.lock().unwrap(), vec![TxReply::YjsAppended(ok(&document, 1))]);
    assert_eq!(*fx.notices.lock().unwrap(), vec![vec![ok(&document, 1)]]);
}

/// Review I7: a guard reads only, so its append is `unavailable_here`, also in an explicit transaction where a hook may
/// append. The twin: the `before` hook of the same write appends.
#[test]
fn a_guard_cannot_append_and_its_before_hook_twin_can() {
    let fx = fx();
    let document = fx.doc("d1", "alice", "b1");
    let replies: Arc<Mutex<Vec<TxReply>>> = Arc::default();
    let sink = replies.clone();
    let guarded = document.clone();
    let guard = script(move |_, tx, session, _| {
        sink.lock().unwrap().push(tx.serve(TxRequest::YjsAppend(server(&guarded, b"g")), session));
        Ok(HookReply::Done)
    });
    let mut table = before_create();
    table.guard.insert((docs(), Operation::Create), vec![1]);
    let (session, seen) = Scripted::boxed(table, vec![appending_hook(&document, &replies), guard]);
    let tx = fx.db.transaction(origin("guarded"), session).unwrap();
    let wrote = tx.request(TxRequest::Write { authority: Authority::User(user("alice")), ops: vec![insert("d2", "alice", None)] });
    assert!(matches!(wrote, TxReply::Written(_)), "{wrote:?}");
    assert!(matches!(tx.request(TxRequest::Commit { key: None }), TxReply::Committed(_)));
    assert_eq!(seen.count(), 2);
    let kinds: Vec<HookKind> = seen.calls().iter().map(|(call, ..)| call.kind).collect();
    let replies = replies.lock().unwrap();
    let guard_reply = &replies[kinds.iter().position(|kind| *kind == HookKind::Guard).expect("a guard call")];
    assert!(matches!(guard_reply, TxReply::Failed(error) if error.code == "unavailable_here"), "{guard_reply:?}");
    let before_reply = &replies[kinds.iter().position(|kind| *kind == HookKind::Before).expect("a before call")];
    assert_eq!(*before_reply, TxReply::YjsAppended(ok(&document, 1)));
    assert_eq!(fx.db.yjs_load(&document).unwrap().seq, 1);
}
