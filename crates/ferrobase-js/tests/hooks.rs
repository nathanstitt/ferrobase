//! The hook runtime: hook calls, time limits, console output and load errors.
use std::time::{Duration, Instant};

use ferrobase_data::{CollectionName, Hooks, Row, Value, database::HookError};
use ferrobase_js::HookRuntime;

const BUNDLE: &str = r#"
globalThis.__ferrobaseHooks = {
    'notes/notes': {
        beforeCreate(row) {
            const title = row.title.trim()
            if (!title) throw new Error('A note needs a title')
            return { ...row, title }
        },
        beforeUpdate(row, old) {
            return { ...row, title: row.title + ' (was ' + old.title + ')' }
        },
    },
    'notes/loops': {
        beforeCreate(row) {
            for (;;) {}
        },
    },
    'notes/broken': {
        beforeCreate(row) {
            return 5
        },
    },
}
"#;

fn row(title: &str) -> Row {
    [
        ("id".to_string(), Value::Text(ferrobase_data::test_id("n1"))),
        ("title".to_string(), Value::Text(title.into())),
        ("private".to_string(), Value::Bool(true)),
        ("count".to_string(), Value::Int(3)),
        ("score".to_string(), Value::Real(1.5)),
        ("nothing".to_string(), Value::Null),
    ]
    .into()
}

/// The collection `short` of the package `notes`; the hook table is keyed by its address `notes/<short>`.
fn name(short: &str) -> CollectionName {
    CollectionName::parse(&format!("notes/{short}")).unwrap()
}

fn runtime() -> HookRuntime {
    HookRuntime::new(BUNDLE, Duration::from_millis(100)).unwrap()
}

#[test]
fn a_hook_changes_the_row_and_each_value_type_survives() {
    let result = runtime().before_create(&name("notes"), row("  hello  ")).unwrap();
    assert_eq!(result["title"], Value::Text("hello".into()));
    assert_eq!(result["private"], Value::Bool(true));
    assert_eq!(result["count"], Value::Int(3));
    assert_eq!(result["score"], Value::Real(1.5));
    assert_eq!(result["nothing"], Value::Null);
}

#[test]
fn a_thrown_error_rejects_with_its_message() {
    let error = runtime().before_create(&name("notes"), row("   ")).unwrap_err();
    assert!(matches!(error, HookError::Rejected(message) if message == "A note needs a title"));
}

#[test]
fn before_update_gets_the_new_and_the_old_row() {
    let result = runtime().before_update(&name("notes"), row("new"), &row("old")).unwrap();
    assert_eq!(result["title"], Value::Text("new (was old)".into()));
}

#[test]
fn a_collection_with_no_hook_returns_the_row_unchanged() {
    assert_eq!(runtime().before_create(&name("other"), row("x")).unwrap(), row("x"));
}

#[test]
fn hooks_are_found_by_the_address_not_the_short_name() {
    let mut runtime = runtime();
    let other_package = CollectionName::parse("other/notes").unwrap();
    assert_eq!(runtime.before_create(&other_package, row("  padded  ")).unwrap(), row("  padded  "));
    assert_eq!(runtime.before_update(&other_package, row("new"), &row("old")).unwrap(), row("new"));
    assert_eq!(runtime.hooked_collections().unwrap(), ["notes/notes", "notes/loops", "notes/broken"]);
}

/// Review Focus 2.
#[test]
fn an_endless_hook_stops_at_the_time_limit_and_the_runtime_still_works() {
    let mut runtime = runtime();
    let started = Instant::now();
    let error = runtime.before_create(&name("loops"), row("x")).unwrap_err();
    assert!(matches!(error, HookError::Timeout));
    assert!(started.elapsed() < Duration::from_millis(1000), "{:?}", started.elapsed());
    assert_eq!(runtime.before_create(&name("notes"), row(" ok ")).unwrap()["title"], Value::Text("ok".into()));
}

#[test]
fn a_hook_that_returns_a_non_object_is_rejected_with_a_clear_message() {
    let error = runtime().before_create(&name("broken"), row("x")).unwrap_err();
    assert!(matches!(error, HookError::Rejected(message) if message.contains("must return the row")));
}

#[test]
fn a_bundle_with_a_syntax_error_fails_at_load() {
    assert!(HookRuntime::new("this is not javascript", Duration::from_millis(100)).is_err());
}

#[test]
#[ignore = "a timing probe: run it by hand with --ignored --nocapture"]
fn empty_hook_cost() {
    let mut runtime = runtime();
    let started = Instant::now();
    for _ in 0..10_000 {
        runtime.before_create(&name("other"), row("x")).unwrap();
    }
    println!("mean empty hook call: {:?}", started.elapsed() / 10_000);
}

#[test]
fn a_bundle_that_loops_at_load_stops_at_the_load_limit() {
    let error =
        HookRuntime::with_limits("for (;;) {}", Duration::from_millis(100), Duration::from_millis(100)).err().expect("the load must fail");
    assert!(matches!(error, ferrobase_js::LoadError::Timeout(limit) if limit == Duration::from_millis(100)), "{error:?}");
}

#[test]
fn the_load_limit_is_separate_from_the_call_limit() {
    // Loading takes longer than the 1 ms call limit; the generous load limit lets it finish.
    let bundle = "const end = Date.now() + 30; while (Date.now() < end) {}\nglobalThis.__ferrobaseHooks = { 'notes/slow': { beforeCreate(row) { return row } } }";
    let mut runtime = HookRuntime::with_limits(bundle, Duration::from_secs(5), Duration::from_millis(1)).unwrap();
    assert!(runtime.before_create(&name("slow"), row("x")).is_ok());
}

#[test]
fn a_whole_real_survives_a_collection_with_no_hook_but_not_a_hook() {
    let mut runtime = runtime();
    let mut input = row("x");
    input.insert("score".into(), Value::Real(2.0));
    assert_eq!(runtime.before_create(&name("other"), input.clone()).unwrap()["score"], Value::Real(2.0));
    // JavaScript has one number type: JSON.stringify writes 2.0 as 2.
    assert_eq!(runtime.before_create(&name("notes"), input).unwrap()["score"], Value::Int(2));
}

const EXTRA: &str = r#"
globalThis.__ferrobaseHooks = {
    'notes/asyncs': { async beforeCreate(row) { return row } },
    'notes/promised': { beforeCreate(row) { return Promise.resolve(row) } },
    'notes/logs': {
        beforeCreate(row) {
            console.log(5, { a: 1 }, undefined, 'text', null)
            return row
        },
    },
    'notes/cyclic': {
        beforeCreate(row) {
            const o = {}
            o.self = o
            console.log(o, () => 1)
            return row
        },
    },
    'notes/stubborn': {
        beforeCreate(row) {
            try { for (;;) {} } catch (e) { for (;;) {} } finally { for (;;) {} }
        },
    },
    'notes/throws': { beforeCreate(row) { throw 'plain string' } },
    'notes/ok': { beforeCreate(row) { return row } },
    'notes/oomnull': { beforeCreate(row) { throw null } },
    'notes/oomerror': {
        beforeCreate(row) {
            const error = new Error('out of memory')
            error.name = 'InternalError'
            throw error
        },
    },
}
"#;

fn extra() -> HookRuntime {
    HookRuntime::new(EXTRA, Duration::from_millis(100)).unwrap()
}

#[test]
fn an_async_hook_is_rejected_not_stored_as_an_empty_row() {
    for collection in ["asyncs", "promised"] {
        let error = extra().before_create(&name(collection), row("x")).unwrap_err();
        assert!(matches!(&error, HookError::Rejected(m) if m.contains("must not be async")), "{collection}: {error:?}");
    }
}

#[test]
fn console_log_takes_any_arguments_and_never_rejects_the_write() {
    assert_eq!(extra().before_create(&name("logs"), row("x")).unwrap(), row("x"));
    assert_eq!(extra().before_create(&name("cyclic"), row("x")).unwrap(), row("x"));
}

#[test]
fn try_catch_finally_cannot_defeat_the_time_limit() {
    let mut runtime = extra();
    let started = Instant::now();
    assert!(matches!(runtime.before_create(&name("stubborn"), row("x")).unwrap_err(), HookError::Timeout));
    assert!(started.elapsed() < Duration::from_millis(1000));
    assert_eq!(runtime.before_create(&name("ok"), row("x")).unwrap(), row("x"));
}

#[test]
fn after_a_hook_throws_the_next_call_succeeds() {
    let mut runtime = extra();
    assert!(runtime.before_create(&name("throws"), row("x")).is_err());
    assert_eq!(runtime.before_create(&name("ok"), row("x")).unwrap(), row("x"));
}

/// QuickJS at the memory limit throws `null` (when it has no memory left for the error object; macOS) or
/// `InternalError: out of memory` (Linux, glibc). The test throws each form itself, so that it does not depend on the
/// allocator of the host: each one is the same refusal, out of memory, on each system.
#[test]
fn each_thrown_form_of_out_of_memory_is_the_same_refusal() {
    for collection in ["oomnull", "oomerror"] {
        let error = extra().before_create(&name(collection), row("x")).unwrap_err();
        assert!(matches!(&error, HookError::Rejected(m) if m == "out of memory"), "{collection}: {error:?}");
    }
}

#[test]
fn a_thrown_string_is_rejected_with_its_text() {
    let error = extra().before_create(&name("throws"), row("x")).unwrap_err();
    assert!(matches!(error, HookError::Rejected(m) if m.contains("plain string")));
}

#[test]
fn before_update_on_a_collection_with_no_hook_returns_the_new_row() {
    assert_eq!(extra().before_update(&name("other"), row("new"), &row("old")).unwrap(), row("new"));
}

const ODD: &str = r#"
globalThis.__ferrobaseHooks = {
    'notes/surrogates': { beforeCreate(row) { console.log('\uD800'); console.log('ok \uDC00 tail'); return row } },
    'notes/symbol': { beforeCreate(row) { console.log(Symbol('s')); return row } },
    'notes/bigint': { beforeCreate(row) { console.log(10n); return row } },
    'notes/tojson': { beforeCreate(row) { console.log({ toJSON() { throw new Error('no') } }); return row } },
    'notes/lone': { beforeCreate(row) { return { ...row, title: 'a\uD800b' } } },
    'notes/echo': { beforeCreate(row) { return row } },
}
"#;

fn odd() -> HookRuntime {
    HookRuntime::new(ODD, Duration::from_millis(100)).unwrap()
}

#[test]
fn console_log_never_changes_a_hook_result() {
    for collection in ["surrogates", "symbol", "bigint", "tojson"] {
        let result = odd().before_create(&name(collection), row("x"));
        assert_eq!(result.unwrap(), row("x"), "{collection}");
    }
}

#[test]
fn emoji_and_nul_in_text_come_back_exactly() {
    let title = "hi \u{1F600} a\u{0}b";
    assert_eq!(odd().before_create(&name("echo"), row(title)).unwrap(), row(title));
}

#[test]
fn a_lone_surrogate_in_a_returned_row_is_reported_not_stored_silently() {
    let result = odd().before_create(&name("lone"), row("x"));
    println!("lone surrogate result: {result:?}");
    match result {
        Err(HookError::Rejected(message)) => assert!(!message.is_empty()),
        Ok(row) => panic!("stored silently: {:?}", row["title"]),
        Err(other) => panic!("{other:?}"),
    }
}

const TYPED: &str = r#"
globalThis.__ferrobaseHooks = {
    'notes/docs': {
        beforeCreate(row) {
            if (!Array.isArray(row.data.tags) || typeof row.data.meta !== 'object') throw new Error('json arrives as JSON text')
            if (typeof row.private !== 'boolean' || typeof row.due !== 'number') throw new Error('bool or date has the wrong type')
            return { ...row, data: { ...row.data, tags: [...row.data.tags, 'hooked'] }, list: [1, { two: 2 }] }
        },
    },
    'notes/wrong': { beforeCreate(row) { return { ...row, title: { not: 'text' } } } },
}
"#;

#[test]
fn a_hook_gets_json_fields_as_javascript_values_and_returns_them() {
    let mut runtime = HookRuntime::new(TYPED, Duration::from_millis(100)).unwrap();
    let mut input = row("x");
    input.insert("data".into(), Value::Json(serde_json::json!({"tags": ["a"], "meta": {"k": null}})));
    input.insert("due".into(), Value::Int(1_764_460_800_000));
    let result = runtime.before_create(&name("docs"), input).unwrap();
    assert_eq!(result["data"], Value::Json(serde_json::json!({"tags": ["a", "hooked"], "meta": {"k": null}})));
    assert_eq!(result["list"], Value::Json(serde_json::json!([1, {"two": 2}])));
    assert_eq!(result["due"], Value::Int(1_764_460_800_000));
    assert_eq!(result["private"], Value::Bool(true));
}

#[test]
fn an_object_for_a_plain_field_comes_back_as_a_json_value_for_the_type_check() {
    // The hook layer does not know the schema: the database's type check refuses it (invalid_row).
    let result = HookRuntime::new(TYPED, Duration::from_millis(100)).unwrap().before_create(&name("wrong"), row("x")).unwrap();
    assert_eq!(result["title"], Value::Json(serde_json::json!({"not": "text"})));
}
