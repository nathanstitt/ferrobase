//! The registration table of the load of a server bundle (spec 6.1 and 7.2).
use std::{collections::BTreeMap, time::Duration};

use ferrobase_data::{
    CollectionName, FieldType, HookTable, OffboardPhase, Operation, PackageAccess, PackageGrants, PackageName, Schema,
    yjs::trigger_job_name,
};
use serde_json::Value;

use crate::channels::{
    ChannelEntry, ChannelRuleOf, ChannelRuleSpec, MAX_CHANNEL_MESSAGE_BYTES, MAX_CHANNEL_PUBLISH_PER_SECOND, RowAddressFault, RowCan,
    RuleUse, check_row_address,
};
use crate::error::RegistryRefusal;
use crate::error::escape_control;
use crate::listeners::{ListenerEntry, check_definition, check_grants};
use crate::registries::{
    Cardinality, Catalogue, MAX_REGISTRY_NAME_BYTES, MAX_REGISTRY_VALUE_BYTES, RegistryDecl, RegistryForm, registry_name_ok,
};
use crate::routes::{MAX_ROUTE_PATH_BYTES, RouteEntry, RouteMethod, RoutePattern, RouteTable};
use crate::rpc::{FunctionEntry, FunctionScope, MAX_FUNCTION_NAME_CHARS, function_name_ok};
use crate::{CronSpec, LoadError, StackMap};

/// The least `delayMs` of `yjs.onAppend` (spec 15.3).
pub const MIN_TRIGGER_DELAY_MS: u64 = 1_000;

/// The longest schedule text of `cron.schedule`, in bytes.
pub const MAX_CRON_SPEC_BYTES: usize = 256;

/// The largest number of attempts that `jobs.define` accepts.
pub const MAX_JOB_ATTEMPTS: u32 = 100;

/// The largest `concurrency` that `jobs.define` accepts.
pub const MAX_JOB_CONCURRENCY: u32 = 1000;

/// The largest number of registrations of one load. A load with more fails with `LoadError::Registration`.
pub const MAX_REGISTRATIONS: usize = 10_000;

/// The longest collection address of a registration, in bytes. The name rules of the schema set no length; a longer
/// address is refused before the runtime copies it.
pub const MAX_ADDRESS_BYTES: usize = 256;

/// The longest operation of a registration, in bytes (`create`, `update` and `delete` are shorter).
pub const MAX_OPERATION_BYTES: usize = 16;

/// The longest job name, in bytes. A job name matches `[a-z][a-z0-9_.:-]*`.
pub const MAX_JOB_NAME_BYTES: usize = 64;

/// The longest position of a registration, in bytes. A longer position is cut.
pub const MAX_POSITION_BYTES: usize = 512;

/// The first segments that a page pattern of `pages.frameAncestors` cannot have (ASCII case is ignored): the paths of
/// the API, of sync, of updates, of the build files and of the test routes are no page of the app.
pub const RESERVED_PAGE_SEGMENTS: [&str; 5] = ["api", "ws", "ota", "assets", "_test"];

/// The kind of a registration call of `ferrobase:server`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegistrationKind {
    /// `hooks.guard`.
    Guard,
    /// `hooks.before`.
    Before,
    /// `hooks.beforeCommit`.
    BeforeCommit,
    /// `hooks.beforeSeat`: a seat rule of the app. The data layer calls it before a write of `users` that gives a row a
    /// seat. It has no collection and no operation.
    Seat,
    /// `hooks.offboard` and `hooks.offboard.before`: the offboard hook of a package, which a user delete calls in its
    /// transaction (plan offboard, D3 and ruling C3). `operation` is `main` or `before`; it has no collection. At most one
    /// of each phase for each package.
    Offboard,
    /// `hooks.after`.
    After,
    /// `jobs.define`.
    Job,
    /// `routes.get`, `routes.post`, `routes.put`, `routes.patch` or `routes.delete`.
    Route,
    /// `cron.schedule`.
    Cron,
    /// The `up` or the `down` of a data step of a migration, which the entry of the build registers with the hidden
    /// function `__registerMigrationStep` (`job` is `<package>/<file stem>`; `operation` is `up` or `down`).
    MigrationStep,
    /// The seed of a package, which the entry of the build registers with the hidden function `__registerSeed` (plan 4d).
    /// Only `Pool::run_seed` calls it.
    Seed,
    /// `hooks.build`: the build hook of a package. It has no collection and no operation; at most one for each package.
    /// Only `Pool::run_build_hooks` calls it.
    Build,
    /// `registries.provide` (part 3c-1): `name` is the registry; a data entry has the JSON text of its value in `payload`
    /// and the fault that the JS half found in `spec`; a function entry has `function` true.
    Registry,
    /// `rpc.define` (plan 2d-1): `path` is the name `<package>.<name>` and `scope` the option `scope`.
    Rpc,
    /// `channels.define` (plan 2d-2): `path` is the name `<package>.<name>` and `payload` the JSON text of the rules and the
    /// options that `server_module.js` read; a function rule in it is the index of its `ChannelRule` registration.
    Channel,
    /// The function of a rule of `channels.define`, registered before the channel: `path` is the name of the channel and
    /// `operation` the use (`subscribe` or `publish`).
    ChannelRule,
    /// `listeners.define` (part 3c-2): `name` is the name `<package>.<name>`, `payload` the JSON text of the options
    /// (`port`, `maxLine`, `maxFrame`, `idleMs`, `closeReply`, `hasConnect`), and `function` true when `onFrame` is a
    /// function (plan 3c-2, ruling 10).
    Listener,
    /// `yjs.onAppend` (spec 2d section 15.3): `collection` is `<collection>.<field>` and `payload` the text of
    /// `delayMs`. Its function is a job of the package with the reserved name `yjs:<collection>.<field>` (ruling 18).
    YjsTrigger,
    /// `pages.frameAncestors`: `path` is the page pattern. The function gives the `frame-ancestors` sources of each page
    /// document whose path matches the pattern.
    FrameAncestors,
}

impl RegistrationKind {
    /// The kind of the name that `server_module.js` sends: `guard`, `before`, `beforeCommit`, `after`, `job`, `cron`,
    /// `route` or `migrationStep`.
    pub(crate) fn of_name(name: &str) -> Option<RegistrationKind> {
        match name {
            "route" => Some(RegistrationKind::Route),
            "migrationStep" => Some(RegistrationKind::MigrationStep),
            "seed" => Some(RegistrationKind::Seed),
            "build" => Some(RegistrationKind::Build),
            "guard" => Some(RegistrationKind::Guard),
            "before" => Some(RegistrationKind::Before),
            "beforeCommit" => Some(RegistrationKind::BeforeCommit),
            "seat" => Some(RegistrationKind::Seat),
            "offboard" => Some(RegistrationKind::Offboard),
            "after" => Some(RegistrationKind::After),
            "job" => Some(RegistrationKind::Job),
            "cron" => Some(RegistrationKind::Cron),
            "registry" => Some(RegistrationKind::Registry),
            "rpc" => Some(RegistrationKind::Rpc),
            "channel" => Some(RegistrationKind::Channel),
            "channelRule" => Some(RegistrationKind::ChannelRule),
            "listener" => Some(RegistrationKind::Listener),
            "yjsTrigger" => Some(RegistrationKind::YjsTrigger),
            "frameAncestors" => Some(RegistrationKind::FrameAncestors),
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
            RegistrationKind::Seat => "hooks.beforeSeat",
            RegistrationKind::Offboard => "hooks.offboard",
            RegistrationKind::After => "hooks.after",
            RegistrationKind::Job => "jobs.define",
            RegistrationKind::Cron => "cron.schedule",
            // A message of a route names its method (`routes.get`).
            RegistrationKind::Route => "routes",
            RegistrationKind::MigrationStep => "migration step",
            RegistrationKind::Seed => "seed",
            RegistrationKind::Build => "hooks.build",
            RegistrationKind::Registry => "registries.provide",
            RegistrationKind::Rpc => "rpc.define",
            RegistrationKind::Channel | RegistrationKind::ChannelRule => "channels.define",
            RegistrationKind::Listener => "listeners.define",
            RegistrationKind::YjsTrigger => "yjs.onAppend",
            RegistrationKind::FrameAncestors => "pages.frameAncestors",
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
    /// The package whose instance made the call. Rust sets it from the instance, never from a field of server code.
    pub package: PackageName,
    /// The registration function.
    pub kind: RegistrationKind,
    /// The collection argument of a hook; `None` for a job, or when the argument is not a text.
    pub collection: Option<String>,
    /// The operation argument of a guard, a `before` hook or an `after` hook; `None` when it is not a text.
    pub operation: Option<String>,
    /// The name of a job (of a schedule: the job that it runs); `None` for a hook, or when the argument is not a text.
    pub job: Option<String>,
    /// The name of a schedule of `cron.schedule`; `None` for any other kind, or when the argument is not a text.
    pub name: Option<String>,
    /// The five-field text of a schedule; `None` for any other kind, or when the argument is not a text.
    pub spec: Option<String>,
    /// The payload of a schedule as JSON text; `None` for any other kind.
    pub payload: Option<String>,
    /// The `attempts` option of a job: `None` when it is not given; NaN when it is not a number, or the options are
    /// not an object.
    pub attempts: Option<f64>,
    /// The `concurrency` option of a job, as `attempts`.
    pub concurrency: Option<f64>,
    /// The method of a route as `server_module.js` names it (`GET`); `None` for any other kind.
    pub method: Option<String>,
    /// The path pattern of a route; `None` for any other kind, or when the argument is not a text.
    pub path: Option<String>,
    /// The `public` option of a route: `None` when it is not given, 1 for true, 0 for false, NaN for a value that is not
    /// a boolean.
    pub public: Option<f64>,
    /// The `stream` option of a route, as `public`.
    pub stream: Option<f64>,
    /// The `scope` option of `rpc.define` as text: `None` when it is not given; a value that is not a text is sent as a
    /// text that is no scope, so that it is refused.
    pub scope: Option<String>,
    /// True when the handler is a function.
    pub function: bool,
    /// The position of the call in the bundle, as QuickJS gives it: `server/index.js:12:7`; at most
    /// [`MAX_POSITION_BYTES`], with its control characters escaped.
    pub position: String,
    /// The first argument (`collection`, `operation`, `job`, `name`, `spec`, `payload` or `path`) that is longer than its limit; it
    /// was not copied.
    pub too_long: Option<&'static str>,
}

/// One registration call of the entry module.
#[derive(Debug, Clone, PartialEq)]
pub struct Registration {
    /// The package of the registration.
    pub package: PackageName,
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
    /// The `concurrency` option of a job, when it is given: the most runs of this job name at one time.
    pub concurrency: Option<u32>,
    /// The schedule of a `cron.schedule` call.
    pub cron: Option<CronEntry>,
    /// The route of a `routes.*` call.
    pub route: Option<RouteEntry>,
    /// The function of a `rpc.define` call.
    pub rpc: Option<FunctionEntry>,
    /// The channel of a `channels.define` call.
    pub channel: Option<ChannelEntry>,
    /// The channel and the use of a function rule of a `channels.define` call.
    pub channel_rule: Option<ChannelRuleOf>,
    /// The registry of a `registries.provide` call.
    pub registry: Option<String>,
    /// The trigger of a `yjs.onAppend` call.
    pub trigger: Option<YjsTriggerEntry>,
    /// The page pattern of a `pages.frameAncestors` call: method `Get`, public, no stream.
    pub frame: Option<RouteEntry>,
    /// For a migration step: true for its `down`, false for its `up`. The key `<package>/<file stem>` is `job`.
    pub step_down: bool,
    /// The phase of an offboard hook; `None` for each other kind.
    pub offboard_phase: Option<OffboardPhase>,
    /// The index of the function in the runtime: the order of the call in the load.
    pub index: usize,
    /// "server/index.js:12:7", as QuickJS gives it; in the table of a pool, mapped through the source map of the
    /// bundle ("server/index.ts:5:1") when the map has the position.
    pub position: String,
    /// The fingerprint of an `after` hook (ruling B of g88): the hex SHA-256 of the source text of its function, which
    /// the server build adds to the `hooks.after` call (`ferrobase_build::fingerprint_after_hooks`). `None` for each other
    /// kind; the load refuses an `after` hook with none (`after_hook_fingerprint`).
    pub fingerprint: Option<String>,
}

/// The fingerprint of an `after` hook (ruling B of g88): `Registration::fingerprint`.
#[must_use]
pub fn after_fingerprint(registration: &Registration) -> Option<&str> {
    registration.fingerprint.as_deref()
}

/// True when `text` is a fingerprint: 64 lowercase hex digits.
fn is_fingerprint(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

/// One schedule of `cron.schedule`, checked.
#[derive(Debug, Clone, PartialEq)]
pub struct CronEntry {
    /// The name of the schedule, unique in the bundle.
    pub name: String,
    /// The parsed schedule.
    pub spec: CronSpec,
    /// The text of the schedule as the app wrote it.
    pub spec_text: String,
    /// The name of the job that a run enqueues; `jobs.define` defines it.
    pub job: String,
    /// The payload of that job as JSON text, at most `MAX_JOB_PAYLOAD` bytes.
    pub payload: String,
}

/// One trigger of `yjs.onAppend`, checked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct YjsTriggerEntry {
    /// The collection of the field, of the package of the registration.
    pub collection: CollectionName,
    /// The `yjs` field.
    pub field: String,
    /// The option `delayMs`; `None` for `yjs.appendDelayMs`.
    pub delay: Option<Duration>,
    /// The name of the job of the trigger.
    pub job_name: String,
}

/// One entry of a registry, as the bundle gave it.
#[derive(Debug, Clone, PartialEq)]
pub struct RegistryEntry {
    /// The index of the registration in `Registrations::all`: the order of the call in the load.
    pub index: usize,
    /// The package that gave the entry.
    pub package: PackageName,
    /// The checked value of a data entry; `None` for a function entry.
    pub value: Option<serde_json::Value>,
}

/// The registration table of a bundle, checked against the schema.
#[derive(Debug, Clone, PartialEq)]
pub struct Registrations {
    /// The routes of each package that registered one, for the match of a request below `/api/<package>`. Two packages
    /// with one pattern do not conflict.
    pub routes: BTreeMap<PackageName, RouteTable>,
    /// Each registration, in the order of the calls; `all[i].index == i`.
    pub all: Vec<Registration>,
    /// The hooks, as the write path consumes them.
    pub hooks: HookTable,
    /// The index of each job, by (package, name). The same name in two packages is two jobs.
    pub jobs: BTreeMap<(PackageName, String), usize>,
    /// The schedules, by (package, name). A schedule runs a job of its own package.
    pub cron: BTreeMap<(PackageName, String), CronEntry>,
    /// The data steps of migrations, by `<package>/<file stem>`: the index of the `up` and of the `down` (when it has one).
    pub migration_steps: BTreeMap<String, (usize, Option<usize>)>,
    /// The index of the seed of each package that has one.
    pub seeds: BTreeMap<PackageName, usize>,
    /// The index of the build hook of each package that has one.
    pub builds: BTreeMap<PackageName, usize>,
    /// The entries of each registry, in the order of the calls.
    pub registries: BTreeMap<String, Vec<RegistryEntry>>,
    /// The functions of `rpc.define`, by `<package>.<name>`.
    pub functions: BTreeMap<String, FunctionEntry>,
    /// The channels of `channels.define`, by `<package>.<name>`.
    pub channels: BTreeMap<String, ChannelEntry>,
    /// The listeners of `listeners.define`, by `<package>.<name>`.
    pub listeners: BTreeMap<String, ListenerEntry>,
    /// The triggers of `yjs.onAppend`, by (package, `<collection>.<field>`). Each one is in `jobs` too.
    pub yjs_triggers: BTreeMap<(PackageName, String), YjsTriggerEntry>,
    /// The page patterns of `pages.frameAncestors` of all packages, in one table: a page path is not below a package, so
    /// two patterns of one shape conflict, also in two packages.
    pub frames: RouteTable,
}

impl Registrations {
    /// Checks the raw table of a load against `schema` and `access`, with no registry and no grants. Several hooks for
    /// one collection and operation are permitted, in the order of their calls (spec 9.5). With no grants, each
    /// `listeners.define` is refused (`capability_missing`): use `check_with` for a table with listeners.
    ///
    /// # Errors
    ///
    /// As for `check_with`.
    pub fn check(raw: Vec<RawRegistration>, schema: &Schema, access: &PackageAccess) -> Result<Registrations, LoadError> {
        Registrations::check_with(raw, schema, None, &Catalogue::empty(), access, &PackageGrants::default())
    }

    /// The index of the job `name` of `package`. A name that two packages share is two jobs: each package finds its own.
    #[must_use]
    pub fn job_of(&self, package: &PackageName, name: &str) -> Option<usize> {
        self.jobs.get(&(package.clone(), name.to_string())).copied()
    }

    /// True when `jobs.define` of `package` defines the job `name`: a job that server code may enqueue and schedule. The
    /// job of a trigger is not one.
    #[must_use]
    pub fn defines(&self, package: &PackageName, name: &str) -> bool {
        self.job_of(package, name).and_then(|index| self.all.get(index)).is_some_and(|job| job.kind == RegistrationKind::Job)
    }

    /// The schedule `name` of `package`.
    #[must_use]
    pub fn cron_of(&self, package: &PackageName, name: &str) -> Option<&CronEntry> {
        self.cron.get(&(package.clone(), name.to_string()))
    }

    /// The package of the registration at `index`.
    #[must_use]
    pub fn package_of(&self, index: usize) -> Option<&PackageName> {
        self.all.get(index).map(|registration| &registration.package)
    }

    /// The index of the `after` hook of `package` for `collection` and `operation` that the reference (`ordinal`,
    /// `fingerprint`) of a stored run names (ruling 2 of g88): the hook at the place `ordinal` among the `after` hooks of
    /// that package for that pair, when its fingerprint is `fingerprint`; else the first of those hooks, in registration
    /// order, whose fingerprint is `fingerprint`. `None` when no hook of the package matches: the run never runs a hook of
    /// another package, of another pair or of another kind.
    #[must_use]
    pub fn after_of(
        &self,
        package: &PackageName,
        collection: &CollectionName,
        operation: Operation,
        ordinal: u32,
        fingerprint: &str,
    ) -> Option<usize> {
        let indexes = self.hooks.after.get(&(collection.clone(), operation))?;
        let own: Vec<usize> = indexes.iter().copied().filter(|&index| self.package_of(index) == Some(package)).collect();
        // Each `after` hook of a table has a fingerprint (the load refuses one with none).
        let matches = |index: &usize| self.all.get(*index).and_then(after_fingerprint) == Some(fingerprint);
        let at = usize::try_from(ordinal).ok().and_then(|ordinal| own.get(ordinal));
        at.filter(|index| matches(index)).or_else(|| own.iter().find(|index| matches(index))).copied()
    }

    /// The `after` hooks of the table as the writer reads them (ruling 4 of g88): for each collection and operation, a
    /// reference of each hook in registration order, with its ordinal among the hooks of its package for that pair.
    #[must_use]
    pub fn after_set(&self) -> ferrobase_data::AfterSet {
        let mut set = BTreeMap::new();
        for (pair, indexes) in &self.hooks.after {
            let mut ordinals: BTreeMap<&PackageName, u32> = BTreeMap::new();
            let mut refs = Vec::with_capacity(indexes.len());
            for &index in indexes {
                // The load refuses an `after` hook with no fingerprint (`add`), so each hook here has one.
                let Some((registration, fingerprint)) =
                    self.all.get(index).and_then(|registration| Some((registration, after_fingerprint(registration)?)))
                else {
                    continue;
                };
                let ordinal = ordinals.entry(&registration.package).or_insert(0);
                refs.push(ferrobase_data::HookRef {
                    package: registration.package.clone(),
                    ordinal: *ordinal,
                    fingerprint: fingerprint.to_string(),
                });
                *ordinal = ordinal.saturating_add(1);
            }
            set.insert(pair.clone(), refs);
        }
        ferrobase_data::AfterSet::new(set)
    }

    /// Checks the raw table of a load against `schema`, with each position mapped through `map`
    /// (`StackMap::map_position`), in the table and in an error, and the registries of `catalogue`: each
    /// `registries.provide` names a registry of it, a registry of cardinality `One` gets one entry from each package at
    /// most, and each data value passes the check of its registry. A hook or a registry entry of a package reaches only
    /// what `access` lets the package address (plan 4a-2, rulings 11 and 13).
    ///
    /// # Errors
    ///
    /// `LoadError::Registration` for the first registration with an argument longer than its limit, a collection that
    /// does not parse or that the schema does not have, a collection of a package that is not a peer
    /// (`collection_not_a_peer`), an operation that is not `create`, `update` or `delete`, a handler that is not a
    /// function, a job name that is not a text, does not match `[a-z][a-z0-9_.:-]*` or is given twice in one package,
    /// a data step of another package (`migration_step_package`), or `attempts` that is not a whole number from 1 to
    /// [`MAX_JOB_ATTEMPTS`]. Each text of server code in a message has its control characters escaped.
    /// `LoadError::Registry` for a refused registry entry. `LoadError::Registration` with the code `listener_definition`
    /// for a refused `listeners.define`, and with the code `capability_missing` for a listener whose package has no
    /// `listen` grant for it in `grants` (the grants of the bundle that loads; plan 3c-2, ruling 8).
    pub fn check_with(
        raw: Vec<RawRegistration>,
        schema: &Schema,
        map: Option<&StackMap>,
        catalogue: &Catalogue,
        access: &PackageAccess,
        grants: &PackageGrants,
    ) -> Result<Registrations, LoadError> {
        // A position is escaped already; a mapped one (a path of the map) is escaped here, one time.
        let raw = raw.into_iter().map(|registration| match map.map(|map| map.map_position(&registration.position)) {
            Some(mapped) if mapped != registration.position => {
                RawRegistration { position: escape_control(&mapped, MAX_POSITION_BYTES), ..registration }
            }
            _ => registration,
        });
        let mut table = Registrations {
            routes: BTreeMap::new(),
            all: Vec::with_capacity(raw.len()),
            hooks: HookTable::default(),
            jobs: BTreeMap::new(),
            cron: BTreeMap::new(),
            migration_steps: BTreeMap::new(),
            seeds: BTreeMap::new(),
            builds: BTreeMap::new(),
            registries: BTreeMap::new(),
            functions: BTreeMap::new(),
            channels: BTreeMap::new(),
            listeners: BTreeMap::new(),
            yjs_triggers: BTreeMap::new(),
            frames: RouteTable::default(),
        };
        for (index, registration) in raw.into_iter().enumerate() {
            if registration.kind == RegistrationKind::Listener {
                let entry = check_definition(&registration, index, &table.listeners)?;
                table.listeners.insert(entry.name.clone(), entry);
                table.all.push(registration_of(&registration, index, None));
            } else if registration.kind == RegistrationKind::Registry {
                match check_registry(registration, index, catalogue, access)? {
                    CheckedEntry::Given(checked, value) => table.add_registry(checked, value, catalogue)?,
                    // The registration keeps its place, so each index of `all` holds; no registry lists it.
                    CheckedEntry::Dropped(checked) => table.all.push(checked),
                }
            } else {
                let checked = check_one(registration, index, schema, access)?;
                table.add(checked)?;
            }
        }
        table.check_cron_jobs()?;
        table.check_audit(schema)?;
        table.check_channel_rules()?;
        if let Some((key, _)) = table.migration_steps.iter().find(|(_, (up, _))| *up == usize::MAX) {
            return Err(refuse(format!("the data step `{}` has a `down` and no `up`", shown(key)), ""));
        }
        // The grants come after the definitions, so that a refused definition names its own fault first.
        let mut in_order: Vec<&ListenerEntry> = table.listeners.values().collect();
        in_order.sort_by_key(|entry| entry.index);
        let position = |index: usize| table.all.get(index).map_or_default(|registration| registration.position.clone());
        check_grants(in_order.into_iter(), grants, position)?;
        Ok(table)
    }

    /// Each schedule names a job that `jobs.define` defines. The definition can come after the schedule in the entry
    /// module, so this runs after the last registration.
    fn check_cron_jobs(&self) -> Result<(), LoadError> {
        for registration in &self.all {
            let Some(entry) = &registration.cron else { continue };
            // The job of a trigger is not one of `jobs.define`: a schedule does not run it.
            if !self.defines(&registration.package, &entry.job) {
                return Err(refuse(
                    format!(
                        "cron.schedule: the schedule `{}` runs the job `{}`, which no jobs.define defines",
                        shown(&entry.name),
                        shown(&entry.job)
                    ),
                    &registration.position,
                ));
            }
        }
        Ok(())
    }

    /// The entries of the registry `ferrobase.audit`, checked against `schema` (the merged schema of the bundle, with the
    /// declared audit set of the Rust packages), in the order of the calls (design of the audit log, section 3.3). The
    /// value check of the registry saw their shape only: it has no schema and no package.
    fn check_audit(&self, schema: &Schema) -> Result<(), LoadError> {
        let Some(entries) = self.registries.get(crate::audit::AUDIT_REGISTRY) else { return Ok(()) };
        let mut set = schema.audit().declared();
        for entry in entries {
            let position = self.all.get(entry.index).map_or_default(|registration| registration.position.clone());
            let refused = |reason: String| {
                let message =
                    format!("registries.provide: the entry of the registry `{}` is refused: {reason}", crate::audit::AUDIT_REGISTRY);
                refuse_with(ferrobase_data::AUDIT_REGISTRATION, message, &position)
            };
            let Some(registration) = entry.value.as_ref().and_then(|value| crate::audit::registration_of(&entry.package, value)) else {
                return Err(refused("the value is not an entry of the registry".to_string()));
            };
            set.add(schema, &registration, true).map_err(|error| refused(error.reason))?;
        }
        Ok(())
    }

    /// Adds a checked entry of a registry, in the order of the calls. A second entry of a registry of one is refused.
    fn add_registry(&mut self, registration: Registration, value: Option<Value>, catalogue: &Catalogue) -> Result<(), LoadError> {
        let Some(name) = registration.registry.clone() else {
            return Err(refuse("registries.provide: the registration is not complete".to_string(), &registration.position));
        };
        let decl = catalogue.find(&name);
        let one = decl.is_some_and(|decl| decl.cardinality == Cardinality::One);
        let most = decl.map_or(0, |decl| usize::from(decl.max_entries));
        let entries = self.registries.entry(name.clone()).or_default();
        if one && entries.iter().any(|entry| entry.package == registration.package) {
            return Err(registry_refusal(
                RegistryRefusal::Conflict,
                format!(
                    "registries.provide: the registry `{name}` takes one entry for each package, and the package {} gives a second one",
                    registration.package
                ),
                &registration.position,
            ));
        }
        // The entries of a function registry are called one after the other, so their count bounds the time of one call.
        if entries.len() >= most {
            return Err(registry_refusal(
                RegistryRefusal::Conflict,
                format!("registries.provide: the registry `{name}` takes at most {most} entries, and the bundle gives more"),
                &registration.position,
            ));
        }
        entries.push(RegistryEntry { index: registration.index, package: registration.package.clone(), value });
        self.all.push(registration);
        Ok(())
    }

    /// True when the registration at `index` is the function of the rule `rule` of the channel `channel` of `package`.
    fn is_rule_of(&self, index: usize, package: &PackageName, channel: &str, rule: RuleUse) -> bool {
        self.all.get(index).is_some_and(|registration| {
            registration.kind == RegistrationKind::ChannelRule
                && registration.package == *package
                && registration.channel_rule.as_ref() == Some(&ChannelRuleOf { channel: channel.to_string(), rule })
        })
    }

    /// Each function of a channel rule is the rule of the one channel of its name: a function that no channel claims, or
    /// that its channel does not name, is a table that `server_module.js` did not make whole.
    fn check_channel_rules(&self) -> Result<(), LoadError> {
        for registration in &self.all {
            let Some(of) = &registration.channel_rule else { continue };
            let claimed = self.channels.get(&of.channel).and_then(|entry| entry.rule(of.rule))
                == Some(&ChannelRuleSpec::Function { index: registration.index });
            if !claimed {
                return Err(refuse(
                    format!(
                        "channels.define: the {} rule of `{}` is a function of no channel: the define of that channel did not end",
                        of.rule.as_str(),
                        shown(&of.channel)
                    ),
                    &registration.position,
                ));
            }
        }
        Ok(())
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
                // The build gives each call the hash of its function or stops (fix round 2 of Task 3 of g88): a hook with
                // no hash is code that no build made, and it would match no stored run.
                let Some(fingerprint) = after_fingerprint(&registration) else {
                    return Err(refuse_with(
                        "after_hook_fingerprint",
                        "after_hook_fingerprint: hooks.after: the call has no fingerprint of its function; call hooks.after(...) \
                         on the hooks import of ferrobase:server, as `import { hooks } from 'ferrobase:server'`"
                            .to_string(),
                        &registration.position,
                    ));
                };
                // One function on one key is one hook: two registrations of it would take the stored runs of each other.
                let pair = (collection.clone(), operation);
                let first = self
                    .hooks
                    .after
                    .get(&pair)
                    .into_iter()
                    .flatten()
                    .filter_map(|&other| self.all.get(other))
                    .find(|other| other.package == registration.package && after_fingerprint(other) == Some(fingerprint));
                if let Some(first) = first {
                    return Err(refuse_with(
                        "after_hook_duplicate",
                        format!(
                            "after_hook_duplicate: hooks.after: one function is registered two times for {} {} of the package {}, \
                             at {} and at {}; register it one time",
                            collection,
                            operation.as_str(),
                            registration.package,
                            first.position,
                            registration.position
                        ),
                        &registration.position,
                    ));
                }
                self.hooks.after.entry(pair).or_default().push(index);
            }
            (RegistrationKind::BeforeCommit, Some(collection), _, _) => self.hooks.before_commit.push((index, collection.clone())),
            // The seat rules run in the order of their registrations, and the first refusal wins.
            (RegistrationKind::Seat, _, _, _) => self.hooks.seat.push(index),
            (RegistrationKind::Offboard, _, _, _) => {
                let (hooks, function) = match registration.offboard_phase {
                    Some(OffboardPhase::Main) => (&mut self.hooks.offboard, "hooks.offboard"),
                    Some(OffboardPhase::Before) => (&mut self.hooks.offboard_before, "hooks.offboard.before"),
                    None => {
                        return Err(refuse("hooks.offboard: the registration is not complete".to_string(), &registration.position));
                    }
                };
                // One hook for each phase and package: the order of two hooks of one package would be the order of the
                // calls, which a reader of the code does not see.
                if hooks.insert(registration.package.clone(), index).is_some() {
                    return Err(refuse_with(
                        "offboard_twice",
                        format!("the package {} calls {function} twice", registration.package),
                        &registration.position,
                    ));
                }
            }
            (RegistrationKind::Job, _, _, Some(job)) => {
                if self.jobs.insert((registration.package.clone(), job.clone()), index).is_some() {
                    return Err(refuse(
                        format!("jobs.define: the job `{job}` is defined twice in the package {}", registration.package),
                        &registration.position,
                    ));
                }
            }
            (RegistrationKind::YjsTrigger, _, _, _) if registration.trigger.is_some() => {
                if let Some(entry) = &registration.trigger {
                    let field = format!("{}.{}", entry.collection, entry.field);
                    if self.yjs_triggers.insert((registration.package.clone(), field.clone()), entry.clone()).is_some() {
                        return Err(refuse_with(
                            "yjs_trigger_taken",
                            format!("yjs.onAppend: yjs_trigger_taken: the field `{field}` has a trigger already"),
                            &registration.position,
                        ));
                    }
                    self.jobs.insert((registration.package.clone(), entry.job_name.clone()), index);
                }
            }
            (RegistrationKind::MigrationStep, _, _, Some(key)) => {
                let slot = self.migration_steps.entry(key.clone()).or_insert((usize::MAX, None));
                let taken = if registration.step_down { slot.1.is_some() } else { slot.0 != usize::MAX };
                if taken {
                    return Err(refuse(format!("the data step `{}` is registered twice", shown(key)), &registration.position));
                }
                if registration.step_down {
                    slot.1 = Some(index);
                } else {
                    slot.0 = index;
                }
            }
            (RegistrationKind::Seed, _, _, _) => {
                if self.seeds.insert(registration.package.clone(), index).is_some() {
                    return Err(refuse_with(
                        "seed_twice",
                        format!("the package {} registers its seed twice", registration.package),
                        &registration.position,
                    ));
                }
            }
            (RegistrationKind::Build, _, _, _) => {
                if self.builds.insert(registration.package.clone(), index).is_some() {
                    return Err(refuse_with(
                        "build_twice",
                        format!("the package {} calls hooks.build twice", registration.package),
                        &registration.position,
                    ));
                }
            }
            (RegistrationKind::Route, _, _, _) if registration.route.is_some() => {
                if let Some(entry) = &registration.route {
                    self.routes
                        .entry(registration.package.clone())
                        .or_default()
                        .insert(entry.clone())
                        .map_err(|message| refuse(message, &registration.position))?;
                }
            }
            (RegistrationKind::Rpc, _, _, _) if registration.rpc.is_some() => {
                if let Some(entry) = &registration.rpc {
                    let name = entry.full_name();
                    if self.functions.insert(name.clone(), entry.clone()).is_some() {
                        return Err(refuse_with(
                            "rpc_name_taken",
                            format!("rpc.define: the function `{name}` is defined twice"),
                            &registration.position,
                        ));
                    }
                }
            }
            (RegistrationKind::FrameAncestors, _, _, _) if registration.frame.is_some() => {
                if let Some(entry) = &registration.frame
                    && let Err(held) = self.frames.insert_or_held(entry.clone())
                {
                    // The held entry is of a registration before this one: an index with no registration is a defect of the
                    // indexes, which must not show as a conflict with the package of this registration.
                    let Some(held_package) = self.all.get(held.index).map(|held| held.package.clone()) else {
                        return Err(refuse(
                            "pages.frameAncestors: the table of page patterns is not whole".to_string(),
                            &registration.position,
                        ));
                    };
                    return Err(refuse(
                        format!(
                            "frame_conflict: {} (package {held_package}) and {} (package {})",
                            shown(held.pattern.text()),
                            shown(entry.pattern.text()),
                            registration.package
                        ),
                        &registration.position,
                    ));
                }
            }
            // The channel that comes after it claims it, or the load is refused (`check_channel_rules`).
            (RegistrationKind::ChannelRule, _, _, _) if registration.channel_rule.is_some() => {}
            (RegistrationKind::Channel, _, _, _) if registration.channel.is_some() => {
                if let Some(entry) = &registration.channel {
                    let name = entry.full_name();
                    for rule in [RuleUse::Subscribe, RuleUse::Publish] {
                        if let Some(ChannelRuleSpec::Function { index }) = entry.rule(rule)
                            && !self.is_rule_of(*index, &registration.package, &name, rule)
                        {
                            return Err(refuse(
                                format!("{}: the registration is not complete", registration.kind.function_name()),
                                &registration.position,
                            ));
                        }
                    }
                    if self.channels.insert(name.clone(), entry.clone()).is_some() {
                        return Err(refuse_with(
                            "channel_name_taken",
                            format!("channels.define: the channel `{}` is defined twice", shown(&name)),
                            &registration.position,
                        ));
                    }
                }
            }
            (RegistrationKind::Cron, _, _, _) if registration.cron.is_some() => {
                if let Some(entry) = &registration.cron
                    && self.cron.insert((registration.package.clone(), entry.name.clone()), entry.clone()).is_some()
                {
                    return Err(refuse(
                        format!(
                            "cron.schedule: the schedule `{}` is defined twice in the package {}",
                            shown(&entry.name),
                            registration.package
                        ),
                        &registration.position,
                    ));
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

/// The error of a refused registration. `position` is escaped already (`RawRegistration::position`), and each text of
/// server code in `message` is escaped (`shown`).
fn refuse(message: String, position: &str) -> LoadError {
    refuse_with("registration", message, position)
}

/// As `refuse`, with the stable code `code`.
pub(crate) fn refuse_with(code: &'static str, message: String, position: &str) -> LoadError {
    LoadError::Registration { code, message, position: position.to_string() }
}

/// The error of a refused `registries.provide` call. `position` is escaped already, and each text of server code in
/// `message` is escaped (`shown`).
fn registry_refusal(refusal: RegistryRefusal, message: String, position: &str) -> LoadError {
    LoadError::Registry { refusal, message, position: position.to_string() }
}

/// A text of server code for a message: its control characters escaped.
pub(crate) fn shown(text: &str) -> String {
    escape_control(text, usize::MAX)
}

/// The checks of a `registries.provide` call, in the order of its arguments: the name, then the value. A name of the
/// catalogue is valid already; a name that is not in it is escaped in the message.
fn check_registry(raw: RawRegistration, index: usize, catalogue: &Catalogue, access: &PackageAccess) -> Result<CheckedEntry, LoadError> {
    let function = RegistrationKind::Registry.function_name();
    let unknown = |message: String| registry_refusal(RegistryRefusal::Unknown, message, &raw.position);
    let name = match (raw.too_long, &raw.name) {
        (Some("name"), _) => return Err(unknown(format!("{function}: the registry name is longer than {MAX_REGISTRY_NAME_BYTES} bytes"))),
        (_, Some(name)) => name.clone(),
        (_, None) => return Err(unknown(format!("{function}: the registry name is not a text"))),
    };
    // The first segment of a registry name is the package that owns it, when that package is installed.
    let owner = name.split('.').next().filter(|first| access.is_installed(first)).and_then(|first| PackageName::parse(first).ok());
    if owner.as_ref().is_some_and(|owner| !access.can_address(&raw.package, Some(owner))) {
        return Err(registry_refusal(
            RegistryRefusal::NotAPeer,
            format!(
                "{function}: the package {} gives an entry to the registry `{}`, a registry of a package that is not a peer of {}",
                raw.package,
                shown(&name),
                raw.package
            ),
            &raw.position,
        ));
    }
    let Some(decl) = catalogue.find(&name) else {
        let absent_peer = registry_name_ok(&name)
            && name.split('.').next().and_then(|first| PackageName::parse(first).ok()).is_some_and(|first| {
                !access.is_installed(first.as_str()) && access.peers(&raw.package).is_some_and(|peers| peers.optional.contains(&first))
            });
        if absent_peer {
            tracing::info!(
                event = "registry_peer_absent",
                package = %raw.package,
                registry = %name,
                "registry_peer_absent: the entry is dropped because its registry belongs to an optional peer that is not installed"
            );
            return Ok(CheckedEntry::Dropped(registration_of(&raw, index, Some(name))));
        }
        return Err(unknown(format!("{function}: the core declares no registry `{}`", shown(&name))));
    };
    let refused = |why: String| {
        registry_refusal(RegistryRefusal::Value, format!("{function}: the value of the registry `{name}` {why}"), &raw.position)
    };
    let value = match decl.form {
        RegistryForm::Function if raw.function => None,
        RegistryForm::Function => return Err(refused("is not a function: the registry takes a function".to_string())),
        RegistryForm::Data if raw.function => return Err(refused("is a function: the registry takes data".to_string())),
        RegistryForm::Data => Some(data_value(&raw, decl).map_err(refused)?),
    };
    Ok(CheckedEntry::Given(registration_of(&raw, index, Some(name)), value))
}

/// What the checks make of a `registries.provide` call.
enum CheckedEntry {
    /// An entry of a registry of the catalogue, with its checked value (`None` for a function).
    Given(Registration, Option<Value>),
    /// An entry of a registry of an optional peer that is not installed.
    Dropped(Registration),
}

/// The registration of a `registries.provide` call or of a `listeners.define` call: the kind of `raw`, with no field of
/// another kind. A listener has its checked definition in `Registrations::listeners`.
fn registration_of(raw: &RawRegistration, index: usize, registry: Option<String>) -> Registration {
    Registration {
        package: raw.package.clone(),
        kind: raw.kind,
        collection: None,
        operation: None,
        job: None,
        attempts: None,
        concurrency: None,
        cron: None,
        route: None,
        rpc: None,
        channel: None,
        channel_rule: None,
        registry,
        trigger: None,
        frame: None,
        step_down: false,
        offboard_phase: None,
        index,
        position: raw.position.clone(),
        fingerprint: None,
    }
}

/// The value of a data entry: its JSON text, parsed again (Rust trusts no text of the JS half) and checked.
fn data_value(raw: &RawRegistration, decl: &RegistryDecl) -> Result<Value, String> {
    match raw.too_long {
        Some("payload") => return Err(format!("is longer than {MAX_REGISTRY_VALUE_BYTES} bytes of JSON")),
        Some(_) => return Err("is not JSON".to_string()),
        None => {}
    }
    if let Some(fault) = &raw.spec {
        return Err(format!("is not JSON: {}", shown(fault)));
    }
    let Some(text) = &raw.payload else {
        return Err("is not JSON".to_string());
    };
    let value: Value = ferrobase_json::from_str(text).map_err(|_| "is not JSON".to_string())?;
    (decl.check)(&value).map_err(|fault| format!("is not valid at `{}`: {}", shown(&fault.path), shown(&fault.why)))?;
    Ok(value)
}

/// True when `name` matches `[a-z][a-z0-9_.:-]*` and has at most `MAX_JOB_NAME_BYTES`.
#[must_use]
pub fn job_name_ok(name: &str) -> bool {
    let mut characters = name.chars();
    name.len() <= MAX_JOB_NAME_BYTES
        && matches!(characters.next(), Some('a'..='z'))
        && characters.all(|c| matches!(c, 'a'..='z' | '0'..='9' | '_' | '.' | ':' | '-'))
}

/// The checks of one registration, in the order of its arguments.
fn check_one(raw: RawRegistration, index: usize, schema: &Schema, access: &PackageAccess) -> Result<Registration, LoadError> {
    let function = match raw.method.as_deref() {
        Some(method) if raw.kind == RegistrationKind::Route => format!("routes.{}", method.to_ascii_lowercase()),
        _ if raw.kind == RegistrationKind::Offboard && raw.operation.as_deref() == Some("before") => "hooks.offboard.before".to_string(),
        _ => raw.kind.function_name().to_string(),
    };
    let function = function.as_str();
    let position = raw.position.clone();
    let mut checked = Registration {
        package: raw.package.clone(),
        kind: raw.kind,
        collection: None,
        operation: None,
        job: None,
        attempts: None,
        concurrency: None,
        cron: None,
        route: None,
        rpc: None,
        channel: None,
        channel_rule: None,
        registry: None,
        trigger: None,
        frame: None,
        step_down: false,
        offboard_phase: None,
        index,
        position,
        // `hooks.after` carries the hash that the build gave it in the `name` field (`server_module.js`). Rust checks it
        // again: a text that is no hash is no fingerprint.
        fingerprint: raw.name.as_deref().filter(|name| raw.kind == RegistrationKind::After && is_fingerprint(name)).map(String::from),
    };
    if let Some(argument) = raw.too_long {
        let (name, limit) = match argument {
            "job" if raw.kind == RegistrationKind::MigrationStep => ("data step key", MAX_ADDRESS_BYTES),
            "collection" => ("collection", MAX_ADDRESS_BYTES),
            "operation" if raw.kind == RegistrationKind::ChannelRule => ("rule", MAX_OPERATION_BYTES),
            "operation" => ("operation", MAX_OPERATION_BYTES),
            "name" => ("schedule name", MAX_JOB_NAME_BYTES),
            "spec" => ("schedule", MAX_CRON_SPEC_BYTES),
            "payload" if raw.kind == RegistrationKind::Channel => ("options", ferrobase_data::MAX_JOB_PAYLOAD),
            "payload" => ("payload", ferrobase_data::MAX_JOB_PAYLOAD),
            "path" if matches!(raw.kind, RegistrationKind::Rpc | RegistrationKind::Channel | RegistrationKind::ChannelRule) => {
                ("name", MAX_ADDRESS_BYTES)
            }
            "path" => ("path", MAX_ROUTE_PATH_BYTES),
            "scope" => ("scope", MAX_OPERATION_BYTES),
            _ => ("job name", MAX_JOB_NAME_BYTES),
        };
        return Err(refuse(format!("{function}: the {name} is longer than {limit} bytes"), &checked.position));
    }
    if raw.kind == RegistrationKind::MigrationStep {
        let Some(key) = raw.job.filter(|key| key.contains('/') && !key.chars().any(char::is_control)) else {
            return Err(refuse(format!("{function}: the key is not `<package>/<file>`"), &checked.position));
        };
        // The key names a step of the package that registers it: a package cannot run a step of another one.
        if !key.starts_with(&format!("{}/", raw.package)) {
            return Err(refuse_with(
                "migration_step_package",
                format!(
                    "{function}: the data step `{}` is registered by the package {}, whose steps start with `{}/`",
                    shown(&key),
                    raw.package,
                    raw.package
                ),
                &checked.position,
            ));
        }
        checked.step_down = match raw.operation.as_deref() {
            Some("up") => false,
            Some("down") => true,
            _ => return Err(refuse(format!("{function}: `{}` is not `up` or `down`", shown(&key)), &checked.position)),
        };
        if !raw.function {
            return Err(refuse(
                format!("{function}: the `{}` of the data step `{}` is not a function", checked_name(checked.step_down), shown(&key)),
                &checked.position,
            ));
        }
        checked.job = Some(key);
        return Ok(checked);
    }
    if raw.kind == RegistrationKind::Seed {
        if !raw.function {
            return Err(refuse(format!("{function}: the seed is not a function"), &checked.position));
        }
        return Ok(checked);
    }
    if raw.kind == RegistrationKind::Build {
        if !raw.function {
            return Err(refuse(format!("{function}: the build hook is not a function"), &checked.position));
        }
        return Ok(checked);
    }
    if raw.kind == RegistrationKind::Seat {
        if !raw.function {
            return Err(refuse(format!("{function}: the seat rule is not a function"), &checked.position));
        }
        return Ok(checked);
    }
    if raw.kind == RegistrationKind::YjsTrigger {
        checked.trigger = Some(check_trigger(&raw, schema, function, &checked.position)?);
        return Ok(checked);
    }
    if raw.kind == RegistrationKind::Offboard {
        checked.offboard_phase = match raw.operation.as_deref() {
            Some("main") => Some(OffboardPhase::Main),
            Some("before") => Some(OffboardPhase::Before),
            _ => return Err(refuse(format!("{function}: the phase is not `main` or `before`"), &checked.position)),
        };
        if !raw.function {
            return Err(refuse(format!("{function}: the offboard hook is not a function"), &checked.position));
        }
        return Ok(checked);
    }
    if raw.kind == RegistrationKind::Route {
        checked.route = Some(check_route(&raw, index, function, &checked.position)?);
        return Ok(checked);
    }
    if raw.kind == RegistrationKind::FrameAncestors {
        checked.frame = Some(check_frame(&raw, index, function, &checked.position)?);
        return Ok(checked);
    }
    if raw.kind == RegistrationKind::Rpc {
        checked.rpc = Some(check_rpc(&raw, index, function, &checked.position)?);
        return Ok(checked);
    }
    if raw.kind == RegistrationKind::ChannelRule {
        checked.channel_rule = Some(check_channel_rule(&raw, function, &checked.position)?);
        return Ok(checked);
    }
    if raw.kind == RegistrationKind::Channel {
        checked.channel = Some(check_channel(&raw, schema, access, function, &checked.position)?);
        return Ok(checked);
    }
    if raw.kind == RegistrationKind::Cron {
        checked.cron = Some(check_cron(&raw.name, &raw.spec, &raw.job, &raw.payload, function, &checked.position)?);
        return Ok(checked);
    }
    if raw.kind == RegistrationKind::Job {
        let Some(job) = raw.job else {
            return Err(refuse(format!("{function}: the job name is not a text"), &checked.position));
        };
        if !job_name_ok(&job) {
            return Err(refuse(
                format!(
                    "{function}: the job name `{}` is not valid: use 1 to {MAX_JOB_NAME_BYTES} characters of `[a-z][a-z0-9_.:-]*`",
                    shown(&job)
                ),
                &checked.position,
            ));
        }
        checked.attempts = match raw.attempts {
            None => None,
            Some(attempts) => Some(whole_from_one(attempts, MAX_JOB_ATTEMPTS).ok_or_else(|| {
                refuse(
                    format!("{function}: the attempts of the job `{job}` must be a whole number from 1 to {MAX_JOB_ATTEMPTS}"),
                    &checked.position,
                )
            })?),
        };
        checked.concurrency = match raw.concurrency {
            None => None,
            Some(concurrency) => Some(whole_from_one(concurrency, MAX_JOB_CONCURRENCY).ok_or_else(|| {
                refuse(
                    format!("{function}: the concurrency of the job `{job}` must be a whole number from 1 to {MAX_JOB_CONCURRENCY}"),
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
    let parsed = CollectionName::parse(&address).ok();
    // A collection of a package that is not installed does not exist: the same code as the record API gives.
    if let Some(owner) = parsed.as_ref().and_then(CollectionName::package)
        && !access.is_installed(owner.as_str())
    {
        return Err(refuse_with(
            "unknown_collection",
            format!("{function}: the collection `{}` does not exist in the schema", shown(&address)),
            &checked.position,
        ));
    }
    // The peer check comes before the schema is asked: a package learns nothing about a collection that it cannot
    // address, not even that it does not exist.
    if let Some(collection) = &parsed
        && !access.can_address(&raw.package, collection.package())
    {
        return Err(refuse_with(
            "collection_not_a_peer",
            format!(
                "{function} of the package {} names {}, a collection of a package that is not a peer of {}",
                raw.package,
                shown(&address),
                raw.package
            ),
            &checked.position,
        ));
    }
    let collection = parsed.filter(|collection| schema.collections.contains_key(collection)).ok_or_else(|| {
        refuse(format!("{function}: the collection `{}` does not exist in the schema", shown(&address)), &checked.position)
    })?;
    let address = shown(&address);
    if raw.kind.has_operation() {
        let operation = match raw.operation.as_deref() {
            Some("create") => Operation::Create,
            Some("update") => Operation::Update,
            Some("delete") => Operation::Delete,
            Some(other) => {
                return Err(refuse(
                    format!(
                        "{function}: `{}` of the collection `{address}` is not an operation: use `create`, `update` or `delete`",
                        shown(other)
                    ),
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

fn checked_name(down: bool) -> &'static str {
    if down { "down" } else { "up" }
}

/// The collection and the field of `address` (`<package>/<collection>.<field>`) when it is a `yjs` field of `package`.
#[must_use]
pub fn yjs_field_of(schema: &Schema, package: &PackageName, address: &str) -> Option<(CollectionName, String)> {
    let (collection, field) = address.rsplit_once('.')?;
    let collection = CollectionName::parse(collection).ok().filter(|found| found.package() == Some(package))?;
    let found = schema.collections.get(&collection)?.fields.get(field)?;
    matches!(found.field_type, FieldType::Yjs(_)).then(|| (collection, field.to_string()))
}

/// The checks of a `yjs.onAppend` call: a `yjs` field of the calling package (ruling 70: the call takes the one
/// trigger slot of the field, so no other package takes it), a `delayMs` of at least 1,000 and a function.
fn check_trigger(raw: &RawRegistration, schema: &Schema, function: &str, position: &str) -> Result<YjsTriggerEntry, LoadError> {
    let address = raw.collection.as_deref().unwrap_or_default();
    let Some((collection, field)) = yjs_field_of(schema, &raw.package, address) else {
        return Err(refuse(format!("{function}: `{}` is not a `yjs` field of the package {}", shown(address), raw.package), position));
    };
    let delay =
        match raw.payload.as_deref() {
            None => None,
            Some(text) => Some(text.parse().ok().filter(|ms| *ms >= MIN_TRIGGER_DELAY_MS).map(Duration::from_millis).ok_or_else(|| {
                refuse(format!("{function}: delayMs must be a whole number of at least {MIN_TRIGGER_DELAY_MS}"), position)
            })?),
        };
    if !raw.function {
        return Err(refuse(format!("{function}: the handler of `{}` is not a function", shown(address)), position));
    }
    let job_name = trigger_job_name(&collection, &field);
    Ok(YjsTriggerEntry { collection, field, delay, job_name })
}

/// The checks of a `cron.schedule` call, in the order of its arguments: the name, the schedule, the job, the payload.
fn check_cron(
    name: &Option<String>,
    spec: &Option<String>,
    job: &Option<String>,
    payload: &Option<String>,
    function: &str,
    position: &str,
) -> Result<CronEntry, LoadError> {
    let Some(name) = name else {
        return Err(refuse(format!("{function}: the schedule name is not a text"), position));
    };
    if !job_name_ok(name) {
        return Err(refuse(
            format!(
                "{function}: the schedule name `{}` is not valid: use 1 to {MAX_JOB_NAME_BYTES} characters of `[a-z][a-z0-9_.:-]*`",
                shown(name)
            ),
            position,
        ));
    }
    let Some(spec_text) = spec else {
        return Err(refuse(format!("{function}: the schedule `{name}` has a schedule that is not a text"), position));
    };
    let parsed = CronSpec::parse(spec_text)
        .map_err(|error| refuse(format!("{function}: the schedule `{name}` has the schedule `{}`: {error}", shown(spec_text)), position))?;
    let Some(job) = job else {
        return Err(refuse(format!("{function}: the job name of the schedule `{name}` is not a text"), position));
    };
    let payload = payload.as_deref().unwrap_or("null");
    if payload.len() > ferrobase_data::MAX_JOB_PAYLOAD || ferrobase_json::from_str::<serde_json::Value>(payload).is_err() {
        return Err(refuse(
            format!("{function}: the payload of the schedule `{name}` must be JSON of at most {} bytes", ferrobase_data::MAX_JOB_PAYLOAD),
            position,
        ));
    }
    Ok(CronEntry { name: name.clone(), spec: parsed, spec_text: spec_text.clone(), job: job.clone(), payload: payload.to_string() })
}

/// The checks of a `routes.*` call, in the order of its arguments: the path, the options, the function.
fn check_route(raw: &RawRegistration, index: usize, function: &str, position: &str) -> Result<RouteEntry, LoadError> {
    let Some(method) = raw.method.as_deref().and_then(RouteMethod::of_name) else {
        return Err(refuse(format!("{function}: the registration is not complete"), position));
    };
    let Some(path) = &raw.path else {
        return Err(refuse(format!("{function}: the path is not a text"), position));
    };
    let pattern = RoutePattern::parse(path)
        .map_err(|error| refuse(format!("{function}: the path `{}` is not valid: {error}", shown(path)), position))?;
    let public = route_flag(raw.public, "public", function, position)?;
    let stream = route_flag(raw.stream, "stream", function, position)?;
    if !raw.function {
        return Err(refuse(
            format!("{function}: the function of the route `{} {}` is not a function", method.as_str(), pattern.text()),
            position,
        ));
    }
    Ok(RouteEntry { method, pattern, public, stream, index })
}

/// The checks of a `pages.frameAncestors` call, in the order of its arguments: the pattern, then the function. A pattern
/// has no `*name` segment, so a sub-path never matches it, and its first segment is not a reserved one
/// (`RESERVED_PAGE_SEGMENTS`), so it cannot name a path of the server.
fn check_frame(raw: &RawRegistration, index: usize, function: &str, position: &str) -> Result<RouteEntry, LoadError> {
    let Some(path) = &raw.path else {
        return Err(refuse(format!("{function}: the path is not a text"), position));
    };
    let pattern = RoutePattern::parse(path)
        .map_err(|error| refuse(format!("{function}: the path `{}` is not valid: {error}", shown(path)), position))?;
    if path == "/" {
        return Err(refuse(format!("{function}: the path `/` is the app index, which cannot be framed"), position));
    }
    if pattern.has_rest() {
        return Err(refuse(
            format!("{function}: the path `{}` is not valid: a page pattern has no `*name` segment", shown(path)),
            position,
        ));
    }
    if pattern.first_segment().is_some_and(|first| RESERVED_PAGE_SEGMENTS.iter().any(|reserved| first.eq_ignore_ascii_case(reserved))) {
        return Err(refuse(
            format!("{function}: the path `{}` is reserved: its first segment is api, ws, ota, assets or _test", shown(path)),
            position,
        ));
    }
    if !raw.function {
        return Err(refuse(format!("{function}: the function of `{}` is not a function", shown(path)), position));
    }
    Ok(RouteEntry { method: RouteMethod::Get, pattern, public: true, stream: false, index })
}

/// The checks of a `rpc.define` call, in the order of its arguments: the name, the function, the scope. The package part of
/// the name must be the package of the module that called (spec 8.1), whatever the text says.
fn check_rpc(raw: &RawRegistration, index: usize, function: &str, position: &str) -> Result<FunctionEntry, LoadError> {
    let Some(name) = &raw.path else {
        return Err(refuse(format!("{function}: the name is not a text"), position));
    };
    let Some((package, short)) = name.split_once('.') else {
        return Err(refuse(format!("{function}: the name `{}` is not `<package>.<name>`", shown(name)), position));
    };
    if !function_name_ok(short) {
        return Err(refuse(
            format!(
                "{function}: the name `{}` is not valid: the part after the dot is 1 to {MAX_FUNCTION_NAME_CHARS} characters of `[a-z][a-zA-Z0-9]*`",
                shown(name)
            ),
            position,
        ));
    }
    if package != raw.package.as_str() {
        return Err(refuse_with(
            "rpc_name_package",
            format!("{function}: the name `{}` must start with `{}.`, the package of the module that defines it", shown(name), raw.package),
            position,
        ));
    }
    if !raw.function {
        return Err(refuse(format!("{function}: the function `{}` is not a function", shown(name)), position));
    }
    let scope = match raw.scope.as_deref() {
        None | Some("write") => FunctionScope::Write,
        Some("read") => FunctionScope::Read,
        Some(other) => {
            return Err(refuse(
                format!("{function}: the scope `{}` of `{}` is not `read` or `write`", shown(other), shown(name)),
                position,
            ));
        }
    };
    Ok(FunctionEntry { package: raw.package.clone(), name: short.to_string(), scope, index })
}

/// The name of a `channels.define` call, checked as the name of `rpc.define` (spec 9.1 and 8.1): `<package>.<name>`, the
/// package of the module and a short name of `[a-z][a-zA-Z0-9]{0,63}`. Gives the short name.
fn channel_name(raw: &RawRegistration, function: &str, position: &str) -> Result<String, LoadError> {
    let Some(name) = &raw.path else {
        return Err(refuse(format!("{function}: the name is not a text"), position));
    };
    let Some((package, short)) = name.split_once('.') else {
        return Err(refuse(format!("{function}: the name `{}` is not `<package>.<name>`", shown(name)), position));
    };
    if !function_name_ok(short) {
        return Err(refuse(
            format!(
                "{function}: the name `{}` is not valid: the part after the dot is 1 to {MAX_FUNCTION_NAME_CHARS} characters of `[a-z][a-zA-Z0-9]*`",
                shown(name)
            ),
            position,
        ));
    }
    if package != raw.package.as_str() {
        return Err(refuse_with(
            "channel_name_package",
            format!("{function}: the name `{}` must start with `{}.`, the package of the module that defines it", shown(name), raw.package),
            position,
        ));
    }
    Ok(short.to_string())
}

/// The checks of the function of a rule of `channels.define`: the name of its channel, its use, and that it is a function.
/// The channel that comes after it claims it (`Registrations::add`).
fn check_channel_rule(raw: &RawRegistration, function: &str, position: &str) -> Result<ChannelRuleOf, LoadError> {
    let short = channel_name(raw, function, position)?;
    let rule = match raw.operation.as_deref() {
        Some("subscribe") => RuleUse::Subscribe,
        Some("publish") => RuleUse::Publish,
        _ => return Err(refuse(format!("{function}: the registration is not complete"), position)),
    };
    if !raw.function {
        return Err(refuse(format!("{function}: the registration is not complete"), position));
    }
    Ok(ChannelRuleOf { channel: format!("{}.{short}", raw.package), rule })
}

/// The checks of a `channels.define` call: the name, then the options that `server_module.js` sent as JSON text (Rust
/// trusts no text of the JS half): `subscribe` (required), `publish`, `maxBytes` (1 to 65,536) and `publishPerSecond` (1 to
/// 50). A `row` rule names a collection of the schema that the package can address (ruling 11).
fn check_channel(
    raw: &RawRegistration,
    schema: &Schema,
    access: &PackageAccess,
    function: &str,
    position: &str,
) -> Result<ChannelEntry, LoadError> {
    let short = channel_name(raw, function, position)?;
    let full = format!("{}.{short}", raw.package);
    let options = raw.payload.as_deref().and_then(|text| ferrobase_json::from_str::<Value>(text).ok());
    let Some(Value::Object(options)) = options else {
        return Err(refuse(format!("{function}: the registration of `{full}` is not complete"), position));
    };
    // A key that is not an option is a typo of the author: a load error, not a silent default.
    if let Some(key) = unknown_key(&options, &["subscribe", "publish", "maxBytes", "publishPerSecond"]) {
        return Err(refuse(
            format!(
                "{function}: `{}` is not an option of `{full}`: use `subscribe`, `publish`, `maxBytes` or `publishPerSecond`",
                shown(&key)
            ),
            position,
        ));
    }
    let context = ChannelCheck { raw, schema, access, full: &full, function, position };
    let rule_of = |use_of: RuleUse, value: &Value| channel_rule_spec(&context, use_of, value);
    let subscribe = match options.get("subscribe") {
        Some(value) => rule_of(RuleUse::Subscribe, value)?,
        None => return Err(refuse(format!("{function}: the channel `{full}` has no `subscribe` rule"), position)),
    };
    let publish = options.get("publish").map(|value| rule_of(RuleUse::Publish, value)).transpose()?;
    let bounded = |key: &str, most: u64| -> Result<Option<u64>, LoadError> {
        match options.get(key) {
            None => Ok(None),
            Some(value) => match value.as_u64().filter(|number| (1..=most).contains(number)) {
                Some(number) => Ok(Some(number)),
                None => {
                    Err(refuse(format!("{function}: the option `{key}` of `{full}` must be a whole number from 1 to {most}"), position))
                }
            },
        }
    };
    let max_bytes = bounded("maxBytes", MAX_CHANNEL_MESSAGE_BYTES as u64)?.and_then(|number| usize::try_from(number).ok());
    let publish_per_second =
        bounded("publishPerSecond", u64::from(MAX_CHANNEL_PUBLISH_PER_SECOND))?.and_then(|number| u32::try_from(number).ok());
    Ok(ChannelEntry { package: raw.package.clone(), name: short, subscribe, publish, max_bytes, publish_per_second })
}

/// The first key of the JSON object of `server_module.js` that is not in `known`. The JS half names an unknown key of
/// server code in the key `unknown`; each other key that is not known is a table that the JS half did not make.
fn unknown_key(object: &serde_json::Map<String, Value>, known: &[&str]) -> Option<String> {
    if let Some(named) = object.get("unknown") {
        return Some(named.as_str().map_or_else(|| "<not text>".to_string(), str::to_string));
    }
    object.keys().find(|key| !known.contains(&key.as_str())).cloned()
}

/// What the check of one rule of a `channels.define` call reads: the call, the schema and the access of the load, the full
/// name of the channel, and the function name and the position for a message.
struct ChannelCheck<'a> {
    raw: &'a RawRegistration,
    schema: &'a Schema,
    access: &'a PackageAccess,
    full: &'a str,
    function: &'a str,
    position: &'a str,
}

/// One rule of a `channels.define` call, from the JSON that `server_module.js` made of it: the text `signedIn`, `{ row,
/// can }`, or `{ function }` with the index of the registration of the function.
fn channel_rule_spec(context: &ChannelCheck<'_>, use_of: RuleUse, value: &Value) -> Result<ChannelRuleSpec, LoadError> {
    let ChannelCheck { raw, schema, access, full, function, position } = *context;
    let what = format!("the {} rule of `{full}`", use_of.as_str());
    let object = match value {
        Value::String(text) if text == "signedIn" => return Ok(ChannelRuleSpec::SignedIn),
        Value::String(text) => {
            return Err(refuse(
                format!("{function}: {what} is `{}`: use `signedIn`, `{{ row, can }}` or a function", shown(text)),
                position,
            ));
        }
        Value::Object(object) => object,
        _ => return Err(refuse(format!("{function}: {what} is not `signedIn`, `{{ row, can }}` or a function"), position)),
    };
    if let Some(index) = object.get("function") {
        let index = index.as_u64().and_then(|index| usize::try_from(index).ok()).filter(|_| object.len() == 1);
        return match index {
            Some(index) => Ok(ChannelRuleSpec::Function { index }),
            None => Err(refuse(format!("{function}: the registration of `{full}` is not complete"), position)),
        };
    }
    if let Some(key) = unknown_key(object, &["row", "can"]) {
        return Err(refuse(format!("{function}: `{}` is not a key of {what}: use `row` and `can`", shown(&key)), position));
    }
    let Some(address) = object.get("row").and_then(Value::as_str) else {
        return Err(refuse(format!("{function}: the `row` of {what} is not a text"), position));
    };
    // As for a hook: a package learns nothing about a collection that it cannot address, not even that it does not exist.
    let collection = match check_row_address(&raw.package, address, schema, access) {
        Ok(collection) => collection,
        Err(RowAddressFault::Missing) => {
            return Err(refuse(
                format!("{function}: the collection `{}` of {what} does not exist in the schema", shown(address)),
                position,
            ));
        }
        Err(RowAddressFault::NotAPeer) => {
            return Err(refuse_with(
                "collection_not_a_peer",
                format!("{function}: {what} names {}, a collection of a package that is not a peer of {}", shown(address), raw.package),
                position,
            ));
        }
    };
    let can = match object.get("can").and_then(Value::as_str) {
        Some("read") => RowCan::Read,
        Some("update") => RowCan::Update,
        Some(other) => {
            return Err(refuse(format!("{function}: the `can` of {what} is `{}`: use `read` or `update`", shown(other)), position));
        }
        None => return Err(refuse(format!("{function}: the `can` of {what} is not `read` or `update`"), position)),
    };
    Ok(ChannelRuleSpec::Row { collection, can })
}

/// An option of a route: not given is false; 1 and 0 are the booleans; anything else is refused.
fn route_flag(flag: Option<f64>, name: &str, function: &str, position: &str) -> Result<bool, LoadError> {
    match flag {
        None => Ok(false),
        Some(value) if value.to_bits() == 1.0_f64.to_bits() => Ok(true),
        Some(value) if value.to_bits() == 0.0_f64.to_bits() => Ok(false),
        Some(_) => Err(refuse(format!("{function}: the option `{name}` must be a boolean"), position)),
    }
}

/// `value` as a whole number from 1 to `max`.
fn whole_from_one(value: f64, max: u32) -> Option<u32> {
    (1..=max).find(|whole| f64::from(*whole) == value)
}
