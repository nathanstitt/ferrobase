//! The four Yjs tables, the life of a document row with its record row, and the store (plan 2d-3 Task 6; spec 10.1,
//! 10.2, 11.2, 11.3, 13.3; rulings 12-14 and 19). Each check that keeps a caller inside its rights has its test here: the
//! update rule of each user of a batch (A4), the share row (A10), the fixed document id (S4), a used document id (S3), and a
//! row that is gone (A5).
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};

use ferrobase_data::{
    AppendBatch, AppendRefusal, Appended, Authority, BatchSource, CollectionName, Database, DocTarget, DocumentId, Op, Options, Origin,
    PackageName, Row, RowId, Schema, StoreError, TxReply, TxRequest, User, Value, VersionKind, VersionRow, WriteError, YjsAppendFault,
    test_id,
};

use crate::scripted::Scripted;
use crate::search_fixture::search_db;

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
    _dir: tempfile::TempDir,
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
    Fx { _dir: dir, db, commits, notices }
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
    }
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
    for read in [fx.db.yjs_load(&unknown).map(|_| ()), fx.db.yjs_compact(&unknown, 1, Vec::new()), fx.db.yjs_mark_notified(&unknown, 1)] {
        assert_eq!(read.unwrap_err(), StoreError::UnknownDocument(unknown.clone()));
    }
}

#[test]
fn a_version_with_the_append_is_atomic() {
    let fx = fx();
    let document = fx.doc("d1", "alice", "b1");
    fx.append(vec![server(&document, b"a")]);
    let with_version =
        |id: &str| AppendBatch { version: Some((id.to_string(), b"before".to_vec(), "apply".into())), ..server(&document, b"b") };
    assert_eq!(fx.append(vec![with_version("v1")]), vec![ok(&document, 2)]);
    let versions = fx.db.yjs_versions(&document).unwrap();
    assert_eq!(versions.len(), 1);
    assert_eq!(
        (versions[0].id.as_str(), versions[0].seq, versions[0].kind, versions[0].label.as_deref()),
        ("v1", 1, VersionKind::BeforeApply, Some("apply"))
    );
    assert_eq!(fx.db.yjs_version_state(&document, "v1").unwrap(), (1, b"before".to_vec()));
    // A version that cannot be written leaves the update out too: the call fails as a whole.
    let error = fx.db.yjs_append(vec![server(&document, b"c"), with_version("v1")]).unwrap_err();
    assert_eq!(error.code(), "conflict");
    assert_eq!((fx.db.yjs_load(&document).unwrap().seq, fx.rows(&document)[1]), (2, 2));
}

/// The origin of an explicit transaction of the tests.
fn origin(request_id: &str) -> Origin {
    Origin { request_id: request_id.into(), caller: None, depth: 0, chain: Vec::new(), mark: None }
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
        source: BatchSource::Share { collection: shares(), id: RowId::from(test_id(name)) },
        ..server(&document, b"s")
    };
    assert_eq!(fx.append(vec![by_share("s1")]), vec![ok(&document, 1)]);
    assert_eq!(fx.append(vec![by_share("s2")]), vec![refused(&document, AppendRefusal::NotAllowed)]);
    assert_eq!(fx.rows(&document)[1], 1);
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
