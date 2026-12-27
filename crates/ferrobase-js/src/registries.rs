//! The registries of the core (docs/specs/2026-12-14-js-3c-registries-listeners-design.md, section 6).
//!
//! A registry is a named extension point that Rust declares with a [`RegistryDecl`]. Server code gives entries to it while
//! its entry module loads (`registries.provide`). The embedder gives the [`Catalogue`] in `PoolSettings::registries`: the
//! one core registry `ferrobase.audit` ([`crate::audit::AUDIT_DECL`]), and the declarations of each Rust package of the
//! server that it holds, so no package name is in the core. A consumer reads the data entries (`Pool::registry_data`)
//! or calls the function entries (`Pool::call_registry`).
use std::sync::Arc;
use std::time::Duration;

use ferrobase_data::{Origin, PackageName, User};
use serde_json::{Value, json};

use tracing::Instrument;

use crate::after::{detail, stack_of};
use crate::shared::PlaceWait;
use crate::trace::{Outcome, record_end};
use crate::{CallError, Class, Place, Pool, TopCall, TopTarget};

/// The longest registry name, in bytes.
pub const MAX_REGISTRY_NAME_BYTES: usize = 64;

/// The largest time limit of a function registry: the call limit of part 3a.
pub const MAX_REGISTRY_LIMIT: Duration = Duration::from_secs(10);

/// The largest `max_entries` of a function registry.
pub const MAX_FUNCTION_ENTRIES: u16 = 64;

/// The largest `max_entries` of a data registry.
pub const MAX_DATA_ENTRIES: u16 = 1024;

/// The longest JSON text of a data value: the limit of a job payload.
pub const MAX_REGISTRY_VALUE_BYTES: usize = ferrobase_data::MAX_JOB_PAYLOAD;

/// The longest JSON text of the result of a function entry.
pub const MAX_REGISTRY_RESULT_BYTES: usize = 1024 * 1024;

/// The form of the entries of a registry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegistryForm {
    /// An entry is a JSON value, read one time at load. It is never called.
    Data,
    /// An entry is a function, which the core calls as a top-level call on a shared thread.
    Function,
}

/// How many entries a registry takes from one package.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cardinality {
    /// Any number of entries.
    Many,
    /// At most one entry from each package; a second one from the same package refuses the bundle (`registry_conflict`).
    One,
}

/// Where a value fails the check of its registry, and why. `path` is `$` for the value, `$.name` for a member and
/// `$[2]` for an item. The texts can hold text of server code: a message escapes them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValueFault {
    /// The path of the part that fails.
    pub path: String,
    /// Why it fails.
    pub why: String,
}

impl ValueFault {
    /// A fault at `path`.
    pub fn new(path: impl Into<String>, why: impl Into<String>) -> ValueFault {
        ValueFault { path: path.into(), why: why.into() }
    }
}

/// The check of a value of a registry: a data value, or the result of a function entry.
pub type ValueCheck = fn(&Value) -> Result<(), ValueFault>;

/// One registry, as a part of the core or a Rust package of the server declares it.
#[derive(Debug, Clone, Copy)]
pub struct RegistryDecl {
    /// The name: [`registry_name_ok`]. It names what the registry is, never a package of an app.
    pub name: &'static str,
    /// Data or function.
    pub form: RegistryForm,
    /// Many entries, or one.
    pub cardinality: Cardinality,
    /// The check of a data value (`Data`) or of a result (`Function`).
    pub check: ValueCheck,
    /// The time limit of one call of a function entry, at most [`MAX_REGISTRY_LIMIT`]; zero for a data registry.
    pub limit: Duration,
    /// The most entries that one bundle gives to the registry (a bundle with more is refused: `registry_conflict`). A
    /// function registry has 1 to [`MAX_FUNCTION_ENTRIES`], a data registry 1 to [`MAX_DATA_ENTRIES`]: one `call_registry`
    /// runs the entries one after the other, so the count bounds the time that it holds its generation.
    pub max_entries: u16,
    /// What a failed entry means to the consumer, for the docs.
    pub failure: &'static str,
}

/// Why a list of declarations is not a catalogue.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CatalogueError {
    /// The name does not match `[a-z][a-zA-Z0-9]*(\.[a-z][a-zA-Z0-9]*)*` or is longer than 64 bytes.
    #[error("the registry name `{0}` is not valid: use 1 to 64 bytes of `[a-z][a-zA-Z0-9]*(.[a-z][a-zA-Z0-9]*)*`")]
    Name(String),
    /// Two declarations have the same name.
    #[error("the registry `{0}` is declared two times")]
    Twice(String),
    /// A function registry has a limit of zero or above 10 s, or a data registry has a limit.
    #[error("the registry `{0}` has a limit out of its range: a function registry has 1 ns to 10 s, a data registry zero")]
    Limit(String),
    /// A function registry has `max_entries` of 0 or above 64, or a data registry has 0 or above 1,024.
    #[error("the registry `{0}` has max_entries out of its range: a function registry has 1 to 64, a data registry 1 to 1024")]
    Entries(String),
}

/// The registries that a pool knows: the declarations that the embedder gives (`PoolSettings::registries`).
#[derive(Debug, Clone)]
pub struct Catalogue {
    decls: Arc<[RegistryDecl]>,
}

impl Default for Catalogue {
    fn default() -> Catalogue {
        Catalogue::empty()
    }
}

impl Catalogue {
    /// A catalogue with no registry: each `registries.provide` refuses the bundle (`unknown_registry`).
    #[must_use]
    pub fn empty() -> Catalogue {
        Catalogue { decls: Arc::from(Vec::new()) }
    }

    /// The catalogue of `decls`, in their order.
    ///
    /// # Errors
    ///
    /// The first declaration with a name that is not valid, a name that an earlier one has, or a limit or a `max_entries`
    /// out of its range.
    pub fn new(decls: &[RegistryDecl]) -> Result<Catalogue, CatalogueError> {
        for (at, decl) in decls.iter().enumerate() {
            if !registry_name_ok(decl.name) {
                return Err(CatalogueError::Name(decl.name.to_string()));
            }
            if decls[..at].iter().any(|other| other.name == decl.name) {
                return Err(CatalogueError::Twice(decl.name.to_string()));
            }
            let limit_ok = match decl.form {
                RegistryForm::Data => decl.limit.is_zero(),
                RegistryForm::Function => !decl.limit.is_zero() && decl.limit <= MAX_REGISTRY_LIMIT,
            };
            if !limit_ok {
                return Err(CatalogueError::Limit(decl.name.to_string()));
            }
            let most = match decl.form {
                RegistryForm::Data => MAX_DATA_ENTRIES,
                RegistryForm::Function => MAX_FUNCTION_ENTRIES,
            };
            if !(1..=most).contains(&decl.max_entries) {
                return Err(CatalogueError::Entries(decl.name.to_string()));
            }
        }
        Ok(Catalogue { decls: Arc::from(decls.to_vec()) })
    }

    /// The declaration of the registry `name`.
    #[must_use]
    pub fn find(&self, name: &str) -> Option<&RegistryDecl> {
        self.decls.iter().find(|decl| decl.name == name)
    }

    /// Each declaration, in the order of `new`.
    #[must_use]
    pub fn decls(&self) -> &[RegistryDecl] {
        &self.decls
    }
}

/// Why a consumer's request of a registry is refused: a fault of the consumer's code, not of the app (ruling 14).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RegistryError {
    /// The catalogue has no registry of the name.
    #[error("the catalogue has no registry `{0}`")]
    Unknown(String),
    /// A data registry was called, or a function registry was read as data.
    #[error("the registry `{0}` has the other form: read data with registry_data, call a function with call_registry")]
    Form(String),
}

impl RegistryError {
    /// The stable code: `unknown_registry` or `registry_form`.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            RegistryError::Unknown(_) => "unknown_registry",
            RegistryError::Form(_) => "registry_form",
        }
    }
}

impl Pool {
    /// The declaration of `name`.
    pub(crate) fn registry_decl(&self, name: &str) -> Result<RegistryDecl, RegistryError> {
        self.catalogue().find(name).copied().ok_or_else(|| RegistryError::Unknown(name.to_string()))
    }

    /// The values of the data entries of the registry `name` in the current generation, each with the package that gave
    /// it, in registration order; an empty list when the bundle gives none. A consumer reads them again after each change of `Pool::swapped` (ruling 8).
    ///
    /// # Errors
    ///
    /// `RegistryError::Unknown` when the catalogue has no `name`; `RegistryError::Form` for a function registry.
    pub fn registry_data(&self, name: &str) -> Result<Vec<RegistryValue>, RegistryError> {
        if self.registry_decl(name)?.form != RegistryForm::Data {
            return Err(RegistryError::Form(name.to_string()));
        }
        let registrations = self.registrations();
        Ok(registrations.registries.get(name).map_or_default(|entries| {
            entries
                .iter()
                .filter_map(|entry| entry.value.clone().map(|value| RegistryValue { package: entry.package.clone(), value }))
                .collect()
        }))
    }
}

/// The value of one data entry of a registry, with the package that gave it (spec 10.4).
#[derive(Debug, Clone, PartialEq)]
pub struct RegistryValue {
    /// The package that gave the entry.
    pub package: PackageName,
    /// The checked value.
    pub value: Value,
}

/// The outcome of one function entry of a registry, with the package that gave it (spec 10.4).
#[derive(Debug, Clone, PartialEq)]
pub struct RegistryAnswer {
    /// The package that gave the entry.
    pub package: PackageName,
    /// What the entry did.
    pub outcome: EntryOutcome,
}

/// The outcome of one function entry of a registry (spec 6.4).
#[derive(Debug, Clone, PartialEq)]
pub enum EntryOutcome {
    /// The result, checked against the declaration.
    Answered(Value),
    /// The entry found no place in `PoolSettings::registry_wait` (`server_busy`).
    Busy,
    /// The entry could not get a place because the pool ended or no thread of its generation is left
    /// (`registry_unavailable`); a wait that timed out is `Busy`.
    Unavailable,
    /// The result is not JSON, is too large, or fails the check of the declaration (`registry_result_invalid`).
    Invalid(ValueFault),
    /// The call failed: a throw, a limit, the memory limit, the end of its thread (`registry_entry_failed`).
    Failed(CallError),
}

impl EntryOutcome {
    /// The code of a failed entry; `None` for an answer.
    #[must_use]
    pub fn code(&self) -> Option<&'static str> {
        match self {
            EntryOutcome::Answered(_) => None,
            EntryOutcome::Busy => Some("server_busy"),
            EntryOutcome::Unavailable => Some("registry_unavailable"),
            EntryOutcome::Invalid(_) => Some("registry_result_invalid"),
            EntryOutcome::Failed(_) => Some("registry_entry_failed"),
        }
    }
}

/// One function entry to call.
struct EntryCall<'a> {
    decl: &'a RegistryDecl,
    /// The package that gave the entry.
    package: &'a PackageName,
    /// The place of the entry among the entries of its registry, from 0.
    entry: usize,
    /// The index of the registration.
    index: usize,
    generation: u64,
    input: &'a Value,
    caller: Option<&'a User>,
    limit: Duration,
    /// What the log line of a failed or refused entry holds of the text of the entry.
    text: EntryText,
}

/// What the log line of an entry that failed or gave a refused result holds of the text that the entry made.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EntryText {
    /// The `detail` and `stack` of a failure, and the `path` and `why` of a refused result.
    Logged,
    /// None of them: only the registry, the place of the entry, and the outcome and reason codes. For a consumer whose
    /// input holds private data (for example the text of a message), which a throw of the entry can copy.
    Withheld,
}

impl Pool {
    /// Calls each function entry of the registry `name`, one after the other in registration order (ruling 7), with
    /// `input` and the user that the server acts for (`None` for none). Each entry waits at most `registry_wait` for a
    /// place of `Class::Registry`, runs with the limit of the declaration, and gives one outcome; a failed entry does not
    /// stop the others. The call holds the generation that is current at its start, and each entry runs on it.
    ///
    /// # Errors
    ///
    /// `RegistryError::Unknown` when the catalogue has no `name`; `RegistryError::Form` for a data registry.
    pub async fn call_registry(
        self: &Arc<Self>,
        name: &str,
        input: &Value,
        caller: Option<&User>,
    ) -> Result<Vec<RegistryAnswer>, RegistryError> {
        self.call_function_entries(name, None, input, caller, EntryText::Logged).await
    }

    /// `call_registry`, but the log line of an entry that fails or gives a refused result holds no text that the entry
    /// made: no `detail`, `stack`, `path` or `why`; only the registry, the place of the entry, and the codes. The span of
    /// the entry is the same. For a consumer whose input holds private data, which a throw of the entry can copy.
    ///
    /// # Errors
    ///
    /// `RegistryError::Unknown` when the catalogue has no `name`; `RegistryError::Form` for a data registry.
    pub async fn call_registry_withheld(
        self: &Arc<Self>,
        name: &str,
        input: &Value,
        caller: Option<&User>,
    ) -> Result<Vec<RegistryAnswer>, RegistryError> {
        self.call_function_entries(name, None, input, caller, EntryText::Withheld).await
    }

    /// The body of `call_registry`, `call_registry_withheld` and `call_registry_of`: with `only`, the entries of that
    /// package. `entry` stays the place among all entries of the registry, so a package sees the same `ctx.entry` in
    /// both calls.
    async fn call_function_entries(
        self: &Arc<Self>,
        name: &str,
        only: Option<&PackageName>,
        input: &Value,
        caller: Option<&User>,
        text: EntryText,
    ) -> Result<Vec<RegistryAnswer>, RegistryError> {
        let decl = self.registry_decl(name)?;
        if decl.form != RegistryForm::Function {
            return Err(RegistryError::Form(name.to_string()));
        }
        let hold = self.hold_current();
        let generation = hold.generation();
        let indices: Vec<(usize, PackageName)> = hold.registrations().registries.get(name).map_or_default(|entries| {
            entries.iter().filter(|entry| entry.value.is_none()).map(|entry| (entry.index, entry.package.clone())).collect()
        });
        let limit = self.registry_limit(&decl);
        let mut outcomes = Vec::with_capacity(indices.len());
        for (entry, (index, package)) in indices.into_iter().enumerate() {
            if only.is_some_and(|only| *only != package) {
                continue;
            }
            let call = EntryCall { decl: &decl, package: &package, entry, index, generation, input, caller, limit, text };
            let outcome = self.call_entry(call).await;
            outcomes.push(RegistryAnswer { package, outcome });
        }
        drop(hold);
        Ok(outcomes)
    }

    /// The function entries of `name` that `package` gave, as `call_registry` calls them: in registration order, on the
    /// generation that is current at the start. A package with no entry gives an empty list.
    ///
    /// # Errors
    ///
    /// `RegistryError::Unknown` when the catalogue has no `name`; `RegistryError::Form` for a data registry.
    pub async fn call_registry_of(
        self: &Arc<Self>,
        name: &str,
        package: &PackageName,
        input: &Value,
        caller: Option<&User>,
    ) -> Result<Vec<RegistryAnswer>, RegistryError> {
        self.call_function_entries(name, Some(package), input, caller, EntryText::Logged).await
    }

    /// Waits for a place of `Class::Registry` on the generation `generation`: at most `registry_wait`; with a held timer
    /// (a test) with no bound.
    async fn registry_place(self: &Arc<Self>, generation: u64) -> Result<Place, EntryOutcome> {
        let wait = self.registry_wait();
        let place = self.place_wait_in(Class::Registry, generation);
        let waited = if wait.is_zero() {
            tokio::time::timeout(Duration::ZERO, place).await.ok()
        } else if self.timer_is_held() {
            Some(place.await)
        } else {
            tokio::time::timeout(wait, place).await.ok()
        };
        // Only a wait that timed out is a busy server.
        waited.map_or(Err(EntryOutcome::Busy), placed)
    }

    /// Runs one function entry, reads its result and writes the log line of an entry that did not answer.
    async fn call_entry(self: &Arc<Self>, call: EntryCall<'_>) -> EntryOutcome {
        // The span starts before the wait for a place, so its `duration_us` holds the wait, and an entry that found no
        // place has a span too. The build id is known when the place is.
        let span = registry_span(call.package, call.decl.name, call.entry, call.caller);
        let started = std::time::Instant::now();
        let place = match self.registry_place(call.generation).instrument(span.clone()).await {
            Ok(place) => place,
            Err(outcome) => {
                record_end(&span, started, span_outcome(&outcome));
                span.in_scope(|| report(call.decl.name, call.entry, &outcome, call.text));
                return outcome;
            }
        };
        span.record("build_id", place.build_id());
        let input = json!({
            "input": call.input,
            "registry": call.decl.name,
            "entry": call.entry,
            "user": call.caller.map(crate::lease::user_value),
        });
        let top = TopCall {
            target: TopTarget::Registry { name: call.decl.name.to_string(), index: call.index },
            input: input.to_string(),
            origin: Origin::new(String::new(), call.caller.cloned()),
            limit: call.limit,
            wall_limit: crate::call_backstop(call.limit),
            job: None,
            route: None,
            seq: None,
            listener: None,
        };
        let result = place.run(top).instrument(span.clone()).await;
        let outcome = match result {
            Ok(text) => match read_result(&text, call.decl) {
                Ok(value) => EntryOutcome::Answered(value),
                Err(fault) => EntryOutcome::Invalid(fault),
            },
            Err(error) => EntryOutcome::Failed(error),
        };
        record_end(&span, started, span_outcome(&outcome));
        span.in_scope(|| report(call.decl.name, call.entry, &outcome, call.text));
        outcome
    }
}

/// The place of a wait that ended, or why the entry has none.
fn placed(wait: PlaceWait) -> Result<Place, EntryOutcome> {
    match wait {
        PlaceWait::Place(place) => Ok(place),
        PlaceWait::Closed | PlaceWait::Gone | PlaceWait::Refused => Err(EntryOutcome::Unavailable),
    }
}

/// How the span of an entry ends: as the call ended, except that a result that the declaration refuses is `invalid`.
fn span_outcome(outcome: &EntryOutcome) -> Outcome {
    match outcome {
        EntryOutcome::Failed(error) => Outcome { outcome: error.outcome(), reason: error.reason() },
        EntryOutcome::Invalid(_) => Outcome { outcome: "invalid", reason: Some("registry_result_invalid") },
        EntryOutcome::Busy => Outcome { outcome: "busy", reason: Some("server_busy") },
        EntryOutcome::Unavailable => Outcome { outcome: "unavailable", reason: Some("registry_unavailable") },
        EntryOutcome::Answered(_) => Outcome::OK,
    }
}

/// The span of one entry (ruling 12): `debug`, as the span of an `after` run; `entry` is the place of the entry among the
/// entries of its registry.
fn registry_span(package: &PackageName, registry: &str, entry: usize, caller: Option<&User>) -> tracing::Span {
    tracing::debug_span!(
        "ferrobase.registry",
        package = package.as_str(),
        kind = "registry",
        registry,
        entry,
        request_id = "",
        user.id = caller.map(|user| user.id.as_str()),
        build_id = tracing::field::Empty,
        duration_us = tracing::field::Empty,
        outcome = tracing::field::Empty,
        reason = tracing::field::Empty,
    )
}

/// The log line of an entry that did not answer: `registry_entry_failed` (error, with the mapped stack),
/// `registry_result_invalid` (warn, with the path), `registry_busy` or `registry_unavailable` (warn). A line holds no
/// value of an entry and no result. The path and the reason of a fault can hold text of server code, so they are cut (at
/// a border of a character); `detail` and `stack` are the texts of a failure, as in `after_hook_failed`. No field is
/// escaped here: the text formatter of the log escapes each field one time. With `EntryText::Withheld` the lines of a
/// failure and of a refused result hold none of these texts.
fn report(registry: &str, entry: usize, outcome: &EntryOutcome, text: EntryText) {
    match outcome {
        EntryOutcome::Answered(_) => {}
        EntryOutcome::Invalid(_) if text == EntryText::Withheld => tracing::warn!(
            registry,
            entry,
            "registry_result_invalid: an entry of a registry gave a result that its registry does not accept; the consumer drops it"
        ),
        EntryOutcome::Failed(error) if text == EntryText::Withheld => tracing::error!(
            registry,
            entry,
            outcome = error.outcome(),
            reason = error.reason().unwrap_or_default(),
            "registry_entry_failed: an entry of a registry failed; the other entries still answer"
        ),
        EntryOutcome::Busy => {
            tracing::warn!(registry, entry, "registry_busy: an entry of a registry found no place in time; the consumer gets server_busy");
        }
        EntryOutcome::Unavailable => tracing::warn!(
            registry,
            entry,
            "registry_unavailable: an entry of a registry found no place because the pool ended or its generation has no thread"
        ),
        EntryOutcome::Invalid(fault) => tracing::warn!(
            registry,
            entry,
            path = cut(&fault.path),
            why = cut(&fault.why),
            "registry_result_invalid: an entry of a registry gave a result that its registry does not accept; the consumer drops it"
        ),
        EntryOutcome::Failed(error) => tracing::error!(
            registry,
            entry,
            outcome = error.outcome(),
            reason = error.reason().unwrap_or_default(),
            detail = %detail(error),
            stack = stack_of(error),
            "registry_entry_failed: an entry of a registry failed; the other entries still answer"
        ),
    }
}

/// The longest path or reason of a fault in a log line, in bytes.
const MAX_FAULT_TEXT_BYTES: usize = 512;

/// `text` cut to `MAX_FAULT_TEXT_BYTES` at a border of a character.
fn cut(text: &str) -> &str {
    let mut end = text.len().min(MAX_FAULT_TEXT_BYTES);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

#[cfg(test)]
mod tests {
    use super::{EntryOutcome, placed};
    use crate::CallError;
    use crate::after::detail;
    use crate::shared::PlaceWait;

    /// A registry call that fails closed names the registry and the entry, not a job.
    #[test]
    fn the_text_of_a_failed_closed_registry_call_names_the_registry() {
        let error = CallError::UnknownRegistryEntry { registry: "test.greeters".to_string(), index: 7 };
        assert_eq!(detail(&error), "the table of the generation has no function entry 7 of the registry test.greeters");
    }

    /// The end of the pool and the loss of the threads of a generation are not a busy server: only a wait that timed out
    /// is `server_busy`.
    #[test]
    fn a_closed_pool_and_a_gone_generation_are_unavailable_not_busy() {
        assert!(matches!(placed(PlaceWait::Closed), Err(EntryOutcome::Unavailable)));
        assert!(matches!(placed(PlaceWait::Gone), Err(EntryOutcome::Unavailable)));
        assert_eq!(EntryOutcome::Unavailable.code(), Some("registry_unavailable"));
        assert_eq!(EntryOutcome::Busy.code(), Some("server_busy"));
    }
}

/// The value of the result text of a function entry: the wrapper of the JS half (`{"value": …}` or
/// `{"fault": {"path", "why"}}`), read as untrusted JSON, then the check of the declaration (ruling 10).
fn read_result(text: &str, decl: &RegistryDecl) -> Result<Value, ValueFault> {
    if text.len() > MAX_REGISTRY_RESULT_BYTES {
        return Err(ValueFault::new("$", format!("is longer than {MAX_REGISTRY_RESULT_BYTES} bytes of JSON")));
    }
    let not_ours = || ValueFault::new("$", "is not a result of the module");
    let wrapper: Value = ferrobase_json::from_str(text).map_err(|_| not_ours())?;
    let Some(object) = wrapper.as_object().filter(|object| object.len() == 1) else {
        return Err(not_ours());
    };
    if let Some(fault) = object.get("fault") {
        let text = |key: &str| fault.get(key).and_then(Value::as_str).map(str::to_string);
        return Err(match (text("path"), text("why")) {
            (Some(path), Some(why)) => ValueFault { path, why },
            _ => not_ours(),
        });
    }
    let Some(value) = object.get("value") else {
        return Err(not_ours());
    };
    (decl.check)(value)?;
    Ok(value.clone())
}

/// True when `name` matches `[a-z][a-zA-Z0-9]*(\.[a-z][a-zA-Z0-9]*)*` and has at most [`MAX_REGISTRY_NAME_BYTES`]
/// (ruling 42 of plan mail-2: `mailproto.beforeSend`). Two names that differ in case only are two registries.
#[must_use]
pub fn registry_name_ok(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_REGISTRY_NAME_BYTES
        && name.split('.').all(|part| {
            let mut characters = part.chars();
            matches!(characters.next(), Some('a'..='z')) && characters.all(|c| c.is_ascii_alphanumeric())
        })
}

/// The registries of the tests of this crate and of the binary (feature `test-support`). No product build has them.
#[cfg(feature = "test-support")]
pub mod test_registries {
    use std::time::Duration;

    use serde_json::Value;

    use super::{Cardinality, Catalogue, CatalogueError, RegistryDecl, RegistryForm, ValueFault};

    /// A function registry: the input is `{ name }`, the result exactly `{ greeting: <text of 1 to 256 bytes> }`.
    pub const GREETERS: RegistryDecl = RegistryDecl {
        name: "test.greeters",
        form: RegistryForm::Function,
        cardinality: Cardinality::Many,
        check: greeting,
        limit: Duration::from_secs(10),
        max_entries: 8,
        failure: "the consumer of a test leaves out the greeting of a failed entry",
    };

    /// A data registry: an array of 1 to 16 texts of 1 to 64 bytes.
    pub const LABELS: RegistryDecl = RegistryDecl {
        name: "test.labels",
        form: RegistryForm::Data,
        cardinality: Cardinality::Many,
        check: labels,
        limit: Duration::ZERO,
        max_entries: 4,
        failure: "a data entry is never called",
    };

    /// A data registry of one entry for each package, at most four in all: a text of 1 to 64 bytes.
    pub const THEME: RegistryDecl = RegistryDecl {
        name: "test.theme",
        form: RegistryForm::Data,
        cardinality: Cardinality::One,
        check: theme,
        limit: Duration::ZERO,
        max_entries: 4,
        failure: "a data entry is never called",
    };

    /// The catalogue of the three test registries.
    ///
    /// # Errors
    ///
    /// None for these declarations; the type is the one of `Catalogue::new`.
    pub fn catalogue() -> Result<Catalogue, CatalogueError> {
        Catalogue::new(&[GREETERS, LABELS, THEME])
    }

    fn text_of(value: &Value, most: usize) -> bool {
        value.as_str().is_some_and(|text| !text.is_empty() && text.len() <= most)
    }

    fn greeting(value: &Value) -> Result<(), ValueFault> {
        let Some(object) = value.as_object() else {
            return Err(ValueFault::new("$", "is not an object"));
        };
        if let Some(key) = object.keys().find(|key| key.as_str() != "greeting") {
            return Err(ValueFault::new(format!("$.{key}"), "is not a member of a greeting"));
        }
        match object.get("greeting") {
            Some(text) if text_of(text, 256) => Ok(()),
            _ => Err(ValueFault::new("$.greeting", "is not a text of 1 to 256 bytes")),
        }
    }

    fn labels(value: &Value) -> Result<(), ValueFault> {
        let Some(items) = value.as_array().filter(|items| (1..=16).contains(&items.len())) else {
            return Err(ValueFault::new("$", "is not an array of 1 to 16 texts"));
        };
        match items.iter().position(|item| !text_of(item, 64)) {
            Some(at) => Err(ValueFault::new(format!("$[{at}]"), "is not a text of 1 to 64 bytes")),
            None => Ok(()),
        }
    }

    fn theme(value: &Value) -> Result<(), ValueFault> {
        if text_of(value, 64) { Ok(()) } else { Err(ValueFault::new("$", "is not a text of 1 to 64 bytes")) }
    }
}
