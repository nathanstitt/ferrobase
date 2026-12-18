//! The commit watch (`Database::commit_wake`, ruling 9 and 10 of core-groups): it moves to the `seq` of a commit
//! after `on_commit` returned, and a rolled-back write does not move it. Each test waits on the watch or on the
//! commit; no test sleeps.
#[allow(dead_code, reason = "this binary uses a part of the scripted session")]
#[path = "support/scripted.rs"]
mod scripted;
mod support;

use std::{
    os::unix::fs::PermissionsExt,
    sync::{Arc, Mutex},
    time::Duration,
};

use ferrobase_data::{
    Authority, CollectionName, Commit, Database, Op, Options, Origin, PackageName, Row, Schema, SqlValue, TxReply, TxRequest, Value,
    WriteError, test_id,
};

/// A wait for an event that does not come within this time is a hang: the test fails. It is not a limit of the code.
const HANG_GUARD: Duration = Duration::from_secs(60);

/// The core tables of the group feature, with open rules: the tests write with full authority.
const CORE: &str = r#"{
    "formatVersion": 6,
    "collections": {
        "users": {
            "fields": { "name": { "type": "text", "required": true, "default": "" } },
            "indexes": [],
            "rules": { "read": {}, "create": null, "update": null, "delete": null }
        },
        "user_groups": {
            "fields": { "name": { "type": "text", "required": true }, "description": { "type": "text", "required": false } },
            "indexes": [{ "fields": ["name"], "unique": true }],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        },
        "group_members": {
            "fields": {
                "group_id": { "type": "relation", "target": "user_groups", "onDelete": "cascade", "required": true },
                "user": { "type": "relation", "target": "users", "onDelete": "cascade", "required": true }
            },
            "indexes": [{ "fields": ["group_id", "user"], "unique": true }],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        }
    }
}"#;

/// A data directory is private (mode 0700).
fn private_tempdir() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    dir
}

type Wake = tokio::sync::watch::Receiver<u64>;

struct Fx {
    db: Database,
    commits: Arc<Mutex<Vec<Arc<Commit>>>>,
    _dir: tempfile::TempDir,
}

fn schema() -> Schema {
    Schema::from_compiled(&PackageName::core(), CORE).unwrap()
}

fn collection(name: &str) -> CollectionName {
    CollectionName::parse(name).unwrap()
}

fn row(fields: &[(&str, Value)]) -> Row {
    fields.iter().map(|(field, value)| ((*field).to_string(), value.clone())).collect()
}

fn text(value: &str) -> Value {
    Value::Text(value.into())
}

fn group(short: &str, name: &str) -> Op {
    Op::Insert { collection: collection("user_groups"), row: row(&[("id", text(&test_id(short))), ("name", text(name))]) }
}

fn member(short: &str, group_short: &str) -> Op {
    Op::Insert {
        collection: collection("group_members"),
        row: row(&[("id", text(&test_id(short))), ("group_id", text(&test_id(group_short))), ("user", text(&test_id("u1")))]),
    }
}

/// Opens with an `on_commit` that records each commit and then runs `after`. The user `u1` is there.
fn open_with(after: impl Fn() + Send + 'static) -> Fx {
    let dir = private_tempdir();
    let commits = Arc::new(Mutex::new(Vec::new()));
    let sink = commits.clone();
    let options = Options {
        on_commit: Box::new(move |commit| {
            sink.lock().unwrap().push(commit);
            after();
        }),
        durability: ferrobase_data::Durability::Off,
        ..Options::default()
    };
    let db = Database::open(&dir.path().join("data"), schema(), options).unwrap();
    let ddl = support::ddl(&schema());
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    db.write_as(&Authority::Full, vec![Op::Insert { collection: collection("users"), row: row(&[("id", text(&test_id("u1")))]) }]).unwrap();
    Fx { db, commits, _dir: dir }
}

fn open() -> Fx {
    open_with(|| {})
}

/// Waits for the next move of the watch and returns its value.
async fn moved(rx: &mut Wake) -> u64 {
    // The writer publishes before it answers, so the watch has moved when the write returned.
    assert!(rx.has_changed().unwrap(), "the wake did not move");
    tokio::time::timeout(HANG_GUARD, rx.changed()).await.expect("the wake did not move").expect("the sender is gone");
    *rx.borrow_and_update()
}

#[tokio::test]
async fn a_group_write_moves_the_wake() {
    let fx = open();
    let mut rx = fx.db.commit_wake();
    rx.mark_unchanged();
    fx.db.write_as(&Authority::Full, vec![group("g1", "staff")]).unwrap();
    let first = moved(&mut rx).await;
    assert_eq!(first, fx.db.seq().unwrap());
    {
        let commits = fx.commits.lock().unwrap();
        let last = commits.last().expect("on_commit got the commit");
        assert_eq!(last.seq, first);
        assert!(last.changes.iter().any(|change| change.collection == collection("user_groups")), "{:?}", last.changes);
    }
    fx.db.write_as(&Authority::Full, vec![member("m1", "g1")]).unwrap();
    let second = moved(&mut rx).await;
    assert!(second > first);
    assert_eq!(second, fx.db.seq().unwrap());
    let commits = fx.commits.lock().unwrap();
    let last = commits.last().unwrap();
    assert!(last.changes.iter().any(|change| change.collection == collection("group_members")), "{:?}", last.changes);
}

#[tokio::test]
async fn a_rollback_does_not_move_it() {
    let fx = open();
    fx.db.write_as(&Authority::Full, vec![group("g1", "staff")]).unwrap();
    let mut rx = fx.db.commit_wake();
    let before = *rx.borrow_and_update();
    let refused = fx.db.write_as(&Authority::Full, vec![group("g2", "staff")]);
    assert!(matches!(refused, Err(WriteError::Taken { .. })), "{refused:?}");
    assert!(!rx.has_changed().unwrap());
    assert_eq!(*rx.borrow(), before);
    // The twin: a write that passes moves it.
    fx.db.write_as(&Authority::Full, vec![group("g3", "ops")]).unwrap();
    let after = moved(&mut rx).await;
    assert!(after > before);
    assert_eq!(after, fx.db.seq().unwrap());
}

#[tokio::test]
async fn the_wake_follows_on_commit() {
    let seen: Arc<Mutex<Option<Wake>>> = Arc::default();
    let seen_in_callback = seen.clone();
    let recorded: Arc<Mutex<Vec<u64>>> = Arc::default();
    let recorder = recorded.clone();
    let fx = open_with(move || {
        if let Some(rx) = seen_in_callback.lock().unwrap().as_ref() {
            recorder.lock().unwrap().push(*rx.borrow());
        }
    });
    let mut rx = fx.db.commit_wake();
    let old = *rx.borrow_and_update();
    *seen.lock().unwrap() = Some(fx.db.commit_wake());
    fx.db.write_as(&Authority::Full, vec![group("g1", "staff")]).unwrap();
    let new = moved(&mut rx).await;
    assert!(new > old);
    let recorded = recorded.lock().unwrap();
    assert_eq!(*recorded, vec![old], "on_commit must see the value before the wake");
}

#[tokio::test]
async fn a_reopen_starts_at_the_stored_seq() {
    let fx = open();
    fx.db.write_as(&Authority::Full, vec![group("g1", "staff")]).unwrap();
    let stored = fx.db.seq().unwrap();
    assert!(stored > 1);
    fx.db.close().unwrap();
    let dir = fx._dir.path().join("data");
    let options = Options { durability: ferrobase_data::Durability::Off, ..Options::default() };
    let reopened = Database::open(&dir, schema(), options).unwrap();
    assert_eq!(reopened.seq().unwrap(), stored);
    assert_eq!(*reopened.commit_wake().borrow(), stored);
}

#[tokio::test]
async fn a_negative_stored_seq_is_refused_at_open() {
    let fx = open();
    fx.db.with_writer(|conn| conn.execute("UPDATE _meta SET value = -1 WHERE key = 'seq'", [])).unwrap().unwrap();
    fx.db.close().unwrap();
    let dir = fx._dir.path().join("data");
    let options = Options { durability: ferrobase_data::Durability::Off, ..Options::default() };
    let opened = Database::open(&dir, schema(), options);
    assert!(matches!(opened, Err(ferrobase_data::OpenError::Setup { .. })), "a negative stored seq must be refused");
}

fn origin(request_id: &str) -> Origin {
    Origin { request_id: request_id.into(), caller: None, depth: 0, chain: Vec::new(), mark: None }
}

#[tokio::test]
async fn a_transaction_commit_moves_the_wake() {
    let fx = open();
    let mut rx = fx.db.commit_wake();
    rx.mark_unchanged();
    let session = scripted::Scripted::boxed(ferrobase_data::HookTable::default(), Vec::new()).0;
    let tx = fx.db.transaction(origin("tx-wake"), session).unwrap();
    let reply = tx.request(TxRequest::Write { authority: Authority::Full, ops: vec![group("g1", "staff")] });
    assert!(matches!(reply, TxReply::Written(_)), "{reply:?}");
    assert!(!rx.has_changed().unwrap(), "the wake moves at the commit, not at the write");
    let seq = match tx.request(TxRequest::Commit { key: None }) {
        TxReply::Committed(seq) => seq,
        other => panic!("expected a commit, got {other:?}"),
    };
    assert_eq!(moved(&mut rx).await, seq);
    assert_eq!(seq, fx.db.seq().unwrap());
}

#[tokio::test]
async fn a_system_write_moves_the_wake() {
    let fx = open();
    let mut rx = fx.db.commit_wake();
    rx.mark_unchanged();
    let (seq, ()) = fx.db.system_write(vec![group("g1", "staff")], |_| Ok(())).unwrap();
    assert_eq!(moved(&mut rx).await, seq);
    assert_eq!(seq, fx.db.seq().unwrap());
}

#[tokio::test]
async fn a_raw_sql_write_moves_the_wake() {
    let fx = open();
    let mut rx = fx.db.commit_wake();
    rx.mark_unchanged();
    let params = [SqlValue::Text(test_id("g1")), SqlValue::Text("staff".into())];
    fx.db.sql(origin("sql-wake"), r#"INSERT INTO "user_groups" ("id", "name") VALUES (?, ?)"#, &params).unwrap();
    assert_eq!(moved(&mut rx).await, fx.db.seq().unwrap());
    let commits = fx.commits.lock().unwrap();
    assert!(commits.last().unwrap().changes.iter().any(|change| change.collection == collection("user_groups")));
}
