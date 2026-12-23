//! The registration table by package (plan 4a-2, Task 3, a security task): a hook and a registry entry reach only a
//! package that is a peer, a job and a schedule belong to their package, a data step belongs to the package of its key,
//! `One` means one entry for each package, and a registry result names its package.
//!
//! Test rules: no sleep, no poll, no time bound, no random input; `HANG_GUARD` is a failure path only; log lines are
//! read with `ferrobase_testlog::capture`.
use crate::support;

use std::sync::Arc;
use std::time::Duration;

use ferrobase_data::{CollectionName, HookError, Operation, PackageAccess, PackageName, Peers, Schema};
use ferrobase_js::registries::test_registries;
use ferrobase_js::{
    Bundle, BundleModule, BundlePackage, Cardinality, Catalogue, EntryOutcome, LoadError, Pool, PoolSettings, Registrations,
    RegistryAnswer, RegistryDecl, RegistryForm, RegistryRefusal, RegistryValue, RuntimeSettings, RuntimeThread, ValueFault,
};
use serde_json::{Value, json};
use support::{CallUntil, HANG_GUARD, MemoryTx, TestTimer, far, guard_at, note, pool_schema, pool_settings, shared_settings};

fn name(text: &str) -> PackageName {
    PackageName::parse(text).unwrap()
}

fn peers(required: &[&str], optional: &[&str]) -> Peers {
    Peers { required: required.iter().map(|peer| name(peer)).collect(), optional: optional.iter().map(|peer| name(peer)).collect() }
}

/// The access of the packages `sets`, each with its peers.
fn access(sets: &[(&str, Peers)]) -> PackageAccess {
    PackageAccess::new(sets.iter().map(|(package, peers)| (name(package), peers.clone())).collect())
}

/// A bundle of the packages `entries` (the bundle order), each with the text of its entry module.
fn bundle(entries: &[(&str, &str)], access: PackageAccess) -> Bundle {
    Bundle {
        modules: entries
            .iter()
            .map(|(package, code)| BundleModule { name: format!("server/{package}.js"), code: (*code).to_string(), map: None })
            .collect(),
        packages: entries
            .iter()
            .map(|(package, _)| BundlePackage { package: name(package), entry: format!("server/{package}.js") })
            .collect(),
        access,
        grants: Default::default(),
        build_id: "table".to_string(),
        build: ferrobase_data::BuildIdentity::unknown(),
        step_modules: Default::default(),
        route_memory: Default::default(),
    }
}

const CRM_SCHEMA: &str = r#"{
    "formatVersion": 6,
    "collections": {
        "deals": {
            "fields": { "title": { "type": "text", "required": false } },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        }
    }
}"#;

const CORE_SCHEMA: &str = r#"{
    "formatVersion": 6,
    "collections": {
        "users": {
            "fields": { "name": { "type": "text", "required": false } },
            "indexes": [],
            "rules": { "read": {}, "create": null, "update": null, "delete": null }
        }
    }
}"#;

/// `notes/notes`, `crm/deals` and the core `users`.
fn schema() -> Schema {
    let mut schema = pool_schema();
    schema.merge(Schema::from_compiled(&name("crm"), CRM_SCHEMA).unwrap()).unwrap();
    schema.merge(Schema::from_compiled(&PackageName::builtin(), CORE_SCHEMA).unwrap()).unwrap();
    schema
}

/// Loads `bundle` on a runtime and checks its raw table against `access`, the schema of the test and `catalogue`.
fn check(bundle: &Bundle, catalogue: &Catalogue) -> Result<Registrations, LoadError> {
    let (_runtime, raw) =
        RuntimeThread::start(bundle, &RuntimeSettings::default()).unwrap_or_else(|error| panic!("the load failed: {error}"));
    Registrations::check_with(raw, &schema(), None, catalogue, &bundle.access, &bundle.grants)
}

/// The code and the message of a registration error of the table.
fn refused(result: Result<Registrations, LoadError>) -> (&'static str, String) {
    match result {
        Err(LoadError::Registration { code, message, .. }) => (code, message),
        Err(other) => panic!("the error must be a registration error; it is {other:?}"),
        Ok(table) => panic!("the table must be refused; it is {table:?}"),
    }
}

/// The code and the message of a registry error of the table.
fn registry_refused(result: Result<Registrations, LoadError>) -> (&'static str, String) {
    match result {
        Err(LoadError::Registry { refusal, message, .. }) => (refusal.code(), message),
        Err(other) => panic!("the error must be a registry error; it is {other:?}"),
        Ok(table) => panic!("the table must be refused; it is {table:?}"),
    }
}

fn none() -> Catalogue {
    Catalogue::empty()
}

/// A guard that makes the order of the guards visible: it adds its package to a list in the runtime and rejects with the
/// list.
const ORDERED_GUARD: &str = "import { hooks } from 'ferrobase:server'
hooks.guard('notes/notes', 'create', () => {
    globalThis.order = (globalThis.order ?? '') + 'WHO,'
    const error = new Error(globalThis.order)
    error.name = 'FerrobaseError'
    error.code = 'rejected'
    error.reason = 'order'
    throw error
})
";

/// H1. A guard test: the order of the table was already right before this task (Task 1 loads the packages in bundle
/// order), so it passes on a table that is not changed; it stops a change that sorts the hooks, or loads the packages in
/// another order. `crm` and `notes` both guard `notes/notes`; the bundle order is `[notes, crm]`: the guard of the owner
/// is first in the table, and a write runs it first.
#[test]
fn the_owner_hook_runs_first() {
    let entries = [("notes", &ORDERED_GUARD.replace("WHO", "notes")), ("crm", &ORDERED_GUARD.replace("WHO", "crm"))];
    let entries: Vec<(&str, &str)> = entries.iter().map(|(package, code)| (*package, code.as_str())).collect();
    let access = access(&[("notes", Peers::default()), ("crm", peers(&["notes"], &[]))]);
    let timer = TestTimer::held();
    let pool = Pool::start_with_timer(bundle(&entries, access), Arc::new(pool_schema()), pool_settings(1), timer).unwrap();
    let table = pool.registrations();
    let notes = CollectionName::parse("notes/notes").unwrap();
    let indices = table.hooks.guard[&(notes, Operation::Create)].clone();
    let packages: Vec<&str> = indices.iter().map(|index| table.all[*index].package.as_str()).collect();
    assert_eq!(packages, ["notes", "crm"]);
    let mut lease = pool.lease().unwrap_or_else(|_| panic!("the pool gave no lease"));
    let mut order = Vec::new();
    for index in indices {
        match lease.call_until(guard_at(index, note("n", "x")), &mut MemoryTx::default(), far()) {
            Err(HookError::Rejected { message, .. }) => order.push(message),
            other => panic!("the guard must reject with its marker; it gave {other:?}"),
        }
    }
    assert_eq!(order, ["notes,", "notes,crm,"]);
}

const GUARD_OF: &str = "import { hooks } from 'ferrobase:server'\nhooks.guard('ADDRESS', 'create', () => {})\n";

/// H2. A package that is not a peer cannot hook the collection of another package. A core collection and an own
/// collection pass, and the twin with the peer passes.
#[test]
fn a_hook_on_a_non_peer_is_refused() {
    let notes = ("notes", "");
    let crm_guard = |address: &str| GUARD_OF.replace("ADDRESS", address);
    let no_peer = access(&[("notes", Peers::default()), ("crm", Peers::default())]);
    let with_peer = access(&[("notes", Peers::default()), ("crm", peers(&["notes"], &[]))]);

    let code = crm_guard("notes/notes");
    let (error_code, message) = refused(check(&bundle(&[notes, ("crm", &code)], no_peer.clone()), &none()));
    assert_eq!(error_code, "collection_not_a_peer");
    assert_eq!(message, "hooks.guard of the package crm names notes/notes, a collection of a package that is not a peer of crm");

    for address in ["users", "crm/deals"] {
        let code = crm_guard(address);
        assert!(check(&bundle(&[notes, ("crm", &code)], no_peer.clone()), &none()).is_ok(), "{address}");
    }
    let code = crm_guard("notes/notes");
    assert!(check(&bundle(&[notes, ("crm", &code)], with_peer), &none()).is_ok(), "the twin with the peer");

    // Each kind of hook is held by the same check.
    let before_commit = "import { hooks } from 'ferrobase:server'\nhooks.beforeCommit('notes/notes', () => {})\n";
    let (error_code, _) = refused(check(&bundle(&[notes, ("crm", before_commit)], no_peer), &none()));
    assert_eq!(error_code, "collection_not_a_peer");
}

/// H2b. A collection of a package that is not installed gives `unknown_collection` for a hook, as the record API does: the
/// refusal does not tell a package that is installed and not a peer from one that is absent.
#[test]
fn a_hook_on_an_uninstalled_package_is_an_unknown_collection() {
    let access = access(&[("notes", Peers::default()), ("crm", Peers::default())]);
    let code = GUARD_OF.replace("ADDRESS", "ghost/things");
    let (error_code, _) = refused(check(&bundle(&[("notes", ""), ("crm", &code)], access), &none()));
    assert_eq!(error_code, "unknown_collection");
}

const SAME_NAMES: &str = "import { jobs, cron, __registerMigrationStep } from 'ferrobase:server'
jobs.define('digest', () => 'done')
cron.schedule('nightly', '0 3 * * *', 'digest')
__registerMigrationStep('WHO/0001_x', () => {})
";

/// J1. The same names in two packages are two jobs, two schedules and two data steps; a name twice in one package is
/// refused; a data step key of another package is refused.
#[test]
fn same_names_in_two_packages() {
    let access = access(&[("notes", Peers::default()), ("crm", Peers::default())]);
    let (notes_code, crm_code) = (SAME_NAMES.replace("WHO", "notes"), SAME_NAMES.replace("WHO", "crm"));
    let table = check(&bundle(&[("notes", &notes_code), ("crm", &crm_code)], access.clone()), &none()).unwrap();
    let keys: Vec<(&str, &str)> = table.jobs.keys().map(|(package, job)| (package.as_str(), job.as_str())).collect();
    assert_eq!(keys, [("crm", "digest"), ("notes", "digest")]);
    let keys: Vec<(&str, &str)> = table.cron.keys().map(|(package, schedule)| (package.as_str(), schedule.as_str())).collect();
    assert_eq!(keys, [("crm", "nightly"), ("notes", "nightly")]);
    assert_eq!(table.migration_steps.keys().map(String::as_str).collect::<Vec<_>>(), ["crm/0001_x", "notes/0001_x"]);
    // Each schedule runs the job of its own package.
    assert_ne!(table.jobs[&(name("notes"), "digest".to_string())], table.jobs[&(name("crm"), "digest".to_string())]);

    let twice = "import { jobs } from 'ferrobase:server'\njobs.define('digest', () => 1)\njobs.define('digest', () => 2)\n";
    let (code, message) = refused(check(&bundle(&[("notes", &notes_code), ("crm", twice)], access.clone()), &none()));
    assert_eq!(code, "registration");
    assert!(message.contains("`digest` is defined twice"), "{message}");

    // A schedule runs a job of its own package: the job of `notes` does not satisfy a schedule of `crm`.
    let alone = "import { cron } from 'ferrobase:server'\ncron.schedule('nightly', '0 3 * * *', 'digest')\n";
    let (_, message) = refused(check(&bundle(&[("notes", &notes_code), ("crm", alone)], access.clone()), &none()));
    assert!(message.contains("`digest`, which no jobs.define defines"), "{message}");

    let foreign = "import { __registerMigrationStep } from 'ferrobase:server'\n__registerMigrationStep('notes/0001_x', () => {})\n";
    let (code, message) = refused(check(&bundle(&[("notes", &notes_code), ("crm", foreign)], access), &none()));
    assert_eq!(code, "migration_step_package");
    assert!(message.contains("notes/0001_x") && message.contains("crm"), "{message}");
}

const THEME: &str = "import { registries } from 'ferrobase:server'\nregistries.provide('test.theme', 'WHO')\n";

/// Y1. A registry of `One` takes one entry from each package: one from each loads, a second from one package is refused.
#[test]
fn one_entry_for_each_package() {
    let catalogue = test_registries::catalogue().unwrap();
    let access = access(&[("notes", Peers::default()), ("crm", Peers::default())]);
    let (notes_code, crm_code) = (THEME.replace("WHO", "dark"), THEME.replace("WHO", "light"));
    let table = check(&bundle(&[("notes", &notes_code), ("crm", &crm_code)], access.clone()), &catalogue).unwrap();
    let entries: Vec<(&str, Option<&Value>)> =
        table.registries["test.theme"].iter().map(|entry| (entry.package.as_str(), entry.value.as_ref())).collect();
    assert_eq!(entries, [("notes", Some(&json!("dark"))), ("crm", Some(&json!("light")))]);

    let twice = format!("{crm_code}registries.provide('test.theme', 'again')\n");
    let (code, message) = registry_refused(check(&bundle(&[("notes", &notes_code), ("crm", &twice)], access), &catalogue));
    assert_eq!(code, "registry_conflict");
    assert!(message.contains("one entry for each package") && message.contains("crm"), "{message}");
}

const LINKS: &str = "import { registries } from 'ferrobase:server'\nregistries.provide('notes.links', ['x'])\n";

fn accept_all(_: &Value) -> Result<(), ValueFault> {
    Ok(())
}

fn links_catalogue() -> Catalogue {
    Catalogue::new(&[RegistryDecl {
        name: "notes.links",
        form: RegistryForm::Data,
        cardinality: Cardinality::Many,
        check: accept_all,
        limit: Duration::ZERO,
        max_entries: 4,
        failure: "a data entry is never called",
    }])
    .unwrap()
}

/// Y2. An entry to a registry of an installed package that is not a peer is refused; the twin with the peer loads, and
/// the owner gives to its own registry.
#[test]
fn a_registry_of_a_non_peer_is_refused() {
    let catalogue = links_catalogue();
    let no_peer = access(&[("notes", Peers::default()), ("crm", Peers::default())]);
    let with_peer = access(&[("notes", Peers::default()), ("crm", peers(&["notes"], &[]))]);
    let (code, message) = registry_refused(check(&bundle(&[("notes", ""), ("crm", LINKS)], no_peer.clone()), &catalogue));
    assert_eq!(code, "registry_not_a_peer");
    assert!(message.contains("notes.links") && message.contains("crm"), "{message}");
    assert!(check(&bundle(&[("notes", ""), ("crm", LINKS)], with_peer), &catalogue).is_ok(), "the twin with the peer");
    assert!(check(&bundle(&[("notes", LINKS), ("crm", "")], no_peer), &catalogue).is_ok(), "the owner");
    assert_eq!(RegistryRefusal::NotAPeer.code(), "registry_not_a_peer");
}

const INBOUND: &str = "import { registries } from 'ferrobase:server'\nregistries.provide('mailx.inbound', ['x'])\n";

/// Y3. An entry to a registry of an optional peer that is not installed is dropped with one `info` line; with no optional
/// peer it is `unknown_registry`; with the optional peer installed and no such registry it is `unknown_registry` too.
#[test]
fn an_absent_optional_peer_drops_the_entry() {
    let optional = access(&[("notes", Peers::default()), ("crm", peers(&[], &["mailx"]))]);
    let bundle_of = |access: PackageAccess| bundle(&[("notes", ""), ("crm", INBOUND)], access);
    let (captured, result) = ferrobase_testlog::capture(|| check(&bundle_of(optional.clone()), &none()));
    let table = result.unwrap();
    assert!(!table.registries.contains_key("mailx.inbound"), "{:?}", table.registries);
    // The entry stays in the table, so the indices of the other registrations hold.
    assert_eq!(table.all.len(), 1);
    assert_eq!(table.all[0].registry.as_deref(), Some("mailx.inbound"));
    let lines = captured.events_named("registry_peer_absent");
    assert_eq!(lines.len(), 1, "{:?}", captured.events);
    assert_eq!(lines[0].level, tracing::Level::INFO);
    assert_eq!(lines[0].field("event"), Some("registry_peer_absent"));
    assert_eq!(lines[0].field("package"), Some("crm"));
    assert_eq!(lines[0].field("registry"), Some("mailx.inbound"));

    let plain = access(&[("notes", Peers::default()), ("crm", Peers::default())]);
    let (code, _) = registry_refused(check(&bundle_of(plain), &none()));
    assert_eq!(code, "unknown_registry");

    let installed = access(&[("notes", Peers::default()), ("crm", peers(&[], &["mailx"])), ("mailx", Peers::default())]);
    let (code, _) = registry_refused(check(&bundle_of(installed), &none()));
    assert_eq!(code, "unknown_registry");
}

const LABELS_AND_GREETERS: &str = "import { registries, jobs } from 'ferrobase:server'
jobs.define('noop', () => 'ok')
registries.provide('test.labels', ['WHO'])
registries.provide('test.greeters', () => ({ greeting: 'hello from WHO' }))
";

/// Y4. A data value and a function answer carry the package of their entry, in registration order.
#[test]
fn results_carry_the_package() {
    let access = access(&[("notes", Peers::default()), ("crm", Peers::default())]);
    let (notes_code, crm_code) = (LABELS_AND_GREETERS.replace("WHO", "notes"), LABELS_AND_GREETERS.replace("WHO", "crm"));
    let settings =
        PoolSettings { registries: test_registries::catalogue().unwrap(), route_calls: 8, registry_calls: 4, ..shared_settings(1, 16) };
    let pool = Pool::start_with_timer(
        bundle(&[("notes", &notes_code), ("crm", &crm_code)], access),
        Arc::new(pool_schema()),
        settings,
        TestTimer::held(),
    )
    .unwrap();
    let values = pool.registry_data("test.labels").unwrap();
    assert_eq!(
        values,
        [RegistryValue { package: name("notes"), value: json!(["notes"]) }, RegistryValue { package: name("crm"), value: json!(["crm"]) },]
    );
    let runtime = support::tokio_runtime();
    let input = json!({ "name": "ann" });
    let call = pool.call_registry("test.greeters", &input, None);
    let answers = runtime.block_on(async { tokio::time::timeout(HANG_GUARD, call).await.expect("an answer").unwrap() });
    let answered = |package: &str, greeting: &str| RegistryAnswer {
        package: name(package),
        outcome: EntryOutcome::Answered(json!({ "greeting": greeting })),
    };
    assert_eq!(answers, [answered("notes", "hello from notes"), answered("crm", "hello from crm")]);
}

/// A pool of the packages `entries` that give `test.greeters` and `test.labels`, with the events of its log.
fn greeter_pool(entries: &[(&str, &str)]) -> (ferrobase_testlog::Capturing, Arc<Pool>) {
    let events = ferrobase_testlog::Capturing::start();
    let installed: Vec<(&str, Peers)> = entries.iter().map(|(package, _)| (*package, Peers::default())).collect();
    let settings =
        PoolSettings { registries: test_registries::catalogue().unwrap(), route_calls: 8, registry_calls: 4, ..shared_settings(1, 16) };
    let pool = Pool::start_with_timer(bundle(entries, access(&installed)), Arc::new(pool_schema()), settings, TestTimer::held()).unwrap();
    (events, pool)
}

fn answered_by(package: &str, greeting: &str) -> RegistryAnswer {
    RegistryAnswer { package: name(package), outcome: EntryOutcome::Answered(json!({ "greeting": greeting })) }
}

/// Y5. A call of one package runs only the entries of that package; a package with no entry gives an empty list.
#[test]
fn a_call_of_one_package_runs_only_its_entries() {
    let (notes_code, crm_code) = (LABELS_AND_GREETERS.replace("WHO", "notes"), LABELS_AND_GREETERS.replace("WHO", "crm"));
    let (_events, pool) = greeter_pool(&[("notes", &notes_code), ("crm", &crm_code), ("mailx", "")]);
    let runtime = support::tokio_runtime();
    let input = json!({ "name": "ann" });
    let call = |registry: &str, package: &str| {
        let package = name(package);
        runtime.block_on(async {
            tokio::time::timeout(HANG_GUARD, pool.call_registry_of(registry, &package, &input, None)).await.expect("an answer")
        })
    };
    assert_eq!(call("test.greeters", "crm").unwrap(), [answered_by("crm", "hello from crm")]);
    assert_eq!(call("test.greeters", "notes").unwrap(), [answered_by("notes", "hello from notes")]);
    assert_eq!(call("test.greeters", "mailx").unwrap(), []);
    assert!(matches!(call("test.labels", "crm"), Err(ferrobase_js::RegistryError::Form(_))));
    assert!(matches!(call("test.nothing", "crm"), Err(ferrobase_js::RegistryError::Unknown(_))));
}

const THROWING_GREETER: &str = "import { registries } from 'ferrobase:server'
registries.provide('test.greeters', () => { throw new Error('notes fails') })
";

/// Y6. The entries of the other packages do not run: a throwing entry of `notes` writes no line on a call of `crm`.
#[test]
fn the_other_packages_entries_do_not_run() {
    let crm_code = LABELS_AND_GREETERS.replace("WHO", "crm");
    let (events, pool) = greeter_pool(&[("notes", THROWING_GREETER), ("crm", &crm_code)]);
    let runtime = support::tokio_runtime();
    let input = json!({ "name": "ann" });
    let of_crm = runtime
        .block_on(async { tokio::time::timeout(HANG_GUARD, pool.call_registry_of("test.greeters", &name("crm"), &input, None)).await });
    assert_eq!(of_crm.expect("an answer").unwrap(), [answered_by("crm", "hello from crm")]);
    assert!(events.named("registry_entry_failed").is_empty(), "{:?}", events.all());
    // The twin: the call of all entries runs the throwing entry and writes the line.
    let all = runtime.block_on(async { tokio::time::timeout(HANG_GUARD, pool.call_registry("test.greeters", &input, None)).await });
    assert_eq!(all.expect("an answer").unwrap().len(), 2);
    assert_eq!(events.named("registry_entry_failed").len(), 1, "{:?}", events.all());
}

const ENTRY_PLACE: &str = "import { registries } from 'ferrobase:server'
registries.provide('test.greeters', (input, ctx) => ({ greeting: 'place ' + ctx.entry }))
";

/// Y7. `ctx.entry` is the place among all entries of the registry, not among the entries of the package.
#[test]
fn the_entry_place_is_the_place_among_all() {
    let (_events, pool) = greeter_pool(&[("notes", ENTRY_PLACE), ("crm", ENTRY_PLACE)]);
    let runtime = support::tokio_runtime();
    let input = json!({});
    let of_crm = runtime
        .block_on(async { tokio::time::timeout(HANG_GUARD, pool.call_registry_of("test.greeters", &name("crm"), &input, None)).await });
    assert_eq!(of_crm.expect("an answer").unwrap(), [answered_by("crm", "place 1")]);
    let all = runtime.block_on(async { tokio::time::timeout(HANG_GUARD, pool.call_registry("test.greeters", &input, None)).await });
    assert_eq!(all.expect("an answer").unwrap(), [answered_by("notes", "place 0"), answered_by("crm", "place 1")]);
}

#[test]
fn a_page_pattern_of_two_packages_refuses_the_load() {
    let code = "import { pages } from 'ferrobase:server'\npages.frameAncestors('/p/forms/:token', () => 'any')\n";
    let other = "import { pages } from 'ferrobase:server'\npages.frameAncestors('/p/forms/:id', () => 'any')\n";
    let bundle = bundle(&[("notes", code), ("crm", other)], access(&[("notes", peers(&[], &[])), ("crm", peers(&[], &[]))]));
    let (code, message) = refused(check(&bundle, &Catalogue::empty()));
    assert_eq!(code, "registration");
    assert_eq!(message, "frame_conflict: /p/forms/:token (package notes) and /p/forms/:id (package crm)");
}
