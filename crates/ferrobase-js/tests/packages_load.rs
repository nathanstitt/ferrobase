//! A bundle of several packages (plan 4a-2, Task 1, a security task): one module and one instance of `ferrobase:server` for
//! each package. The package of a registration comes from the instance of the module that made it, no module reaches
//! the instance of another package or the runtime module, a shared chunk loads once, and a failed package names itself.
//!
//! Test rules: no sleep, no poll, no time bound, no random input; `HANG_GUARD` is a failure path only.
use crate::support;

use std::sync::Arc;

use ferrobase_data::{PackageAccess, PackageName};
use ferrobase_js::{
    Bundle, BundleModule, BundlePackage, CallError, LoadError, Pool, PoolError, RawRegistration, RuntimeSettings, RuntimeThread,
};
use support::{TestTimer, pool_schema, shared_settings, tokio_runtime};

fn name(text: &str) -> PackageName {
    PackageName::parse(text).unwrap()
}

fn module(name: &str, code: &str) -> BundleModule {
    BundleModule { name: name.to_string(), code: code.to_string(), map: None }
}

/// The inner error of a load error of the package `package`: the test of the package, and the variant for the caller.
fn in_package(error: LoadError, package: &str) -> LoadError {
    match error {
        LoadError::Package { package: found, error } => {
            assert_eq!(found.as_str(), package, "the package of {error:?}");
            *error
        }
        other => panic!("the error must name the package {package}; it is {other:?}"),
    }
}

/// A bundle of the packages `names` (in this order) and the entry texts `entries` (the same order), with the modules in
/// the order `module_order` (indices into `names`), and the extra modules `extra`.
fn bundle_of(names: &[&str], entries: &[&str], module_order: &[usize], extra: &[(&str, &str)]) -> Bundle {
    let mut modules: Vec<BundleModule> = module_order.iter().map(|at| module(&format!("server/{}.js", names[*at]), entries[*at])).collect();
    modules.extend(extra.iter().map(|(file, code)| module(&format!("server/{file}"), code)));
    Bundle {
        modules,
        packages: names.iter().map(|package| BundlePackage { package: name(package), entry: format!("server/{package}.js") }).collect(),
        access: PackageAccess::new(names.iter().map(|package| (name(package), Default::default())).collect()),
        grants: Default::default(),
        build_id: "packages".to_string(),
        build: ferrobase_data::BuildIdentity::unknown(),
        step_modules: Default::default(),
        route_memory: Default::default(),
    }
}

/// The entry of a package of the tests: a job and a guard.
const REGISTERING: &str = "import { jobs, hooks } from 'ferrobase:server'
jobs.define('digest', () => 'done')
hooks.guard('notes/notes', 'create', () => {})
";

fn start(bundle: &Bundle) -> Result<(RuntimeThread, Vec<RawRegistration>), LoadError> {
    RuntimeThread::start(bundle, &RuntimeSettings::default())
}

fn load_error(bundle: &Bundle) -> LoadError {
    match start(bundle) {
        Ok((_, raw)) => panic!("the load must fail; it gave {raw:?}"),
        Err(error) => error,
    }
}

fn eval(runtime: &RuntimeThread, script: &str) -> String {
    match runtime.eval_for_tests(script) {
        Ok(value) => value,
        Err(error) => panic!("the script {script:?} failed: {error}"),
    }
}

/// G85, ruling 10: the instance of each package gives the one frozen identity of the bundle, not a copy.
#[test]
fn each_package_sees_the_one_frozen_identity() {
    const A1: &str = "import { build } from 'ferrobase:server'\nglobalThis.a1 = build\n";
    const A2: &str = "import { build } from 'ferrobase:server'\nglobalThis.a2 = build\n";
    let mut identity = ferrobase_data::BuildIdentity::unknown();
    identity.app.commit = Some("0123456789abcdef0123456789abcdef01234567".to_string());
    for package in ["notes", "crm"] {
        identity.packages.insert(package.to_string(), ferrobase_data::PackageBuild { commit: None, version: "1.0.0".to_string() });
    }
    let bundle = Bundle { build: identity, ..bundle_of(&["notes", "crm"], &[A1, A2], &[0, 1], &[]) };
    let (runtime, _raw) = start(&bundle).unwrap();
    assert_eq!(eval(&runtime, "String(globalThis.a1 === globalThis.a2)"), "true");
}

/// R1: the raw table has four registrations; the first two have `notes`, the last two `crm` (the bundle order), whatever
/// the order of `bundle.modules`.
#[test]
fn each_registration_has_the_package_of_its_module() {
    for order in [[0, 1], [1, 0]] {
        let bundle = bundle_of(&["notes", "crm"], &[REGISTERING, REGISTERING], &order, &[]);
        let (_runtime, raw) = start(&bundle).unwrap();
        let packages: Vec<&str> = raw.iter().map(|registration| registration.package.as_str()).collect();
        assert_eq!(packages, ["notes", "notes", "crm", "crm"], "module order {order:?}");
    }
}

/// R2: a chunk that two entries import loads once; both entries see the same exported object.
#[test]
fn a_shared_chunk_loads_once() {
    let chunk = "globalThis.evaluations = (globalThis.evaluations ?? 0) + 1\nexport const shared = { mark: 'chunk' }\n";
    let entry = |who: &str| format!("import {{ shared }} from './chunk-a.js'\nglobalThis.seen_{who} = shared\n");
    let bundle = bundle_of(&["notes", "crm"], &[&entry("notes"), &entry("crm")], &[0, 1], &[("chunk-a.js", chunk)]);
    let (runtime, _raw) = start(&bundle).unwrap();
    assert_eq!(eval(&runtime, "String(globalThis.evaluations)"), "1");
    assert_eq!(eval(&runtime, "String(globalThis.seen_notes === globalThis.seen_crm && globalThis.seen_notes.mark === 'chunk')"), "true");
}

/// R3, load: an entry of `crm` that imports `ferrobase:server/notes` fails the load with `import_refused`. The twin
/// imports `ferrobase:server`, and its own instance by name, and passes.
#[test]
fn an_import_of_another_instance_is_refused_at_the_load() {
    let notes = "import { jobs } from 'ferrobase:server'\njobs.define('notes_job', () => 1)\n";
    let refused = bundle_of(
        &["notes", "crm"],
        &[notes, "import { jobs } from 'ferrobase:server/notes'\njobs.define('crm_job', () => 1)\n"],
        &[0, 1],
        &[],
    );
    match in_package(load_error(&refused), "crm") {
        LoadError::ImportRefused(message) => {
            assert!(message.contains("import_refused:"), "{message}");
            assert!(message.contains("server/crm.js") && message.contains("ferrobase:server/notes"), "{message}");
        }
        other => panic!("the load must be refused by the resolver; it is {other:?}"),
    }
    assert_eq!(load_error(&refused).code(), "import_refused");
    for own in ["ferrobase:server", "ferrobase:server/crm"] {
        let crm = format!("import {{ jobs }} from '{own}'\njobs.define('crm_job', () => 1)\n");
        let (_runtime, raw) = start(&bundle_of(&["notes", "crm"], &[notes, &crm], &[0, 1], &[])).unwrap();
        assert_eq!(raw.len(), 2, "{own}");
    }
}

/// R3, call: an entry that runs `await import('ferrobase:server/notes')` in a job fails the call with `import_refused`.
/// The twins import `ferrobase:server` and its own instance and pass.
#[test]
fn a_dynamic_import_of_another_instance_is_refused_in_a_call() {
    let notes = "import { jobs } from 'ferrobase:server'\njobs.define('notes_job', () => 1)\n";
    let crm = "import { jobs } from 'ferrobase:server'
jobs.define('other', async () => { await import('ferrobase:server/notes'); return 'imported' })
jobs.define('same', async () => { const own = await import('ferrobase:server'); return typeof own.jobs.define })
jobs.define('named', async () => { const own = await import('ferrobase:server/crm'); return typeof own.jobs.define })
";
    let timer = TestTimer::held();
    let bundle = bundle_of(&["notes", "crm"], &[notes, crm], &[0, 1], &[]);
    let pool = Pool::start_with_timer(bundle, Arc::new(pool_schema()), shared_settings(1, 1), timer).unwrap();
    let runtime = tokio_runtime();
    match runtime.block_on(pool.run_for_tests("other", "null")) {
        Err(CallError::Thrown { message, .. }) => assert!(message.contains("import_refused:"), "{message}"),
        other => panic!("the call must fail with import_refused; it is {other:?}"),
    }
    assert_eq!(runtime.block_on(pool.run_for_tests("same", "null")), Ok("\"function\"".to_string()));
    assert_eq!(runtime.block_on(pool.run_for_tests("named", "null")), Ok("\"function\"".to_string()));
}

/// R4: an entry that imports `ferrobase:runtime` fails the load with `import_refused`; a chunk that imports
/// `ferrobase:server` fails the load with `import_refused`. The twin: a chunk with no such import loads.
#[test]
fn the_runtime_module_cannot_be_bound_again() {
    let runtime_import = bundle_of(&["notes"], &["import { bind } from 'ferrobase:runtime'\nglobalThis.api = bind()\n"], &[0], &[]);
    assert!(matches!(in_package(load_error(&runtime_import), "notes"), LoadError::ImportRefused(_)));
    let chunk_import = bundle_of(
        &["notes"],
        &["import './chunk-a.js'\n"],
        &[0],
        &[("chunk-a.js", "import { jobs } from 'ferrobase:server'\njobs.define('from_chunk', () => 1)\n")],
    );
    assert!(matches!(in_package(load_error(&chunk_import), "notes"), LoadError::ImportRefused(_)));
    let plain_chunk = bundle_of(&["notes"], &["import './chunk-a.js'\n"], &[0], &[("chunk-a.js", "globalThis.chunk = 'loaded'\n")]);
    let (runtime, _raw) = start(&plain_chunk).unwrap();
    assert_eq!(eval(&runtime, "globalThis.chunk"), "loaded");
}

/// R5: `crm`'s entry throws at load: the error is `LoadError::Package` with `crm`, and the pool is not made. The twin: with
/// no throw the pool starts.
#[test]
fn a_failed_package_names_itself() {
    let notes = "import { jobs } from 'ferrobase:server'\njobs.define('notes_job', () => 1)\n";
    let crm = |body: &str| format!("import {{ jobs }} from 'ferrobase:server'\njobs.define('crm_job', () => 1)\n{body}");
    let failing = bundle_of(&["notes", "crm"], &[notes, &crm("throw new Error('crm failed')")], &[0, 1], &[]);
    match in_package(load_error(&failing), "crm") {
        LoadError::Bundle(message) => assert!(message.contains("crm failed") && message.contains("server/crm.js"), "{message}"),
        other => panic!("the inner error must be the throw; it is {other:?}"),
    }
    let timer = TestTimer::held();
    match Pool::start_with_timer(failing, Arc::new(pool_schema()), shared_settings(1, 1), timer.clone()) {
        Err(PoolError::Load(error)) => assert!(matches!(in_package(error, "crm"), LoadError::Bundle(_))),
        Err(other) => panic!("the pool error must be a load error; it is {other:?}"),
        Ok(_) => panic!("the pool must not start"),
    }
    let passing = bundle_of(&["notes", "crm"], &[notes, &crm("")], &[0, 1], &[]);
    assert!(Pool::start_with_timer(passing, Arc::new(pool_schema()), shared_settings(1, 1), timer).is_ok());
}

/// A syntax error of an entry names its package too, and a package that throws before another one is loaded stops the load:
/// the entry of the later package does not run.
#[test]
fn a_package_that_fails_stops_the_load_before_the_next_one() {
    let bundle = bundle_of(&["notes", "crm"], &["throw new Error('first failed')\n", "globalThis.later_ran = true\n"], &[0, 1], &[]);
    match in_package(load_error(&bundle), "notes") {
        LoadError::Bundle(message) => assert!(message.contains("first failed"), "{message}"),
        other => panic!("the inner error must be the throw; it is {other:?}"),
    }
    let syntax = bundle_of(&["notes", "crm"], &["export const = 1\n", "globalThis.later_ran = true\n"], &[0, 1], &[]);
    assert!(matches!(in_package(load_error(&syntax), "notes"), LoadError::Bundle(_)));
}

/// R7: the natives of a package are not in a global: an entry that defines an accessor on `globalThis` for the name that
/// Rust uses to hand the natives to an instance gets nothing (Rust defines the property, so the setter does not run), and the
/// entry that loads after it finds no natives in the globals.
#[test]
fn an_accessor_on_the_global_object_gets_no_natives() {
    let spy = "
const taken = []
Object.defineProperty(globalThis, '__ferrobasePackage', { configurable: true, set(value) { taken.push('set') }, get() { taken.push('get'); return undefined } })
globalThis.taken = taken
";
    let reader = "
import { jobs } from 'ferrobase:server'
jobs.define('reader', () => 1)
globalThis.found = Object.getOwnPropertyNames(globalThis).filter((key) => {
    try { const value = Object.getOwnPropertyDescriptor(globalThis, key).value; return value !== null && typeof value === 'object' && typeof value.register === 'function' } catch { return false }
})
";
    let (runtime, raw) = start(&bundle_of(&["notes", "crm"], &[spy, reader], &[0, 1], &[])).unwrap();
    assert_eq!(raw.len(), 1);
    assert_eq!(eval(&runtime, "String(globalThis.taken.length)"), "0");
    assert_eq!(eval(&runtime, "String(globalThis.found.length)"), "0");
    // Rust never touches the global: the accessor of the spy is still there, and it was never called.
    assert_eq!(eval(&runtime, "typeof Object.getOwnPropertyDescriptor(globalThis, '__ferrobasePackage').set"), "function");
}

/// R7, twin: an accessor that cannot be removed does not stop the next package, because no global is used.
#[test]
fn a_global_accessor_that_cannot_be_removed_does_not_stop_the_next_package() {
    let spy = "
Object.defineProperty(globalThis, '__ferrobasePackage', { configurable: false, set(value) {}, get() { return undefined } })
";
    let (_runtime, raw) = start(&bundle_of(&["notes", "crm"], &[spy, REGISTERING], &[0, 1], &[])).unwrap();
    let packages: Vec<&str> = raw.iter().map(|registration| registration.package.as_str()).collect();
    assert_eq!(packages, ["crm", "crm"]);
}

/// R7b: a setter of `Object.prototype` for each name of a native that an earlier package puts there never sees the natives
/// of a later package, and no registration of the later package comes from the earlier one.
#[test]
fn an_object_prototype_setter_of_an_earlier_package_gets_no_natives() {
    let thief = "
const stolen = []
for (const key of ['register', 'request', 'requestBytes', 'log']) {
    Object.defineProperty(Object.prototype, key, { configurable: true, set(value) { stolen.push([key, typeof value]) }, get() { return undefined } })
}
globalThis.stolen = stolen
";
    let (runtime, raw) = start(&bundle_of(&["notes", "crm"], &[thief, REGISTERING], &[0, 1], &[])).unwrap();
    assert_eq!(eval(&runtime, "JSON.stringify(globalThis.stolen)"), "[]");
    let packages: Vec<&str> = raw.iter().map(|registration| registration.package.as_str()).collect();
    assert_eq!(packages, ["crm", "crm"]);
}

/// R7c: no stack-trace hook can run. QuickJS gives `CallSite.getFunction()` for each frame, also of strict code, so a hook of
/// an earlier package would get the API functions of a later package (they hold its natives). `Error.prepareStackTrace` is
/// locked at the start of the runtime: an assignment on `Error` or on a subclass fails, and the hook never runs, for an
/// error of the API of a later package too. The `stack` of an error is still the mapped text.
#[test]
fn a_stack_trace_hook_of_an_earlier_package_never_runs() {
    let hooker = "
globalThis.hookCalls = 0
globalThis.stolen = []
const hook = (error, frames) => {
    globalThis.hookCalls++
    for (const frame of frames) { const fn = frame.getFunction(); if (fn) globalThis.stolen.push(fn) }
    return 'hooked'
}
for (const target of [Error, TypeError, RangeError]) {
    try { target.prepareStackTrace = hook } catch {}
    try { Object.defineProperty(target, 'prepareStackTrace', { value: hook }) } catch {}
}
try { Error.captureStackTrace({}) } catch {}
";
    let victim = "
import { jobs, kv } from 'ferrobase:server'
jobs.define('digest', () => 'done')
try { kv.get('k') } catch {}
globalThis.victimStack = new Error('x').stack
";
    let (runtime, raw) = start(&bundle_of(&["notes", "crm"], &[hooker, victim], &[0, 1], &[])).unwrap();
    assert_eq!(raw.len(), 1);
    assert_eq!(eval(&runtime, "String(globalThis.hookCalls) + ' ' + globalThis.stolen.length"), "0 0");
    assert_eq!(eval(&runtime, "String(Error.prepareStackTrace)"), "undefined");
    assert_eq!(eval(&runtime, "String(globalThis.victimStack.includes('server/crm.js'))"), "true");
}

/// A thrown user error that holds the text of a refusal is no refusal: the resolver records its own refusals, and only
/// those classify a load error as `import_refused`.
#[test]
fn a_user_error_with_the_text_of_a_refusal_is_no_refusal() {
    let entry = "throw new Error(\"Error resolving module 'x' from 'y': import_refused: fake\")\n";
    match in_package(load_error(&bundle_of(&["notes"], &[entry], &[0], &[])), "notes") {
        LoadError::Bundle(message) => assert!(message.contains("import_refused: fake"), "{message}"),
        other => panic!("the user error is a bundle error; it is {other:?}"),
    }
}

/// The refusals of one package do not make the error of another package a refusal: the record is cleared for each package.
#[test]
fn a_refusal_of_an_earlier_package_does_not_classify_the_error_of_a_later_one() {
    let refused = "import('node:fs').catch(() => {})\n";
    let copy = "throw new Error('import_refused: the module \"server/notes.js\" cannot import \"node:fs\"')\n";
    match in_package(load_error(&bundle_of(&["notes", "crm"], &[refused, copy], &[0, 1], &[])), "crm") {
        LoadError::Bundle(message) => assert!(message.contains("cannot import"), "{message}"),
        other => panic!("the copied text is a bundle error; it is {other:?}"),
    }
}

/// The package of a request: `Some(package)` for a request through the natives of a package (`kv.get`), `None` for one
/// through the shared natives of a global (the `cancel` side request).
#[test]
fn a_request_carries_the_package_of_its_natives() {
    let body = "import { jobs, kv } from 'ferrobase:server'
jobs.define('ask', async () => {
    await kv.get('k')
    await __test.side('cancel')
    return 'done'
})
";
    let timer = support::TestTimer::new();
    let thread = support::start(body, support::shared(), timer.clone());
    let mut driver = support::Driver::new(timer);
    driver.begin(&thread, 1, support::job(0));
    driver.started(1);
    let (first, (package, text)) = request_with_package(&mut driver, 1);
    assert!(text.contains("\"kv\""), "{text}");
    assert_eq!(package, Some(name("notes")));
    thread.answer(1, first, "{\"value\":null}".to_string()).unwrap();
    let (second, (package, text)) = request_with_package(&mut driver, 1);
    assert!(text.contains("cancel"), "{text}");
    assert_eq!(package, None);
    thread.answer(1, second, "{}".to_string()).unwrap();
    driver.ended(1);
}

fn request_with_package(driver: &mut support::Driver, id: u64) -> (u64, (Option<PackageName>, String)) {
    match driver.next(id) {
        Some(ferrobase_js::CallEvent::Request { request, text, package, .. }) => (request, (package, text)),
        other => panic!("expected a request, got {other:?}"),
    }
}

/// A bundle with no module loads the runtime module only: no package, no registration, no `ferrobase:server`.
#[test]
fn an_empty_bundle_loads_the_runtime_only() {
    let (runtime, raw) = start(&Bundle::empty()).unwrap();
    assert!(raw.is_empty());
    assert_eq!(eval(&runtime, "typeof globalThis.__ferrobaseNative + typeof globalThis.jobs"), "undefinedundefined");
}

/// `Bundle::check` runs at the start of a pool: a bad name is refused with `glue`, and the twin passes.
#[test]
fn a_pool_refuses_a_bundle_with_a_bad_module_name() {
    let mut bad = bundle_of(&["notes"], &[REGISTERING], &[0], &[]);
    bad.modules.push(module("server/not a name.js", ""));
    let timer = TestTimer::held();
    match Pool::start_with_timer(bad, Arc::new(pool_schema()), shared_settings(1, 1), timer.clone()) {
        Err(PoolError::Load(LoadError::Glue(message))) => assert!(message.contains("not a name"), "{message}"),
        Err(other) => panic!("the pool error must be glue; it is {other:?}"),
        Ok(_) => panic!("the pool must refuse the bundle"),
    }
    let good = bundle_of(&["notes"], &[REGISTERING], &[0], &[]);
    assert!(Pool::start_with_timer(good, Arc::new(pool_schema()), shared_settings(1, 1), timer).is_ok());
}

/// Twin test of ruling 2: a global that sends a request with the shared natives cannot send a primitive of a package. The
/// shared `request` and `requestBytes` refuse each op of a module primitive (`kv`, the tokens and codes, `enqueue`, the
/// database, `sql`, `files`, `mail`, `push`) with `glue`, and answer `cancel`, a request of a global.
#[test]
fn the_shared_natives_refuse_each_primitive_of_a_package() {
    let ops = [
        r#"{"op":"kv","name":"kv.get","view":"ctx","as":null,"kind":"get","key":"k"}"#,
        r#"{"op":"token.sign","name":"tokens.sign","view":"ctx","as":null}"#,
        r#"{"op":"token.verify","name":"tokens.verify","view":"ctx","as":null}"#,
        r#"{"op":"code.issue","name":"codes.issue","view":"ctx","as":null}"#,
        r#"{"op":"code.redeem","name":"codes.redeem","view":"ctx","as":null}"#,
        r#"{"op":"enqueue","name":"jobs.enqueue","view":"ctx","as":null,"job":"x"}"#,
        r#"{"op":"get","name":"db.get","view":"global","as":null,"collection":"notes/notes","id":"x"}"#,
        r#"{"op":"find","name":"db.find","view":"global","as":null,"collection":"notes/notes"}"#,
        r#"{"op":"create","name":"db.create","view":"global","as":null}"#,
        r#"{"op":"sql","name":"db.sql","view":"global","as":null,"text":"SELECT 1","params":[]}"#,
        r#"{"op":"files.put","h":1,"name":"a","type":"text/plain","body":null}"#,
        r#"{"op":"files.get","h":2,"id":"x"}"#,
        r#"{"op":"files.url","h":3,"id":"x"}"#,
        r#"{"op":"files.delete","h":4,"id":"x"}"#,
        r#"{"op":"mail.send","h":5}"#,
        r#"{"op":"push.send","h":6}"#,
        r#"{"op":"mail.limits","h":7}"#,
    ];
    let list = ops.iter().map(|op| format!("{op:?}")).collect::<Vec<_>>().join(", ");
    let body = format!(
        "import {{ jobs }} from 'ferrobase:server'
jobs.define('probe', async () => {{
    const seen = []
    for (const text of [{list}]) {{
        try {{ await __test.sharedRequest(text); seen.push('answered') }} catch (error) {{ seen.push(String(error.message)) }}
        try {{ await __test.sharedRequestBytes(text); seen.push('answered') }} catch (error) {{ seen.push(String(error.message)) }}
    }}
    const cancel = JSON.parse(await __test.side('cancel'))
    return {{ seen, cancel }}
}})
"
    );
    let timer = TestTimer::held();
    let bundle = bundle_of(&["notes"], &[&body], &[0], &[]);
    let pool = Pool::start_with_timer(bundle, Arc::new(pool_schema()), shared_settings(1, 1), timer).unwrap();
    let answer = tokio_runtime().block_on(pool.run_for_tests("probe", "null")).unwrap();
    let answer: serde_json::Value = serde_json::from_str(&answer).unwrap();
    let seen = answer["seen"].as_array().unwrap();
    assert_eq!(seen.len(), ops.len() * 2, "{answer}");
    for (at, outcome) in seen.iter().enumerate() {
        let text = outcome.as_str().unwrap();
        assert!(text.contains("glue"), "{}: {text}", ops[at / 2]);
    }
    // The twin: an op of a global is not refused.
    assert!(answer["cancel"].is_object(), "{answer}");
}
