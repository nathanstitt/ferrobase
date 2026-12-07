//! The server bundle, and the registration table of its load (spec 6.1 and 7.2).
use std::collections::BTreeMap;

use ferrobase_data::{CollectionName, HookTable, Operation, Schema};

use crate::LoadError;

/// The largest number of attempts that `jobs.define` accepts.
pub const MAX_JOB_ATTEMPTS: u32 = 100;

/// The server bundle that a pool loads.
#[derive(Debug, Clone)]
pub struct Bundle {
    /// The ES module `server/index.js` of the build.
    pub code: String,
    /// Its source map, `server/index.js.map`; `None` when there is none.
    pub map: Option<String>,
    /// The build id of the build that holds the bundle.
    pub build_id: String,
}

impl Bundle {
    /// The bundle of an app with no server code.
    #[must_use]
    pub fn empty() -> Bundle {
        Bundle { code: String::new(), map: None, build_id: String::new() }
    }
}

/// The kind of a registration call of `ferrobase:server`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegistrationKind {
    /// `hooks.guard`.
    Guard,
    /// `hooks.before`.
    Before,
    /// `hooks.beforeCommit`.
    BeforeCommit,
    /// `hooks.after`.
    After,
    /// `jobs.define`.
    Job,
}

impl RegistrationKind {
    /// The kind of the name that `server_module.js` sends: `guard`, `before`, `beforeCommit`, `after` or `job`.
    pub(crate) fn of_name(name: &str) -> Option<RegistrationKind> {
        match name {
            "guard" => Some(RegistrationKind::Guard),
            "before" => Some(RegistrationKind::Before),
            "beforeCommit" => Some(RegistrationKind::BeforeCommit),
            "after" => Some(RegistrationKind::After),
            "job" => Some(RegistrationKind::Job),
            _ => None,
        }
    }

    /// The name of the registration function in server code.
    #[must_use]
    pub fn function_name(self) -> &'static str {
        match self {
            RegistrationKind::Guard => "hooks.guard",
            RegistrationKind::Before => "hooks.before",
            RegistrationKind::BeforeCommit => "hooks.beforeCommit",
            RegistrationKind::After => "hooks.after",
            RegistrationKind::Job => "jobs.define",
        }
    }

    /// True for a hook of one collection and one operation.
    fn has_operation(self) -> bool {
        matches!(self, RegistrationKind::Guard | RegistrationKind::Before | RegistrationKind::After)
    }
}

/// One registration call as the runtime recorded it, before the checks. A runtime of a pool gives the same list for
/// one bundle; two lists that differ are `LoadError::RegistrationDiffers`.
#[derive(Debug, Clone, PartialEq)]
pub struct RawRegistration {
    /// The registration function.
    pub kind: RegistrationKind,
    /// The collection argument of a hook; `None` for a job, or when the argument is not a text.
    pub collection: Option<String>,
    /// The operation argument of a guard, a `before` hook or an `after` hook; `None` when it is not a text.
    pub operation: Option<String>,
    /// The name of a job; `None` for a hook, or when the argument is not a text.
    pub job: Option<String>,
    /// The `attempts` option of a job: `None` when it is not given; NaN when it is not a number, or the options are
    /// not an object.
    pub attempts: Option<f64>,
    /// True when the handler is a function.
    pub function: bool,
    /// The position of the call in the bundle, as QuickJS gives it: `server/index.js:12:7`.
    pub position: String,
}

/// One registration call of the entry module.
#[derive(Debug, Clone, PartialEq)]
pub struct Registration {
    /// The registration function.
    pub kind: RegistrationKind,
    /// The collection of a hook.
    pub collection: Option<CollectionName>,
    /// The operation of a guard, a `before` hook or an `after` hook.
    pub operation: Option<Operation>,
    /// The name of a job.
    pub job: Option<String>,
    /// The `attempts` option of a job, when it is given.
    pub attempts: Option<u32>,
    /// The index of the function in the runtime: the order of the call in the load.
    pub index: usize,
    /// "server/index.js:12:7", as QuickJS gives it; plan 2 maps it.
    pub position: String,
}

/// The registration table of a bundle, checked against the schema.
#[derive(Debug, Clone, PartialEq)]
pub struct Registrations {
    /// Each registration, in the order of the calls; `all[i].index == i`.
    pub all: Vec<Registration>,
    /// The hooks, as the write path consumes them.
    pub hooks: HookTable,
    /// The index of each job, by name.
    pub jobs: BTreeMap<String, usize>,
}

impl Registrations {
    /// Checks the raw table of a load against `schema`. Several hooks for one collection and operation are
    /// permitted, in the order of their calls (spec 9.5).
    ///
    /// # Errors
    ///
    /// `LoadError::Registration` for the first registration with a collection that does not parse or that the
    /// schema does not have, an operation that is not `create`, `update` or `delete`, a handler that is not a
    /// function, a job name that is empty, not a text or given twice, or `attempts` that is not a whole number
    /// from 1 to [`MAX_JOB_ATTEMPTS`].
    pub fn check(raw: Vec<RawRegistration>, schema: &Schema) -> Result<Registrations, LoadError> {
        let mut table = Registrations { all: Vec::with_capacity(raw.len()), hooks: HookTable::default(), jobs: BTreeMap::new() };
        for (index, registration) in raw.into_iter().enumerate() {
            let checked = check_one(registration, index, schema)?;
            table.add(checked)?;
        }
        Ok(table)
    }

    fn add(&mut self, registration: Registration) -> Result<(), LoadError> {
        let index = registration.index;
        match (registration.kind, &registration.collection, registration.operation, &registration.job) {
            (RegistrationKind::Guard, Some(collection), Some(operation), _) => {
                self.hooks.guard.entry((collection.clone(), operation)).or_default().push(index);
            }
            (RegistrationKind::Before, Some(collection), Some(operation), _) => {
                self.hooks.before.entry((collection.clone(), operation)).or_default().push(index);
            }
            (RegistrationKind::After, Some(collection), Some(operation), _) => {
                self.hooks.after.entry((collection.clone(), operation)).or_default().push(index);
            }
            (RegistrationKind::BeforeCommit, Some(collection), _, _) => self.hooks.before_commit.push((index, collection.clone())),
            (RegistrationKind::Job, _, _, Some(job)) => {
                if self.jobs.insert(job.clone(), index).is_some() {
                    return Err(refuse(format!("jobs.define: the job `{job}` is defined twice"), &registration.position));
                }
            }
            _ => {
                return Err(refuse(
                    format!("{}: the registration is not complete", registration.kind.function_name()),
                    &registration.position,
                ));
            }
        }
        self.all.push(registration);
        Ok(())
    }
}

fn refuse(message: String, position: &str) -> LoadError {
    LoadError::Registration { message, position: position.to_string() }
}

/// The checks of one registration, in the order of its arguments.
fn check_one(raw: RawRegistration, index: usize, schema: &Schema) -> Result<Registration, LoadError> {
    let function = raw.kind.function_name();
    let position = raw.position;
    let mut checked = Registration { kind: raw.kind, collection: None, operation: None, job: None, attempts: None, index, position };
    if raw.kind == RegistrationKind::Job {
        let Some(job) = raw.job else {
            return Err(refuse(format!("{function}: the job name is not a text"), &checked.position));
        };
        if job.is_empty() {
            return Err(refuse(format!("{function}: the job name is empty"), &checked.position));
        }
        checked.attempts = match raw.attempts {
            None => None,
            Some(attempts) => Some(job_attempts(attempts).ok_or_else(|| {
                refuse(
                    format!("{function}: the attempts of the job `{job}` must be a whole number from 1 to {MAX_JOB_ATTEMPTS}"),
                    &checked.position,
                )
            })?),
        };
        if !raw.function {
            return Err(refuse(format!("{function}: the handler of the job `{job}` is not a function"), &checked.position));
        }
        checked.job = Some(job);
        return Ok(checked);
    }
    let Some(address) = raw.collection else {
        return Err(refuse(format!("{function}: the collection is not a text"), &checked.position));
    };
    let collection = CollectionName::parse(&address)
        .ok()
        .filter(|collection| schema.collections.contains_key(collection))
        .ok_or_else(|| refuse(format!("{function}: the collection `{address}` does not exist in the schema"), &checked.position))?;
    if raw.kind.has_operation() {
        let operation = match raw.operation.as_deref() {
            Some("create") => Operation::Create,
            Some("update") => Operation::Update,
            Some("delete") => Operation::Delete,
            Some(other) => {
                return Err(refuse(
                    format!("{function}: `{other}` of the collection `{address}` is not an operation: use `create`, `update` or `delete`"),
                    &checked.position,
                ));
            }
            None => {
                return Err(refuse(format!("{function}: the operation of the collection `{address}` is not a text"), &checked.position));
            }
        };
        checked.operation = Some(operation);
    }
    if !raw.function {
        return Err(refuse(format!("{function}: the hook of the collection `{address}` is not a function"), &checked.position));
    }
    checked.collection = Some(collection);
    Ok(checked)
}

/// `attempts` as a whole number from 1 to `MAX_JOB_ATTEMPTS`.
fn job_attempts(attempts: f64) -> Option<u32> {
    (1..=MAX_JOB_ATTEMPTS).find(|whole| f64::from(*whole) == attempts)
}
