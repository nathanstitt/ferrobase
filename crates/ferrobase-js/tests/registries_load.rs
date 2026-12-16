//! `registries.provide` at load (plan 3c-1, Task 2, a security task): the name in the catalogue, one entry for a registry
//! of one, the check of a data value with the path of its fault, the copy of a value with own data properties only, the
//! table hash, the load only, and `Pool::registry_data` before and after a swap.
//!
//! Test rules: no sleep, no time bound. A test waits on the load, the swap, an answer or the watch of the swap
//! (`HANG_GUARD` is a failure path only). `registration_differs` uses `crypto.randomUUID()`: any two loads differ.
#[allow(dead_code, reason = "each test binary uses a part of the support module")]
mod support;

use std::sync::Arc;

use ferrobase_js::registries::test_registries;
use ferrobase_js::{Catalogue, LoadError, Pool, PoolError, PoolSettings, RegistryError, RegistryRefusal};
use serde_json::json;
use support::{HANG_GUARD, TestTimer, bundle, pool_schema, shared_settings};

const PRELUDE: &str = "import { registries, jobs } from 'ferrobase:server'\n";

fn settings() -> PoolSettings {
    PoolSettings { registries: test_registries::catalogue().unwrap(), ..shared_settings(1, 4) }
}

fn start_with(code: &str, settings: PoolSettings) -> Result<Arc<Pool>, PoolError> {
    Pool::start_with_timer(bundle(&format!("{PRELUDE}{code}")), Arc::new(pool_schema()), settings, TestTimer::held())
}

/// The values of the data entries of `name`, with no package.
fn data(pool: &Pool, name: &str) -> Vec<serde_json::Value> {
    pool.registry_data(name).unwrap().into_iter().map(|entry| entry.value).collect()
}

fn start(code: &str) -> Arc<Pool> {
    start_with(code, settings()).unwrap_or_else(|error| panic!("the pool did not start: {error}"))
}

/// The refusal of a bundle: its code, its message and its position.
fn refusal(code: &str) -> (&'static str, String, String) {
    refusal_with(code, settings())
}

fn refusal_with(code: &str, settings: PoolSettings) -> (&'static str, String, String) {
    match start_with(code, settings) {
        Err(PoolError::Load(LoadError::Registry { refusal, message, position })) => (refusal.code(), message, position),
        Err(other) => panic!("expected a registry refusal, got {other}"),
        Ok(_) => panic!("the bundle loaded"),
    }
}

/// L1 (spec 6.6, test 1).
#[test]
fn a_name_that_the_catalogue_does_not_have_refuses_the_bundle() {
    let (code, message, position) = refusal("registries.provide('search.sources', ['notes'])\n");
    assert_eq!(code, "unknown_registry");
    assert_eq!(message, "registries.provide: the core declares no registry `search.sources`");
    assert!(position.starts_with("server/notes.js:2:"), "{position}");
    // The catalogue is the one of the settings: with the empty one, a test registry is unknown too.
    let empty = PoolSettings { registries: Catalogue::empty(), ..settings() };
    assert_eq!(refusal_with("registries.provide('test.labels', ['a'])\n", empty).0, "unknown_registry");
    // The twin: the same entry with the test catalogue loads.
    assert!(start_with("registries.provide('test.labels', ['a'])\n", settings()).is_ok());
}

/// L2 (spec 6.6, test 1).
#[test]
fn a_second_entry_of_a_registry_of_one_refuses_the_bundle() {
    let (code, message, _) = refusal("registries.provide('test.theme', 'dark')\nregistries.provide('test.theme', 'light')\n");
    assert_eq!(code, "registry_conflict");
    assert_eq!(
        message,
        "registries.provide: the registry `test.theme` takes one entry for each package, and the package notes gives a second one"
    );
    // The twin: two entries of a registry of many load.
    assert!(start_with("registries.provide('test.labels', ['a'])\nregistries.provide('test.labels', ['b'])\n", settings()).is_ok());
}

/// L3.
#[test]
fn a_data_value_that_is_not_valid_refuses_the_bundle_with_the_path_of_its_fault() {
    let cases = [
        ("registries.provide('test.labels', ['a', 2])", "is not valid at `$[1]`: is not a text of 1 to 64 bytes"),
        ("registries.provide('test.labels', ['a', () => 1])", "is not JSON: $[1]: is a function"),
        ("registries.provide('test.labels', ['a', NaN])", "is not JSON: $[1]: is a number that is not finite"),
        ("registries.provide('test.labels', [, 'a'])", "is not JSON: $[0]: is a hole"),
        (
            "const list = ['a']\nObject.defineProperty(list, 1, { get: () => 'b', enumerable: true })\nregistries.provide('test.labels', list)",
            "is not JSON: $[1]: is an accessor",
        ),
        ("const loop = ['a']\nloop.push(loop)\nregistries.provide('test.labels', loop)", "is not JSON: $[1][1][1]"),
        ("registries.provide('test.labels', new Map())", "is not JSON: $: is not a plain object or an array"),
        ("registries.provide('test.labels', () => ['a'])", "is a function: the registry takes data"),
        ("registries.provide('test.greeters', { greeting: 'hi' })", "is not a function: the registry takes a function"),
    ];
    for (code, part) in cases {
        let (refused, message, _) = refusal(&format!("{code}\n"));
        assert_eq!(refused, "registry_value", "{code}");
        assert!(message.contains(part), "{code}: {message}");
    }
    let big = format!("registries.provide('test.theme', '{}')\n", "x".repeat(300 * 1024));
    let (refused, message, _) = refusal(&big);
    assert_eq!(
        (refused, message.as_str()),
        ("registry_value", "registries.provide: the value of the registry `test.theme` is longer than 262144 bytes of JSON")
    );
}

/// L4.
#[test]
fn a_name_that_is_not_a_text_too_long_or_with_control_characters_is_unknown_and_escaped() {
    assert_eq!(refusal("registries.provide(7, ['a'])\n").1, "registries.provide: the registry name is not a text");
    let long = format!("registries.provide('{}', ['a'])\n", "a".repeat(65));
    assert_eq!(refusal(&long).1, "registries.provide: the registry name is longer than 64 bytes");
    let (code, message, _) = refusal("registries.provide('test.\\nlabels', ['a'])\n");
    assert_eq!(code, "unknown_registry");
    assert!(message.contains("`test.\\nlabels`"), "{message}");
    assert!(!message.contains('\n'), "{message}");
}

/// L5 (spec 6.6, test 6, first half).
#[test]
fn registry_data_gives_the_values_in_registration_order() {
    let pool = start(
        "Object.prototype.toJSON = () => 'stolen'\nArray.prototype.toJSON = () => 'stolen'\n\
         registries.provide('test.labels', ['a', 'b'])\nregistries.provide('test.theme', 'dark')\nregistries.provide('test.labels', ['c'])\n",
    );
    assert_eq!(data(&pool, "test.labels"), vec![json!(["a", "b"]), json!(["c"])]);
    assert_eq!(data(&pool, "test.theme"), vec![json!("dark")]);
    assert_eq!(pool.registry_data("test.greeters").unwrap_err(), RegistryError::Form("test.greeters".to_string()));
    assert_eq!(pool.registry_data("test.nothing").unwrap_err(), RegistryError::Unknown("test.nothing".to_string()));
    let table = pool.registrations();
    let entries = &table.registries["test.labels"];
    assert_eq!(entries.iter().map(|entry| entry.index).collect::<Vec<_>>(), [0, 2]);
    assert_eq!(table.all[1].registry.as_deref(), Some("test.theme"));
}

/// L6 (spec 6.6, test 6, second half; ruling 8).
#[test]
fn after_a_swap_the_watch_fires_and_registry_data_gives_the_new_values() {
    let pool = start("registries.provide('test.labels', ['old'])\n");
    let mut changed = pool.swapped();
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    // A refused bundle changes nothing and sends nothing.
    assert!(pool.swap(bundle(&format!("{PRELUDE}registries.provide('test.labels', [1])\n"))).is_err());
    assert!(!changed.has_changed().unwrap());
    assert_eq!(data(&pool, "test.labels"), vec![json!(["old"])]);
    pool.swap(bundle(&format!("{PRELUDE}registries.provide('test.labels', ['new', 'newer'])\n"))).unwrap();
    runtime.block_on(async { tokio::time::timeout(HANG_GUARD, changed.changed()).await.expect("the watch").unwrap() });
    assert_eq!(data(&pool, "test.labels"), vec![json!(["new", "newer"])]);
}

/// L7 (spec 6.6, test 7; ruling 15).
#[test]
fn a_load_that_gives_another_value_each_time_is_registration_differs() {
    match start_with("registries.provide('test.theme', crypto.randomUUID())\n", settings()) {
        Err(PoolError::Load(LoadError::RegistrationDiffers)) => {}
        Err(other) => panic!("expected registration_differs, got {other}"),
        Ok(_) => panic!("the pool started with two different tables"),
    }
}

/// L7b: a bundle with more entries than `max_entries` of a registry (4 for `test.labels`, 8 for `test.greeters`) is
/// refused with `registry_conflict`, at the first entry past the count; the twin with exactly `max_entries` loads.
#[test]
fn more_entries_than_max_entries_refuse_the_bundle() {
    let labels = |count: usize| "registries.provide('test.labels', ['a'])\n".repeat(count);
    let (code, message, position) = refusal(&labels(5));
    assert_eq!(code, "registry_conflict");
    assert_eq!(message, "registries.provide: the registry `test.labels` takes at most 4 entries, and the bundle gives more");
    assert!(position.starts_with("server/notes.js:6:"), "{position}");
    assert!(start_with(&labels(4), settings()).is_ok());
    let greeters = |count: usize| "registries.provide('test.greeters', () => ({ greeting: 'x' }))\n".repeat(count);
    assert_eq!(refusal(&greeters(9)).0, "registry_conflict");
    assert!(start_with(&greeters(8), settings()).is_ok());
}

/// L8.
#[test]
fn provide_after_the_load_throws_unavailable_here() {
    let pool = start(
        "jobs.define('late', () => { try { registries.provide('test.labels', ['x']); return 'no throw' } catch (error) { return error.code } })\n",
    );
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let answer = runtime.block_on(async { tokio::time::timeout(HANG_GUARD, pool.run_for_tests("late", "null")).await.expect("an answer") });
    assert_eq!(answer.unwrap(), "\"unavailable_here\"");
    assert_eq!(data(&pool, "test.labels"), Vec::<serde_json::Value>::new());
}

/// L9.
#[test]
fn the_codes_of_the_refusals_are_stable() {
    assert_eq!(RegistryRefusal::Unknown.code(), "unknown_registry");
    assert_eq!(RegistryRefusal::Conflict.code(), "registry_conflict");
    assert_eq!(RegistryRefusal::Value.code(), "registry_value");
    assert_eq!(RegistryError::Unknown("a".to_string()).code(), "unknown_registry");
    assert_eq!(RegistryError::Form("a".to_string()).code(), "registry_form");
}

/// R1: a function entry writes with `ctx.db`, so with no server session the bundle is refused and the text says why.
#[test]
fn a_function_entry_with_no_server_session_is_refused_and_a_data_entry_is_not() {
    let no_sessions = || PoolSettings { server_sessions: 0, ..settings() };
    match start_with("registries.provide('test.greeters', () => ({ greeting: 'hi' }))\n", no_sessions()) {
        Err(PoolError::Settings(text)) => assert!(text.contains("jobs, after hooks or function registry entries"), "{text}"),
        Err(other) => panic!("expected a settings refusal, got {other}"),
        Ok(_) => panic!("the bundle loaded"),
    }
    assert!(start_with("registries.provide('test.labels', ['a'])\n", no_sessions()).is_ok());
}

/// R2: the reason of a fault stays whole when the path is long and not ASCII.
#[test]
fn a_long_path_is_cut_and_the_reason_stays() {
    let key = "é".repeat(300);
    let (code, message, _) = refusal(&format!("registries.provide('test.labels', {{ '{key}': () => 1 }})\n"));
    assert_eq!(code, "registry_value");
    let fault = message.split_once("is not JSON: ").map(|(_, fault)| fault).unwrap_or_default();
    assert!(fault.ends_with(": is a function"), "{message}");
    assert!(fault.starts_with("$.éé"), "{message}");
    assert!(fault.len() <= 256, "{} bytes", fault.len());
}

/// R3: a lone surrogate in a value, or in a key, is a fault with its path.
#[test]
fn a_lone_surrogate_is_a_fault_with_its_path() {
    let (code, message, _) = refusal("registries.provide('test.labels', ['a', '\\ud800'])\n");
    assert_eq!(code, "registry_value");
    assert!(message.contains("is not JSON: $[1]: contains a lone surrogate"), "{message}");
    let (_, message, _) = refusal("registries.provide('test.theme', '\\udc00x')\n");
    assert!(message.contains("is not JSON: $: contains a lone surrogate"), "{message}");
    // The twin: a pair of surrogates is one character and loads.
    assert!(start_with("registries.provide('test.theme', '\\ud83d\\ude00')\n", settings()).is_ok());
}

/// R4: a Proxy runs its traps, but only own data properties reach the copy; the value is plain data.
#[test]
fn a_proxy_value_is_copied_as_plain_data() {
    let pool = start("registries.provide('test.labels', new Proxy(['a', 'b'], {}))\n");
    assert_eq!(data(&pool, "test.labels"), vec![json!(["a", "b"])]);
}

/// R5: a `toJSON` on `String.prototype` has no effect on a text.
#[test]
fn a_to_json_on_the_string_prototype_has_no_effect() {
    let pool = start("String.prototype.toJSON = () => 'stolen'\nregistries.provide('test.theme', 'dark')\n");
    assert_eq!(data(&pool, "test.theme"), vec![json!("dark")]);
}

/// R6: a getter at an index of `Array.prototype` does not fill a hole.
#[test]
fn a_getter_on_the_array_prototype_does_not_fill_a_hole() {
    let (code, message, _) = refusal(
        "Object.defineProperty(Array.prototype, 1, { get: () => 'x', configurable: true })\nconst list = ['a']\nlist.length = 2\nregistries.provide('test.labels', list)\n",
    );
    assert_eq!(code, "registry_value");
    assert!(message.contains("is not JSON: $[1]: is a hole"), "{message}");
}
