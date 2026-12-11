//! The rows of the known native loops of the engine (`tests/native_loops.rs`): the code of each row and the rows that
//! are not quick, with their class. `tests/engine.rs` runs the first `abandoned` row in a call.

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
pub fn receivers(prototype: &str) -> &'static [(&'static str, &'static str)] {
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
pub fn prototype_code(prototype: &str) -> &'static str {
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
pub const OTHER_CALLS: &[(&str, &str)] = &[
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

/// The prototypes whose functions the table walks.
pub const PROTOTYPES: [&str; 7] =
    ["Array.prototype", "TypedArray.prototype", "String.prototype", "Object", "Iterator.prototype", "Map.prototype", "Set.prototype"];

/// The code of the row of the function `name` of `prototype` on the receiver that `receiver` makes.
pub fn row_code(prototype: &str, name: &str, receiver: &str) -> String {
    if prototype == "Object" {
        format!("{receiver}\nReflect.apply(Object[{name:?}], Object, [receiver, ...{}])\n", arguments(prototype, name))
    } else {
        format!("{receiver}\nReflect.apply({}[{name:?}], receiver, {})\n", prototype_code(prototype), arguments(prototype, name))
    }
}

/// The code of the row `row`, by its name; `None` for a name that is not a row.
pub fn code_of(row: &str) -> Option<String> {
    if let Some((_, code)) = OTHER_CALLS.iter().find(|(name, _)| *name == row) {
        return Some(format!("{code}\n"));
    }
    let (head, label) = row.strip_suffix(')')?.rsplit_once(" (")?;
    let prototype = PROTOTYPES.into_iter().find(|prototype| head.strip_prefix(prototype).is_some_and(|rest| rest.starts_with('.')))?;
    let name = &head[prototype.len() + 1..];
    let (_, receiver) = receivers(prototype).iter().find(|(known, _)| *known == label)?;
    Some(row_code(prototype, name, receiver))
}

/// The rows that are not `quick`, with their class. Each other row is `quick` (a value or an error at once).
/// - `timeout`: the loop calls the interrupt handler; the load ends at its limit.
/// - `out_of_memory`: the call fills memory (each row of `FILLS_MEMORY`); it ends at the memory limit.
/// - `abandoned` (KNOWN OPEN): a native loop with no interrupt poll; the host abandons the thread.
/// - `out_of_memory_or_timeout`: the call fills memory, and the heap at the failure decides the form of the error
///   (facts file, section 13.5). The uncatchable `InternalError` ends it at the memory limit (`out_of_memory`); the
///   `null` form is caught by the call itself, which goes on until its time limit (`timeout`). A loop that polls the
///   interrupt handler and grows memory at each step (`Iterator.prototype.join` of an endless iterator) has this class
///   too: the speed of the build decides whether the memory limit or the time limit comes first (a release build
///   reaches the memory limit).
pub const NOT_QUICK: &[(&str, &str)] = &[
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
    ("Iterator.prototype.join (endless iterator)", "out_of_memory_or_timeout"),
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
    // `Promise.all` catches an abrupt completion of its loop, so it catches the `null` form: macOS gave
    // `out_of_memory`, Linux `timeout`, after the module `ferrobase:server` of Task 12B changed the heap of a load.
    ("Promise.all (sparse)", "out_of_memory_or_timeout"),
    // The same loop of `Promise.all` over the arguments: macOS gave `timeout` in one full run of the crate (part 1
    // fixes), `out_of_memory` before. The class is the heap at the failure, as for the row above.
    ("Promise.all of arguments (grown)", "out_of_memory_or_timeout"),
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
