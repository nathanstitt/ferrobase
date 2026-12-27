//! KNOWN OPEN: the native loops of QuickJS-ng that do not call the interrupt handler
//! (docs/specs/2026-12-06-js-runtime-3-design.md, section 7.4).
//!
//! The engine does not poll the interrupt handler in these native loops. A load that reaches one ends with `Timeout`
//! after the wall backstop of the load (two times its limit) plus the grace (`THREAD_GRACE`), and its thread is
//! abandoned. Closing the class needs an engine
//! patch or a separate process: the owner decides. The table below records each known row with its class; the test
//! fails when a row changes class in either direction, so that an engine upgrade that closes (or opens) a row is seen.
//!
//! Each call runs in its own child process of this test binary: an abandoned thread keeps one core busy until its
//! process ends, so it must not slow the next rows. Four children run at one time. Each child has a watchdog: if a step
//! never returns, the child exits with status 3, so that a failure is a failed test and not a run that hangs. The
//! watchdog of a row is `HANG_GUARD` past the longest wait of the host for its load (`child_guard`), so it never ends a
//! child before the bounded stop path of the load. The table test takes about two minutes (about 128 s in one run): a
//! row that fills the memory has a limit of 30 s, so it costs the wall backstop of 60 s plus the grace of 2 s; each
//! other abandoned row costs the wall backstop of its limit of 1 s, 2 s, plus the grace; a row that runs on the CPU ends
//! at its CPU limit of 1 s.
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use ferrobase_data::SystemTimer;
use ferrobase_js::{Bundle, EngineCounts, LoadError, RawRegistration, RuntimeKind, RuntimeSettings, RuntimeThread, THREAD_GRACE};

use crate::native_rows::{NOT_QUICK, OTHER_CALLS, PROTOTYPES, prototype_code, receivers, row_code};
use crate::support::{HANG_GUARD, in_child_guarded, in_child_of, test_path};

/// True in the child process of the test `name`. The child also starts the watchdog of the support module, whose line
/// names the wait in progress.
fn in_child(name: &str) -> bool {
    in_child_of("FERROBASE_CHILD", name)
}

/// The watchdog of a child that loads under `limit`: `HANG_GUARD` past the longest wait of the host for the load (the
/// wall backstop of `limit` plus `THREAD_GRACE`). So the watchdog never ends the child before the bounded stop path of
/// the load that the test observes.
fn child_guard(limit: Duration) -> Duration {
    let backstop = ferrobase_js::load_backstop(limit).unwrap_or(Duration::MAX);
    HANG_GUARD.saturating_add(backstop).saturating_add(THREAD_GRACE)
}

/// A row of the table that a child runs: its name, for the messages of the parent, and its code.
struct Row<'a> {
    name: &'a str,
    code: &'a str,
}

/// Runs the test `name` in a child process with the environment of `row`, and returns its standard output, after it
/// checks that the child ended by itself with success. A failure names the row.
fn run_child(name: &str, row: Option<Row<'_>>, fills_memory: bool) -> String {
    let mut command = std::process::Command::new(std::env::current_exe().unwrap());
    command.args(["--exact", &test_path(module_path!(), name), "--nocapture", "--test-threads", "1"]).env("FERROBASE_CHILD", name);
    let label = row.as_ref().map_or_else(|| name.to_string(), |row| format!("the row {}", row.name));
    if let Some(row) = row {
        command.env("FERROBASE_ROW", row.code);
    }
    if fills_memory {
        command.env("FERROBASE_FILLS_MEMORY", "1");
    }
    let output = command.output().unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    assert!(output.status.success(), "{label}: status {:?}\n{stdout}\n{}", output.status, String::from_utf8_lossy(&output.stderr));
    stdout
}

fn bundle(code: &str) -> Bundle {
    Bundle::single(ferrobase_data::PackageName::parse("notes").unwrap(), code, None, "native-loops")
}

fn short_limit() -> RuntimeSettings {
    RuntimeSettings { load_limit: Duration::from_millis(50), ..RuntimeSettings::default() }
}

/// Starts a write thread for `bundle` with `settings`, on the system clock, with the counts `counts`.
fn start_counted(
    bundle: &Bundle,
    settings: &RuntimeSettings,
    counts: &Arc<EngineCounts>,
) -> Result<(RuntimeThread, Vec<RawRegistration>), LoadError> {
    RuntimeThread::start_counted(bundle, settings, RuntimeKind::Write, Arc::new(SystemTimer), counts.clone())
}

/// A native loop that never polls the interrupt handler: `join` of a sparse array of 2^30 holes.
const NATIVE_LOOP: &str = "const a = []\na.length = 2 ** 30\nglobalThis.a = a\n";

/// The JS before the native loop must not stop at the limit of 50 ms, also when the machine is busy: the child turns
/// the time ends of the interrupt handler off, so only the host's wait (the limit plus the grace) ends the load.
#[test]
fn a_load_in_a_native_loop_past_the_limit_abandons_the_thread() {
    const NAME: &str = "a_load_in_a_native_loop_past_the_limit_abandons_the_thread";
    if in_child(NAME) {
        // This test proves the host's abandon path only; each_native_loop_of_the_engine_has_its_known_class proves that a native join ignores the interrupt.
        ferrobase_js::time_interrupts_off_for_tests(true);
        let counts = EngineCounts::new();
        // The code before the native loop uses microseconds of CPU, and the CPU limit of the load counts only from the
        // entry module, so no limit ends the load before the loop, also on a loaded machine. The wall backstop
        // (2 x 500 ms) is large against a delay of the OS scheduler. So the load reaches the loop, which never polls,
        // and the host abandons the thread after the backstop plus the grace.
        let settings = RuntimeSettings { load_limit: Duration::from_millis(500), ..RuntimeSettings::default() };
        let result = start_counted(&bundle(&format!("{NATIVE_LOOP}a.join('')\n")), &settings, &counts);
        let code = result.err().map_or("loaded", |error| error.code());
        println!("RESULT {code} {}", counts.abandoned());
        return;
    }
    let stdout = run_child(NAME, None, false);
    assert!(stdout.contains("RESULT timeout 1"), "{stdout}");
}

/// As above: the evaluation before the native loop must not stop at its limit of 50 ms on a busy machine.
#[test]
fn dropping_a_runtime_that_does_not_answer_abandons_its_thread() {
    const NAME: &str = "dropping_a_runtime_that_does_not_answer_abandons_its_thread";
    if in_child(NAME) {
        // This test proves the host's abandon path only; each_native_loop_of_the_engine_has_its_known_class proves that a native join ignores the interrupt.
        ferrobase_js::time_interrupts_off_for_tests(true);
        let counts = EngineCounts::new();
        let (runtime, _) = start_counted(&bundle(NATIVE_LOOP), &short_limit(), &counts).unwrap();
        let answer = runtime.eval_for_tests("a.join('')");
        println!("EVAL {}", answer.is_err());
        drop(runtime);
        println!("RESULT dropped {}", counts.abandoned());
        return;
    }
    let stdout = run_child(NAME, None, false);
    assert!(stdout.contains("EVAL true") && stdout.contains("RESULT dropped 1"), "{stdout}");
}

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

/// The rows whose call fills memory, in a native loop or in JS. Each runs with a time limit of 30 s: it ends at the
/// memory limit (8 MiB, in less than 1 s on the measuring machine), never at the time limit, so its class does not
/// depend on the speed of the machine. A native loop of these rows that fills memory more slowly is a bounded call: it
/// would be abandoned only if it ran longer than the time limit plus the grace.
const FILLS_MEMORY: &[&str] = &[
    "Array.from (sparse)",
    "Array.prototype.fill (array-like)",
    "Array.prototype.fill (sparse)",
    "Iterator.prototype.join (endless iterator)",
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
    let counts = EngineCounts::new();
    // A small memory limit, so that a call that fills memory ends at once.
    let settings = RuntimeSettings { load_limit: limit, loaded_memory_max_bytes: 8 * 1024 * 1024, memory_bytes: 8 * 1024 * 1024 };
    let started = std::time::Instant::now();
    let result = start_counted(&bundle(code), &settings, &counts);
    let class = match &result {
        Err(LoadError::Timeout(_)) if counts.abandoned() > 0 => "abandoned",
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
                rows.push((format!("{prototype}.{name} ({label})"), row_code(prototype, name, receiver)));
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
    // The limit of the row of a child; the watchdog of the child follows it.
    let limit = if std::env::var_os("FERROBASE_FILLS_MEMORY").is_some() { MEMORY_ROW_LIMIT } else { ROW_LIMIT };
    if in_child_guarded("FERROBASE_CHILD", NAME, child_guard(limit)) {
        let Ok(code) = std::env::var("FERROBASE_ROW") else { panic!("the child of a row needs FERROBASE_ROW") };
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
                ferrobase_log::spawn_scoped(scope, move || {
                    chunk
                        .iter()
                        .map(|(row, code)| {
                            let stdout = run_child(NAME, Some(Row { name: row, code }), FILLS_MEMORY.contains(&row.as_str()));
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
    let expected: BTreeMap<&str, &str> = NOT_QUICK.iter().copied().collect();
    let not_quick: BTreeMap<&str, &str> = results
        .iter()
        .filter(|(_, class, _)| class != "quick")
        .map(|(row, class, _)| (row.as_str(), either_class(expected.get(row.as_str()).copied(), class)))
        .collect();
    assert_eq!(not_quick, expected, "{report}");
}

/// The class of a row as the table states it: a row of the class `out_of_memory_or_timeout` gives one of the two by
/// the heap at the failure (facts file, section 13.5).
fn either_class<'a>(expected: Option<&'static str>, class: &'a str) -> &'a str {
    match (expected, class) {
        (Some("out_of_memory_or_timeout"), "out_of_memory" | "timeout") => "out_of_memory_or_timeout",
        _ => class,
    }
}
