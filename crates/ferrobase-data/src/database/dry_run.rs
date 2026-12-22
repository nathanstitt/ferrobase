//! The dry run of a client write (the `records/write` route of the remote command line with `dryRun`): the batch runs
//! on the writer as a real write does, with its rules, its `before` and its `beforeCommit` hooks, and then rolls back.
//! The answer is the record of each insert and update as the user reads it in the open transaction.
use std::sync::mpsc;

use super::{AlsoJob, CommitMark, Database, Op, WriteCommand, WriteError, writer_gone};
use crate::{
    authority::Authority,
    names::{CollectionName, RowId},
    scalar::{Row, User, Value},
    server_read::get_on,
    session::{HookSession, Origin},
};

/// The error with which the `also` step of a dry run ends its transaction before the commit. The writer logs no
/// line for it and stores nothing for it (fact B4); `write_dry_run` never gives it to its caller.
const DRY_RUN_END: &str = "a dry run ends before its commit";

impl Database {
    /// The dry run of the client batch `ops` of `user` (plan remote-cli-1, ruling 3): the writer runs the batch in one
    /// transaction as a real write with no key, so the rules, the `before` hooks and the `beforeCommit` hooks of
    /// `session` run as for the real write. Then the `also` step reads the record of each insert and update with the
    /// read rules of `user` in the open transaction, and returns an error, so that the transaction rolls back: no row,
    /// no job, no write key and no commit stay, and no `after` hook and no job wake-up run. `mark` and `decided` are as
    /// for [`Database::write_keyed_marked_stamped`]; the mark row is written only at a commit, so a dry run writes none.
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
        decided: Option<u64>,
    ) -> Result<Vec<Option<Row>>, WriteError> {
        let authority = Authority::User(user.clone());
        let targets = written_rows(&ops);
        let schema = self.schema();
        let reader = authority.clone();
        let (records_tx, records_rx) = mpsc::channel();
        let also: AlsoJob = Box::new(move |tx| {
            let mut records = Vec::with_capacity(targets.len());
            for (collection, id) in &targets {
                let record = get_on(tx, &schema, &reader, collection, id).map_err(|error| WriteError::Storage(error.to_string()))?;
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
        let answer = self.enqueue(|reply| WriteCommand {
            authority,
            origin,
            ops,
            key: None,
            session,
            records: true,
            claim: None,
            mark,
            decided,
            expect: Vec::new(),
            also: Some(also),
            span: crate::TraceContext::capture(),
            reply,
        })?;
        let result = answer.recv().map_err(|_| writer_gone())?;
        // The records are on the channel only when `also` ran to its end, after each check of the batch: then the
        // error of the write is the end of the dry run. Without them, the error is the refusal of the batch.
        match (result, records_rx.try_recv()) {
            (Err(_), Ok(records)) => Ok(records),
            (Err(refusal), Err(_)) => Err(refusal),
            (Ok(_), _) => Err(WriteError::ServerError("a dry run reached its commit".into())),
        }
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
