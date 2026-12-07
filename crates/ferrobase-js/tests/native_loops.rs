//! KNOWN OPEN: the native loops of QuickJS-ng that do not call the interrupt handler
//! (docs/specs/2026-12-06-js-runtime-3-design.md, section 7.4).
//!
//! The engine does not poll the interrupt handler in these native loops. A load that reaches one ends with `Timeout`
//! after the limit plus the grace (`THREAD_GRACE`), and its thread is abandoned. Closing the class needs an engine
//! patch or a separate process: the owner decides. The table below records each known row with its class; the test
//! fails when a row changes class in either direction, so that an engine upgrade that closes (or opens) a row is seen.
//!
//! Each call runs in its own child process of this test binary: an abandoned thread keeps one core busy until its
//! process ends, so it must not slow the next rows. Four children run at one time. Each child has a watchdog: if a step
//! never returns, the child exits with status 3, so that a failure is a failed test and not a run that hangs. The table
//! test takes about one minute (each abandoned row costs its limit of 1 s plus the grace of 2 s).
use std::collections::BTreeMap;
use std::sync::mpsc;
use std::time::Duration;

use ferrobase_js::{Bundle, LoadError, RuntimeSettings, RuntimeThread, abandoned_threads};

/// The time after which a child gives up: a failure path only. A passing child ends long before it.
const WATCHDOG: Duration = Duration::from_secs(60);

/// True in the child process of the test `name`. The child also starts its watchdog.
fn in_child(name: &str) -> bool {
    if std::env::var("FERROBASE_CHILD").ok().as_deref() != Some(name) {
        return false;
    }
    // The sender is never dropped, so the watchdog wakes only at its limit.
    let (keep, never) = mpsc::channel::<()>();
    std::mem::forget(keep);
    std::thread::spawn(move || {
        if never.recv_timeout(WATCHDOG).is_err() {
            println!("WATCHDOG: a step of the child did not return");
            std::process::exit(3);
        }
    });
    true
}

/// Runs the test `name` in a child process with the environment `row`, and returns its standard output, after it
/// checks that the child ended by itself with success.
fn run_child(name: &str, row: Option<&str>, fills_memory: bool) -> String {
    let mut command = std::process::Command::new(std::env::current_exe().unwrap());
    command.args(["--exact", name, "--nocapture", "--test-threads", "1"]).env("FERROBASE_CHILD", name);
    if let Some(row) = row {
        command.env("FERROBASE_ROW", row);
    }
    if fills_memory {
        command.env("FERROBASE_FILLS_MEMORY", "1");
    }
    let output = command.output().unwrap();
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

/// A native loop that never polls the interrupt handler: `join` of a sparse array of 2^30 holes.
const NATIVE_LOOP: &str = "const a = []\na.length = 2 ** 30\nglobalThis.a = a\n";

#[test]
fn a_load_in_a_native_loop_past_the_limit_abandons_the_thread() {
    const NAME: &str = "a_load_in_a_native_loop_past_the_limit_abandons_the_thread";
    if in_child(NAME) {
        let result = RuntimeThread::start(&bundle(&format!("{NATIVE_LOOP}a.join('')\n")), &short_limit());
        let code = result.err().map_or("loaded", |error| error.code());
        println!("RESULT {code} {}", abandoned_threads());
        return;
    }
    let stdout = run_child(NAME, None, false);
    assert!(stdout.contains("RESULT timeout 1"), "{stdout}");
}

#[test]
fn dropping_a_runtime_that_does_not_answer_abandons_its_thread() {
    const NAME: &str = "dropping_a_runtime_that_does_not_answer_abandons_its_thread";
    if in_child(NAME) {
        let (runtime, _) = RuntimeThread::start(&bundle(NATIVE_LOOP), &short_limit()).unwrap();
        let answer = runtime.eval_for_tests("a.join('')");
        println!("EVAL {}", answer.is_err());
        drop(runtime);
        println!("RESULT dropped {}", abandoned_threads());
        return;
    }
    let stdout = run_child(NAME, None, false);
    assert!(stdout.contains("EVAL true") && stdout.contains("RESULT dropped 1"), "{stdout}");
}

/// A set-like object of a size of 2^53-1, for the set methods.
const HUGE_SET_LIKE: &str =
    "{ size: 2 ** 53 - 1, has: () => true, keys: () => Iterator.from({ next() { return { done: false, value: 1 } } }) }";

/// The arguments of a call of `name` of `prototype`: the ones that make the function go over the whole receiver.
fn arguments(prototype: &str, name: &str) -> String {
    let arguments = match (prototype, name) {
        ("Iterator.prototype", "drop") => "[2 ** 32 - 2]",
        ("Iterator.prototype", "take" | "chunks" | "windows") => "[2 ** 32 - 1]",
        ("Iterator.prototype", "includes") => "[2]",
        ("Iterator.prototype", "flatMap") => "[() => []]",
        (
            "Set.prototype",
            "union" | "intersection" | "difference" | "symmetricDifference" | "isSubsetOf" | "isSupersetOf" | "isDisjointFrom",
        ) => {
            return format!("[{HUGE_SET_LIKE}]");
        }
        (_, "every") => "[() => true]",
        (_, "some" | "find" | "findIndex" | "findLast" | "findLastIndex" | "filter" | "forEach" | "map" | "flatMap") => "[() => false]",
        (_, "reduce" | "reduceRight") => "[(a) => a, 0]",
        (_, "join") => "['']",
        (_, "indexOf" | "lastIndexOf" | "includes" | "push" | "unshift") => "[1]",
        (_, "fill") => "[0]",
        (_, "copyWithin" | "splice" | "toSpliced" | "with") => "[0, 1]",
        (_, "concat") => "[[1]]",
        (_, "set") => "[{ length: 2 ** 53 - 2 }]",
        (_, "subarray") => "[0, 2 ** 53]",
        (_, "repeat") => "[2 ** 30]",
        (_, "padStart" | "padEnd") => "[2 ** 30, 'ab']",
        (_, "replaceAll" | "replace") => "['x', 'yy']",
        (_, "split" | "normalize" | "localeCompare") => "['']",
        (_, "assign") => "[{}]",
        _ => "[]",
    };
    arguments.to_string()
}

/// The hostile receivers of one prototype: (label, code that makes `receiver`).
fn receivers(prototype: &str) -> &'static [(&'static str, &'static str)] {
    const ARRAY_LIKE: (&str, &str) = ("array-like", "const receiver = { length: 2 ** 53 - 2 }");
    match prototype {
        "Array.prototype" | "Object" => &[("sparse", "const receiver = []; receiver.length = 2 ** 32 - 1"), ARRAY_LIKE],
        "TypedArray.prototype" => &[("typed", "const receiver = new Uint8Array(2 ** 16)"), ARRAY_LIKE],
        "String.prototype" => &[("string", "const receiver = 'x'.repeat(2 ** 16)"), ARRAY_LIKE],
        "Iterator.prototype" => &[
            ("sparse array iterator", "const a = []; a.length = 2 ** 32 - 1; const receiver = a.values()"),
            ("endless iterator", "const receiver = Iterator.from({ next() { return { done: false, value: 1 } } })"),
        ],
        "Map.prototype" => &[("map", "const receiver = new Map([[1, 1]])"), ARRAY_LIKE],
        _ => &[("set", "const receiver = new Set([1])"), ARRAY_LIKE],
    }
}

/// The code that reaches each prototype.
fn prototype_code(prototype: &str) -> &'static str {
    match prototype {
        "Array.prototype" => "Array.prototype",
        "TypedArray.prototype" => "Object.getPrototypeOf(Uint8Array.prototype)",
        "String.prototype" => "String.prototype",
        "Iterator.prototype" => "Iterator.prototype",
        "Map.prototype" => "Map.prototype",
        "Set.prototype" => "Set.prototype",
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
    ("Promise.all (sparse)", "const a = []; a.length = 2 ** 32 - 1; Promise.all(a)"),
    ("JSON.stringify (nested sparse)", "const a = []; a.length = 2 ** 32 - 1; JSON.stringify({ x: [a] })"),
    ("JSON.stringify (sparse, array replacer)", "const a = []; a.length = 2 ** 32 - 1; JSON.stringify({ x: a }, ['x'])"),
    ("JSON.stringify (sparse, replacer function)", "const a = []; a.length = 2 ** 32 - 1; JSON.stringify(a, (k, v) => v)"),
    ("JSON.stringify (proxy of sparse)", "const a = []; a.length = 2 ** 32 - 1; JSON.stringify(new Proxy(a, {}))"),
    ("console.log (sparse)", "const a = []; a.length = 2 ** 32 - 1; console.log(a)"),
    ("join (proxy of sparse)", "const a = []; a.length = 2 ** 32 - 1; Array.prototype.join.call(new Proxy(a, {}), '')"),
    ("join (length getter)", "Array.prototype.join.call({ get length() { return 2 ** 53 - 2 } }, '')"),
    ("join (inherited length)", "Array.prototype.join.call(Object.create({ length: 2 ** 53 - 2 }), '')"),
    ("join (bound call)", "const a = []; a.length = 2 ** 32 - 1; Function.prototype.call.bind(Array.prototype.join)(a, '')"),
    ("nested join through toString (sparse)", "const a = []; a.length = 2 ** 32 - 1; [a].join('')"),
    ("spread of arguments (grown)", "(function () { arguments.length = 2 ** 32 - 1; return [...arguments].length })(1)"),
    (
        "drop of the arguments iterator (grown)",
        "(function () { arguments.length = 2 ** 32 - 1; return arguments[Symbol.iterator]().drop(2 ** 32 - 2).next().done })(1)",
    ),
    (
        "drop of the arguments iterator on an array-like",
        "const v = (function () { return arguments[Symbol.iterator] })(); v.call({ length: 2 ** 53 - 1 }).drop(2 ** 53 - 2).next().done",
    ),
    ("drop of an array iterator (grown)", "const a = [1]; const it = a.keys(); a.length = 2 ** 32 - 1; it.drop(2 ** 32 - 2).next().value"),
    ("Promise.all of arguments (grown)", "(function () { arguments.length = 2 ** 32 - 1; return Promise.all(arguments) })(1)"),
    ("new Set of an array iterator (grown)", "const a = [1]; const it = a.values(); a.length = 2 ** 32 - 1; new Set(it).size"),
    ("new Map of an array iterator (grown)", "const a = [[1, 1]]; const it = a.values(); a.length = 2 ** 32 - 1; new Map(it).size"),
    (
        "Object.fromEntries of an array iterator (grown)",
        "const a = [[1, 1]]; const it = a.values(); a.length = 2 ** 32 - 1; Object.fromEntries(it)",
    ),
    ("toArray of an endless iterator", "Iterator.from({ next() { return { done: false, value: 1 } } }).toArray()"),
    ("Map.groupBy (sparse)", "const a = []; a.length = 2 ** 32 - 1; Map.groupBy(a, () => 1)"),
    ("Object.groupBy (sparse)", "const a = []; a.length = 2 ** 32 - 1; Object.groupBy(a, () => 1)"),
];

const PROTOTYPES: [&str; 7] =
    ["Array.prototype", "TypedArray.prototype", "String.prototype", "Object", "Iterator.prototype", "Map.prototype", "Set.prototype"];

/// The function names of each prototype in this version of the engine. An upgrade that adds or removes a function
/// fails here, so that the new function gets a row in the table.
const FUNCTIONS: [(&str, &str); 7] = [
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
    ("Iterator.prototype", "chunks,drop,every,filter,find,flatMap,forEach,includes,join,map,reduce,some,take,toArray,windows"),
    ("Map.prototype", "clear,constructor,delete,entries,forEach,get,getOrInsert,getOrInsertComputed,has,keys,set,values"),
    (
        "Set.prototype",
        "add,clear,constructor,delete,difference,entries,forEach,has,intersection,isDisjointFrom,isSubsetOf,isSupersetOf,keys,\
         symmetricDifference,union,values",
    ),
];

/// The rows that are not `quick`, with their class. Each other row is `quick` (a value or an error at once).
/// - `timeout`: the loop calls the interrupt handler; the load ends at its limit.
/// - `out_of_memory`: the call fills memory (each row of `FILLS_MEMORY`); it ends at the memory limit.
/// - `abandoned` (KNOWN OPEN): a native loop with no interrupt poll; the host abandons the thread.
const NOT_QUICK: &[(&str, &str)] = &[
    ("Array.from (sparse)", "out_of_memory"),
    ("Array.prototype.concat (sparse)", "abandoned"),
    ("Array.prototype.copyWithin (array-like)", "abandoned"),
    ("Array.prototype.copyWithin (sparse)", "abandoned"),
    ("Array.prototype.every (array-like)", "timeout"),
    ("Array.prototype.every (sparse)", "timeout"),
    ("Array.prototype.fill (array-like)", "out_of_memory"),
    ("Array.prototype.fill (sparse)", "out_of_memory"),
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
    ("Array.prototype.flat (array-like)", "abandoned"),
    ("Array.prototype.flat (sparse)", "abandoned"),
    ("Array.prototype.flatMap (array-like)", "abandoned"),
    ("Array.prototype.flatMap (sparse)", "abandoned"),
    ("Array.prototype.forEach (array-like)", "timeout"),
    ("Array.prototype.forEach (sparse)", "timeout"),
    ("Array.prototype.includes (array-like)", "timeout"),
    ("Array.prototype.includes (sparse)", "timeout"),
    ("Array.prototype.indexOf (array-like)", "timeout"),
    ("Array.prototype.indexOf (sparse)", "timeout"),
    ("Array.prototype.join (array-like)", "abandoned"),
    ("Array.prototype.join (sparse)", "abandoned"),
    ("Array.prototype.lastIndexOf (array-like)", "timeout"),
    ("Array.prototype.lastIndexOf (sparse)", "timeout"),
    ("Array.prototype.map (sparse)", "timeout"),
    ("Array.prototype.reduce (array-like)", "timeout"),
    ("Array.prototype.reduce (sparse)", "timeout"),
    ("Array.prototype.reduceRight (array-like)", "timeout"),
    ("Array.prototype.reduceRight (sparse)", "timeout"),
    ("Array.prototype.reverse (array-like)", "abandoned"),
    ("Array.prototype.reverse (sparse)", "abandoned"),
    ("Array.prototype.shift (array-like)", "abandoned"),
    ("Array.prototype.shift (sparse)", "abandoned"),
    ("Array.prototype.slice (sparse)", "abandoned"),
    ("Array.prototype.some (array-like)", "timeout"),
    ("Array.prototype.some (sparse)", "timeout"),
    ("Array.prototype.sort (array-like)", "abandoned"),
    ("Array.prototype.sort (sparse)", "abandoned"),
    ("Array.prototype.splice (array-like)", "abandoned"),
    ("Array.prototype.splice (sparse)", "abandoned"),
    ("Array.prototype.toLocaleString (array-like)", "abandoned"),
    ("Array.prototype.toLocaleString (sparse)", "abandoned"),
    ("Array.prototype.toString (sparse)", "abandoned"),
    ("Array.prototype.unshift (array-like)", "abandoned"),
    ("Array.prototype.unshift (sparse)", "abandoned"),
    ("concat of a sparse argument", "abandoned"),
    ("concat of a spreadable array-like", "abandoned"),
    ("console.log (sparse)", "out_of_memory"),
    ("drop of an array iterator (grown)", "abandoned"),
    ("drop of the arguments iterator (grown)", "abandoned"),
    ("drop of the arguments iterator on an array-like", "abandoned"),
    ("flat of a nested sparse array", "abandoned"),
    ("flatMap to a sparse array", "abandoned"),
    ("for-of (sparse)", "timeout"),
    ("Iterator.prototype.every (endless iterator)", "timeout"),
    ("Iterator.prototype.every (sparse array iterator)", "timeout"),
    ("Iterator.prototype.find (endless iterator)", "timeout"),
    ("Iterator.prototype.find (sparse array iterator)", "timeout"),
    ("Iterator.prototype.forEach (endless iterator)", "timeout"),
    ("Iterator.prototype.forEach (sparse array iterator)", "timeout"),
    ("Iterator.prototype.includes (endless iterator)", "timeout"),
    ("Iterator.prototype.includes (sparse array iterator)", "abandoned"),
    ("Iterator.prototype.join (endless iterator)", "timeout"),
    ("Iterator.prototype.join (sparse array iterator)", "abandoned"),
    ("Iterator.prototype.reduce (endless iterator)", "timeout"),
    ("Iterator.prototype.reduce (sparse array iterator)", "timeout"),
    ("Iterator.prototype.some (endless iterator)", "timeout"),
    ("Iterator.prototype.some (sparse array iterator)", "timeout"),
    ("Iterator.prototype.toArray (endless iterator)", "out_of_memory"),
    ("Iterator.prototype.toArray (sparse array iterator)", "out_of_memory"),
    ("join (bound call)", "abandoned"),
    ("join (inherited length)", "abandoned"),
    ("join (length getter)", "abandoned"),
    ("join (proxy of sparse)", "abandoned"),
    ("JSON.stringify (nested sparse)", "out_of_memory"),
    ("JSON.stringify (proxy of sparse)", "out_of_memory"),
    ("JSON.stringify (sparse, array replacer)", "out_of_memory"),
    ("JSON.stringify (sparse, replacer function)", "out_of_memory"),
    ("JSON.stringify (sparse)", "out_of_memory"),
    ("Map.groupBy (sparse)", "out_of_memory"),
    ("nested join through toString (sparse)", "abandoned"),
    ("new Array(n).fill", "out_of_memory"),
    ("new Set (sparse)", "timeout"),
    ("new Set of an array iterator (grown)", "timeout"),
    ("Object.groupBy (sparse)", "out_of_memory"),
    ("Promise.all (sparse)", "out_of_memory"),
    ("Promise.all of arguments (grown)", "out_of_memory"),
    ("regular expression backtracking", "timeout"),
    ("rest destructuring (sparse)", "out_of_memory"),
    ("Set.prototype.symmetricDifference (set)", "timeout"),
    ("Set.prototype.union (set)", "timeout"),
    ("spread (sparse)", "out_of_memory"),
    ("spread arguments (sparse)", "out_of_memory"),
    ("spread of arguments (grown)", "out_of_memory"),
    ("spread of entries (sparse)", "out_of_memory"),
    ("spread of keys (sparse)", "out_of_memory"),
    ("String (sparse)", "abandoned"),
    ("template (sparse)", "abandoned"),
    ("toArray of an endless iterator", "out_of_memory"),
];

/// The rows whose call fills memory, in a native loop or in JS. Each runs with a time limit of 30 s: it ends at the
/// memory limit (8 MiB, in less than 1 s on the measuring machine), never at the time limit, so its class does not
/// depend on the speed of the machine. A native loop of these rows that fills memory more slowly is a bounded call: it
/// would be abandoned only if it ran longer than the time limit plus the grace.
const FILLS_MEMORY: &[&str] = &[
    "Array.from (sparse)",
    "Array.prototype.fill (array-like)",
    "Array.prototype.fill (sparse)",
    "Iterator.prototype.toArray (endless iterator)",
    "Iterator.prototype.toArray (sparse array iterator)",
    "JSON.stringify (nested sparse)",
    "JSON.stringify (proxy of sparse)",
    "JSON.stringify (sparse)",
    "JSON.stringify (sparse, array replacer)",
    "JSON.stringify (sparse, replacer function)",
    "Map.groupBy (sparse)",
    "Object.groupBy (sparse)",
    "Promise.all (sparse)",
    "Promise.all of arguments (grown)",
    "console.log (sparse)",
    "new Array(n).fill",
    "rest destructuring (sparse)",
    "spread (sparse)",
    "spread arguments (sparse)",
    "spread of arguments (grown)",
    "spread of entries (sparse)",
    "spread of keys (sparse)",
    "toArray of an endless iterator",
];

/// The time limit of a row: far above the time of a quick call (a few milliseconds), so that no quick row becomes a
/// timeout on a busy machine.
const ROW_LIMIT: Duration = Duration::from_secs(1);

/// The time limit of a row of `FILLS_MEMORY`.
const MEMORY_ROW_LIMIT: Duration = Duration::from_secs(30);

/// How a call ended: `quick` (it returned or threw before the limit), `out_of_memory`, `timeout` (the interrupt or the
/// clock check stopped it), `abandoned` (the host gave up on the thread: a native loop); then the error code and the
/// time, for the reader of the output only.
fn class_of(code: &str, limit: Duration) -> String {
    let before = abandoned_threads();
    // A small memory limit, so that a call that fills memory ends at once.
    let settings = RuntimeSettings { load_limit: limit, memory_bytes: 8 * 1024 * 1024 };
    let started = std::time::Instant::now();
    let result = RuntimeThread::start(&bundle(code), &settings);
    let class = match &result {
        Err(LoadError::Timeout(_)) if abandoned_threads() > before => "abandoned",
        Err(LoadError::Timeout(_)) => "timeout",
        Err(LoadError::MemoryLimit { .. }) => "out_of_memory",
        Ok(_) | Err(_) => "quick",
    };
    let how = result.err().map_or("loaded", |error| error.code());
    format!("{class}\t{how} in {} ms", started.elapsed().as_millis())
}

/// The function names of each prototype, as the engine gives them.
fn function_names(prototype: &str) -> String {
    let (runtime, _) = RuntimeThread::start(&bundle(""), &RuntimeSettings::default()).unwrap();
    let script = format!(
        "const p = {}; Object.getOwnPropertyNames(p).filter((n) => typeof Object.getOwnPropertyDescriptor(p, n).value === 'function').sort().join(',')",
        prototype_code(prototype)
    );
    runtime.eval_for_tests(&script).unwrap()
}

/// Each row of the table: its name and its code.
fn rows(functions: &BTreeMap<&str, String>) -> Vec<(String, String)> {
    let mut rows = Vec::new();
    for prototype in PROTOTYPES {
        for name in functions[prototype].split(',') {
            for (label, receiver) in receivers(prototype) {
                let code = if prototype == "Object" {
                    format!("{receiver}\nReflect.apply(Object[{name:?}], Object, [receiver, ...{}])\n", arguments(prototype, name))
                } else {
                    format!(
                        "{receiver}\nReflect.apply({}[{name:?}], receiver, {})\n",
                        prototype_code(prototype),
                        arguments(prototype, name)
                    )
                };
                rows.push((format!("{prototype}.{name} ({label})"), code));
            }
        }
    }
    for (name, code) in OTHER_CALLS {
        rows.push(((*name).to_string(), format!("{code}\n")));
    }
    rows
}

#[test]
fn each_native_loop_of_the_engine_has_its_known_class() {
    const NAME: &str = "each_native_loop_of_the_engine_has_its_known_class";
    if in_child(NAME) {
        let Ok(code) = std::env::var("FERROBASE_ROW") else { panic!("the child of a row needs FERROBASE_ROW") };
        let limit = if std::env::var_os("FERROBASE_FILLS_MEMORY").is_some() { MEMORY_ROW_LIMIT } else { ROW_LIMIT };
        // The test harness writes the test's name with no line end before the child's first line.
        println!("\nCLASS\t{}", class_of(&code, limit));
        return;
    }
    let functions: BTreeMap<&str, String> = PROTOTYPES.into_iter().map(|prototype| (prototype, function_names(prototype))).collect();
    let expected_functions: BTreeMap<&str, String> =
        FUNCTIONS.into_iter().map(|(prototype, names)| (prototype, names.to_string())).collect();
    assert_eq!(functions, expected_functions);
    let rows = rows(&functions);
    assert!(rows.len() > 300, "{}", rows.len());
    // Four children at one time.
    let results: Vec<(String, String, String)> = std::thread::scope(|scope| {
        let workers: Vec<_> = rows
            .chunks(rows.len().div_ceil(4))
            .map(|chunk| {
                scope.spawn(move || {
                    chunk
                        .iter()
                        .map(|(row, code)| {
                            let stdout = run_child(NAME, Some(code), FILLS_MEMORY.contains(&row.as_str()));
                            let line =
                                stdout.lines().find_map(|line| line.strip_prefix("CLASS\t")).unwrap_or_else(|| panic!("{row}: {stdout}"));
                            let (class, how) = line.split_once('\t').unwrap_or_else(|| panic!("{row}: {line}"));
                            (row.clone(), class.to_string(), how.to_string())
                        })
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        workers.into_iter().flat_map(|worker| worker.join().unwrap()).collect()
    });
    let report: String = results.iter().map(|(row, class, how)| format!("{row}\t{class}\t{how}\n")).collect();
    let not_quick: BTreeMap<&str, &str> =
        results.iter().filter(|(_, class, _)| class != "quick").map(|(row, class, _)| (row.as_str(), class.as_str())).collect();
    let expected: BTreeMap<&str, &str> = NOT_QUICK.iter().copied().collect();
    assert_eq!(not_quick, expected, "{report}");
}
