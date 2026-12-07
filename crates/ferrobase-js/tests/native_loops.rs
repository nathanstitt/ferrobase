//! The native loops of QuickJS-ng that do not call the interrupt handler, and what the runtime does about them
//! (docs/specs/2026-12-06-js-runtime-3-design.md, section 7.4).
//!
//! Each test runs its body in a child process of this test binary. A runtime thread that the host abandons keeps one
//! core busy until its process ends, so the child holds it, not the test binary. The child has a watchdog: if a step
//! never returns, the child exits with status 3, so that a failure is a failed test and not a test run that hangs.
use std::collections::BTreeMap;
use std::sync::mpsc;
use std::time::Duration;

use ferrobase_js::{Bundle, LoadError, RuntimeSettings, RuntimeThread, abandoned_threads};

/// The times after which a child gives up: a failure path only. A passing child ends long before them.
const WATCHDOG_ONE_LOAD: Duration = Duration::from_secs(60);
const WATCHDOG_ALL_FUNCTIONS: Duration = Duration::from_secs(900);

/// True in the child process of the test `name`. The child also starts its watchdog of `limit`.
fn in_child(name: &str, limit: Duration) -> bool {
    if std::env::var("FERROBASE_CHILD").ok().as_deref() != Some(name) {
        return false;
    }
    // The sender is never dropped, so the watchdog wakes only at its limit.
    let (keep, never) = mpsc::channel::<()>();
    std::mem::forget(keep);
    std::thread::spawn(move || {
        if never.recv_timeout(limit).is_err() {
            println!("WATCHDOG: a step of the child did not return");
            std::process::exit(3);
        }
    });
    true
}

/// Runs the test `name` in a child process and returns its standard output, after it checks that the child ended by
/// itself with success.
fn run_child(name: &str) -> String {
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", name, "--nocapture", "--test-threads", "1"])
        .env("FERROBASE_CHILD", name)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    assert!(output.status.success(), "status {:?}\n{stdout}\n{}", output.status, String::from_utf8_lossy(&output.stderr));
    stdout
}

fn bundle(code: &str) -> Bundle {
    Bundle { code: code.to_string(), map: None, build_id: "native-loops".to_string() }
}

fn short_limit() -> RuntimeSettings {
    RuntimeSettings { load_limit: Duration::from_millis(50), ..RuntimeSettings::default() }
}

/// A native loop that never polls the interrupt handler: `join` of a sparse array of 2^30 holes. The guards of
/// `ferrobase:server` refuse it, so these tests load the bundle with no guards.
const NATIVE_LOOP: &str = "const a = []\na.length = 2 ** 30\nglobalThis.a = a\n";

#[test]
fn a_load_in_a_native_loop_past_the_limit_abandons_the_thread() {
    const NAME: &str = "a_load_in_a_native_loop_past_the_limit_abandons_the_thread";
    if in_child(NAME, WATCHDOG_ONE_LOAD) {
        let result = RuntimeThread::start_unguarded_for_tests(&bundle(&format!("{NATIVE_LOOP}a.join('')\n")), &short_limit());
        let code = result.err().map_or("loaded", |error| error.code());
        println!("RESULT {code} {}", abandoned_threads());
        return;
    }
    let stdout = run_child(NAME);
    assert!(stdout.contains("RESULT timeout 1"), "{stdout}");
}

#[test]
fn dropping_a_runtime_that_does_not_answer_abandons_its_thread() {
    const NAME: &str = "dropping_a_runtime_that_does_not_answer_abandons_its_thread";
    if in_child(NAME, WATCHDOG_ONE_LOAD) {
        let (runtime, _) = RuntimeThread::start_unguarded_for_tests(&bundle(NATIVE_LOOP), &short_limit()).unwrap();
        let answer = runtime.eval_for_tests("a.join('')");
        println!("EVAL {}", answer.is_err());
        drop(runtime);
        println!("RESULT dropped {}", abandoned_threads());
        return;
    }
    let stdout = run_child(NAME);
    assert!(stdout.contains("EVAL true") && stdout.contains("RESULT dropped 1"), "{stdout}");
}

/// The arguments of a call of `name`: the ones that make the function go over the whole receiver.
fn arguments(name: &str) -> &'static str {
    match name {
        "every" => "[() => true]",
        "some" | "find" | "findIndex" | "findLast" | "findLastIndex" | "filter" | "forEach" | "map" | "flatMap" => "[() => false]",
        "reduce" | "reduceRight" => "[(a) => a, 0]",
        "join" => "['']",
        "indexOf" | "lastIndexOf" | "includes" | "push" | "unshift" => "[1]",
        "fill" => "[0]",
        "copyWithin" | "splice" | "toSpliced" | "with" => "[0, 1]",
        "concat" => "[[1]]",
        "set" => "[{ length: 2 ** 53 - 2 }]",
        "subarray" => "[0, 2 ** 53]",
        "repeat" => "[2 ** 30]",
        "padStart" | "padEnd" => "[2 ** 30, 'ab']",
        "replaceAll" | "replace" => "['x', 'yy']",
        "split" | "normalize" | "localeCompare" | "concat_string" => "['']",
        "assign" => "[{}]",
        _ => "[]",
    }
}

/// The hostile receivers of one prototype: (label, code that makes `receiver`).
fn receivers(prototype: &str) -> &'static [(&'static str, &'static str)] {
    const ARRAY_LIKE: (&str, &str) = ("array-like", "const receiver = { length: 2 ** 53 - 2 }");
    match prototype {
        "Array.prototype" | "Object" => &[("sparse", "const receiver = []; receiver.length = 2 ** 32 - 1"), ARRAY_LIKE],
        "TypedArray.prototype" => &[("typed", "const receiver = new Uint8Array(2 ** 16)"), ARRAY_LIKE],
        _ => &[("string", "const receiver = 'x'.repeat(2 ** 16)"), ARRAY_LIKE],
    }
}

/// The code that reaches each prototype.
fn prototype_code(prototype: &str) -> &'static str {
    match prototype {
        "Array.prototype" => "Array.prototype",
        "TypedArray.prototype" => "Object.getPrototypeOf(Uint8Array.prototype)",
        "String.prototype" => "String.prototype",
        _ => "Object",
    }
}

/// Calls that are not a method on a receiver.
const OTHER_CALLS: &[(&str, &str)] = &[
    ("Array.from (array-like)", "Array.from({ length: 2 ** 53 - 2 })"),
    ("Array.of (array-like spread)", "Array.of.apply(null, { length: 2 ** 32 - 1 })"),
    ("new Array(n).fill", "new Array(2 ** 32 - 1).fill(0)"),
    ("Reflect.ownKeys (sparse)", "const a = []; a.length = 2 ** 32 - 1; Reflect.ownKeys(a)"),
    ("JSON.stringify (sparse)", "const a = []; a.length = 2 ** 32 - 1; JSON.stringify(a)"),
    ("String (sparse)", "const a = []; a.length = 2 ** 32 - 1; String(a)"),
    ("template (sparse)", "const a = []; a.length = 2 ** 32 - 1; `${a}`"),
    ("spread (sparse)", "const a = []; a.length = 2 ** 32 - 1; [...a]"),
    ("for-of (sparse)", "const a = []; a.length = 2 ** 32 - 1; for (const x of a) {}"),
    ("Function.prototype.apply (array-like)", "Math.max.apply(null, { length: 2 ** 32 - 1 })"),
    ("Reflect.apply (array-like)", "Reflect.apply(Math.max, null, { length: 2 ** 32 - 1 })"),
    ("Reflect.construct (array-like)", "Reflect.construct(Array, { length: 2 ** 32 - 1 })"),
    ("String.fromCharCode.apply (array-like)", "String.fromCharCode.apply(null, { length: 2 ** 32 - 1 })"),
    ("new Set (sparse)", "const a = []; a.length = 2 ** 32 - 1; new Set(a)"),
    ("Object.assign (sparse source)", "const a = []; a.length = 2 ** 32 - 1; Object.assign({}, a)"),
    ("Atomics.wait", "Atomics.wait(new Int32Array(new SharedArrayBuffer(16)), 0, 0)"),
    ("Atomics.wait with a time", "Atomics.wait(new Int32Array(new SharedArrayBuffer(16)), 0, 0, 3600000)"),
    ("regular expression backtracking", "/(a+)+$/.test('a'.repeat(40) + 'b')"),
    ("structuredClone", "typeof structuredClone === 'function' ? structuredClone(new Array(2 ** 32 - 1)) : 0"),
    ("concat of a sparse argument", "const a = []; a.length = 2 ** 32 - 1; [].concat(a)"),
    ("concat of a spreadable array-like", "[].concat({ length: 2 ** 53 - 2, [Symbol.isConcatSpreadable]: true })"),
    ("flat of a nested sparse array", "const a = []; a.length = 2 ** 32 - 1; [[a]].flat(Infinity)"),
    ("flatMap to a sparse array", "const a = []; a.length = 2 ** 32 - 1; [1].flatMap(() => a)"),
    ("spread of keys (sparse)", "const a = []; a.length = 2 ** 32 - 1; [...a.keys()]"),
    ("spread of entries (sparse)", "const a = []; a.length = 2 ** 32 - 1; [...a.entries()]"),
    ("Array.from (sparse)", "const a = []; a.length = 2 ** 32 - 1; Array.from(a)"),
    ("rest destructuring (sparse)", "const a = []; a.length = 2 ** 32 - 1; const [first, ...rest] = a"),
    ("spread arguments (sparse)", "const a = []; a.length = 2 ** 32 - 1; Math.max(...a)"),
    ("iterator toArray (sparse)", "const a = []; a.length = 2 ** 32 - 1; a.values().toArray()"),
    ("Promise.all (sparse)", "const a = []; a.length = 2 ** 32 - 1; Promise.all(a)"),
    ("JSON.stringify (nested sparse)", "const a = []; a.length = 2 ** 32 - 1; JSON.stringify({ x: [a] })"),
    ("JSON.stringify (sparse, array replacer)", "const a = []; a.length = 2 ** 32 - 1; JSON.stringify({ x: a }, ['x'])"),
    ("JSON.stringify (sparse, replacer function)", "const a = []; a.length = 2 ** 32 - 1; JSON.stringify(a, (k, v) => v)"),
    ("JSON.stringify (proxy of sparse)", "const a = []; a.length = 2 ** 32 - 1; JSON.stringify(new Proxy(a, {}))"),
    ("console.log (sparse)", "const a = []; a.length = 2 ** 32 - 1; console.log(a)"),
    ("join (proxy of sparse)", "const a = []; a.length = 2 ** 32 - 1; Array.prototype.join.call(new Proxy(a, {}), '')"),
    ("join (length getter)", "let n = 0; Array.prototype.join.call({ get length() { return n++ === 0 ? 1 : 2 ** 53 - 2 } }, '')"),
    ("join (inherited length)", "Array.prototype.join.call(Object.create({ length: 2 ** 53 - 2 }), '')"),
    ("join (bound call)", "const a = []; a.length = 2 ** 32 - 1; Function.prototype.call.bind(Array.prototype.join)(a, '')"),
    ("join deleted, then String (sparse)", "const a = []; a.length = 2 ** 32 - 1; delete Array.prototype.join; String(a)"),
    (
        "join replaced by toLocaleString (sparse)",
        "const a = []; a.length = 2 ** 32 - 1; Array.prototype.join = Array.prototype.toLocaleString; String(a)",
    ),
    ("nested join through toString (sparse)", "const a = []; a.length = 2 ** 32 - 1; [a].join('')"),
];

/// How a call ended: `quick` (it returned or threw before the limit), `timeout` (the interrupt or the clock check
/// stopped it), `abandoned` (the host gave up on the thread: a native loop).
fn class_of(code: &str, guarded: bool) -> String {
    let before = abandoned_threads();
    // A limit far above the time of a quick call (a few milliseconds), so that no quick row becomes a timeout on a
    // slow machine. The time is printed for the reader of the output only.
    let settings = RuntimeSettings { load_limit: Duration::from_millis(400), ..RuntimeSettings::default() };
    let started = std::time::Instant::now();
    let result = if guarded {
        RuntimeThread::start(&bundle(code), &settings)
    } else {
        RuntimeThread::start_unguarded_for_tests(&bundle(code), &settings)
    };
    let class = match &result {
        Err(LoadError::Timeout(_)) if abandoned_threads() > before => "abandoned",
        Err(LoadError::Timeout(_)) => "timeout",
        Ok(_) | Err(_) => "quick",
    };
    let how = result.err().map_or("loaded", |error| error.code());
    format!("{class}\t{how} in {} ms", started.elapsed().as_millis())
}

/// The function names of each prototype, as the engine gives them.
fn function_names(prototype: &str) -> Vec<String> {
    let (runtime, _) = RuntimeThread::start(&bundle(""), &RuntimeSettings::default()).unwrap();
    let script = format!(
        "const p = {}; Object.getOwnPropertyNames(p).filter((n) => typeof Object.getOwnPropertyDescriptor(p, n).value === 'function').sort().join(',')",
        prototype_code(prototype)
    );
    runtime.eval_for_tests(&script).unwrap().split(',').map(str::to_string).collect()
}

const PROTOTYPES: [&str; 4] = ["Array.prototype", "TypedArray.prototype", "String.prototype", "Object"];

/// The function names of each prototype in this version of the engine. An upgrade that adds or removes a function
/// fails here, so that the new function gets a row in the table.
const FUNCTIONS: [(&str, &str); 4] = [
    (
        "Array.prototype",
        "at,concat,constructor,copyWithin,entries,every,fill,filter,find,findIndex,findLast,findLastIndex,flat,flatMap,forEach,\
         includes,indexOf,join,keys,lastIndexOf,map,pop,push,reduce,reduceRight,reverse,shift,slice,some,sort,splice,toLocaleString,\
         toReversed,toSorted,toSpliced,toString,unshift,values,with",
    ),
    (
        "TypedArray.prototype",
        "at,constructor,copyWithin,entries,every,fill,filter,find,findIndex,findLast,findLastIndex,forEach,includes,indexOf,join,\
         keys,lastIndexOf,map,reduce,reduceRight,reverse,set,slice,some,sort,subarray,toLocaleString,toReversed,toSorted,toString,\
         values,with",
    ),
    (
        "String.prototype",
        "anchor,at,big,blink,bold,charAt,charCodeAt,codePointAt,concat,constructor,endsWith,fixed,fontcolor,fontsize,includes,\
         indexOf,isWellFormed,italics,lastIndexOf,link,localeCompare,match,matchAll,normalize,padEnd,padStart,repeat,replace,\
         replaceAll,search,slice,small,split,startsWith,strike,sub,substr,substring,sup,toLocaleLowerCase,toLocaleUpperCase,\
         toLowerCase,toString,toUpperCase,toWellFormed,trim,trimEnd,trimLeft,trimRight,trimStart,valueOf",
    ),
    (
        "Object",
        "assign,create,defineProperties,defineProperty,entries,freeze,fromEntries,getOwnPropertyDescriptor,\
         getOwnPropertyDescriptors,getOwnPropertyNames,getOwnPropertySymbols,getPrototypeOf,groupBy,hasOwn,is,isExtensible,\
         isFrozen,isSealed,keys,preventExtensions,seal,setPrototypeOf,values",
    ),
];

/// The rows that are not `quick`, with their class. Each other row is `quick`. With no guard
/// (`FERROBASE_NATIVE_LOOPS_UNGUARDED=1`) these rows were `abandoned` in QuickJS-ng of rquickjs 0.15: `concat`
/// (sparse), `copyWithin`, `flat`, `flatMap`, `join`, `reverse`, `shift`, `slice` (sparse), `sort`, `splice`,
/// `toLocaleString`, `toString` (sparse, through `join`), `unshift`, `JSON.stringify` (sparse), `String` and a
/// template of a sparse array (through `join`), and the spread of a sparse array; the guards make each one `quick`.
/// The rows below stop at the interrupt (their loop calls the interrupt handler), or at the memory limit.
const NOT_QUICK: &[(&str, &str)] = &[
    ("Array.prototype.every (array-like)", "timeout"),
    ("Array.prototype.every (sparse)", "timeout"),
    ("Array.prototype.fill (array-like)", "memory or time"),
    ("Array.prototype.fill (sparse)", "memory or time"),
    ("Array.prototype.filter (array-like)", "timeout"),
    ("Array.prototype.filter (sparse)", "timeout"),
    ("Array.prototype.find (array-like)", "timeout"),
    ("Array.prototype.find (sparse)", "timeout"),
    ("Array.prototype.findIndex (array-like)", "timeout"),
    ("Array.prototype.findIndex (sparse)", "timeout"),
    ("Array.prototype.findLast (array-like)", "timeout"),
    ("Array.prototype.findLast (sparse)", "timeout"),
    ("Array.prototype.findLastIndex (array-like)", "timeout"),
    ("Array.prototype.findLastIndex (sparse)", "timeout"),
    ("Array.prototype.forEach (array-like)", "timeout"),
    ("Array.prototype.forEach (sparse)", "timeout"),
    ("Array.prototype.includes (array-like)", "timeout"),
    ("Array.prototype.includes (sparse)", "timeout"),
    ("Array.prototype.indexOf (array-like)", "timeout"),
    ("Array.prototype.indexOf (sparse)", "timeout"),
    ("Array.prototype.lastIndexOf (array-like)", "timeout"),
    ("Array.prototype.lastIndexOf (sparse)", "timeout"),
    ("Array.prototype.map (sparse)", "timeout"),
    ("Array.prototype.reduce (array-like)", "timeout"),
    ("Array.prototype.reduce (sparse)", "timeout"),
    ("Array.prototype.reduceRight (array-like)", "timeout"),
    ("Array.prototype.reduceRight (sparse)", "timeout"),
    ("Array.prototype.some (array-like)", "timeout"),
    ("Array.prototype.some (sparse)", "timeout"),
    ("JSON.stringify (proxy of sparse)", "timeout"),
    ("new Array(n).fill", "memory or time"),
    ("regular expression backtracking", "timeout"),
];

/// The rows whose call fills memory: `fill` writes each element. They end at the memory limit (a quick
/// `out_of_memory`) or at the time limit, whichever comes first on the machine.
const MEMORY_OR_TIME: &[&str] = &["Array.prototype.fill (array-like)", "Array.prototype.fill (sparse)", "new Array(n).fill"];

#[test]
fn each_native_loop_of_the_engine_ends_at_the_limit_or_at_once() {
    const NAME: &str = "each_native_loop_of_the_engine_ends_at_the_limit_or_at_once";
    if in_child(NAME, WATCHDOG_ALL_FUNCTIONS) {
        // Set to see the classes of the engine with no guard (for an upgrade of the engine).
        let guarded = std::env::var_os("FERROBASE_NATIVE_LOOPS_UNGUARDED").is_none();
        // The test harness writes the test's name with no line end before the child's first line.
        println!();
        for prototype in PROTOTYPES {
            let names = function_names(prototype);
            println!("FUNCTIONS {prototype}\t{}", names.join(","));
            for name in &names {
                for (label, receiver) in receivers(prototype) {
                    let code =
                        format!("{receiver}\nReflect.apply({}[{name:?}], receiver, {})\n", prototype_code(prototype), arguments(name));
                    let code = if prototype == "Object" {
                        format!("{receiver}\nReflect.apply(Object[{name:?}], Object, [receiver, ...{}])\n", arguments(name))
                    } else {
                        code
                    };
                    println!("ROW {prototype}.{name} ({label})\t{}", class_of(&code, guarded));
                }
            }
        }
        for (name, code) in OTHER_CALLS {
            println!("ROW {name}\t{}", class_of(&format!("{code}\n"), guarded));
        }
        println!("ABANDONED {}", abandoned_threads());
        return;
    }
    let stdout = run_child(NAME);
    let functions: BTreeMap<&str, &str> = stdout.lines().filter_map(|line| line.strip_prefix("FUNCTIONS ")?.split_once('\t')).collect();
    let expected_functions: BTreeMap<&str, &str> = FUNCTIONS.into_iter().collect();
    assert_eq!(functions, expected_functions, "{stdout}");
    let rows: BTreeMap<&str, &str> = stdout
        .lines()
        .filter_map(|line| {
            let (row, rest) = line.strip_prefix("ROW ")?.split_once('\t')?;
            let (class, how) = rest.split_once('\t')?;
            // A call that fills memory ends at the memory limit or at the time limit, whichever comes first.
            let ends_at_a_limit = MEMORY_OR_TIME.contains(&row) && (class == "timeout" || how.starts_with("out_of_memory"));
            Some((row, if ends_at_a_limit { "memory or time" } else { class }))
        })
        .collect();
    assert!(rows.len() > 200, "{stdout}");
    let not_quick: BTreeMap<&str, &str> = rows.iter().filter(|(_, class)| **class != "quick").map(|(row, class)| (*row, *class)).collect();
    let expected: BTreeMap<&str, &str> = NOT_QUICK.iter().copied().collect();
    assert_eq!(not_quick, expected, "{stdout}");
    assert!(stdout.contains("ABANDONED 0"), "{stdout}");
}
