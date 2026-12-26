//! The service behind the `yjs` functions of server code (spec 2d section 15): [`HubYjs`] puts [`AppYjs`] over the rooms
//! of the hub and the database. A write outside a transaction goes through the room of its document, so the clients of
//! the room get it. A call of a user checks the row rules of that user; a batch of a user is checked again in the
//! transaction of its append.

use std::{future::Future, sync::Arc};

use bytes::Bytes;
use ferrobase_data::{
    CheckOperation, CollectionName, Database, Row, RowId, Value,
    yjs::{AppendRefusal, BatchSource, DocTarget, DocumentId, Loaded, StoreError, VersionKind, VersionRow, YjsTrigger},
};
use ferrobase_js::{AppYjs, NativeTrigger, Pool, RestoreCopy, TriggerRun, YjsCallError, YjsCaller, YjsErrorCode, YjsFuture};
use ferrobase_sync::{
    rooms::{AppendOptions, Rooms, ServerAppendError},
    server::Hub,
};
use tokio::{runtime::Handle, task::JoinHandle};

pub use crate::yjs_triggers::RustYjsTriggers;

/// Gives the server code of `pool` the documents of the rooms of `hub`. Call it on the runtime of the server: the calls
/// run there, as the writer of the rooms does.
pub fn attach(pool: &Arc<Pool>, hub: &Arc<Hub>, database: &Arc<Database>) {
    attach_with(pool, hub, database, RustYjsTriggers::default());
}

/// [`attach`] with the triggers of the Rust packages; the answer is the service, for the contexts of those packages.
pub fn attach_with(pool: &Arc<Pool>, hub: &Arc<Hub>, database: &Arc<Database>, triggers: RustYjsTriggers) -> Arc<dyn AppYjs> {
    let service = service_of(hub, database, triggers);
    pool.attach_yjs(service.clone());
    service
}

/// The service over the rooms of `hub`, with no pool.
pub(crate) fn service_of(hub: &Arc<Hub>, database: &Arc<Database>, triggers: RustYjsTriggers) -> Arc<dyn AppYjs> {
    let service = Service { rooms: hub.rooms().clone(), database: database.clone() };
    Arc::new(HubYjs { service: Arc::new(service), runtime: Handle::current(), triggers })
}

/// [`AppYjs`] over the hub.
struct HubYjs {
    service: Arc<Service>,
    runtime: Handle,
    triggers: RustYjsTriggers,
}

/// What a call uses.
struct Service {
    /// The rooms and not the hub: the hub can hold the pool, and the pool holds this service.
    rooms: Arc<Rooms>,
    database: Arc<Database>,
}

/// A task that ends when the call that waits for it is dropped (the end of the call limit). The batches that it gave to
/// a room stay: they commit.
struct Task<T>(JoinHandle<T>);

impl<T> Drop for Task<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}

fn refused(failure: ServerAppendError) -> YjsCallError {
    match failure {
        ServerAppendError::Stale { seq } => YjsCallError::stale(seq),
        ServerAppendError::Gone => YjsCallError::new("unknown_document", "the row or its document is not there"),
        other => YjsCallError::new(other.code(), "the write was refused"),
    }
}

fn stored(failure: &StoreError) -> YjsCallError {
    YjsCallError::new(failure.code(), "the store refused the call")
}

/// The refusal of a version write in its transaction.
fn unwritten(refusal: AppendRefusal) -> YjsCallError {
    match refusal {
        AppendRefusal::NotAllowed => YjsCallError::new("not_allowed", "the caller has not the right on the row"),
        _ => YjsCallError::new("unknown_document", "the row or its document is not there"),
    }
}

fn cause_of(failure: ServerAppendError) -> YjsErrorCode {
    match failure {
        ServerAppendError::Storage => YjsErrorCode::Storage,
        ServerAppendError::ServerBusy => YjsErrorCode::ServerBusy,
        ServerAppendError::HookTimeout => YjsErrorCode::HookTimeout,
        ServerAppendError::ServerError => YjsErrorCode::ServerError,
        ServerAppendError::ReadOnly => YjsErrorCode::ReadOnly,
        ServerAppendError::NotAllowed => YjsErrorCode::NotAllowed,
        ServerAppendError::InvalidUpdate => YjsErrorCode::InvalidUpdate,
        ServerAppendError::TooLarge => YjsErrorCode::DocumentTooLarge,
        ServerAppendError::Gone => YjsErrorCode::UnknownDocument,
        other @ ServerAppendError::Stale { .. } => YjsErrorCode::Other(other.code().to_string()),
    }
}

fn source_of(caller: YjsCaller) -> BatchSource {
    match caller {
        YjsCaller::User(user) => BatchSource::Users(vec![user]),
        YjsCaller::Full => BatchSource::Server,
    }
}

impl Service {
    /// The document of `target`, after the row rule of `operation` for a user.
    fn document(&self, caller: &YjsCaller, target: &DocTarget, operation: CheckOperation) -> Result<DocumentId, YjsCallError> {
        if let YjsCaller::User(user) = caller {
            let row: Row = [("id".to_string(), Value::Text(target.record.as_str().to_string()))].into_iter().collect();
            let allowed = self
                .database
                .check(user, operation, &target.collection, &row, None)
                .map_err(|failure| YjsCallError::new(failure.code(), "the rule of the row cannot be checked"))?;
            if !allowed {
                return Err(YjsCallError::new("not_allowed", "the caller has not the right on the row"));
            }
        }
        let found = self.database.yjs_document_of(target).map_err(|failure| stored(&failure))?;
        found.ok_or_else(|| YjsCallError::new("unknown_document", "the row or its document is not there"))
    }

    fn state(&self, caller: &YjsCaller, target: &DocTarget, seq: Option<u64>) -> Result<(Bytes, u64), YjsCallError> {
        let document = self.document(caller, target, CheckOperation::Read)?;
        let rooms = &self.rooms;
        match seq {
            None => {
                let (state, seq) = rooms.committed_state(&document).map_err(refused)?;
                Ok((Bytes::from(state), seq))
            }
            Some(seq) => {
                let (base, log) = self.database.yjs_state_at(&document, seq).map_err(|failure| stored(&failure))?;
                let state = rooms.state_of_parts(base.as_deref(), &log).map_err(refused)?;
                Ok((Bytes::from(state), seq))
            }
        }
    }

    fn create_version(
        &self,
        caller: &YjsCaller,
        target: &DocTarget,
        label: Option<String>,
        kind: VersionKind,
    ) -> Result<(String, u64), YjsCallError> {
        let document = self.document(caller, target, CheckOperation::Update)?;
        let rooms = &self.rooms;
        let (state, seq) = rooms.committed_state(&document).map_err(refused)?;
        let id = rooms.new_version_id();
        let created_by = match caller {
            YjsCaller::User(user) => Some(user.id.clone()),
            YjsCaller::Full => None,
        };
        let created_at = self.database.clock().now_ms();
        let row = VersionRow { id: id.clone(), seq, kind, label, created_by, created_at };
        // For a user the store checks the rule again in the transaction of the write.
        match caller {
            YjsCaller::User(user) => {
                self.database
                    .yjs_create_version_for(user, &document, row, state)
                    .map_err(|failure| stored(&failure))?
                    .map_err(unwritten)?;
            }
            YjsCaller::Full => self.database.yjs_create_version(&document, row, state).map_err(|failure| stored(&failure))?,
        }
        Ok((id, seq))
    }

    fn delete_version(&self, caller: &YjsCaller, target: &DocTarget, id: &str) -> Result<bool, YjsCallError> {
        let document = self.document(caller, target, CheckOperation::Update)?;
        match caller {
            YjsCaller::User(user) => {
                self.database.yjs_delete_version_for(user, &document, id).map_err(|failure| stored(&failure))?.map_err(unwritten)
            }
            YjsCaller::Full => self.database.yjs_delete_version(&document, id).map_err(|failure| stored(&failure)),
        }
    }

    fn version_state(&self, caller: &YjsCaller, target: &DocTarget, version: &str) -> Result<Bytes, YjsCallError> {
        let document = self.document(caller, target, CheckOperation::Update)?;
        let (_, state) = self.database.yjs_version_state(&document, version).map_err(|failure| stored(&failure))?;
        Ok(Bytes::from(state))
    }

    /// A server apply: one batch, or, for an update over the slice size, one batch for each slice (ruling 29).
    async fn apply(
        self: Arc<Self>,
        caller: YjsCaller,
        target: DocTarget,
        update: Bytes,
        expect_seq: Option<u64>,
        version: Option<String>,
        run: Option<Arc<TriggerRun>>,
    ) -> Result<u64, YjsCallError> {
        let rooms = self.rooms.clone();
        let mut options = AppendOptions { expect_seq, version_label: version, check_server_id: true, source: source_of(caller.clone()) };
        let small = update.len() <= rooms.slice_bytes();
        let (service, of) = (self.clone(), target.clone());
        let slices = blocking(move || {
            let document = service.document(&caller, &of, CheckOperation::Update)?;
            if small {
                return Ok(vec![update.to_vec()]);
            }
            // A stale `expectSeq` is refused before the checks of the slices; the first slice checks it again.
            if let Some(expected) = expect_seq {
                let seq = service.database.yjs_seq(&document).map_err(|failure| stored(&failure))?;
                if seq != expected {
                    return Err(YjsCallError::stale(seq));
                }
            }
            service.rooms.server_slices(&document, &update).map_err(refused)
        })
        .await?;
        let count = u32::try_from(slices.len()).unwrap_or(u32::MAX);
        let mut seq = 0;
        for (applied, slice) in (0_u32..).zip(slices) {
            // Only the first slice has `expectSeq` and the version.
            let next = AppendOptions { expect_seq: None, version_label: None, ..options.clone() };
            seq = match rooms.server_append(&target, slice, options).await {
                Ok(seq) => seq,
                Err(failure) if applied == 0 => return Err(refused(failure)),
                Err(failure) => {
                    return Err(YjsCallError::PartialApply { cause: cause_of(failure), seq, applied, slices: count });
                }
            };
            record(run.as_deref(), &target, seq);
            options = next;
        }
        Ok(seq)
    }

    async fn restore(
        self: Arc<Self>,
        caller: YjsCaller,
        target: DocTarget,
        version: String,
        expect_seq: Option<u64>,
        run: Option<Arc<TriggerRun>>,
    ) -> Result<u64, YjsCallError> {
        let source = source_of(caller.clone());
        let (service, of) = (self.clone(), target.clone());
        let state = blocking(move || service.version_state(&caller, &of, &version)).await?;
        let options = AppendOptions { expect_seq, version_label: None, check_server_id: false, source };
        let seq = self.rooms.server_restore(&target, state.to_vec(), options).await.map_err(refused)?;
        record(run.as_deref(), &target, seq);
        Ok(seq)
    }
}

/// Records an append of the run of a trigger.
fn record(run: Option<&TriggerRun>, target: &DocTarget, seq: u64) {
    if let Some(run) = run {
        run.appended(target, seq);
    }
}

/// Runs `work` on the blocking pool.
async fn blocking<T: Send + 'static>(work: impl FnOnce() -> Result<T, YjsCallError> + Send + 'static) -> Result<T, YjsCallError> {
    ferrobase_log::spawn_blocking(work).await.unwrap_or_else(|_| Err(YjsCallError::new("server_error", "the call did not end")))
}

impl HubYjs {
    fn run<T: Send + 'static>(&self, work: impl Future<Output = Result<T, YjsCallError>> + Send + 'static) -> YjsFuture<T> {
        let mut task = Task(ferrobase_spawn::spawn_on(&self.runtime, work));
        Box::pin(async move { (&mut task.0).await.unwrap_or_else(|_| Err(YjsCallError::new("server_error", "the call did not end"))) })
    }

    fn read<T: Send + 'static>(&self, work: impl FnOnce(&Service) -> Result<T, YjsCallError> + Send + 'static) -> YjsFuture<T> {
        let service = self.service.clone();
        self.run(blocking(move || work(&service)))
    }
}

impl AppYjs for HubYjs {
    fn state(&self, caller: YjsCaller, target: DocTarget, seq: Option<u64>) -> YjsFuture<(Bytes, u64)> {
        self.read(move |service| service.state(&caller, &target, seq))
    }

    fn apply(
        &self,
        caller: YjsCaller,
        target: DocTarget,
        update: Bytes,
        expect_seq: Option<u64>,
        version: Option<String>,
        run: Option<Arc<TriggerRun>>,
    ) -> YjsFuture<u64> {
        self.run(self.service.clone().apply(caller, target, update, expect_seq, version, run))
    }

    fn native_triggers(&self) -> Vec<YjsTrigger> {
        self.triggers.triggers()
    }

    fn native_trigger(&self, package: &str, name: &str) -> Option<NativeTrigger> {
        self.triggers.job(package, name)
    }

    fn trigger_ran(&self, document: DocumentId) {
        self.service.rooms.trigger_ran(&document);
    }

    fn trigger_tried(&self, document: &DocumentId) -> u64 {
        self.service.rooms.trigger_tried(document)
    }

    fn trigger_epoch(&self) -> u64 {
        self.service.rooms.trigger_epoch()
    }

    fn set_trigger_tried(&self, document: &DocumentId, seq: u64, epoch: u64) {
        self.service.rooms.set_trigger_tried(document, seq, epoch);
    }

    fn create_version(&self, caller: YjsCaller, target: DocTarget, label: Option<String>, kind: VersionKind) -> YjsFuture<(String, u64)> {
        self.read(move |service| service.create_version(&caller, &target, label, kind))
    }

    fn versions(&self, caller: YjsCaller, target: DocTarget) -> YjsFuture<Vec<VersionRow>> {
        self.read(move |service| {
            let document = service.document(&caller, &target, CheckOperation::Read)?;
            service.database.yjs_versions(&document).map_err(|failure| stored(&failure))
        })
    }

    fn delete_version(&self, caller: YjsCaller, target: DocTarget, id: String) -> YjsFuture<bool> {
        self.read(move |service| service.delete_version(&caller, &target, &id))
    }

    fn restore(
        &self,
        caller: YjsCaller,
        target: DocTarget,
        version: String,
        expect_seq: Option<u64>,
        run: Option<Arc<TriggerRun>>,
    ) -> YjsFuture<u64> {
        self.run(self.service.clone().restore(caller, target, version, expect_seq, run))
    }

    fn share_target(&self, caller: YjsCaller, target: DocTarget, share: (CollectionName, RowId), edit: bool) -> YjsFuture<DocumentId> {
        self.read(move |service| {
            let exists = service.database.yjs_share_exists(&share.0, &share.1).map_err(|failure| stored(&failure))?;
            if !exists {
                return Err(YjsCallError::new("not_found", "the share row is not there"));
            }
            let operation = if edit { CheckOperation::Update } else { CheckOperation::Read };
            service.document(&caller, &target, operation)
        })
    }

    fn slice_bytes(&self) -> usize {
        self.service.rooms.slice_bytes()
    }

    fn new_version_id(&self) -> String {
        self.service.rooms.new_version_id()
    }

    fn scan(&self, update: &[u8]) -> Result<(), YjsCallError> {
        if self.service.rooms.scans(update) { Ok(()) } else { Err(YjsCallError::new("invalid_update", "the update is not valid")) }
    }

    fn copy_apply(&self, loaded: &Loaded, update: &[u8]) -> Result<(), YjsCallError> {
        self.service.rooms.copy_apply(loaded, update).map_err(refused)
    }

    fn copy_state(&self, loaded: &Loaded) -> Result<Vec<u8>, YjsCallError> {
        self.service.rooms.copy_state(loaded).map_err(refused)
    }

    fn copy_restore(&self, loaded: &Loaded, version_state: &[u8]) -> Result<RestoreCopy, YjsCallError> {
        let copy = self.service.rooms.copy_restore(loaded, version_state).map_err(refused)?;
        Ok(RestoreCopy { update: copy.update, current: copy.current, database_id: copy.database_id })
    }
}
