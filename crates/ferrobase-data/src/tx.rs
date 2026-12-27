//! The requests of server code on an open transaction (spec sections 6.4, 8.5 and 8.8): [`TxScope`] serves them on
//! the writer's connection, for a hook while its call runs and for an explicit transaction ([`Database::transaction_for`]).
//! The explicit transaction holds the single writer from "begun" to its end. It ends with a commit, a rollback,
//! a dropped [`TxHandle`] (also when its owner panics), a limit of `db.transaction` (CPU time, or the wall
//! backstop), or a fatal error. Each end
//! that is not a commit rolls back on the writer thread, and the writer then serves the next command.
use std::{
    rc::Rc,
    sync::{
        Arc, OnceLock,
        atomic::AtomicU64,
        mpsc::{self, Receiver, RecvTimeoutError, Sender},
    },
    time::Instant,
};

use rusqlite::Connection;

use crate::{
    authority::{Authority, check_on},
    capture::has_net_change,
    database::{
        Batch, Begun, Database, Deadline, Feed, Keyed, Op, Place, QueryError, Tools, WriteClaim, WriteError, WriterCommand, Writing,
        aggregate_on, apply, begin_batch, check_answer_size, check_batch_max_bytes, finish_batch, log_slow, run_before_commit,
        store_keyed_refusal, store_unchanged, stored_key, stored_transaction_on, transaction_gone, write_storage,
    },
    job_tx::{self, JobTx},
    names::{CollectionName, PackageName, RowId},
    progress::TxCpu,
    raw_sql::{RawFailure, SqlScope, SqlValue, raw_on_writer},
    scalar::User,
    server_read::{FindQuery, find_shaped_on, get_on},
    session::{
        DbError, HookAuthority, HookSession, JobChecked, JobCommit, Limit, OpKind, Origin, TxReply, TxRequest, TxServer, WriteSource,
    },
    write_key::JobWriteKey,
};

/// The name of the savepoint of a record write of server code. SQLite nests savepoints of one name.
const NESTED: &str = "nested_write";

/// One request, the channel of its answer, and the claim of a request of a call (`TxHandle::request_claimed`).
type Envelope = (TxRequest, Sender<TxReply>, Option<Arc<WriteClaim>>);

/// What the writer does for a request of server code on the open transaction: a hook's request while its call
/// runs (`apply` makes one for each hook call), or a request of an explicit transaction. A record write runs
/// `apply` for each op, in order, in a savepoint, with the guards of a user's op in the transaction.
pub(crate) struct TxScope<'s, 'a, 'f> {
    w: &'s mut Writing<'a, 'f>,
    /// The origin of the writes of this scope, at their depth: one level below a hook, or the depth of the
    /// transaction's origin.
    origin: Origin,
    /// For a hook: its deadline, which a write of the hook and the hooks of that write share. `None` for an
    /// explicit transaction: each op gets its own hook deadline (`op_deadline`).
    outer: Option<Deadline>,
    /// The collection of each hook above the writes of this scope, from the outermost.
    chain: Vec<CollectionName>,
    /// For a guard: its user. A guard's handle is the caller's view (spec section 9.1): it reads only with the
    /// authority of that user, and it cannot write.
    guard: Option<User>,
}

/// The refusal of a request that does not work in this place (spec section 14.1).
fn unavailable(message: &str) -> TxReply {
    TxReply::Failed(DbError { code: "unavailable_here", message: message.into(), field: None, reason: None })
}

impl<'s, 'a, 'f> TxScope<'s, 'a, 'f> {
    /// The scope of a hook call: its writes are one level deeper than the hook and share its deadline. `guard` is
    /// the user of a guard call. Its writes have the source `Hook`, whatever the source of the write of the hook.
    pub(crate) fn for_hook(
        w: &'s mut Writing<'a, 'f>,
        hook: &Origin,
        deadline: Deadline,
        chain: Vec<CollectionName>,
        guard: Option<User>,
    ) -> Self {
        let origin = Origin { depth: hook.depth.saturating_add(1), source: WriteSource::Hook, ..hook.clone() };
        TxScope { w, origin, outer: Some(deadline), chain, guard }
    }

    /// The scope of an explicit transaction: its writes have the depth of its origin.
    fn for_transaction(w: &'s mut Writing<'a, 'f>, origin: &Origin) -> Self {
        TxScope { w, origin: origin.clone(), outer: None, chain: Vec::new(), guard: None }
    }

    /// The refusal of a request that a guard may not make: a write, a commit or a rollback, and a read with
    /// another authority than its caller's.
    fn guard_refusal(&self, request: &TxRequest) -> Option<TxReply> {
        let user = self.guard.as_ref()?;
        let as_caller = |authority: &Authority| authority.user() == Some(user);
        match request {
            TxRequest::Write { .. } | TxRequest::JobWrite { .. } | TxRequest::Commit { .. } | TxRequest::Rollback => {
                Some(unavailable("a guard cannot write: its database handle is the caller's view"))
            }
            TxRequest::Enqueue(_) => Some(unavailable("jobs.enqueue does not work in a guard: a guard reads only")),
            TxRequest::Kv(_) => Some(unavailable("a guard reads the request; it cannot read or change KV")),
            TxRequest::YjsAppend(_) | TxRequest::YjsVersion(_) => {
                Some(unavailable("a guard cannot write a Yjs document: a guard reads only"))
            }
            TxRequest::YjsLoad { .. } | TxRequest::YjsVersionState { .. } => Some(unavailable("a guard cannot load a Yjs document")),
            TxRequest::AuditEvent(_) => Some(unavailable("a guard cannot write an event of the audit log")),
            TxRequest::SeedOwned { .. } | TxRequest::SeedMark { .. } => {
                Some(unavailable("a guard cannot read or change the record of seeding"))
            }
            TxRequest::BuildDone { .. } => Some(unavailable("a guard cannot write the mark of a build hook")),
            // Raw SQL needs full authority (spec section 6.5); a guard's handle is the caller's view.
            TxRequest::Sql { .. } => Some(unavailable("a guard cannot run raw SQL: its database handle is the caller's view")),
            TxRequest::Get { authority, .. } | TxRequest::Find { authority, .. } | TxRequest::Aggregate { authority, .. }
                if !as_caller(authority) =>
            {
                Some(unavailable("a guard reads only as its caller: use the caller's view"))
            }
            TxRequest::JobBegin { .. } | TxRequest::JobCheck { .. } => Some(unavailable("a guard has no key of a job transaction")),
            TxRequest::Get { .. } | TxRequest::Find { .. } | TxRequest::Aggregate { .. } | TxRequest::Check { .. } => None,
        }
    }

    /// The answer to a failed request whose error is `error`: a storage error is fatal (SQLite can have ended the
    /// transaction, and a statement after that would commit at once); any other error goes to the caller.
    fn failure(&mut self, error: WriteError) -> TxReply {
        if matches!(error, WriteError::Storage(_)) { self.fail(error) } else { TxReply::Failed(DbError::from(&error)) }
    }

    /// The answer to a failed read: a storage error or an internal error is fatal, as in `failure`.
    fn read_failure(&mut self, error: QueryError) -> TxReply {
        match error {
            QueryError::Storage(text) | QueryError::Internal(text) => self.fail(WriteError::Storage(text)),
            other => TxReply::Failed(DbError::from(&other)),
        }
    }

    /// The request without the guards of `serve`.
    fn dispatch(&mut self, request: TxRequest, session: &mut dyn HookSession) -> TxReply {
        let (conn, schema) = (self.w.conn, self.w.schema);
        match request {
            TxRequest::Get { authority, collection, id, fields, memory_bytes } => {
                match get_on(conn, schema, &authority, &collection, &id, (fields.as_deref(), memory_bytes)) {
                    Ok(record) => TxReply::Record(record),
                    Err(error) => self.read_failure(error),
                }
            }
            TxRequest::Find { authority, collection, filter, order, limit, expand, shape } => {
                let query = FindQuery { filter: filter.as_ref(), order: &order, limit, expand: expand.as_ref(), shape: &shape };
                match find_shaped_on(conn, schema, &authority, &collection, &query) {
                    Ok(records) => TxReply::Records(records),
                    Err(error) => self.read_failure(error),
                }
            }
            TxRequest::Aggregate { authority, collection, filter, query } => {
                match aggregate_on(conn, schema, &authority, &collection, filter.as_ref(), &query) {
                    Ok(groups) => TxReply::Groups(groups),
                    Err(error) => self.read_failure(error),
                }
            }
            TxRequest::Check { user, operation, collection, record, set } => {
                match check_on(conn, schema, &user, operation, &collection, &record, set.as_ref()) {
                    Ok(allowed) => TxReply::Allowed(allowed),
                    Err(error) => self.failure(error),
                }
            }
            TxRequest::Write { authority, ops, records } => self.write(&authority, ops, records, session),
            TxRequest::Sql { text, params, scope } => self.raw(&text, &params, scope.as_ref()),
            TxRequest::Enqueue(job) => self.enqueue(&job),
            TxRequest::Kv(op) => self.kv(&op),
            TxRequest::YjsAppend(batch) => self.yjs_append(batch),
            TxRequest::YjsLoad { target, user } => self.yjs_load_for_write(&target, user.as_ref()),
            TxRequest::YjsVersion(version) => self.yjs_version(&version),
            TxRequest::YjsVersionState { document, id } => self.yjs_version_state_in_tx(&document, &id),
            TxRequest::SeedOwned { package, env, collection, id } => self.seed_owned(&package, &env, &collection, &id),
            TxRequest::SeedMark { package, env, collection, id, run } => self.seed_mark(&package, &env, &collection, &id, run),
            TxRequest::BuildDone { package, build_id } => self.build_done(&package, &build_id),
            TxRequest::AuditEvent(event) => self.event(event),
            // The explicit transaction handles its own end before it calls `serve`: only a hook comes here.
            TxRequest::Commit { .. } | TxRequest::Rollback => unavailable("a hook cannot commit or roll back the transaction of its write"),
            TxRequest::JobBegin { .. } | TxRequest::JobCheck { .. } if self.outer.is_some() => {
                unavailable("a hook has no key of a job transaction")
            }
            TxRequest::JobBegin { key } => self.job_begin(&key),
            TxRequest::JobCheck { key } => self.job_check(&key),
            // `dispatch_of_job` takes the write out of it: only a hook comes here.
            TxRequest::JobWrite { .. } => unavailable("a hook has no write of a job transaction"),
        }
    }

    /// Starts the writes of a job transaction. A key that the commit replaces (a divergence at the begin) is not read:
    /// what it holds is not of this transaction, and the run is a run again.
    fn job_begin(&mut self, key: &JobWriteKey) -> TxReply {
        let replaces = matches!(key, JobWriteKey::Replace { .. });
        let stored = if replaces { Ok(None) } else { stored_transaction_on(self.w.conn, key) };
        match stored {
            Ok(stored) => {
                let first = stored.filter(|stored| !stored.fresh).map(|stored| stored.touched);
                let again = replaces || first.is_some();
                self.w.batch.job = Some(JobTx::new(first));
                TxReply::Allowed(again)
            }
            Err(error) => self.failure(error),
        }
    }

    /// Compares the writes of the transaction with what `key` stores (G130).
    fn job_check(&mut self, key: &JobWriteKey) -> TxReply {
        let hash = self.w.batch.job.as_ref().map_or_else(|| JobTx::default().hash(), JobTx::hash);
        let checked = match stored_transaction_on(self.w.conn, key) {
            Ok(None) => Ok(JobChecked::New),
            Ok(Some(stored)) if stored.fresh => Ok(JobChecked::Fresh),
            Ok(Some(stored)) => stored_key(self.w.conn, &Keyed::job_transaction(key, hash)).map(|answer| match answer {
                None => JobChecked::New,
                Some(Ok(_)) => JobChecked::Same(stored.result),
                Some(Err(WriteError::KeyReused)) => JobChecked::Differs,
                Some(Err(refusal)) => JobChecked::Refused(DbError::from(&refusal)),
            }),
            Err(error) => Err(error),
        };
        match checked {
            Ok(checked) => TxReply::JobChecked(checked),
            Err(error) => self.failure(error),
        }
    }

    /// `dispatch_in_time` of a request of an explicit transaction of a job run: its writes and the authority of its
    /// reads go into the hash of its key. The requests of a hook (`outer` is set) are not the job's.
    fn dispatch_of_job(&mut self, request: TxRequest, session: &mut dyn HookSession) -> TxReply {
        if self.outer.is_some() {
            return self.dispatch_in_time(request, session);
        }
        let (mut request, as_updates) = match request {
            TxRequest::JobWrite { write, as_updates } => (*write, as_updates),
            request => (request, Vec::new()),
        };
        // The hash is of the request as the code sent it.
        let part = self.w.batch.job.is_some().then(|| job_tx::part(&request)).flatten();
        if let TxRequest::Write { ops, .. } = &mut request {
            for place in as_updates {
                if let Some(op) = ops.get_mut(place) {
                    op.create_as_update();
                }
            }
        }
        if let Some(job) = &self.w.batch.job {
            job.adjust(self.w, &mut request);
        }
        let raw = matches!(request, TxRequest::Sql { .. }).then_some(self.w.batch.raw_writes);
        let reply = self.dispatch_in_time(request, session);
        let read_only = raw.is_some_and(|before| before == self.w.batch.raw_writes);
        if let (Some(job), Some(part)) = (self.w.batch.job.as_mut(), part) {
            let part = if read_only { job_tx::raw_read() } else { part };
            job.add(part, matches!(reply, TxReply::Failed(_)));
        }
        reply
    }

    /// A record write: its ops in order, in a savepoint, so that a write that fails leaves nothing of any of its
    /// ops and the caller can go on. A failure that is not a decision about the ops is also put in
    /// `Batch::fatal`, so the transaction rolls back. With `wanted` false the answer has no record.
    fn write(&mut self, authority: &Authority, ops: Vec<Op>, wanted: bool, session: &mut dyn HookSession) -> TxReply {
        let depth = self.origin.depth;
        if depth > self.w.limits.depth {
            let chain: Vec<String> = self.chain.iter().map(ToString::to_string).collect();
            tracing::error!(request_id = %self.origin.request_id, depth, limit = self.w.limits.depth, chain = %chain.join(" > "), "a hook chain is too deep; its transaction fails");
            let error = WriteError::ServerError(format!(
                "a write at depth {depth} is above the hook depth limit of {}; the chain of hooks: {}",
                self.w.limits.depth,
                chain.join(" > ")
            ));
            return self.fail(error);
        }
        let start = self.w.feed.capture.recorded();
        // The jobs that the hooks of this write enqueue are undone with the savepoint, so their count is too.
        let jobs_before = self.w.batch.jobs_added;
        let kv_before = self.w.batch.kv_written;
        let yjs_before = self.w.batch.yjs_appended.len();
        let versions_before = self.w.batch.yjs_versions;
        if let Err(error) = self.w.conn.execute_batch(&format!("SAVEPOINT {NESTED}")) {
            return self.fail(write_storage(error));
        }
        let place = Place { origin: &self.origin, outer: self.outer, chain: &self.chain, guards_in_tx: true, records: wanted };
        let mut records = Vec::new();
        // All the ops are checked before the first guard or hook; a refused write applies none and the caller can go on.
        let mut failure = check_batch_max_bytes(self.w.schema, &ops).err();
        let ops = if failure.is_none() { ops } else { Vec::new() };
        for op in ops {
            // One request cannot hold the writer past its end: the end is checked before each op, also for an op
            // with no hook.
            if let Some(late) = self.past_end(OpKind::Write) {
                failure = Some(late);
                break;
            }
            match apply(self.w, Some(&mut *session), authority, &place, op, None) {
                Ok(Some(record)) => records.push(record),
                Ok(None) => {}
                Err(error) => {
                    failure = Some(error);
                    break;
                }
            }
        }
        // A fatal error of an op, or a transaction that SQLite ended: no savepoint statement runs after it.
        if let Some(fatal) = self.w.batch.fatal.clone().or_else(|| transaction_gone(self.w.conn)) {
            return self.fail(fatal);
        }
        let Some(error) = failure else {
            return match self.w.conn.execute_batch(&format!("RELEASE {NESTED}")) {
                Ok(()) => TxReply::Written(records),
                Err(error) => self.fail(write_storage(error)),
            };
        };
        if let Err(undo) = self.w.conn.execute_batch(&format!("ROLLBACK TO {NESTED}; RELEASE {NESTED}")) {
            return self.fail(write_storage(undo));
        }
        // The capture forgets the changes that the savepoint undid, so that the commit does not send them.
        self.w.feed.capture.truncate(start);
        self.w.batch.jobs_added = jobs_before;
        self.w.batch.kv_written = kv_before;
        self.w.batch.yjs_appended.truncate(yjs_before);
        self.w.batch.yjs_versions = versions_before;
        self.w.batch.deleted.read = self.w.batch.deleted.read.min(start);
        if error.is_decided() { TxReply::Failed(DbError::from(&error)) } else { self.fail(error) }
    }

    /// A raw statement on the transaction (`raw_on_writer`): no hook and no record validation run. The progress
    /// handler stops it at the end of this scope's time (`end`). A refusal leaves the transaction usable; the limit
    /// and a failure of SQLite are fatal.
    fn raw(&mut self, text: &str, params: &[SqlValue], scope: Option<&SqlScope>) -> TxReply {
        let end = self.end().unwrap_or_else(|| Deadline::after(self.w.timer.as_ref(), self.w.limits.db_transaction, Limit::DbTransaction));
        let start = self.w.feed.capture.recorded();
        match raw_on_writer(self.w.conn, self.w.schema, self.w.feed, (text, params, scope), end, self.w.timer, &self.w.ends) {
            Ok((rows, writes)) => {
                self.w.batch.raw_writes += usize::from(writes);
                TxReply::SqlRows(rows)
            }
            Err(RawFailure::Refused(error)) => {
                // The savepoint undid the statement's changes, and the capture forgot them.
                self.w.batch.deleted.read = self.w.batch.deleted.read.min(start);
                TxReply::Failed(error)
            }
            Err(RawFailure::Fatal(error)) => self.fail(error),
        }
    }

    /// `tx.audit.event` on an explicit transaction: the event joins its commit (`Batch::add_event`). A hook has none: an
    /// event joins no savepoint, so a hook's event would stay after the rollback of the write that ran the hook. A refusal
    /// leaves the transaction usable.
    fn event(&mut self, event: crate::audit::AuditEvent) -> TxReply {
        if self.outer.is_some() {
            return unavailable("a hook cannot write an event of the audit log: use db.audit.event or the handle of a transaction");
        }
        match self.w.batch.add_event(self.w.schema, event) {
            Ok(()) => TxReply::Done,
            Err(error) => TxReply::Failed(DbError::from(&error)),
        }
    }

    /// `jobs.enqueue` on the transaction (spec 11.2): the row is part of it. A row that it added counts in
    /// `Batch::jobs_added`, so the transaction commits for it, and the commit wakes the runner. A refusal (the size of the
    /// payload) leaves the transaction usable; a failure of SQLite is fatal.
    fn enqueue(&mut self, job: &crate::jobs::NewJob) -> TxReply {
        let now = self.w.clock.now_ms();
        let id = crate::jobs::new_job_id(now, self.w.seed, self.w.next_job);
        match crate::jobs::enqueue_on(self.w.conn, job, &self.origin, now, &id) {
            Ok(enqueued) => {
                if enqueued.added {
                    self.w.batch.jobs_added += 1;
                }
                TxReply::Enqueued(enqueued.id)
            }
            Err(error) if error.code == "storage" => self.fail(WriteError::Storage(error.message)),
            Err(error) => TxReply::Failed(error),
        }
    }

    /// A KV operation on the transaction (ruling 20): a set or a delete is part of it and counts in `Batch::kv_written`, so
    /// the transaction commits for it. A refusal (a limit) leaves the transaction usable; a failure of SQLite is fatal.
    fn kv(&mut self, op: &crate::kv::KvOp) -> TxReply {
        let now = self.w.clock.now_ms();
        match crate::kv::apply_on(self.w.conn, op, now) {
            Ok(answer) => {
                // A set that did not set, a delete that found no live row and a limit hit that was refused changed nothing:
                // they are no change of the transaction. A limit hit that counted is a change, so the transaction commits it.
                if matches!(
                    answer,
                    crate::kv::KvAnswer::Set(true) | crate::kv::KvAnswer::Deleted(true) | crate::kv::KvAnswer::Limit { allowed: true, .. }
                ) {
                    self.w.batch.kv_written += 1;
                }
                TxReply::Kv(answer)
            }
            Err(error) if error.code == "storage" => self.fail(WriteError::Storage(error.message)),
            Err(error) => TxReply::Failed(error),
        }
    }

    /// `TxRequest::YjsLoad`: the document rows of the rows of this transaction are made first (they are else made at its
    /// commit), so that the document of a new row is there.
    fn yjs_load_for_write(&mut self, target: &crate::yjs::DocTarget, user: Option<&User>) -> TxReply {
        if self.w.cap.is_none() {
            return unavailable("a Yjs load works only in an explicit transaction (db.transaction)");
        }
        if let Err(error) = crate::yjs::settle(self.w.conn, self.w.feed, self.w.clock.now_ms()) {
            return self.failure(error);
        }
        match crate::yjs::load_for_write_on(self.w.conn, self.w.schema, target, user) {
            Ok(Ok(loaded)) => TxReply::YjsLoaded(Box::new(loaded)),
            Ok(Err(refusal)) => TxReply::Failed(DbError {
                code: if refusal == crate::yjs::AppendRefusal::NotAllowed { "not_allowed" } else { "unknown_document" },
                message: "the document cannot be written by this caller, or it is not there".into(),
                field: None,
                reason: None,
            }),
            Err(error) => self.fail(WriteError::Storage(error.to_string())),
        }
    }

    /// `TxRequest::YjsVersionState`: the state of a version, read in the transaction.
    fn yjs_version_state_in_tx(&mut self, document: &crate::yjs::DocumentId, id: &str) -> TxReply {
        if self.w.cap.is_none() {
            return unavailable("a Yjs version works only in an explicit transaction (db.transaction)");
        }
        match crate::yjs::version_state_on(self.w.conn, document, id) {
            Ok((_, state)) => TxReply::YjsVersionState(state),
            Err(error @ (crate::yjs::StoreError::UnknownVersion(_) | crate::yjs::StoreError::UnknownDocument(_))) => {
                TxReply::Failed(DbError { code: error.code(), message: error.to_string(), field: None, reason: None })
            }
            Err(error) => self.fail(WriteError::Storage(error.to_string())),
        }
    }

    /// `TxRequest::YjsVersion`: a version row in the transaction.
    fn yjs_version(&mut self, version: &crate::session::NewVersion) -> TxReply {
        if self.w.cap.is_none() {
            return unavailable("a Yjs version works only in an explicit transaction (db.transaction)");
        }
        match crate::yjs::version_on(self.w.conn, &version.document, &version.row, &version.state) {
            Ok(()) => {
                self.w.batch.yjs_versions += 1;
                TxReply::Done
            }
            Err(crate::yjs::StoreError::VersionTaken(_)) => {
                TxReply::Failed(DbError { code: "conflict", message: "a version has this id already".into(), field: None, reason: None })
            }
            Err(error) => self.fail(WriteError::Storage(error.to_string())),
        }
    }

    /// One Yjs batch on the transaction (ruling 14): its outcome counts in `Batch::yjs_appended`, so the transaction
    /// commits for an appended batch, and the writer gives the outcomes to `Options::on_yjs_append` after the commit. A
    /// refused batch writes nothing and leaves the transaction usable; a failure of SQLite is fatal.
    fn yjs_append(&mut self, batch: crate::yjs::AppendBatch) -> TxReply {
        // Only the commit of an explicit transaction gives the outcomes to `on_yjs_append`: an append of a hook of a
        // plain write would reach no room (review I5).
        if self.w.cap.is_none() {
            return unavailable("a Yjs append works only in an explicit transaction (db.transaction)");
        }
        let now = self.w.clock.now_ms();
        match crate::yjs::append_on(self.w.conn, self.w.schema, &batch, now) {
            // A used version id leaves this batch out, and the transaction goes on (ruling 13).
            Ok(Err(crate::yjs::AppendRefusal::VersionTaken)) => TxReply::Failed(DbError {
                code: "conflict",
                message: "the before_apply version of the batch has the id of a version that exists".into(),
                field: None,
                reason: None,
            }),
            Ok(outcome) => {
                let appended = crate::yjs::Appended { document: batch.document, outcome };
                self.w.batch.yjs_appended.push(appended.clone());
                TxReply::YjsAppended(appended)
            }
            Err(error) => self.fail(WriteError::Storage(error.to_string())),
        }
    }

    /// `seed.owned` (plan 4d, ruling 26): whether (`package`, `env`) has the row in `_seeded`, as the transaction sees it.
    fn seed_owned(&mut self, package: &PackageName, env: &str, collection: &CollectionName, id: &RowId) -> TxReply {
        if let Some(refused) = self.seed_refusal(collection) {
            return refused;
        }
        match crate::seeded::owned_on(self.w.conn, package.as_str(), env, &collection.to_string(), id.as_str()) {
            Ok(owned) => TxReply::Allowed(owned),
            Err(error) => self.fail(write_storage(error)),
        }
    }

    /// `seed.mark`: puts the row in `_seeded` with the run, in the transaction. It counts in `Batch::seeded_written`, so
    /// the transaction commits for it also when the put changed no field.
    fn seed_mark(&mut self, package: &PackageName, env: &str, collection: &CollectionName, id: &RowId, run: i64) -> TxReply {
        if let Some(refused) = self.seed_refusal(collection) {
            return refused;
        }
        match crate::seeded::mark_on(self.w.conn, package.as_str(), env, &collection.to_string(), id.as_str(), run) {
            Ok(()) => {
                self.w.batch.seeded_written += 1;
                TxReply::Done
            }
            Err(error) => self.fail(write_storage(error)),
        }
    }

    /// `BuildDone`: sets the done-mark of the build hook of `package` in the transaction. It counts in `Batch::build_marks`,
    /// so the transaction commits for it also when the hook changed no row.
    fn build_done(&mut self, package: &PackageName, build_id: &str) -> TxReply {
        match crate::build_runs::mark_on(self.w.conn, package.as_str(), build_id, self.w.clock.now_ms()) {
            Ok(()) => {
                self.w.batch.build_marks += 1;
                TxReply::Done
            }
            Err(error) => self.fail(write_storage(error)),
        }
    }

    /// The refusal of a seed request about a collection that the schema does not have.
    fn seed_refusal(&self, collection: &CollectionName) -> Option<TxReply> {
        if self.w.schema.collections.contains_key(collection) {
            return None;
        }
        Some(TxReply::Failed(DbError::from(&WriteError::UnknownCollection(collection.clone()))))
    }

    /// The end of this scope's time: for a hook, its deadline; for an explicit transaction, the end of `db.transaction`.
    fn end(&self) -> Option<Deadline> {
        self.outer.or(self.w.cap)
    }

    /// The kind that the `hook_timeout` of a request of this scope names. A request of a hook is part of the write of
    /// that hook; only a request of an explicit transaction has a kind of its own.
    fn timeout_op(&self, request: &TxRequest) -> OpKind {
        if self.outer.is_some() { OpKind::Write } else { request.op_kind() }
    }

    /// `hook_timeout` when the time of this scope is over, as the hook timer says: the CPU limit of an explicit
    /// transaction; else for a hook its deadline, and for an explicit transaction its wall backstop. The error is not
    /// a decision, so it is fatal.
    fn past_end(&self, op: OpKind) -> Option<WriteError> {
        let limit = if self.w.ends.cpu_over(self.w.timer.as_ref()) {
            Limit::DbTransaction
        } else {
            let end = self.end()?;
            if self.w.timer.now() < end.at {
                return None;
            }
            end.limit
        };
        tracing::error!(event = "hook_timeout", request_id = %self.origin.request_id, limit = limit.as_str(), "a request of server code came after the end of its time; its transaction fails");
        Some(WriteError::HookTimeout { limit, op })
    }

    /// `dispatch` under the progress handler of the end of this scope (G93): the end stops a statement that runs (a find,
    /// an aggregate, the SQL of a record write), not only the next request. The handler of an end of a nested request or
    /// of a raw statement goes on top while it runs, and this handler is back after it (`crate::progress`). A request
    /// whose handler stopped a statement is the fatal `hook_timeout` of the end, whatever error the statement gave: the
    /// stop is its cause.
    fn dispatch_in_time(&mut self, request: TxRequest, session: &mut dyn HookSession) -> TxReply {
        let Some(end) = self.end() else { return self.dispatch(request, session) };
        let ends = Rc::clone(&self.w.ends);
        let stop = ends.push(self.w.conn, (end.at, end.limit), self.w.timer);
        let op = self.timeout_op(&request);
        let reply = self.dispatch(request, session);
        if !stop.fired() {
            return reply;
        }
        // An earlier stop of a nested end keeps its limit, and its event is logged already; any other error is the
        // effect of this stop.
        let timeout = match self.w.batch.fatal.take() {
            Some(WriteError::HookTimeout { limit, .. }) => WriteError::HookTimeout { limit, op },
            _ => {
                let limit = stop.limit().unwrap_or(end.limit);
                tracing::error!(event = "hook_timeout", request_id = %self.origin.request_id, limit = limit.as_str(), "a statement of server code ran past the end of its time; it is stopped and its transaction fails");
                WriteError::HookTimeout { limit, op }
            }
        };
        self.fail(timeout)
    }

    /// A failure that the transaction cannot survive: it is kept in `Batch::fatal` and goes to the caller. The first
    /// one wins, also in the reply: a transaction that SQLite ended because a raw statement was stopped answers with
    /// the limit, not with the end of the transaction.
    fn fail(&mut self, error: WriteError) -> TxReply {
        TxReply::Failed(DbError::from(&*self.w.batch.fatal.get_or_insert(error)))
    }
}

impl TxServer for TxScope<'_, '_, '_> {
    /// Serves one request, with three guards of atomicity: a request after a fatal error runs no SQL and gets
    /// that error; a storage error of any request is fatal; and when the transaction is gone after the request
    /// (SQLite rolled it back by itself), that is fatal too, whatever the request answered. A request that comes
    /// after the end of the scope's time (`past_end`) runs nothing and is fatal, and a statement that runs at the end
    /// is stopped (`dispatch_in_time`).
    fn serve(&mut self, request: TxRequest, session: &mut dyn HookSession) -> TxReply {
        if let Some(fatal) = &self.w.batch.fatal {
            return TxReply::Failed(DbError::from(fatal));
        }
        if let Some(refusal) = self.guard_refusal(&request) {
            return refusal;
        }
        if let Some(late) = self.past_end(self.timeout_op(&request)) {
            return self.fail(late);
        }
        let injected = self.w.fault.and_then(|fault| fault(self.w.conn, &request));
        let reply = match injected {
            Some(error) => self.failure(error),
            None => self.dispatch_of_job(request, session),
        };
        match transaction_gone(self.w.conn) {
            Some(gone) => self.fail(gone),
            None => reply,
        }
    }
}

/// An explicit transaction for the writer thread.
pub(crate) struct TransactionCommand {
    pub(crate) origin: Origin,
    /// How the transaction runs: the `authority` of its `beforeCommit` and `after` hooks.
    pub(crate) authority: HookAuthority,
    /// Runs the hooks of the record writes of the transaction. It ends with the transaction.
    pub(crate) session: Box<dyn HookSession>,
    pub(crate) requests: Receiver<Envelope>,
    /// "Begun", or the error that stopped the start.
    pub(crate) begun: Sender<Result<(), WriteError>>,
    /// Why the transaction ended when it ended by itself (the limit, a fatal error, a failed commit): the
    /// handle puts it in the `reason` of `transaction_closed`.
    pub(crate) ended: Arc<OnceLock<&'static str>>,
    pub(crate) span: crate::TraceContext,
    /// The CPU time of the JS turns of the call that holds the transaction ([`TxHandle::cpu_meter`]).
    pub(crate) js_cpu: Arc<AtomicU64>,
}

/// The parts of a [`TransactionCommand`] that `serve_transaction` uses, and the time of its tombstones.
pub(crate) struct Open<'o> {
    pub(crate) origin: &'o Origin,
    pub(crate) authority: HookAuthority,
    pub(crate) session: &'o mut dyn HookSession,
    pub(crate) requests: Receiver<Envelope>,
    pub(crate) begun: Sender<Result<(), WriteError>>,
    pub(crate) ended: Arc<OnceLock<&'static str>>,
    pub(crate) js_cpu: Arc<AtomicU64>,
    /// The time in milliseconds, for tombstones.
    pub(crate) at: i64,
}

/// How an explicit transaction ended.
pub(crate) enum Ended {
    /// The transaction committed as `seq`. The writer publishes it, gives `appended` (its Yjs batches) to
    /// `Options::on_yjs_append`, and then answers `reply`.
    Committed { seq: u64, reply: Sender<TxReply>, appended: Vec<crate::yjs::Appended> },
    /// A commit with no net change (none, or changes that cancel out): the transaction rolled back, with no number, no
    /// stamp and no publish. The writer
    /// answers `reply` with `Committed(seq)`, the current number.
    Unchanged { seq: u64, reply: Sender<TxReply> },
    /// Rolled back: nothing to publish. Each answer is sent.
    RolledBack,
}

/// Why the loop of an explicit transaction stopped.
enum Stop {
    /// The commit, with the claim of its request, and for the transaction of a job run what its key stores.
    Commit(Sender<TxReply>, Option<Arc<WriteClaim>>, Option<Box<JobStore>>),
    Rollback(Option<Sender<TxReply>>),
}

/// What the key of the transaction of a job run stores at its commit.
struct JobStore {
    keyed: Keyed,
    /// The JSON text of the result of the callback: the answer of the key. `None` for a transaction at an order number
    /// with no write, whose run again is as the first one.
    result: Option<String>,
    /// The creates and the deletes, for a key at an order number (`job_answers_hold`, `JobTx::adjust`).
    created: Option<String>,
}

/// The [`JobStore`] of `commit` with the writes `job`: `None` for a transaction with no `JobBegin`, whose writes the
/// writer did not follow, so it stores the result (bounded, as each stored answer) and no creates.
fn job_store(commit: JobCommit, job: Option<JobTx>) -> Result<Box<JobStore>, WriteError> {
    let ordered = commit.key.number().is_some();
    let wrote = job.as_ref().is_none_or(JobTx::wrote);
    let job = job.unwrap_or_default();
    let created = ordered
        .then(|| serde_json::to_string(&job.touched.stored()))
        .transpose()
        .map_err(|error| write_storage(format!("the creates of a job write key: {error}")))?;
    let result = (!ordered || wrote).then_some(commit.result);
    Ok(Box::new(JobStore { keyed: Keyed::job_transaction(&commit.key, job.hash()), result, created }))
}

/// Rolls `tx` back and logs a failure. The writer loop then checks that the connection has no open transaction.
fn roll_back(tx: rusqlite::Transaction<'_>, origin: &Origin) {
    // SQLite ended the transaction by itself: there is nothing to roll back.
    if tx.is_autocommit() {
        return;
    }
    if let Err(error) = tx.rollback() {
        tracing::error!(request_id = %origin.request_id, error = %error, "the rollback of a transaction failed");
    }
}

/// Runs an explicit transaction on the writer thread: `begin_batch`, "begun", then each request until the end. The
/// requests come with `recv_timeout` until the wall backstop (`limits.transaction_wall()` from "begun"), and the CPU
/// limit (`limits.db_transaction`, `TxCpu`) is checked at each request, at the commit and inside a statement. The
/// transaction ends at `Commit` (`run_before_commit` when there is a change, then `finish_batch`), `Rollback`, a
/// closed channel (the handle was dropped), a limit, or the first fatal error of a request; each end but a commit
/// rolls back here. The receiver of the
/// requests is dropped at the end, so a later request gets `transaction_closed`.
pub(crate) fn serve_transaction(
    conn: &mut Connection,
    schema: &crate::schema::Schema,
    feed: &Feed<'_>,
    tools: Tools<'_>,
    open: Open<'_>,
) -> Ended {
    let Open { origin, authority, session, requests, begun, ended, js_cpu, at } = open;
    let limits = tools.limits;
    let (tx, seq) = match begin_batch(conn, None) {
        Ok(Begun::Open(tx, seq)) => (tx, seq),
        Ok(Begun::Replayed(_)) => {
            let _ = begun.send(Err(WriteError::Storage("a transaction with no write key was replayed".into())));
            return Ended::RolledBack;
        }
        Err(error) => {
            let _ = begun.send(Err(error));
            return Ended::RolledBack;
        }
    };
    // Each check of the writer reads the end on the clock of the hook timer; the wait for a request ends at the end on
    // the real clock.
    let end = Deadline::after(tools.timer.as_ref(), limits.transaction_wall(), Limit::DbTransactionWall);
    let cpu = TxCpu::start(tools.timer.as_ref(), limits.db_transaction, js_cpu);
    if begun.send(Ok(())).is_err() {
        // The caller went away before "begun": nobody can end the transaction.
        roll_back(tx, origin);
        return Ended::RolledBack;
    }
    let mut w: Writing<'_, '_> = tools.writing(&tx, schema, feed, Batch::new(seq), Some(end));
    w.ends.count_cpu(cpu.clone());
    let stop = loop {
        if let Some(fatal) = &w.batch.fatal {
            let _ = ended.set(fatal.code());
            tracing::warn!(request_id = %origin.request_id, code = fatal.code(), "a transaction had a fatal error; it is rolled back");
            break Stop::Rollback(None);
        }
        // The wait for the next request is on the real clock (`end.real`). With the system timer the two clocks agree.
        // With an injected timer the end on the timer's clock is checked when a request comes (`past_end`), so a
        // request after the end gets `hook_timeout` whether the writer began this wait before or after the timer moved.
        // With a held timer (`HookTimer::held`) no wait ends by real time: the end is checked at each request.
        let message = if crate::database::timer_is_held(tools.timer.as_ref()) {
            requests.recv().map_err(|_| RecvTimeoutError::Disconnected)
        } else {
            match end.real.checked_duration_since(Instant::now()) {
                Some(rest) if !rest.is_zero() => requests.recv_timeout(rest),
                _ => Err(RecvTimeoutError::Timeout),
            }
        };
        let (request, reply, claim) = match message {
            Ok(envelope) => envelope,
            Err(RecvTimeoutError::Timeout) => {
                let _ = ended.set(Limit::DbTransactionWall.as_str());
                tracing::error!(event = "hook_timeout", request_id = %origin.request_id, limit = Limit::DbTransactionWall.as_str(), "a transaction did not end in time; it is rolled back");
                break Stop::Rollback(None);
            }
            Err(RecvTimeoutError::Disconnected) => {
                tracing::warn!(request_id = %origin.request_id, "the handle of a transaction was dropped with no commit; it is rolled back");
                break Stop::Rollback(None);
            }
        };
        // A request whose call ended before the writer reached it does not run, and the call's transaction ends with
        // it: the call can make no later request.
        if claim.as_ref().is_some_and(|claim| !claim.begin()) {
            tracing::debug!(request_id = %origin.request_id, "the call of a transaction ended before the writer reached its request; it is rolled back");
            break Stop::Rollback(None);
        }
        match request {
            // The limits of `db.transaction` count to the commit (spec section 8.7): a commit that comes after one is
            // refused as any request after it is (fatal `hook_timeout`, reason `db_transaction` or
            // `db_transaction_wall`), and the next turn of the loop rolls the transaction back.
            TxRequest::Commit { key } => match TxScope::for_transaction(&mut w, origin).past_end(OpKind::Write) {
                Some(late) => {
                    let answer = TxReply::Failed(DbError::from(&*w.batch.fatal.get_or_insert(late)));
                    let _ = reply.send(answer);
                }
                None => {
                    let job = w.batch.job.take();
                    match key.map(|commit| job_store(commit, job)).transpose() {
                        Ok(store) => break Stop::Commit(reply, claim, store),
                        Err(error) => {
                            let _ = reply.send(TxReply::Failed(DbError::from(&*w.batch.fatal.get_or_insert(error))));
                        }
                    }
                }
            },
            // A rollback after the end gets what it asks for: the transaction rolls back, and the answer is `Done`.
            TxRequest::Rollback => break Stop::Rollback(Some(reply)),
            request => {
                let answer = TxScope::for_transaction(&mut w, origin).serve(request, &mut *session);
                let _ = reply.send(answer);
            }
        }
    };
    // The key of the transaction of a job run is looked up at its commit too, before the `beforeCommit` hooks (plan 2,
    // Task 2B; the primitive looks it up at the begin first): a stored key rolls the transaction back and answers its
    // stored number, or its stored refusal.
    let stop = match stop {
        Stop::Commit(reply, claim, Some(store)) if store.keyed.replace.is_none() => {
            let stored = match stored_key(&tx, &store.keyed) {
                Ok(None) => None,
                Ok(Some(Ok(seq))) => Some(TxReply::Committed(seq)),
                Ok(Some(Err(error))) | Err(error) => Some(TxReply::Failed(DbError::from(&error))),
            };
            if let Some(answer) = stored {
                roll_back(tx, origin);
                let _ = reply.send(answer);
                return Ended::RolledBack;
            }
            Stop::Commit(reply, claim, Some(store))
        }
        stop => stop,
    };
    // The `beforeCommit` hooks run at the commit, when there is a net change (`has_net_change`: changes that cancel
    // out are none); their time counts in `hooks_slow`.
    let refused = match &stop {
        Stop::Commit(..) if has_net_change(feed) => {
            run_before_commit(&mut w, Some(&mut *session), origin, authority).err().or_else(|| w.batch.fatal.clone())
        }
        Stop::Commit(..) | Stop::Rollback(_) => None,
    };
    let Writing { batch, .. } = w;
    // A transaction that commits writes the mark of its origin in its own transaction (ruling 3 of the merge of 3a into
    // 1c): the transaction of an `after` run or of a job run that an impersonation write caused.
    let refused = match (&stop, refused) {
        (Stop::Commit(..), None) if crate::jobs::commits(feed, &batch) => {
            crate::database::origin_mark(origin, tools.marks).and_then(|mark| crate::database::write_mark(&tx, mark, batch.seq, at)).err()
        }
        (_, refused) => refused,
    };
    // A statement of the transaction that tried to write the audit log fails the whole transaction, also when the server
    // code caught its error (design 4.4).
    let refused = match (&stop, refused) {
        (Stop::Commit(..), None) if crate::audit::take_refusal() => Some(WriteError::AuditReadOnly),
        (_, refused) => refused,
    };
    // The key of a job transaction stores the result of its callback: one that does not fit fails the transaction.
    let refused = match (&stop, refused) {
        (Stop::Commit(_, _, Some(store)), None) => check_answer_size(store.result.as_deref(), store.created.as_deref()).err(),
        (_, refused) => refused,
    };
    log_slow(&batch.clock, &limits, origin);
    match (stop, refused) {
        (Stop::Commit(reply, _, keyed), Some(error)) => {
            let _ = ended.set(error.code());
            let cause = match &error {
                WriteError::AuditReadOnly => "a statement of the transaction wrote the audit log",
                _ => "a beforeCommit hook failed the commit of a transaction",
            };
            tracing::warn!(request_id = %origin.request_id, code = error.code(), "{cause}; it is rolled back");
            roll_back(tx, origin);
            // A decided refusal is the answer of the key, as for a record write.
            if let Some(store) = keyed.filter(|_| error.is_decided()) {
                store_keyed_refusal(conn, &store.keyed, at, &error);
            }
            let _ = reply.send(TxReply::Failed(DbError::from(&error)));
            Ended::RolledBack
        }
        // No net change (also after the `beforeCommit` hooks), as an empty batch: no stamp, no new number, no publish. An
        // enqueue is a change (plan 2, E10): a transaction that only enqueued commits.
        (Stop::Commit(reply, _, keyed), None) if !crate::jobs::commits(feed, &batch) => {
            // The mark of a seeded row is no change of a record: it commits with no stamp and no new number, so a put of the
            // values that a row has gives no client a change (plan 4d, review 1 of Task 5). The done-mark of a build hook is
            // the same.
            let marked = if batch.seeded_written > 0 || batch.build_marks > 0 {
                // A commit with no `finish_batch`: the changes of the transaction can cancel out and still be over the cap.
                feed.capture
                    .check()
                    .and_then(|()| tx.commit().map_err(|error| write_storage(format!("the commit of a mark failed: {error}"))))
            } else {
                roll_back(tx, origin);
                Ok(())
            };
            let number = marked.and_then(|()| {
                u64::try_from(batch.seq - 1)
                    .map_err(|error| write_storage(format!("the sequence number {} is out of range: {error}", batch.seq - 1)))
            });
            match number {
                Ok(seq) => {
                    if let Some(store) = keyed {
                        store_unchanged(conn, &store.keyed, seq, store.result.as_deref(), at);
                    }
                    Ended::Unchanged { seq, reply }
                }
                Err(error) => {
                    let _ = reply.send(TxReply::Failed(DbError::from(&error)));
                    Ended::RolledBack
                }
            }
        }
        // The stamp of the commit stops at the limits of `db.transaction`, as each statement of the transaction does.
        (Stop::Commit(reply, claim, keyed), None) => {
            let stamp_end = Some((end, tools.timer.as_ref(), Some(&cpu)));
            // A transaction stores its callback's result, and its creates.
            let stored = crate::database::StoredAnswer {
                answer: keyed.as_ref().and_then(|store| store.result.as_deref()),
                created: keyed.as_ref().and_then(|store| store.created.as_deref()),
            };
            let key = keyed.as_ref().map(|store| &store.keyed);
            let actor = crate::audit::AuditActor::of(origin);
            let audit = tools.audit(schema, &actor).with_jobs(batch.jobs_added).with_events(&batch.events);
            match finish_batch(tx, feed, batch.seq, at, key, stored, stamp_end, claim.as_deref(), audit, origin, authority) {
                Ok(seq) => Ended::Committed { seq, reply, appended: batch.yjs_appended },
                Err(error) => {
                    // `finish_batch` dropped the transaction, which rolled it back.
                    let _ = ended.set(error.code());
                    tracing::error!(request_id = %origin.request_id, error = %error, "the commit of a transaction failed; it is rolled back");
                    let _ = reply.send(TxReply::Failed(DbError::from(&error)));
                    Ended::RolledBack
                }
            }
        }
        (Stop::Rollback(reply), _) => {
            roll_back(tx, origin);
            if let Some(reply) = reply {
                let _ = reply.send(TxReply::Done);
            }
            Ended::RolledBack
        }
    }
}

/// An open explicit transaction (`db.transaction` of server code). Each request goes to the writer thread, which
/// holds the transaction. Dropping the handle without a commit rolls the transaction back; so does the end of the
/// thread that holds it, also by a panic. Server code has no write key (spec section 10.4): a request has none.
pub struct TxHandle {
    requests: Sender<Envelope>,
    ended: Arc<OnceLock<&'static str>>,
    js_cpu: Arc<AtomicU64>,
}

impl TxHandle {
    /// The count of the CPU time, in nanoseconds, that the JS of the holder of the transaction used since "begun". The
    /// runtime adds each turn of the holding call to it; it counts in the limit of `db.transaction`, which the writer
    /// checks at each request and at the commit.
    #[must_use]
    pub fn cpu_meter(&self) -> Arc<AtomicU64> {
        self.js_cpu.clone()
    }

    /// Sends one request and waits for its reply. `Commit` answers `Committed(seq)` after the commit and after
    /// `on_commit` has run; the commit survives a crash of the process, and a power loss can lose it (spec section
    /// 8.10). `Rollback` answers `Done`. After the transaction ended (a commit, a rollback, a
    /// limit of `db.transaction`, a fatal error, a failed commit) each request gets
    /// `DbError { code: "transaction_closed", .. }` and does nothing; when the transaction ended by itself, the
    /// `reason` names why (`db_transaction_wall`, or the code of the error).
    pub fn request(&self, request: TxRequest) -> TxReply {
        self.send(request, None)
    }

    /// [`TxHandle::request`] for a call that can end while its request waits or runs (spec 8.9, `WriteClaim`): a
    /// request that the writer has not begun when the caller gives `claim` up does not run, and the transaction rolls
    /// back; a `Commit` that the caller abandons before its commit step rolls back.
    pub fn request_claimed(&self, request: TxRequest, claim: Arc<WriteClaim>) -> TxReply {
        self.send(request, Some(claim))
    }

    fn send(&self, request: TxRequest, claim: Option<Arc<WriteClaim>>) -> TxReply {
        let (reply, answer) = mpsc::channel();
        if self.requests.send((request, reply, claim)).is_ok()
            && let Ok(answer) = answer.recv()
        {
            return answer;
        }
        TxReply::Failed(DbError {
            code: "transaction_closed",
            message: "the transaction has ended".into(),
            field: None,
            reason: self.ended.get().map(|reason| (*reason).to_string()),
        })
    }
}

impl Database {
    /// Opens a write transaction for server code (spec section 8.5). It returns when the writer has begun it. From
    /// then on the transaction holds the single writer: each other write waits in the writer's queue, in order,
    /// and runs after the transaction ends. Readers are not blocked and see the state before the transaction
    /// until it commits. `session` runs the hooks of its record writes; their hook deadlines end no later than
    /// the wall backstop of `db.transaction` (`HookLimits::transaction_wall`, from "begun"). The CPU limit of
    /// `db.transaction` (`HookLimits::db_transaction`) counts the writer and the JS of the holder
    /// ([`TxHandle::cpu_meter`]).
    ///
    /// `authority` is how the transaction runs: `User` for one that is bound to its caller (`ctx.db.transaction` of a
    /// route), whose every write has the rules of the caller; else `Full`. Its `beforeCommit` and `after` hooks get
    /// `authority`. It changes no rule check: each request carries its own authority. The caller names it each time, so
    /// that no transaction gets `Full` by default.
    ///
    /// # Errors
    ///
    /// `server_busy` when the writer thread has stopped (part 1 fixes, M4); `storage` when the transaction cannot begin.
    pub fn transaction_for(&self, origin: Origin, authority: HookAuthority, session: Box<dyn HookSession>) -> Result<TxHandle, WriteError> {
        let (requests, inbox) = mpsc::channel();
        let (begun, started) = mpsc::channel();
        let ended = Arc::new(OnceLock::new());
        let span = crate::TraceContext::capture();
        let js_cpu = Arc::new(AtomicU64::new(0));
        let command =
            TransactionCommand { origin, authority, session, requests: inbox, begun, ended: ended.clone(), span, js_cpu: js_cpu.clone() };
        self.writer.send(WriterCommand::Transaction(Box::new(command))).map_err(|_| WriteError::Busy)?;
        started.recv().map_err(|_| WriteError::Busy)??;
        Ok(TxHandle { requests, ended, js_cpu })
    }
}

/// The tests that need the writer's queue or the raw channel of a handle. The tests of the public behavior are in
/// `tests/transaction.rs`.
#[cfg(test)]
mod tests {
    use std::{
        sync::{Arc, Mutex},
        time::Duration,
    };

    use super::*;
    use crate::{
        database::{Commit, Options, ReadShape},
        names::PackageName,
        scalar::{Row, Value},
        schema::Schema,
        session::{HookCall, HookDeadline, HookError, HookLimits, HookOutcome, HookTable, Written},
    };

    /// A wait for an event that does not come within this time is a hang: the test fails.
    const HANG_GUARD: Duration = Duration::from_secs(60);

    struct EmptySession(HookTable);

    impl HookSession for EmptySession {
        fn table(&self) -> &HookTable {
            &self.0
        }

        fn call(&mut self, _call: HookCall, _tx: &mut dyn TxServer, _deadline: HookDeadline) -> HookOutcome {
            HookOutcome { reply: Err(HookError::Failed("no hook is registered".into())), cpu: Duration::ZERO }
        }
    }

    fn notes() -> CollectionName {
        CollectionName::parse("demo/notes").unwrap()
    }

    fn open() -> (Database, Arc<Mutex<Vec<Arc<Commit>>>>, tempfile::TempDir) {
        let dir = ferrobase_testlog::private_tempdir();
        let schema = Schema::from_compiled(
            &PackageName::parse("demo").unwrap(),
            r#"{"formatVersion":7,"collections":{"notes":{"fields":{"title":{"type":"text","required":true}},"indexes":[],
                "rules":{"read":{},"create":{},"update":{},"delete":{}}}}}"#,
        )
        .unwrap();
        let commits = Arc::new(Mutex::new(Vec::new()));
        let sink = commits.clone();
        let options = Options {
            on_commit: Box::new(move |commit| sink.lock().unwrap().push(commit)),
            durability: crate::Durability::Off,
            hook_limits: HookLimits { db_transaction: Duration::from_secs(3600), ..HookLimits::default() },
            ..Options::default()
        };
        let db = Database::open(dir.path(), schema, options).unwrap();
        // The table name is a validated collection name.
        let ddl = format!(
            "CREATE TABLE \"{table}\" (\"id\" TEXT PRIMARY KEY, \"title\" TEXT NOT NULL, \"_version\" INTEGER NOT NULL DEFAULT 1,
                \"_seq\" INTEGER NOT NULL DEFAULT 0) STRICT; CREATE INDEX \"ix_{table}:_seq\" ON \"{table}\" (\"_seq\");",
            table = notes().table()
        );
        db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
        (db, commits, dir)
    }

    fn note(id: &str) -> Op {
        let row: Row = [("id".to_string(), Value::Text(crate::test_id(id))), ("title".to_string(), Value::Text(id.into()))].into();
        Op::Insert { collection: notes(), row }
    }

    fn origin() -> Origin {
        Origin::new("unit".into(), None)
    }

    fn begin(db: &Database) -> TxHandle {
        db.transaction_for(origin(), HookAuthority::Full, Box::new(EmptySession(HookTable::default()))).unwrap()
    }

    fn queued(db: &Database, id: &str) -> Receiver<Result<Written, WriteError>> {
        db.enqueue_write(Authority::Full, origin(), vec![note(id)], None, None, (false, None)).unwrap()
    }

    fn titles(reply: TxReply) -> Vec<Value> {
        match reply {
            TxReply::Records(rows) => rows.into_iter().filter_map(|row| row.get("title").cloned()).collect(),
            other => panic!("expected records, got {other:?}"),
        }
    }

    /// The writes of other callers are in the writer's queue (`enqueue_write` returned) while the transaction is
    /// open: none runs inside it, none is lost, and they run after it, in the order of the queue.
    #[test]
    fn writes_that_come_during_a_transaction_wait_and_run_after_it_in_order() {
        let (db, commits, _dir) = open();
        let tx = begin(&db);
        assert!(matches!(
            tx.request(TxRequest::Write { authority: Authority::Full, ops: vec![note("own")], records: true }),
            TxReply::Written(_)
        ));
        let waiting: Vec<_> = ["w1", "w2", "w3"].into_iter().map(|id| queued(&db, id)).collect();
        let find = || TxRequest::Find {
            authority: Authority::Full,
            collection: notes(),
            filter: None,
            order: Vec::new(),
            limit: None,
            expand: None,
            shape: ReadShape::default(),
        };
        assert_eq!(titles(tx.request(find())), vec![Value::Text("own".into())], "no queued write ran inside the transaction");
        let TxReply::Committed(seq) = tx.request(TxRequest::Commit { key: None }) else { panic!("the commit fails") };
        let seqs: Vec<u64> = waiting.into_iter().map(|answer| answer.recv_timeout(HANG_GUARD).unwrap().unwrap().seq).collect();
        assert_eq!(seqs, vec![seq + 1, seq + 2, seq + 3]);
        let commits = commits.lock().unwrap();
        assert_eq!(commits.len(), 4);
        assert!(commits.iter().all(|commit| commit.changes.len() == 1), "each commit has only its own write");
    }

    /// A commit request is the owner's decision: when the owner goes away before the answer comes, the commit
    /// still stands, it is published one time, and the writer serves the next write.
    #[test]
    fn a_commit_whose_answer_nobody_waits_for_stands_and_the_writer_goes_on() {
        let (db, commits, _dir) = open();
        let tx = begin(&db);
        assert!(matches!(
            tx.request(TxRequest::Write { authority: Authority::Full, ops: vec![note("own")], records: true }),
            TxReply::Written(_)
        ));
        let (reply, answer) = mpsc::channel();
        drop(answer);
        tx.requests.send((TxRequest::Commit { key: None }, reply, None)).unwrap();
        let next = queued(&db, "next").recv_timeout(HANG_GUARD).expect("the writer serves the next write").unwrap();
        assert_eq!(next.seq, 2);
        assert_eq!(commits.lock().unwrap().len(), 2);
        assert_eq!(db.seq().unwrap(), 2);
        assert!(matches!(tx.request(TxRequest::Commit { key: None }), TxReply::Failed(DbError { code: "transaction_closed", .. })));
    }
}
