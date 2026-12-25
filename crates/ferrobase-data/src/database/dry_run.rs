//! The dry run of a client write (the `records/write` route of the remote command line with `dryRun`): the batch runs
//! on the writer as a real write does, with its rules, its `before` and its `beforeCommit` hooks, and then rolls back.
//! The answer is the record of each insert and update as the user reads it in the open transaction.
use std::sync::mpsc::{self, Receiver, Sender};

use super::{AlsoJob, CommitMark, Database, Op, WriteCommand, WriteError, writer_gone};
use crate::{
    authority::Authority,
    names::{CollectionName, RowId},
    scalar::{Row, User, Value},
    server_read::get_on,
    session::{HookSession, Origin, Written},
};

/// The error with which the `also` step of a dry run ends its transaction before the commit. The writer logs no
/// line for it and stores nothing for it (fact B4); `write_dry_run` never gives it to its caller.
const DRY_RUN_END: &str = "a dry run ends before its commit";

/// The record of each insert and update of a dry run, in op order (`None`: the user cannot read it).
type Records = Vec<Option<Row>>;

impl Database {
    /// The dry run of the client batch `ops` of `user` (plan remote-cli-1, ruling 3): the writer runs the batch in one
    /// transaction as a real write with no key, so the rules, the `before` hooks and the `beforeCommit` hooks of
    /// `session` run as for the real write. Then the `also` step reads the record of each insert and update with the
    /// read rules of `user` in the open transaction, and returns an error, so that the transaction rolls back: no row,
    /// no job, no write key and no commit stay, and no `after` hook and no job wake-up run. `mark` and `decided` are as
    /// for [`Database::write_keyed_marked_stamped`]; the mark row is written only at a commit, so a dry run writes none.
    /// With no generation in `decided`, the dry run is decided under the generation of the writer at the call, so that
    /// the schema of its read is the schema of the writer. A row of `decided.read` that changed gives `write_conflict`.
    ///
    /// Returns one item for each insert and update, in op order: the record as `user` reads it, or `None` when `user`
    /// cannot read the row. A field that `user` cannot read is not in the record, also when a hook wrote it.
    ///
    /// # Errors
    ///
    /// The refusal of the batch before the read, as the real write gives it: a rule, a guard of the writer, a hook,
    /// `server_busy` for a write decided under another generation; or a failure of the read.
    pub fn write_dry_run(
        &self,
        user: &User,
        origin: Origin,
        ops: Vec<Op>,
        session: Option<Box<dyn HookSession>>,
        mark: Option<CommitMark>,
        decided: crate::Decided,
    ) -> Result<Records, WriteError> {
        let prepared = prepare(self, user, (origin, ops, session), (mark, decided));
        run(self, prepared)
    }
}

/// The maker of the writer command of a dry run, from the sender of its answer.
type MakeCommand = Box<dyn FnOnce(Sender<Result<Written, WriteError>>) -> WriteCommand>;

/// A dry run with its schema read, ready for the writer: the maker of its command and the channel of its records.
struct Prepared {
    make: MakeCommand,
    records: Receiver<Records>,
}

/// The command of the dry run, with the schema of its read.
fn prepare(
    db: &Database,
    user: &User,
    (origin, ops, session): (Origin, Vec<Op>, Option<Box<dyn HookSession>>),
    (mark, decided): (Option<CommitMark>, crate::Decided),
) -> Prepared {
    let authority = Authority::User(user.clone());
    let targets = written_rows(&ops);
    // The generation first, then the schema: the schema is of this generation or a later one. With no `decided` of the
    // caller, the write is decided under this generation, so the writer refuses it (`server_busy`) when an operation
    // installed another schema before the writer reaches it, and the read never uses the read rules of an old schema.
    let generation = db.write_generation();
    let schema = db.schema();
    let crate::Decided { generation: decided, read } = decided;
    let decided = decided.or(Some(generation));
    let reader = authority.clone();
    let (records_tx, records) = mpsc::channel();
    let also: AlsoJob = Box::new(move |tx| {
        let mut records = Vec::with_capacity(targets.len());
        for (collection, id) in &targets {
            let record =
                get_on(tx, &schema, &reader, collection, id, (None, None)).map_err(|error| WriteError::Storage(error.to_string()))?;
            records.push(record);
        }
        let _ = records_tx.send(records);
        Err(WriteError::ServerError(DRY_RUN_END.into()))
    });
    // The commit's origin would carry the mark, as for a real write: the hooks of the batch see it.
    let origin = match &mark {
        Some(mark) => Origin { mark: Some(mark.clone()), ..origin },
        None => origin,
    };
    let make = Box::new(move |reply| WriteCommand {
        authority,
        origin,
        ops,
        key: None,
        session,
        records: true,
        claim: None,
        mark,
        decided,
        read,
        expect: Vec::new(),
        also: Some(std::sync::Arc::new(std::sync::Mutex::new(Some(also)))),
        events: Vec::new(),
        seat: crate::seat::SeatSlot::Absent,
        span: crate::TraceContext::capture(),
        reply,
    });
    Prepared { make, records }
}

/// Sends the prepared dry run to the writer and gives its answer.
fn run(db: &Database, prepared: Prepared) -> Result<Records, WriteError> {
    let Prepared { make, records } = prepared;
    let answer = db.enqueue(make)?;
    let result = answer.recv().map_err(|_| writer_gone())?;
    dry_run_answer(result, records.try_recv().ok())
}

/// The answer of a dry run from the result of its write and the records that its `also` step sent. The records are
/// on the channel only when `also` ran to its end, after each check of the batch. The records are the answer only
/// when the error of the write is the end error of `also` too ([`DRY_RUN_END`]); any other error is the answer, also
/// with records (fail closed, if a later step after `also` fails).
fn dry_run_answer(result: Result<Written, WriteError>, records: Option<Records>) -> Result<Records, WriteError> {
    match (result, records) {
        (Err(WriteError::ServerError(end)), Some(records)) if end == DRY_RUN_END => Ok(records),
        (Err(error), _) => Err(error),
        (Ok(_), _) => Err(WriteError::ServerError("a dry run reached its commit".into())),
    }
}

/// The `(collection, id)` of each insert and update of `ops`, in op order. An insert with no text id gets an empty
/// id, which no row has: the writer refuses such an insert before the read.
fn written_rows(ops: &[Op]) -> Vec<(CollectionName, RowId)> {
    ops.iter()
        .filter_map(|op| match op {
            Op::Insert { collection, row } => {
                let id = match row.get("id") {
                    Some(Value::Text(id)) => id.clone(),
                    _ => String::new(),
                };
                Some((collection.clone(), RowId::from(id)))
            }
            Op::Update { collection, id, .. } => Some((collection.clone(), id.clone())),
            Op::Delete { .. } => None,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        names::{PackageName, test_id},
        schema::Schema,
    };

    /// The table of `demo/notes`. A unit test cannot use the canonical DDL of `ferrobase-migrate` (it links another
    /// build of this crate), so it writes the table as `search_read`'s tests do.
    const NOTES_DDL: &str = r#"
        CREATE TABLE "demo_notes" ("id" TEXT PRIMARY KEY, "title" TEXT NOT NULL, "secret" TEXT,
            "_version" INTEGER NOT NULL DEFAULT 1, "_seq" INTEGER NOT NULL DEFAULT 0) STRICT;
        CREATE INDEX "ix_demo_notes:_seq" ON "demo_notes" ("_seq");
    "#;

    /// `demo/notes` with `secret` readable by `secret_read` (`{}`: each user).
    fn notes_schema(secret_read: &str) -> Schema {
        let text = format!(
            r#"{{"formatVersion": 6, "collections": {{ "notes": {{
                "fields": {{
                    "title": {{ "type": "text", "required": true }},
                    "secret": {{ "type": "text", "required": false, "read": {secret_read} }}
                }},
                "indexes": [],
                "rules": {{ "read": {{}}, "create": {{}}, "update": {{}}, "delete": {{}} }}
            }} }} }}"#
        );
        Schema::from_compiled(&PackageName::parse("demo").expect("package"), &text).expect("schema")
    }

    fn notes() -> CollectionName {
        CollectionName::parse("demo/notes").expect("notes")
    }

    fn alice() -> User {
        crate::scalar::test_user(test_id("alice"), "member")
    }

    fn origin() -> Origin {
        Origin::new("dry".into(), Some(alice()))
    }

    fn retitle() -> Vec<Op> {
        vec![Op::Update { collection: notes(), id: test_id("n1").into(), set: [("title".to_string(), Value::Text("new".into()))].into() }]
    }

    /// A database whose schema lets each user read `secret`, with the note `n1` and its secret.
    fn open() -> (tempfile::TempDir, Database) {
        let dir = ferrobase_testlog::private_tempdir();
        let db = Database::open(&dir.path().join("data"), notes_schema("{}"), super::super::Options::default()).expect("open");
        db.with_writer(|conn| conn.execute_batch(NOTES_DDL)).expect("writer").expect("table");
        let row = [("id", test_id("n1")), ("title", "old".into()), ("secret", "kept".into())];
        let row: Row = row.into_iter().map(|(field, value)| (field.to_string(), Value::Text(value))).collect();
        db.write_as(&Authority::Full, vec![Op::Insert { collection: notes(), row }]).expect("the note");
        (dir, db)
    }

    /// An operation that installs the schema in which only an admin reads `secret`.
    fn hide_the_secret(db: &Database) {
        let next = super::super::NextGeneration { schema: notes_schema(r#"{ "_user": { "role": { "_eq": "admin" } } }"#), access: None };
        db.operation(|_| Ok(()), next, || {}).expect("the operation");
    }

    /// M1 of the review of Task 3: a dry run with no `decided` whose schema was read before an operation installed the
    /// next generation is refused as `server_busy` by the writer; it never reads with the old read rules.
    #[test]
    fn a_dry_run_read_under_an_old_schema_is_refused() {
        let (_dir, db) = open();
        let prepared = prepare(&db, &alice(), (origin(), retitle(), None), (None, crate::Decided::default()));
        hide_the_secret(&db);
        let answer = run(&db, prepared);
        assert!(matches!(answer, Err(WriteError::Busy)), "{answer:?}");
    }

    /// The twin: the same dry run prepared after the operation reads with the new rules.
    #[test]
    fn a_dry_run_after_the_operation_reads_with_the_new_rules() {
        let (_dir, db) = open();
        hide_the_secret(&db);
        let answer = run(&db, prepare(&db, &alice(), (origin(), retitle(), None), (None, crate::Decided::default()))).expect("the dry run");
        let record = answer[0].as_ref().expect("the note");
        assert_eq!(record.get("title"), Some(&Value::Text("new".into())));
        assert_eq!(record.get("secret"), None, "{record:?}");
    }

    /// M3 of the review of Task 3: only the end error of the dry run, with the records, is the answer; another error
    /// with records is the error.
    #[test]
    fn only_the_end_error_gives_the_records() {
        let records = vec![None];
        let end = dry_run_answer(Err(WriteError::ServerError(DRY_RUN_END.into())), Some(records.clone()));
        assert_eq!(end, Ok(records.clone()));
        let other = dry_run_answer(Err(WriteError::ServerError("a later step failed".into())), Some(records.clone()));
        assert_eq!(other, Err(WriteError::ServerError("a later step failed".into())));
        assert_eq!(dry_run_answer(Err(WriteError::Busy), Some(records)), Err(WriteError::Busy));
        assert_eq!(dry_run_answer(Err(WriteError::Busy), None), Err(WriteError::Busy));
    }
}
