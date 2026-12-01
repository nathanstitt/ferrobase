//! `evaluate_pure`: a script runs in a context with no clock, no random source and no I/O, and its
//! result comes back as JSON text.
use std::time::{Duration, Instant};

use ferrobase_js::{LoadError, MAX_RESULT_BYTES, evaluate_pure};

const LIMIT: Duration = Duration::from_secs(5);

fn eval(script: &str) -> Result<String, LoadError> {
    evaluate_pure(script, LIMIT)
}

/// The script's value is the value of its last expression, as for a bundle that is one IIFE.
fn iife(body: &str) -> String {
    format!("(function () {{\n{body}\n}})();\n")
}

fn error_text(script: &str) -> String {
    match eval(script) {
        Ok(json) => panic!("the script must fail: {script}\ngot {json}"),
        Err(error) => error.to_string(),
    }
}

#[test]
fn the_result_comes_back_as_json_text_in_insertion_order() {
    let json = eval(&iife("return { b: 1, a: [true, null, 'x', 1.5], c: { z: 0, y: 1 } }")).unwrap();
    assert_eq!(json, r#"{"b":1,"a":[true,null,"x",1.5],"c":{"z":0,"y":1}}"#);
}

#[test]
fn date_and_math_random_throw_and_say_that_a_schema_must_be_pure() {
    for (expression, name) in
        [("Date.now()", "Date"), ("new Date()", "Date"), ("Date()", "Date"), ("new Date(0)", "Date"), ("Math.random()", "Math.random")]
    {
        let error = error_text(&iife(&format!("return {{ value: {expression} }}")));
        assert!(error.contains(name) && error.contains("a schema must be pure"), "{expression}: {error}");
    }
}

#[test]
fn io_timers_and_host_objects_are_absent() {
    for name in [
        "performance",
        "fetch",
        "setTimeout",
        "setInterval",
        "queueMicrotask",
        "console",
        "require",
        "eval",
        "WebAssembly",
        "crypto",
        "process",
        "Deno",
        "Bun",
        "WeakRef",
        "FinalizationRegistry",
    ] {
        let json =
            eval(&iife(&format!("return {{ type: typeof {name}, own: Object.prototype.hasOwnProperty.call(globalThis, '{name}') }}")))
                .unwrap();
        assert_eq!(json, r#"{"type":"undefined","own":false}"#, "{name}");
    }
    let error = error_text(&iife("console.log('x'); return 1"));
    assert!(error.contains("console"), "{error}");
}

#[test]
fn every_function_constructor_throws_and_says_that_a_schema_must_be_pure() {
    for expression in [
        "new Function('return 1')",
        "Function('return 1')",
        "(function () {}).constructor('return 1')",
        "Object.getPrototypeOf(function* () {}).constructor('yield 1')",
        "Object.getPrototypeOf(async function () {}).constructor('return 1')",
        "Object.getPrototypeOf(async function* () {}).constructor('yield 1')",
    ] {
        let error = error_text(&iife(&format!("return {{ value: {expression} }}")));
        assert!(error.contains("Function") && error.contains("a schema must be pure"), "{expression}: {error}");
    }
}

#[test]
fn a_dynamic_import_is_an_error() {
    let error = error_text(&iife("const name = 'x'; import(name); return 1"));
    assert!(error.contains("async") && error.contains("import()"), "{error}");
}

#[test]
fn a_promise_result_or_work_left_for_a_microtask_is_an_error() {
    let error = error_text(&iife("return Promise.resolve({ a: 1 })"));
    assert!(error.contains("promise"), "{error}");
    let error = error_text(&iife("return (async () => ({ a: 1 }))()"));
    assert!(error.contains("promise"), "{error}");
    let error = error_text(&iife("const result = {}; Promise.resolve().then(() => { result.a = 1 }); return result"));
    assert!(error.contains("async"), "{error}");
}

#[test]
fn a_result_that_is_not_json_is_an_error() {
    for (body, needle) in [
        ("return undefined", "undefined"),
        ("return () => 1", "function"),
        ("const a = {}; a.self = a; return a", "circular"),
        ("return { n: 1n }", "BigInt"),
        ("return Symbol('x')", "symbol"),
    ] {
        let error = error_text(&iife(body));
        assert!(error.contains(needle), "{body}: {error}");
    }
}

#[test]
fn a_thrown_error_keeps_its_message() {
    let error = error_text(&iife("throw new Error('collection \"x\" is wrong')"));
    assert!(error.contains("collection \"x\" is wrong"), "{error}");
}

#[test]
fn an_endless_loop_stops_at_the_time_limit() {
    let started = Instant::now();
    let error = evaluate_pure("for (;;) {}", Duration::from_millis(100)).unwrap_err();
    assert!(matches!(error, LoadError::Timeout(limit) if limit == Duration::from_millis(100)), "{error:?}");
    assert!(started.elapsed() < Duration::from_secs(2), "{:?}", started.elapsed());
    let error =
        evaluate_pure("for (;;) { try { for (;;) {} } catch (e) {} finally { continue } }", Duration::from_millis(100)).unwrap_err();
    assert!(matches!(error, LoadError::Timeout(_)), "{error:?}");
}

#[test]
fn an_allocation_loop_stops_at_the_memory_limit() {
    for script in [
        "const a = []; for (;;) a.push('x'.repeat(1000) + a.length)",
        "(function () { const a = []; for (;;) a.push('x'.repeat(1000) + a.length) })()",
        "(function () { const a = []; for (;;) a.push({ n: a.length }) })()",
        "'x'.repeat(100 * 1024 * 1024)",
    ] {
        let error = eval(script).unwrap_err();
        assert!(matches!(error, LoadError::OutOfMemory), "{script}: {error:?}");
        assert!(error.to_string().contains("64 MiB"), "{error}");
    }
}

/// QuickJS throws `null` when it has no memory left for an error object, so the two read the same.
#[test]
fn a_thrown_null_reads_as_a_memory_error_and_says_so() {
    let error = eval("throw null").unwrap_err();
    assert!(matches!(error, LoadError::OutOfMemory), "{error:?}");
    assert!(error.to_string().contains("null"), "{error}");
    assert!(matches!(eval("throw undefined").unwrap_err(), LoadError::Bundle(message) if message.contains("undefined")));
}

#[test]
fn a_result_larger_than_8_mib_is_an_error_that_names_the_limit() {
    assert_eq!(MAX_RESULT_BYTES, 8 * 1024 * 1024);
    let error = eval(&iife("return { text: 'x'.repeat(8 * 1024 * 1024) }")).unwrap_err();
    assert!(matches!(error, LoadError::TooLarge { .. }), "{error:?}");
    assert!(error.to_string().contains("8388608"), "{error}");
    // Just under the limit is accepted: the JSON adds 11 bytes around the text.
    let json = eval(&iife(&format!("return {{ text: 'x'.repeat({}) }}", MAX_RESULT_BYTES - 11))).unwrap();
    assert_eq!(json.len(), MAX_RESULT_BYTES);
}

#[test]
fn a_regular_expression_works() {
    assert_eq!(eval(&iife("return /^[a-z]+$/.test('notes')")).unwrap(), "true");
}

#[test]
fn a_syntax_error_is_a_bundle_error() {
    assert!(matches!(eval("this is not javascript").unwrap_err(), LoadError::Bundle(_)));
}

#[test]
fn two_calls_give_the_same_bytes() {
    let script = iife("const out = {}; for (let i = 30; i > 0; i--) out['c' + i] = { n: i, half: i / 2 }; return out");
    assert_eq!(eval(&script).unwrap(), eval(&script).unwrap());
}

#[test]
fn a_script_cannot_reach_the_globals_of_an_earlier_call() {
    eval(&iife("globalThis.leak = 1; return 1")).unwrap();
    assert_eq!(eval(&iife("return typeof leak")).unwrap(), r#""undefined""#);
}
