//! The `yjs` documents for Rust packages (plan 2d-3, Task 17; spec 2d section 15; rulings 20, 66, 70): [`PackageYjs`]
//! (`PackageContext::yjs`) and the after-append triggers ([`crate::rust_package::RustPackage::yjs_triggers`]).
//!
//! Each call goes to the service that the `yjs` functions of server code use, with full authority: no row rule runs. The
//! package gets no server client id. It builds its update bytes through `ferrobase-yjs`.
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use ferrobase_data::package_scope::PackageDb;
use ferrobase_data::schema::Schema;
use ferrobase_data::yjs::{DocTarget, VersionKind, VersionRow};
use ferrobase_data::{Clock, CollectionName, PackageName, RowId};
use ferrobase_js::{
    AppYjs, MIN_TRIGGER_DELAY_MS, ShareRequest, TokenKey, TriggerRun, YjsCallError, YjsCaller, log_other_package, share_token, yjs_field_of,
};
use serde_json::Value;

use crate::rust_package::{PackageContext, PackageError, PackageFuture};

/// What the binary gives a context for [`PackageContext::yjs`].
#[derive(Clone)]
pub struct YjsServices {
    /// The service over the rooms of the hub.
    pub service: Arc<dyn AppYjs>,
    /// The key of the share tokens.
    pub key: Arc<dyn TokenKey>,
}

/// The role of a share token.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShareRole {
    /// The token reads the document.
    Read,
    /// The token reads and writes the document.
    Edit,
}

/// The kind of a version that a package makes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NewVersionKind {
    /// `manual`
    Manual,
    /// `auto`
    Auto,
}

/// The documents of the `yjs` fields, with full authority.
#[derive(Clone)]
pub struct PackageYjs {
    pub(crate) package: PackageName,
    pub(crate) services: Option<YjsServices>,
    pub(crate) clock: Arc<dyn Clock>,
    /// The run of a trigger: it records the appends of this handle.
    pub(crate) run: Option<Arc<TriggerRun>>,
}

fn unavailable() -> YjsCallError {
    YjsCallError::new("unavailable_here", "yjs does not work here")
}

impl PackageYjs {
    /// The service, for one call on `target`; a call across packages is logged here (ruling 66).
    fn service(&self, target: &DocTarget) -> Result<Arc<dyn AppYjs>, YjsCallError> {
        let services = self.services.as_ref().ok_or_else(unavailable)?;
        log_other_package(&self.package, target);
        Ok(services.service.clone())
    }

    /// The committed full state and its document sequence; with `seq`, the state at that sequence.
    ///
    /// # Errors
    /// `unknown_document`, `not_retained`, `server_busy`, `storage`, `unavailable_here` with no service.
    pub async fn state(&self, target: &DocTarget, seq: Option<u64>) -> Result<(Bytes, u64), YjsCallError> {
        self.service(target)?.state(YjsCaller::Full, target.clone(), seq).await
    }

    /// Appends `update` through the room of the document, in slices when it is large. `version` is the label of a
    /// `before_apply` version. The answer is the new document sequence.
    ///
    /// # Errors
    /// The codes of spec 24; [`YjsCallError::PartialApply`] after the first slice.
    pub async fn apply(
        &self,
        target: &DocTarget,
        update: impl Into<Bytes>,
        expect_seq: Option<u64>,
        version: Option<String>,
    ) -> Result<u64, YjsCallError> {
        let update = update.into();
        self.service(target)?.apply(YjsCaller::Full, target.clone(), update, expect_seq, version, self.run.clone()).await
    }

    /// Writes a version of the committed state; the answer is its id and its sequence.
    ///
    /// # Errors
    /// As [`PackageYjs::state`].
    pub async fn create_version(
        &self,
        target: &DocTarget,
        label: Option<String>,
        kind: NewVersionKind,
    ) -> Result<(String, u64), YjsCallError> {
        let kind = match kind {
            NewVersionKind::Manual => VersionKind::Manual,
            NewVersionKind::Auto => VersionKind::Auto,
        };
        self.service(target)?.create_version(YjsCaller::Full, target.clone(), label, kind).await
    }

    /// The versions of the document.
    ///
    /// # Errors
    /// As [`PackageYjs::state`].
    pub async fn versions(&self, target: &DocTarget) -> Result<Vec<VersionRow>, YjsCallError> {
        self.service(target)?.versions(YjsCaller::Full, target.clone()).await
    }

    /// Deletes a version; false when the document has none with the id.
    ///
    /// # Errors
    /// As [`PackageYjs::state`].
    pub async fn delete_version(&self, target: &DocTarget, id: &str) -> Result<bool, YjsCallError> {
        self.service(target)?.delete_version(YjsCaller::Full, target.clone(), id.to_string()).await
    }

    /// Restores a version as new edits; the answer is the new document sequence.
    ///
    /// # Errors
    /// As [`PackageYjs::apply`], with no slices.
    pub async fn restore(&self, target: &DocTarget, version: &str, expect_seq: Option<u64>) -> Result<u64, YjsCallError> {
        let version = version.to_string();
        self.service(target)?.restore(YjsCaller::Full, target.clone(), version, expect_seq, self.run.clone()).await
    }

    /// A share token of the document for the share row `id` of `collection`, which is of this package.
    ///
    /// # Errors
    /// `invalid_argument`, `not_allowed`, `not_found`, `unknown_document`.
    pub async fn share_token(
        &self,
        target: &DocTarget,
        role: ShareRole,
        share: (CollectionName, RowId),
        expires_at_ms: i64,
    ) -> Result<String, YjsCallError> {
        let service = self.service(target)?;
        let key = self.services.as_ref().map(|services| services.key.clone());
        let request = ShareRequest { caller: YjsCaller::Full, target: target.clone(), share, edit: role == ShareRole::Edit, expires_at_ms };
        share_token(&*service, key, &self.package, self.clock.now_ms(), request).await
    }
}

/// A handler passes a failure of [`PackageContext::yjs`] on with `?`: the code stays, so the job runner still knows
/// `read_only`. A large `apply` that stopped after its first slices keeps `partial_apply`.
impl From<YjsCallError> for PackageError {
    fn from(error: YjsCallError) -> PackageError {
        match error {
            YjsCallError::Refused { code, message, .. } => PackageError { code, message: message.to_string() },
            YjsCallError::PartialApply { cause, seq, applied, slices } => PackageError {
                code: "partial_apply",
                message: format!(
                    "{applied} of {slices} slices are committed, up to sequence {seq}; the next one failed with {}",
                    cause.as_str()
                ),
            },
        }
    }
}

/// The function of a trigger.
pub type RustYjsHandler = Arc<dyn Fn(RustTriggerCall) -> PackageFuture<'static, Result<(), PackageError>> + Send + Sync>;

/// The after-append trigger of one `yjs` field of the package (spec 15.3).
#[derive(Clone)]
pub struct RustYjsTrigger {
    /// The field, as `<package>/<collection>.<field>`.
    pub field: &'static str,
    /// The pause after the last append, at least 1 s; `None` for `yjs.appendDelayMs`.
    pub delay: Option<Duration>,
    /// The handler. It runs as a task under `serverCode.callLimitMs`; use `spawn_blocking` for blocking work.
    pub handler: RustYjsHandler,
}

/// What the handler of a trigger gets.
pub struct RustTriggerCall {
    cx: Arc<PackageContext>,
    target: DocTarget,
    seq: u64,
    from_seq: u64,
    run: Arc<TriggerRun>,
}

impl RustTriggerCall {
    /// For the binary: the call of one run.
    #[must_use]
    pub fn new(cx: Arc<PackageContext>, target: DocTarget, seq: u64, from_seq: u64, run: Arc<TriggerRun>) -> RustTriggerCall {
        RustTriggerCall { cx, target, seq, from_seq, run }
    }

    /// The document.
    #[must_use]
    pub fn target(&self) -> &DocTarget {
        &self.target
    }

    /// The document sequence at the enqueue of the run.
    #[must_use]
    pub fn seq(&self) -> u64 {
        self.seq
    }

    /// The document sequence that the runs before this one handled.
    #[must_use]
    pub fn from_seq(&self) -> u64 {
        self.from_seq
    }

    /// The documents, for this run: its own appends to the document of the run do not trigger it again.
    #[must_use]
    pub fn yjs(&self) -> PackageYjs {
        PackageYjs { run: Some(self.run.clone()), ..self.cx.yjs() }
    }

    /// The database as the package sees it.
    #[must_use]
    pub fn db(&self) -> &PackageDb {
        self.cx.db()
    }

    /// A setting of the package.
    #[must_use]
    pub fn setting(&self, key: &str) -> Option<&Value> {
        self.cx.setting(key)
    }
}

/// One checked trigger.
#[derive(Clone)]
pub struct CheckedTrigger {
    /// The package of the trigger and of the field.
    pub package: PackageName,
    /// The collection of the field.
    pub collection: CollectionName,
    /// The `yjs` field.
    pub field: String,
    /// The pause after the last append; `None` for `yjs.appendDelayMs`.
    pub delay: Option<Duration>,
    /// The handler.
    pub handler: RustYjsHandler,
}

/// The checks of the triggers of `package` (ruling 70): each takes a `yjs` field of the package itself, one trigger for
/// each field, and a delay of at least 1 s.
///
/// # Errors
/// `yjs_trigger_field`, `yjs_trigger_delay` or `yjs_trigger_taken`.
pub fn check_yjs_triggers(package: &str, triggers: &[RustYjsTrigger], schema: &Schema) -> Result<Vec<CheckedTrigger>, PackageError> {
    let refused = |code, what: String| PackageError { code, message: format!("yjs trigger of {package}: {what}") };
    let name = PackageName::parse(package).map_err(|_| refused("yjs_trigger_field", "not a package name".to_string()))?;
    let mut checked: Vec<CheckedTrigger> = Vec::new();
    for trigger in triggers {
        let field_name = trigger.field;
        let Some((collection, field)) = yjs_field_of(schema, &name, field_name) else {
            return Err(refused("yjs_trigger_field", format!("`{field_name}` is not a `yjs` field of the package")));
        };
        if trigger.delay.is_some_and(|delay| delay < Duration::from_millis(MIN_TRIGGER_DELAY_MS)) {
            return Err(refused("yjs_trigger_delay", format!("the delay of `{field_name}` is under {MIN_TRIGGER_DELAY_MS} ms")));
        }
        if checked.iter().any(|other| other.collection == collection && other.field == field) {
            return Err(refused("yjs_trigger_taken", format!("`{field_name}` has two triggers")));
        }
        let (delay, handler) = (trigger.delay, trigger.handler.clone());
        checked.push(CheckedTrigger { package: name.clone(), collection, field, delay, handler });
    }
    Ok(checked)
}
