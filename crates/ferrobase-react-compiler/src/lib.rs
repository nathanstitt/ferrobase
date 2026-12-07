//! React Compiler for one file: text in, text and a source map out.
//!
//! The compiler is `oxc_react_compiler` from the source of Oxc 0.158.0, vendored in `vendor/oxc_react_compiler`
//! as a copy with two recorded local changes (see its `VENDORED.md`): the release on crates.io (0.143.0) gives no
//! source places inside a compiled function.
//! Oxc 0.158.0 is the Oxc version of Rolldown, so the build links one Oxc version. Only text crosses this
//! interface all the same: the build does not depend on the compiler's syntax tree.
//!
//! # Known limits of the port
//!
//! The port (vendored from Oxc 0.158.0) has three counters for the whole process, and none is reset:
//! - `NEXT_VALUE_ID` (`infer_mutation_aliasing_effects.rs`): `ValueId::new()` adds 1 for each allocation site.
//!   The ids of `ValueId::from_identifier` have the high bit set, so that the two kinds do not collide. After
//!   2^31 calls of `ValueId::new()` in one process, the counter reaches the high bit, and the two kinds of id
//!   can be equal: the compiler can then join two values that are different, with no panic. A long-lived process
//!   (the `serve` command) could reach this count; the bounds below stop it before that.
//! - `REF_ID_COUNTER` (`validate_no_ref_access_in_render.rs`) is a non-max `u32` index: only the one call that
//!   gets `u32::MAX` panics (that file gives [`Outcome::Failed`]); the counter then wraps to 0, and later files
//!   compile.
//! - `COUNTER` (`object_shape.rs`, `next_anon_id`) names generated shapes `<generated_N>`, for the shapes of the
//!   built-in base (made one time in each process) and for the shapes that each compile adds. It is a `u32`, and it
//!   wraps after 2^32 calls in one process. After the wrap, a shape that a compile adds can get the name of a shape
//!   of the base. `ShapeRegistry::get` reads the compile's own shapes first, so that compile no longer sees the
//!   built-in shape: the compiler can then infer a wrong type for a value and give wrong output (for example, a
//!   memo that is wrong). This is a limit of the same class as `NEXT_VALUE_ID`: only a long-lived process can
//!   reach the count.
//!
//! **The safe range.** The first recorded local change of the vendored copy adds three functions that read these
//! counters (`vendor/oxc_react_compiler/VENDORED.md`, "Local changes"). [`counters`] reads them. [`compile`] reads them before
//! and after each compile, and compares each with its bound in [`Bounds::SAFE`]: 2^30 for `NEXT_VALUE_ID` (half of
//! its 2^31 values), 2^31 for the two others (half of 2^32). A compile that starts with a counter at or above its
//! bound does not run. A compile that ends with a counter at or above its bound is discarded. Both are
//! [`Outcome::Failed`] with [`LIMIT_REASON`], which tells the operator to restart the process. A cache must not keep
//! such a failure. [`process_is_inside_safe_range`] tells whether each counter is below its bound.
//!
//! The half above each bound is the margin for the compiles that started inside the range. Each such compile, on
//! each thread, must take more than 2^30 steps of one counter before the sum passes a wrap point. The most steps
//! that one compile took in a measurement of 924 compiles (2026-12-06, the corpus of this crate, the example app,
//! the build's fixtures and the `.js` files of `expo-router`, `@react-navigation/*`, `react-native-reanimated`,
//! `react-native-gesture-handler`, `react-native-screens`, `react-native-safe-area-context` and `expo`) were 1662
//! (`NEXT_VALUE_ID`), 304 (`COUNTER`) and 18 (`REF_ID_COUNTER`).
//!
//! An estimate from the size of the source cannot replace the real counters. A function gets one `ValueId` for each
//! value that it and its nested functions capture, so the steps for each byte have no bound. On the corpus the most
//! was 0.0785 steps of `NEXT_VALUE_ID` for each byte. A component with 200 locals that an arrow nested 14 deep
//! captures took 3420 steps for 4390 bytes (0.78 for each byte), and the rate grows with the depth (`tests/bounds.rs`
//! has a smaller one). The crate had a budget of source bytes before it read the real counters; it is removed.
//!
//! The order in which threads take numbers from these counters does not change the output: a test compiles
//! the same files on parallel threads and compares the bytes and the diagnostics (`tests/parallel.rs`).
//!
//! A stack overflow in the port or in Oxc is not a panic: it ends the process, and [`compile`] cannot catch
//! it. The caller must run [`compile`] on a thread with a large enough stack (`tests/stack.rs` measures one).
//!
//! **A catch parameter.** The compiler (port and plugin) does not take a catch parameter as a value that changes
//! between renders: a memo block in a catch body (also in a `useMemo` callback or an IIFE, which the compiler
//! inlines) can be tested on the sentinel only, and a later render with another error shows the first one. And when
//! a nested function uses the parameter, the port's output can assign a name that it does not declare. [`compile`]
//! does not give the port a component or hook in which a catch parameter is used at any depth (`catch_capture.rs`):
//! it stays as the app wrote it, and the report lists it as skipped (`Invariant`). A catch with no parameter, or a
//! parameter that nothing uses, does not decline; a `try`/`catch` in a function declared at module level keeps the
//! component that calls it compiled.
//!
//! **Slow compiles.** Before the second local change of the vendored copy, the time of one compile doubled with each
//! level of nested closures: the port's `rename_variables` walked a function nested N deep 2^(N-1) times (release
//! build, 20 locals that an arrow nested N deep captures: N = 24, 18.6 s; N = 26, 55 s). Now it walks each function
//! once (`tests/deep_nesting.rs` counts the walks), and the time grows with a small power of the depth. Measurements
//! after the change (2026-12-07, a debug build): 20 locals, N = 20, 17 ms; N = 40, 58 ms; N = 60, 184 ms; 200 locals,
//! N = 50, 1.4 s; N = 100, 3.6 s. [`compile`] has no
//! time limit: a thread cannot be stopped from outside. A file-level `"use no memo"` (or `"use no forget"`) is the way
//! out: [`compile`] does not give such a file to the port. A function-level directive does not help: the port compiles
//! the function and then drops the result, as the Babel plugin does.
//!
//! A panic is caught on any thread. Its place (`file:line`) comes from this crate's panic hook, which the
//! first [`compile`] installs over the hook that was there. If other code sets a hook after that, a caught
//! panic still becomes [`Outcome::Failed`] with its message, but it loses its place, and the new hook
//! prints it on stderr (`guard.rs` tests this).
//!
//! # Functions that the compiler does not compile
//!
//! Each compile candidate (a function that the compiler takes as a component or a hook) is in exactly one of
//! these groups: compiled (the compiler put its own body into the function; a function with no memo slot has
//! no cache call), skipped ([`Skipped`]), or opted out (a `"use no memo"` directive, counted). The port skips
//! some functions with no diagnostic (the Babel plugin compiles them): a function with a `using` or `await using`
//! declaration, and a function with an inline TypeScript `enum` in a block that is not the function's body or
//! whose members a nested function reads (`build_hir.rs`). Such a function is skipped with the reason
//! [`NO_REASON`]. (The port of 0.143.0 skipped each function with an inline `enum`; this port compiles one in
//! the function's body.) The port does not read a file that already imports the memo cache function: such a
//! file is [`Outcome::AlreadyCompiled`], with no group for its functions.
//!
//! The reason of a diagnostic is `[ReactCompiler] <category>: <message>`: the port gives the category (for
//! example `Refs`) as the diagnostic's code, and the crate puts it before the message.
//!
//! # Suppression comments
//!
//! The port skips a function that holds a Flow suppression (`$FlowFixMe[react-rule…]`, `$FlowExpectedError`,
//! `$FlowIssue`), with a `Suppression` diagnostic at the comment. ESLint suppressions of
//! `react-hooks/exhaustive-deps` and `react-hooks/rules-of-hooks` do not stop the compiler: the crate gives the
//! port an empty list of ESLint rules (`eslint_suppression_rules`). The port's default is to read them always
//! and to skip each function that such a comment covers, as `babel-plugin-react-compiler` 1.0.0 does. The crate
//! keeps the choice of upstream React, which facebook/react fca172e3f3 made (#35184, 2025-11-24): with its own
//! checks of memo dependencies and hook calls on (`validate_exhaustive_memoization_dependencies`,
//! `validate_hooks_usage`, both on here), the compiler finds wrong memo dependencies and hook calls itself, so a
//! suppression (for example in a `useEffect`) need not stop it. The plugin build of the reference test
//! (`babel-plugin-react-compiler` 0.0.0-experimental-a1856f3-20260507) does the same.
//!
//! The check of an unused `useMemo` result (`validate_no_void_use_memo`) is on, as in upstream React (the port's
//! default is off, as in 1.0.0): it gives notes, and the function is compiled all the same.
//!
//! # Places
//!
//! A line or a column in this crate is from 1. A column counts UTF-16 code units (as editors and source maps
//! do). A line ends at LF, CRLF or CR. A byte-order mark at the start of the file is not counted.
mod bounds;
mod candidates;
mod catch_capture;
mod compiled;
mod group;
mod guard;

pub use bounds::{Bounds, Counters, LIMIT_REASON, counters};

use std::path::{Path, PathBuf};

use oxc_allocator::Allocator;
use oxc_codegen::{Codegen, CodegenOptions, CommentOptions};
use oxc_diagnostics::OxcDiagnostic;
use oxc_parser::{Parser, ParserReturn};
use oxc_react_compiler::{CompileResult, CompilerTarget, PluginOptions};
use oxc_semantic::SemanticBuilder;
use oxc_span::SourceType;

/// The crate that compiles. It is vendored (`vendor/oxc_react_compiler`).
pub const COMPILER_CRATE: &str = "oxc_react_compiler";
/// The version of [`COMPILER_CRATE`]: the Oxc release of its vendored source (the tag `crates_v<version>`). The
/// vendored manifest still says 0.143.0, the last release of the crate on crates.io; this is not that code. A
/// test compares the version with `VENDORED.md` and with the Oxc crates of Cargo.lock.
pub const COMPILER_VERSION: &str = "0.158.0";
/// The React version that the output is for.
pub const REACT_TARGET: &str = "19";
/// The module that the output imports.
pub const RUNTIME_MODULE: &str = "react/compiler-runtime";
/// The reason of a [`Skipped`] function that the compiler did not compile and gave no diagnostic for. Its
/// place is the place of the function.
pub const NO_REASON: &str = "not compiled; the compiler gave no reason";
/// The start of the reason of an [`Outcome::Failed`] that comes from a caught panic. Such a failure is not a function
/// of the input alone (the place in the reason comes from the process's panic hook, and the port has counters for
/// the whole process), so a cache must not keep it.
pub const PANIC_REASON: &str = "the compiler stopped: ";
/// The hash of the vendored copy (`vendor/`), read from its one record, the line `hash: <hex>` of
/// `vendor/oxc_react_compiler/VENDORED.md`. A test compares the record with the files. A cache key holds it, so a
/// local change of the copy (with the same [`COMPILER_VERSION`]) is another key.
pub const VENDORED_HASH: &str = recorded_hash(include_str!("../../../vendor/oxc_react_compiler/VENDORED.md"));
/// The version of this crate's own code around the compiler (each file of `src/`, and `Cargo.toml`, which pins the
/// Oxc parser and printer). A cache key holds it: a change of that code can change the result for a file while
/// [`COMPILER_VERSION`] and [`VENDORED_HASH`] stay. The test `tests/wrapper_version.rs` records the hash of those files
/// for each version, and fails when they change and this number does not.
pub const WRAPPER_VERSION: u32 = 12;
/// The `name version` of each package that the output of [`compile`] can depend on, one on each line, sorted: the
/// closure of this crate's dependencies in `Cargo.lock`, which the build script reads (`build.rs`). A cache key holds
/// it, so a `cargo update` that changes a crate of the compiler (for example `indexmap` or `rustc-hash`, which can
/// change an iteration order) is another key.
pub const DEPENDENCIES: &str = include_str!(concat!(env!("OUT_DIR"), "/dependencies.txt"));

/// The 64 characters after the first line start `hash: ` of `record`. A record with no such line does not compile.
const fn recorded_hash(record: &'static str) -> &'static str {
    const HEAD: &[u8] = b"\nhash: ";
    const LENGTH: usize = 64;
    let bytes = record.as_bytes();
    let mut at = 0;
    while at + HEAD.len() + LENGTH <= bytes.len() {
        let mut matched = 0;
        while matched < HEAD.len() && bytes[at + matched] == HEAD[matched] {
            matched += 1;
        }
        if matched == HEAD.len() {
            let (_, rest) = bytes.split_at(at + HEAD.len());
            let (hash, _) = rest.split_at(LENGTH);
            if let Ok(text) = std::str::from_utf8(hash) {
                return text;
            }
        }
        at += 1;
    }
    panic!("vendor/oxc_react_compiler/VENDORED.md has no line `hash: <64 hex characters>`")
}

/// One file. `name` is the file as the app shows it (`app/index.tsx`): it gives the syntax, and it is the
/// source name of the map.
#[derive(Debug, Clone, Copy)]
pub struct Input<'a> {
    /// The file as the app shows it. Its extension gives the syntax (with [`Options::jsx_in_js`]).
    pub name: &'a str,
    /// The text of the file.
    pub source: &'a str,
    /// Make a source map of the output.
    pub map: bool,
    /// The options that a caller chooses. Each is in [`options_text`].
    pub options: Options,
}

/// The options of [`compile`] that a caller chooses. Each one can change the outcome of a file, so
/// [`options_text`] names each one: an id or a cache key that hashes the text sees every option. Add a field
/// here only with its name in [`options_text`] (its destructuring fails to compile until then) and in the test
/// `each_option_changes_the_options_text`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Options {
    /// Read `.js` with JSX. `.mjs` and `.cjs` stay JavaScript with no JSX, as in the Ferrobase builds (their Rolldown
    /// `module_types` entry is for `.js` only). Set it as the bundler that reads the output does. Both Ferrobase
    /// builds read `.js` with JSX (React Native apps and packages put JSX in `.js` files). Rolldown's default reads
    /// `.js` with no JSX: there, a JSX element is its syntax error, which it reports at the source's place.
    pub jsx_in_js: bool,
    /// Whether the compiler moves a function that reads no local value to a module-level `_temp` (see
    /// [`Outlining`]).
    pub outlining: Outlining,
}

/// Function outlining of the compiler: a function expression that reads no local value of its component moves to a
/// module-level function `_temp` (`_temp2`, …), and the component passes its name.
///
/// The web build keeps it on, as `babel-plugin-react-compiler` has it. The native build turns it off: the worklets
/// transform finds a worklet by its place (the argument of a Reanimated hook, of a gesture builder method or of a
/// layout animation's `withCallback`), and it does not follow a name in every place (not in `withCallback`). A
/// callback that the compiler moved there would not be a worklet, and would fail on the UI thread. Off, each
/// function stays where the app wrote it, as the worklets transform reads uncompiled code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outlining {
    /// The compiler outlines functions (its default).
    On,
    /// The compiler does not outline functions.
    Off,
}

impl Outlining {
    /// The option as [`options_text`] names it: `on` or `off`.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Outlining::On => "on",
            Outlining::Off => "off",
        }
    }
}

/// A function that the compiler did not compile: a function that the compiler takes as a component or a
/// hook, with the functions inside it. Line and column give the start of the function (see "Places" in the
/// crate's documentation). An entry for diagnostics outside each such function has no name, and the place of
/// its diagnostic; both are 0 when the compiler gives no place. The field order gives the source order.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Skipped {
    /// The line of the function, from 1.
    pub line: u32,
    /// The column of the function, from 1, in UTF-16 code units.
    pub column: u32,
    /// The compiler's name of the function: its own name, or the name of the variable that holds it (also
    /// through `memo(…)` or `forwardRef(…)`); `default` for a nameless `export default`.
    pub name: Option<String>,
    /// The compiler's diagnostics for the function, in source order. There is at least one.
    pub diagnostics: Vec<CompilerDiagnostic>,
}

/// A function with notes of the compiler: diagnostics that do not stop the compiler (the port's events, as
/// "useMemo() result is unused"). The fields are those of [`Skipped`].
pub type Note = Skipped;

/// One diagnostic of the compiler. Line and column are from 1 (see "Places" in the crate's documentation);
/// both are 0 when the compiler gives no place.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct CompilerDiagnostic {
    /// The line of the diagnostic, from 1.
    pub line: u32,
    /// The column of the diagnostic, from 1, in UTF-16 code units.
    pub column: u32,
    /// The compiler's message.
    pub reason: String,
}

/// The result of [`compile`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// The compiler changed the file. `map` is a source map (JSON) from `code` to `source`, when `Input::map`
    /// is set.
    Compiled {
        /// The printed output. It keeps TypeScript and JSX.
        code: String,
        /// The source map as JSON, when [`Input::map`] is set.
        map: Option<String>,
        /// The functions that the compiler did not compile.
        skipped: Vec<Skipped>,
        /// The compiler's notes, for each function: the function was compiled or skipped all the same.
        notes: Vec<Note>,
        /// The functions that a `"use no memo"` directive kept from the compiler.
        opted_out: usize,
    },
    /// The compiler changed nothing.
    Unchanged {
        /// The functions that the compiler did not compile.
        skipped: Vec<Skipped>,
        /// The compiler's notes, for each function: the function was compiled or skipped all the same.
        notes: Vec<Note>,
        /// The functions that a `"use no memo"` directive kept from the compiler.
        opted_out: usize,
    },
    /// The compiler changed nothing, because the file imports the memo cache function `c` from
    /// [`RUNTIME_MODULE`] (a value import): the compiler takes the file as compiled before, and reads none of
    /// its functions. Each such file is reported one time; no function of it is skipped or counted.
    AlreadyCompiled,
    /// The file cannot be compiled as a whole: a parse error, a fatal result, or a panic. The caller keeps
    /// the source.
    Failed {
        /// Why the file failed.
        reason: String,
    },
}

fn options(outlining: Outlining) -> PluginOptions {
    let mut options = PluginOptions {
        target: CompilerTarget::Version(REACT_TARGET.to_string()),
        // ESLint suppressions do not stop the compiler: see "Suppression comments" in the crate's documentation.
        eslint_suppression_rules: Some(Vec::new()),
        ..PluginOptions::default()
    };
    // As One does: the types of Reanimated's hooks, so that a shared value is not frozen.
    options.environment.enable_custom_type_definition_for_reanimated = true;
    // The check of an unused `useMemo` result, as upstream React has it on (the port's default is off, as in
    // `babel-plugin-react-compiler` 1.0.0). It gives notes only: the function is compiled all the same.
    options.environment.validate_no_void_use_memo = true;
    options.environment.enable_function_outlining = outlining == Outlining::On;
    options
}

/// The options that change the output, as one line of text: for a cache key and for an id. It holds the fixed
/// options of the crate and each field of `options`. The file's name and text, and whether a map is made, are not
/// in it: a cache key holds them beside it.
#[must_use]
pub fn options_text(options: Options) -> String {
    // No `..`: a new field of `Options` fails to compile here until the text names it.
    let Options { jsx_in_js, outlining } = options;
    let jsx_in_js = if jsx_in_js { "on" } else { "off" };
    format!(
        "mode=infer target={REACT_TARGET} reanimated-types=true eslint-suppressions=none void-use-memo=on jsx-in-js={jsx_in_js} outlining={}",
        outlining.as_str()
    )
}

/// The line and column of a byte offset of `source`, as [`CompilerDiagnostic`] states them: from 1, the column
/// in UTF-16 code units, a line ends at LF, CRLF or CR, and a BOM at the start is not counted. An offset inside
/// a character is the start of that character; an offset past the end is the end.
fn place(source: &str, offset: u32) -> (u32, u32) {
    let end = usize::try_from(offset).map_or(source.len(), |offset| source.floor_char_boundary(offset));
    let before = &source[..end];
    let (mut line, mut line_start) = (1_usize, 0);
    let bytes = source.as_bytes();
    for (at, byte) in bytes[..end].iter().enumerate() {
        let ends_line = *byte == b'\n' || (*byte == b'\r' && bytes.get(at + 1) != Some(&b'\n'));
        if ends_line {
            line += 1;
            line_start = at + 1;
        }
    }
    let text = &before[line_start..];
    let text = if line_start == 0 { text.strip_prefix('\u{feff}').unwrap_or(text) } else { text };
    let column = text.encode_utf16().count() + 1;
    (u32::try_from(line).unwrap_or(u32::MAX), u32::try_from(column).unwrap_or(u32::MAX))
}

/// The place of the first label of a diagnostic, or `(0, 0)`.
fn place_of(source: &str, diagnostic: &OxcDiagnostic) -> (u32, u32) {
    diagnostic.labels.first().map_or((0, 0), |label| place(source, label.offset()))
}

/// Compiles one file inside the safe range of the process ([`Bounds::SAFE`], see "Known limits of the port"). A panic
/// of the compiler is caught and becomes [`Outcome::Failed`]. Outside the range, the outcome is [`Outcome::Failed`]
/// with [`LIMIT_REASON`].
#[must_use]
pub fn compile(input: &Input<'_>) -> Outcome {
    compile_within(&Bounds::SAFE, input)
}

/// [`compile`] with the catch rule of `catch_capture.rs` turned off: each candidate goes to the port, also one in which
/// a catch parameter is used. Only with the feature `test-support` (the crate's own dev-dependency turns it on), for
/// the test that proves that the guard of stale catch values finds the defect that the rule prevents.
#[cfg(feature = "test-support")]
#[doc(hidden)]
#[must_use]
pub fn compile_without_catch_rule_for_tests(input: &Input<'_>) -> Outcome {
    let input = *input;
    guard::guard(move || compile_file_with(&input, CatchRule::Off).outcome)
        .unwrap_or_else(|message| Outcome::Failed { reason: format!("{PANIC_REASON}{message}") })
}

/// [`compile`] with the bounds `bounds` in place of [`Bounds::SAFE`] (a test gives low ones). The real counters are
/// read before the compile: when one is not below its bound, the compile is refused and does not run. They are read
/// again after the compile ends: when one is not below its bound, the result is discarded. Compiles on other threads
/// move the counters too, so the read after a compile can include their steps: that only discards more.
#[must_use]
pub fn compile_within(bounds: &Bounds, input: &Input<'_>) -> Outcome {
    let limit = |what: &str| Outcome::Failed {
        reason: format!(
            "{LIMIT_REASON}{what}; restart the process to compile again (the limits of the compiler's counters for the whole process)"
        ),
    };
    if !bounds.hold(counters()) {
        return limit("refused before the compile");
    }
    let input = *input;
    let outcome = guard::guard(move || compile_file(&input).outcome)
        .unwrap_or_else(|message| Outcome::Failed { reason: format!("{PANIC_REASON}{message}") });
    if !bounds.hold(counters()) {
        return limit("the result was discarded, because a counter passed its bound during the compile");
    }
    outcome
}

/// Whether this process is still inside its safe range: each counter is below its bound in [`Bounds::SAFE`] (see
/// "Known limits of the port").
#[must_use]
pub fn process_is_inside_safe_range() -> bool {
    Bounds::SAFE.hold(counters())
}

/// The result of one file, with what the crate found for each compile candidate.
struct FileResult {
    outcome: Outcome,
    /// The candidates of the source, in source order.
    #[cfg_attr(not(test), expect(dead_code, reason = "the tests read it"))]
    candidates: Vec<candidates::Candidate>,
    /// For each candidate, what the output holds (all default when the compiler changed nothing).
    #[cfg_attr(not(test), expect(dead_code, reason = "the tests read it"))]
    found: Vec<compiled::Found>,
}

/// Parses `source`, or gives the reason (with the place of the first error) why it cannot.
fn parse<'a>(allocator: &'a Allocator, name: &str, source: &'a str, jsx_in_js: bool) -> Result<ParserReturn<'a>, String> {
    let Ok(source_type) = SourceType::from_path(name) else {
        return Err("the file name has no script extension".to_string());
    };
    // With `jsx_in_js`, JSX in `.js` too (not in `.mjs` or `.cjs`). In JavaScript, JSX only adds syntax (an expression
    // does not start with `<`), so a file with no JSX parses the same. TypeScript stays as its extension says: `<T>x`
    // is a cast in `.ts`.
    let js = Path::new(name).extension().is_some_and(|e| e == "js");
    let source_type = if jsx_in_js && js { source_type.with_jsx(true) } else { source_type };
    let parsed = Parser::new(allocator, source, source_type).parse();
    if parsed.fatal_error || parsed.diagnostics.has_errors() {
        let reason = parsed.diagnostics.errors().next().map_or_else(
            || "the parser stopped".to_string(),
            |first| {
                let (line, column) = place_of(source, first);
                format!("line {line}, column {column}: {}", first.message)
            },
        );
        return Err(format!("cannot parse: {reason}"));
    }
    Ok(parsed)
}

/// Whether the catch rule of `catch_capture.rs` runs. Only a test turns it off
/// ([`compile_without_catch_rule_for_tests`]).
#[derive(Clone, Copy, PartialEq, Eq)]
enum CatchRule {
    On,
    #[cfg_attr(not(feature = "test-support"), expect(dead_code, reason = "only the test-support function builds it"))]
    Off,
}

fn compile_file(input: &Input<'_>) -> FileResult {
    compile_file_with(input, CatchRule::On)
}

fn compile_file_with(input: &Input<'_>, catch_rule: CatchRule) -> FileResult {
    let Input { name, source, map, options: Options { jsx_in_js, outlining } } = *input;
    let allocator = Allocator::default();
    let mut program = match parse(&allocator, name, source, jsx_in_js) {
        Ok(parsed) => parsed.program,
        Err(reason) => return FileResult { outcome: Outcome::Failed { reason }, candidates: Vec::new(), found: Vec::new() },
    };
    // The port's first check (`has_memo_cache_function_import`): it then returns no output and no diagnostic.
    if compiled::imports_cache(&program) {
        return FileResult { outcome: Outcome::AlreadyCompiled, candidates: Vec::new(), found: Vec::new() };
    }
    // The functions are found in the program as the app wrote it, before the compiler's edit.
    let candidates = candidates::candidates(&program);
    let bodies = compiled::bodies(&program, &candidates);
    // A file with an opt-out directive at its top: the port would compile each function and then drop each result, so
    // the outcome is known before it runs. It does not run, so that the directive is a way out of a file whose compile
    // takes too long (see "Known limits of the port").
    if group::file_opts_out(&program) {
        let outcome = Outcome::Unchanged { skipped: Vec::new(), notes: Vec::new(), opted_out: candidates.len() };
        let found = vec![compiled::Found::default(); candidates.len()];
        return FileResult { outcome, candidates, found };
    }
    // A function in which a catch parameter is used is kept from the port, which can give a stale value for it
    // (`catch_capture.rs`). The scan needs a catch clause, so a file with no `catch` text skips it.
    let declined = if catch_rule == CatchRule::On && source.contains("catch") {
        let semantic = SemanticBuilder::new().with_build_nodes(true).build(&program).semantic;
        catch_capture::captured(&semantic, &candidates)
    } else {
        vec![None; candidates.len()]
    };
    let shielded: Vec<(u32, u32)> =
        candidates.iter().zip(&declined).filter(|(c, d)| d.is_some() && !c.opts_out).map(|(c, _)| (c.start, c.end)).collect();
    if !shielded.is_empty() {
        catch_capture::shield(&allocator, &mut program, &shielded);
    }
    let result = {
        let semantic = SemanticBuilder::new().with_build_nodes(true).build(&program).semantic;
        oxc_react_compiler::compile(&program, &semantic, &allocator, options(outlining))
    };
    let (diagnostics, output) = match result {
        CompileResult::Fatal { diagnostics } => {
            let reason = diagnostics.iter().next().map_or_else(|| "fatal".to_string(), |d| d.message.to_string());
            return FileResult { outcome: Outcome::Failed { reason }, candidates, found: Vec::new() };
        }
        CompileResult::Success { output, diagnostics } => (diagnostics, output),
    };
    let changed = output.is_some();
    if let Some(output) = output {
        output.transform(&mut program);
    }
    if !shielded.is_empty() {
        catch_capture::unshield(&mut program);
    }
    let found = compiled::find(&program, &candidates, &bodies);
    let is_compiled: Vec<bool> = found.iter().map(|f| f.compiled()).collect();
    let group::Grouped { skipped, notes, opted_out } = group::group(source, &candidates, &diagnostics, &is_compiled, &declined);
    let outcome = if changed {
        let options = CodegenOptions { source_map_path: map.then(|| PathBuf::from(name)), ..CodegenOptions::default() };
        let printed = Codegen::new().with_options(options).with_source_text(source).build(&program);
        let map = printed.map.map(|m| m.to_json_string());
        Outcome::Compiled { code: printed.code, map, skipped, notes, opted_out }
    } else {
        Outcome::Unchanged { skipped, notes, opted_out }
    };
    FileResult { outcome, candidates, found }
}

/// Parses and prints `source` with the printer of [`compile`], with no comments. For the reference test: a
/// `.js` file is read with JSX.
///
/// # Errors
///
/// The parse reason, when `source` does not parse.
pub fn reprint(name: &str, source: &str) -> Result<String, String> {
    let allocator = Allocator::default();
    let program = parse(&allocator, name, source, true)?.program;
    let options = CodegenOptions { comments: CommentOptions::disabled(), ..CodegenOptions::default() };
    Ok(Codegen::new().with_options(options).build(&program).code)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    const COMPONENT: &str =
        "export function Hello({ name }: { name: string }) {\n    const text = `Hello ${name}`\n    return <p>{text}</p>\n}\n";

    /// A component that writes a ref during render (line 4) and reads it (line 5). The port gives two
    /// diagnostics for `renders.current += 1`: at `renders` (column 5) and at `.current` (column 12). The Babel
    /// plugin gives only the first (a known difference of the reference test, `violation-ref.tsx`).
    const BAD: &str = "import { useRef } from 'react'\nexport function Bad() {\n    const renders = useRef(0)\n    renders.current += 1\n    return <p>{renders.current}</p>\n}\n";

    /// The options of most tests: JSX in `.js`, outlining on.
    pub(crate) const OPTIONS: Options = Options { jsx_in_js: true, outlining: Outlining::On };

    fn run(name: &str, source: &str) -> Outcome {
        compile(&Input { name, source, map: false, options: OPTIONS })
    }

    /// Each option can change the outcome, so the ids and the cache key, which hash the options text, must see
    /// each one: two different option sets give two different texts. A new field of [`Options`] breaks the
    /// destructuring below (and in [`options_text`]), so it cannot be left out of this test.
    #[test]
    fn each_option_changes_the_options_text() {
        let mut all = Vec::new();
        for jsx_in_js in [true, false] {
            for outlining in [Outlining::On, Outlining::Off] {
                all.push(Options { jsx_in_js, outlining });
            }
        }
        for options in &all {
            let Options { jsx_in_js, outlining } = *options;
            let text = options_text(*options);
            let jsx = if jsx_in_js { "on" } else { "off" };
            assert!(text.contains(&format!(" jsx-in-js={jsx}")), "{text}");
            assert!(text.contains(&format!(" outlining={}", outlining.as_str())), "{text}");
        }
        let texts: std::collections::BTreeSet<String> = all.iter().map(|o| options_text(*o)).collect();
        assert_eq!(texts.len(), all.len(), "{texts:?}");
    }

    #[test]
    fn a_component_is_compiled_and_imports_the_runtime() {
        let Outcome::Compiled { code, map, skipped, notes, opted_out } = run("app/hello.tsx", COMPONENT) else { panic!("not compiled") };
        assert!(code.contains(RUNTIME_MODULE), "{code}");
        assert!(code.contains("_c("), "{code}");
        // The output keeps TypeScript and JSX: Rolldown or SWC removes them later. The compiler itself drops
        // the type annotations of a compiled function's parameters and declarations, but not an `as` cast.
        assert!(code.contains("<p>"), "{code}");
        assert_eq!((map, skipped, notes, opted_out), (None, vec![], vec![], 0));
        let typed = COMPONENT.replace("`Hello ${name}`", "`Hello ${name}` as string");
        let Outcome::Compiled { code, .. } = run("app/hello.tsx", &typed) else { panic!("not compiled") };
        assert!(code.contains("as string"), "{code}");
    }

    #[test]
    fn a_file_with_no_component_is_unchanged() {
        assert_eq!(
            run("lib/sum.ts", "export const sum = (a: number, b: number) => a + b\n"),
            Outcome::Unchanged { skipped: vec![], notes: vec![], opted_out: 0 }
        );
    }

    #[test]
    fn use_no_memo_in_a_function_or_at_the_top_of_a_file_stops_the_compiler() {
        let in_function = COMPONENT.replace("{\n    const text", "{\n    'use no memo'\n    const text");
        assert_eq!(run("app/hello.tsx", &in_function), Outcome::Unchanged { skipped: vec![], notes: vec![], opted_out: 1 });
        let in_file = format!("'use no memo'\n{COMPONENT}");
        assert_eq!(run("app/hello.tsx", &in_file), Outcome::Unchanged { skipped: vec![], notes: vec![], opted_out: 1 });
    }

    #[test]
    fn an_opted_out_function_that_breaks_a_rule_is_not_skipped() {
        // The compiler still reports the problems of an opted-out function; the crate drops them.
        let in_function = BAD.replace("{\n    const renders", "{\n    'use no forget'\n    const renders") + COMPONENT;
        let Outcome::Compiled { code, skipped, opted_out, .. } = run("app/two.tsx", &in_function) else { panic!("not compiled") };
        assert_eq!((skipped, opted_out), (vec![], 1));
        assert!(code.contains("renders.current += 1") && code.contains("_c("), "{code}");
        let in_file = format!("'use no memo'\n{BAD}{COMPONENT}");
        assert_eq!(run("app/two.tsx", &in_file), Outcome::Unchanged { skipped: vec![], notes: vec![], opted_out: 2 });
    }

    #[test]
    fn a_file_directive_counts_only_the_functions_that_the_compiler_would_compile() {
        // An object of arrows and a function that returns no React node are not compile candidates.
        let source = "'use no memo'\nexport const Screens = { Home: () => <p/>, About: () => <i/> }\nexport function Point() { return { x: 1 } }\nexport default function () { return <p/> }\n";
        assert_eq!(run("app/x.tsx", source), Outcome::Unchanged { skipped: vec![], notes: vec![], opted_out: 0 });
        let with_memo = "'use no memo'\nimport { memo } from 'react'\nexport default memo(() => <p/>)\n";
        assert_eq!(run("app/x.tsx", with_memo), Outcome::Unchanged { skipped: vec![], notes: vec![], opted_out: 1 });
    }

    #[test]
    fn a_nameless_default_export_is_named_default() {
        let source = "import { memo, useRef } from 'react'\nexport default memo(() => {\n    const r = useRef(0)\n    r.current = 1\n    return <p/>\n})\n";
        let Outcome::Unchanged { skipped, .. } = run("app/x.tsx", source) else { panic!("changed") };
        assert_eq!(skipped.iter().map(|s| (s.name.as_deref(), s.line)).collect::<Vec<_>>(), [(Some("default"), 2)], "{skipped:?}");
    }

    #[test]
    fn a_component_made_inside_a_factory_is_its_own_entry() {
        let source = "import { useRef } from 'react'\nexport function make() {\n    const Inner = () => {\n        const r = useRef(0)\n        r.current = 1\n        return <p/>\n    }\n    return Inner\n}\n";
        let Outcome::Unchanged { skipped, .. } = run("app/x.tsx", source) else { panic!("changed") };
        assert_eq!(
            skipped.iter().map(|s| (s.name.as_deref(), s.line, s.column)).collect::<Vec<_>>(),
            [(Some("Inner"), 3, 19)],
            "{skipped:?}"
        );
    }

    #[test]
    fn a_compiled_function_with_a_note_is_not_skipped() {
        // The port logs `VoidUseMemo` as an event and compiles the function.
        let source = "import { useMemo } from 'react'\nexport function A({ x }) {\n    useMemo(() => f(x), [x])\n    return <p/>\n}\n";
        let Outcome::Compiled { code, skipped, notes, .. } = run("app/a.tsx", source) else { panic!("not compiled") };
        assert!(code.contains("_c("), "{code}");
        assert_eq!(skipped, vec![]);
        assert_eq!(notes.len(), 1, "{notes:?}");
        assert_eq!((notes[0].name.as_deref(), notes[0].line, places(&notes[0])), (Some("A"), 2, vec![(3, 5)]), "{notes:?}");
        assert!(notes[0].diagnostics[0].reason.contains("VoidUseMemo"), "{notes:?}");
    }

    #[test]
    fn an_eslint_suppression_does_not_stop_the_compiler() {
        // The port reads ESLint suppressions only when one of its hook checks is off; both are on. The plugin
        // build of the reference does the same (corpus files `eslint-disable-*.tsx`); plugin 1.0.0 reads them
        // always. See "Suppression comments" in the crate's documentation.
        let file_wide =
            format!("/* eslint-disable react-hooks/exhaustive-deps */\n{COMPONENT}export function B() {{\n    return <i/>\n}}\n");
        let Outcome::Compiled { code, skipped, .. } = run("app/x.tsx", &file_wide) else { panic!("not compiled") };
        assert_eq!((code.matches("_c(").count(), skipped), (2, vec![]));
        let next_line = format!("// eslint-disable-next-line react-hooks/rules-of-hooks\n{COMPONENT}");
        assert!(matches!(run("app/x.tsx", &next_line), Outcome::Compiled { skipped, .. } if skipped.is_empty()));
    }

    #[test]
    fn a_flow_suppression_inside_a_function_skips_that_function_by_name() {
        let inside = "export function A({ x }) {\n    // $FlowFixMe[react-rule-hook]\n    return <p>{x}</p>\n}\nexport function B() {\n    return <i/>\n}\n";
        let Outcome::Compiled { skipped, .. } = run("app/x.tsx", inside) else { panic!("not compiled") };
        assert_eq!(skipped.iter().map(|s| (s.name.as_deref(), places(s))).collect::<Vec<_>>(), [(Some("A"), vec![(2, 5)])]);
        assert!(skipped[0].diagnostics[0].reason.contains("Suppression"), "{skipped:?}");
        // Before the function, or a TypeScript comment: no effect.
        for comment in ["// $FlowFixMe[react-rule-hook]\n", "// @ts-ignore\n", "/* @ts-expect-error */\n"] {
            let source = format!("{comment}{COMPONENT}");
            assert!(matches!(run("app/x.tsx", &source), Outcome::Compiled { skipped, .. } if skipped.is_empty()), "{comment}");
        }
    }

    #[test]
    fn a_place_after_non_ascii_text_counts_utf16_units() {
        // `é` is 1 UTF-16 unit (2 bytes), and the emoji is 2 units (4 bytes). The ref read is after both.
        let source = "import { useRef } from 'react'\nexport function Bad() {\n    const renders = useRef(0)\n    renders.current += 1\n    return <p>é😀{renders.current}</p>\n}\n";
        let Outcome::Unchanged { skipped, .. } = run("app/x.tsx", source) else { panic!("changed") };
        assert_eq!(places(&skipped[0]), [(4, 5), (4, 12), (5, 19)], "{skipped:?}");
    }

    #[test]
    fn a_bom_is_not_counted_and_crlf_is_one_line_end() {
        // The function starts on line 1, after the BOM; the import is at the end (an import is hoisted).
        let with_bom = "\u{feff}export function Bad() {\n    const renders = useRef(0)\nrenders.current += 1\n    return <p>{renders.current}</p>\n}\nimport { useRef } from 'react'\n";
        let Outcome::Unchanged { skipped, .. } = run("app/x.tsx", with_bom) else { panic!("changed") };
        assert_eq!((skipped[0].line, skipped[0].column), (1, 8), "{skipped:?}");
        assert_eq!(places(&skipped[0]), [(3, 1), (3, 8), (4, 16)], "{skipped:?}");
        let crlf = BAD.replace('\n', "\r\n");
        let Outcome::Unchanged { skipped, .. } = run("app/x.tsx", &crlf) else { panic!("changed") };
        assert_eq!(places(&skipped[0]), [(4, 5), (4, 12), (5, 16)], "{skipped:?}");
    }

    #[test]
    fn place_counts_utf16_from_one_and_rounds_down_inside_a_character() {
        let source = "\u{feff}a😀b\r\ncé\rd";
        // The BOM is at offset 0..3; `a` 3; the emoji 4..8; `b` 8; CR LF 9..11; `c` 11; `é` 12..14; CR 14; `d` 15.
        assert_eq!(place(source, 3), (1, 1));
        assert_eq!(place(source, 8), (1, 4));
        assert_eq!(place(source, 6), (1, 2), "inside the emoji: its start");
        assert_eq!(place(source, 11), (2, 1));
        assert_eq!(place(source, 13), (2, 2), "inside `é`: its start");
        assert_eq!(place(source, 15), (3, 1));
        assert_eq!(place(source, 99), (3, 2), "past the end: the end");
    }

    /// A hook with no memo slot and a `VoidUseMemo` note.
    const ZERO_SLOT_NOTE: &str = "import { useMemo, useSyncExternalStore } from 'react'\nexport function useOnline() {\n    useMemo(() => 1, [])\n    return useSyncExternalStore(() => () => {}, () => true)\n}\n";

    #[test]
    fn a_compiled_function_with_no_memo_slot_can_have_a_note() {
        let Outcome::Compiled { code, skipped, notes, .. } = run("app/x.ts", ZERO_SLOT_NOTE) else { panic!("not compiled") };
        assert!(!code.contains("_c("), "{code}");
        assert_eq!(skipped, vec![]);
        assert_eq!(notes.len(), 1, "{notes:?}");
        assert_eq!((notes[0].line, notes[0].column, notes[0].name.as_deref()), (2, 8, Some("useOnline")));
    }

    #[test]
    fn a_compiled_file_is_unchanged() {
        let Outcome::Compiled { code, .. } = run("app/hello.tsx", COMPONENT) else { panic!("not compiled") };
        assert_eq!(run("app/hello.tsx", &code), Outcome::AlreadyCompiled);
    }

    #[test]
    fn a_file_that_imports_the_cache_function_is_already_compiled_with_no_skipped_function() {
        // A hook with no memo slot has no cache call after the compiler.
        let hook = "import { useSyncExternalStore } from 'react'\nexport function useOnline() {\n    return useSyncExternalStore(() => () => {}, () => true)\n}\n";
        let Outcome::Compiled { code, .. } = run("app/x.tsx", &format!("{hook}{COMPONENT}")) else { panic!("not compiled") };
        assert!(code.contains("_c("), "{code}");
        let again = run("app/x.tsx", &code);
        assert_eq!(again, Outcome::AlreadyCompiled);
        let other_use = format!("import {{ c }} from 'react/compiler-runtime'\n{COMPONENT}");
        assert_eq!(run("app/x.tsx", &other_use), Outcome::AlreadyCompiled);
        // A type import of `c` is not the cache function.
        let type_only = format!("import type {{ c }} from 'react/compiler-runtime'\n{COMPONENT}");
        assert!(matches!(run("app/x.tsx", &type_only), Outcome::Compiled { .. }));
    }

    #[test]
    fn a_function_that_the_compiler_skips_with_no_diagnostic_is_skipped_with_no_reason() {
        let using =
            "export function useThing() {\n    using r = useOpen()\n    return [r.x]\n}\nexport function Foo() {\n    return <p/>\n}\n";
        let Outcome::Compiled { code, skipped, .. } = run("app/using.tsx", using) else { panic!("not compiled") };
        assert!(code.contains("using r"), "{code}");
        let no_reason = |line, column, name: &str| Skipped {
            line,
            column,
            name: Some(name.to_string()),
            diagnostics: vec![CompilerDiagnostic { line, column, reason: NO_REASON.to_string() }],
        };
        assert_eq!(skipped, vec![no_reason(1, 8, "useThing")]);
    }

    #[test]
    fn a_js_file_with_jsx_is_compiled() {
        // React Native apps and packages put JSX in `.js` files, and both builds parse them with JSX.
        let component = "function Hello({ name }) {\n    return <p>{name}</p>\n}\n";
        let module = format!("{component}export {{ Hello }}\n");
        let common = format!("{component}module.exports = {{ Hello }}\n");
        let Outcome::Compiled { code, skipped, .. } = run("app/hello.js", &module) else { panic!("not compiled") };
        assert!(code.contains("_c(2)") && code.contains("<p>{name}</p>"), "{code}");
        assert_eq!(skipped, vec![]);
        // With the option off (as Rolldown's default reads `.js`): JSX is a syntax error, and the bundler reports it.
        // `.mjs` and `.cjs` never get JSX, as the bundlers read them.
        let failed = |name, source, jsx_in_js| {
            let input = Input { name, source, map: false, options: Options { jsx_in_js, ..OPTIONS } };
            matches!(compile(&input), Outcome::Failed { reason } if reason.starts_with("cannot parse"))
        };
        assert!(failed("app/hello.js", &module, false));
        for (name, source) in [("app/hello.mjs", &module), ("app/hello.cjs", &common)] {
            assert!(failed(name, source, true) && failed(name, source, false), "{name}");
        }
        // `.jsx` and TypeScript keep the syntax of their extension.
        let jsx = Input { name: "app/hello.jsx", source: &module, map: false, options: Options { jsx_in_js: false, ..OPTIONS } };
        assert!(matches!(compile(&jsx), Outcome::Compiled { .. }));
    }

    #[test]
    fn a_js_file_with_no_jsx_and_no_candidate_is_unchanged_with_no_warning() {
        let source = "function add(a, b) {\n    return a < b ? b : a\n}\nconst x = 1 < 2 > false\n";
        let module = format!("{source}export {{ add, x }}\n");
        let common = format!("{source}module.exports = {{ add, x }}\n");
        for (name, source) in [("lib/add.js", &module), ("lib/add.mjs", &module), ("lib/add.cjs", &common)] {
            for jsx_in_js in [true, false] {
                let outcome = compile(&Input { name, source, map: false, options: Options { jsx_in_js, ..OPTIONS } });
                assert_eq!(outcome, Outcome::Unchanged { skipped: vec![], notes: vec![], opted_out: 0 }, "{name} {jsx_in_js}");
            }
        }
    }

    #[test]
    fn a_function_with_an_inline_enum_is_compiled() {
        // The port of Oxc 0.143.0 skipped it with no diagnostic; this port compiles it, as the Babel plugin does.
        let enumeration = "export function Foo() {\n    enum E { A }\n    return <p>{E.A}</p>\n}\n";
        let Outcome::Compiled { code, skipped, .. } = run("app/enum.tsx", enumeration) else { panic!("not compiled") };
        assert!(code.contains("_c(1)") && code.contains("enum E"), "{code}");
        assert_eq!(skipped, vec![]);
        // An enum in an inner block is still a silent skip of the port.
        let in_block =
            "export function Foo({ a }) {\n    if (a) {\n        enum E { A }\n        return <p>{E.A}</p>\n    }\n    return null\n}\n";
        let Outcome::Unchanged { skipped, .. } = run("app/enum.tsx", in_block) else { panic!("changed") };
        assert_eq!(skipped.iter().map(|s| (s.line, s.diagnostics[0].reason.as_str())).collect::<Vec<_>>(), [(1, NO_REASON)]);
    }

    /// The inputs of the partition test: the candidate table, this module's sources, and the corpus.
    fn partition_inputs() -> Vec<(String, String)> {
        let mut inputs: Vec<(String, String)> =
            candidates::tests::TABLE.iter().map(|(source, ..)| ("table.tsx".to_string(), (*source).to_string())).collect();
        let note = "import { useMemo } from 'react'\nexport function A({ x }) {\n    useMemo(() => f(x), [x])\n    return <p/>\n}\n";
        for source in [COMPONENT, BAD, note, ZERO_SLOT_NOTE] {
            inputs.push(("module.tsx".to_string(), source.to_string()));
        }
        let corpus = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/corpus");
        let mut paths: Vec<_> = std::fs::read_dir(&corpus)
            .map_or_else(|e| panic!("{e}"), |dir| dir.map(|e| e.map_or_else(|e| panic!("{e}"), |e| e.path())).collect());
        paths.sort();
        for path in paths {
            let name = path.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
            inputs.push((name, std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{e}"))));
        }
        inputs
    }

    #[test]
    fn each_candidate_is_compiled_skipped_or_opted_out() {
        let mut counts = [0_usize; 3];
        for (name, source) in partition_inputs() {
            let input = Input { name: &name, source: &source, map: false, options: OPTIONS };
            let FileResult { outcome, candidates, found } = compile_file(&input);
            let (skipped, notes, opted_out) = match outcome {
                Outcome::Compiled { skipped, notes, opted_out, .. } | Outcome::Unchanged { skipped, notes, opted_out } => {
                    (skipped, notes, opted_out)
                }
                other => panic!("{name}: {other:?}"),
            };
            let file_opts_out = source.trim_start().starts_with("'use no memo'");
            let mut opted = 0;
            for (candidate, found) in candidates.iter().zip(&found) {
                let (line, column) = place(&source, candidate.start);
                let is_skipped = skipped.iter().any(|s| (s.line, s.column) == (line, column));
                let is_opted_out = file_opts_out || candidate.opts_out;
                let groups = [found.compiled(), is_skipped, is_opted_out];
                assert_eq!(groups.iter().filter(|g| **g).count(), 1, "{name}: {source}\n{candidate:?} {found:?} {groups:?}");
                if is_skipped {
                    assert!(!found.cache_call && !found.replaced, "{name}: a skipped function is compiled: {candidate:?}");
                }
                opted += usize::from(is_opted_out);
                for (count, group) in counts.iter_mut().zip(groups) {
                    *count += usize::from(group);
                }
            }
            assert_eq!(opted, opted_out, "{name}");
            for note in &notes {
                let index = candidates.iter().position(|c| place(&source, c.start) == (note.line, note.column));
                let found = index.map(|index| found[index]);
                // Compiled, with or without a cache call: a function with no memo slot has none.
                assert!(found.is_some_and(|f| f.replaced), "{name}: a function with a note is not compiled: {note:?}");
            }
            // Each skipped entry with a name is a candidate.
            for entry in skipped.iter().filter(|s| s.name.is_some()) {
                assert!(candidates.iter().any(|c| place(&source, c.start) == (entry.line, entry.column)), "{name}: {entry:?}");
            }
        }
        // Each group is in the inputs.
        assert!(counts.iter().all(|count| *count > 0), "{counts:?}");
    }

    /// The group of a function, by place.
    type Groups = std::collections::BTreeMap<(u64, u64), (&'static str, Option<String>)>;

    /// The functions on which the crate and Babel's plugin are known to differ: file, place, the crate's group,
    /// Babel's group. The reasons are in `tests/fixture-babel-expected/differences.json`.
    const KNOWN: &[(&str, (u64, u64), &str, &str)] = &[
        ("crates/ferrobase-react-compiler/tests/corpus/file-no-memo.tsx", (2, 8), "opted-out", "compiled"),
        ("crates/ferrobase-react-compiler/tests/corpus/file-no-memo.tsx", (5, 8), "opted-out", "compiled"),
        ("crates/ferrobase-react-compiler/tests/corpus/using-declaration.tsx", (7, 8), "skipped", "compiled"),
        ("crates/ferrobase-react-compiler/tests/corpus/memo-local-let.ts", (3, 8), "compiled", "skipped"),
        ("crates/ferrobase-react-compiler/tests/corpus/memo-recursive-local.ts", (3, 8), "compiled", "skipped"),
        // The own-body rule of `catch_capture.rs`.
        ("crates/ferrobase-react-compiler/tests/corpus/catch-outside-closure.tsx", (2, 8), "skipped", "compiled"),
        ("crates/ferrobase-react-compiler/tests/corpus/catch-render-call.jsx", (3, 8), "skipped", "compiled"),
        ("crates/ferrobase-react-compiler/tests/corpus/catch-render-compound.jsx", (2, 8), "skipped", "compiled"),
        ("crates/ferrobase-react-compiler/tests/corpus/catch-render-derived.jsx", (3, 8), "skipped", "compiled"),
        ("crates/ferrobase-react-compiler/tests/corpus/catch-render-destructured.jsx", (2, 8), "skipped", "compiled"),
        ("crates/ferrobase-react-compiler/tests/corpus/catch-render-nested-block.jsx", (4, 8), "skipped", "compiled"),
        ("crates/ferrobase-react-compiler/tests/corpus/catch-render-read.jsx", (2, 8), "skipped", "compiled"),
        ("crates/ferrobase-react-compiler/tests/corpus/catch-render-reassign.jsx", (3, 8), "skipped", "compiled"),
        ("e2e-native/fixture/app/depfix.tsx", (6, 16), "skipped", "compiled"),
        ("crates/ferrobase-react-compiler/tests/corpus/catch-handler.jsx", (3, 8), "skipped", "compiled"),
        ("crates/ferrobase-react-compiler/tests/corpus/catch-helper-inside.jsx", (3, 8), "skipped", "compiled"),
        ("crates/ferrobase-react-compiler/tests/corpus/catch-iife.jsx", (2, 8), "skipped", "compiled"),
        ("crates/ferrobase-react-compiler/tests/corpus/catch-inner-component.jsx", (2, 8), "skipped", "compiled"),
        ("crates/ferrobase-react-compiler/tests/corpus/catch-usecallback.js", (5, 8), "skipped", "compiled"),
        ("crates/ferrobase-react-compiler/tests/corpus/catch-usememo-jsx.jsx", (4, 8), "skipped", "compiled"),
        ("crates/ferrobase-react-compiler/tests/corpus/catch-usememo-object.js", (5, 8), "skipped", "compiled"),
        ("e2e-native/fixture/app/location.tsx", (5, 16), "skipped", "compiled"),
        // The port does not compile a function that reads the implicit `arguments`; the plugin does, with a stale value.
        ("crates/ferrobase-react-compiler/tests/corpus/implicit-arguments.js", (3, 8), "skipped", "compiled"),
    ];

    /// Babel's groups from its recorded events: `compiled`, `opted-out`, or `skipped` (an error with no
    /// `compiled` event for the function). A diagnostic of a compiled function is a note, not a group.
    fn babel_groups(events: &[serde_json::Value]) -> Groups {
        let at = |e: &serde_json::Value| Some((e["function"][0].as_u64()?, e["function"][1].as_u64()?));
        let mut groups = Groups::new();
        for (kind, group) in [("compiled", "compiled"), ("opted-out", "opted-out")] {
            for event in events.iter().filter(|e| e["kind"] == kind) {
                let name = event["name"].as_str().map(String::from);
                groups.insert(at(event).unwrap_or_else(|| panic!("{event}")), (group, name));
            }
        }
        for event in events.iter().filter(|e| matches!(e["kind"].as_str(), Some("error" | "diagnostic" | "pipeline-error"))) {
            if let Some(place) = at(event) {
                groups.entry(place).or_insert(("skipped", None));
            }
        }
        groups
    }

    /// The crate's groups from its result and its candidates only (not from `compiled.rs`): skipped (a named
    /// entry), opted out (a directive), or else compiled.
    fn rust_groups(name: &str, source: &str) -> Groups {
        let input = Input { name, source, map: false, options: OPTIONS };
        let FileResult { outcome, candidates, .. } = compile_file(&input);
        let skipped = match outcome {
            Outcome::Compiled { skipped, .. } | Outcome::Unchanged { skipped, .. } => skipped,
            other => panic!("{name}: {other:?}"),
        };
        let file_opts_out = source.trim_start().starts_with("'use no memo'");
        let mut groups = Groups::new();
        for candidate in &candidates {
            let (line, column) = place(source, candidate.start);
            let is_skipped = skipped.iter().any(|s| s.name.is_some() && (s.line, s.column) == (line, column));
            let group = if is_skipped {
                "skipped"
            } else if file_opts_out || candidate.opts_out {
                "opted-out"
            } else {
                "compiled"
            };
            groups.insert((line.into(), column.into()), (group, candidate.name.clone()));
        }
        groups
    }

    #[test]
    fn the_groups_of_the_functions_are_those_of_the_babel_plugin() {
        let expected = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixture-babel-expected");
        let repo = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let read = |path: &std::path::Path| std::fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        let events: serde_json::Value =
            serde_json::from_str(&read(&expected.join("events.json"))).unwrap_or_else(|e| panic!("events.json: {e}"));
        let mut used = std::collections::BTreeSet::new();
        let mut differences = Vec::new();
        let mut counts = std::collections::BTreeMap::<&str, usize>::new();
        let files = read(&expected.join("files.txt"));
        for file in files.lines().filter(|l| !l.is_empty()) {
            let babel = babel_groups(events[file].as_array().unwrap_or_else(|| panic!("{file}: no events")));
            let rust = rust_groups(file, &read(&repo.join(file)));
            // Babel places an opt-out at its directive: the function is the last candidate that starts before.
            let babel: Groups = babel
                .into_iter()
                .map(|(at, group)| match group.0 {
                    "opted-out" => (rust.range(..=at).next_back().map_or(at, |(start, _)| *start), group),
                    _ => (at, group),
                })
                .collect();
            let places: std::collections::BTreeSet<_> = babel.keys().chain(rust.keys()).copied().collect();
            for at in places {
                let (ours, theirs) = (rust.get(&at), babel.get(&at));
                let (our_group, their_group) = (ours.map_or("none", |g| g.0), theirs.map_or("none", |g| g.0));
                if our_group == their_group {
                    *counts.entry(our_group).or_default() += 1;
                    // Babel names only the functions that it compiles, and only by their own name.
                    if let (Some((_, Some(our_name))), Some((_, Some(their_name)))) = (ours, theirs) {
                        assert_eq!(our_name, their_name, "{file} {at:?}");
                    }
                } else if KNOWN.contains(&(file, at, our_group, their_group)) {
                    used.insert((file, at));
                } else {
                    differences.push(format!("{file} {at:?}: the crate {our_group}, Babel {their_group}"));
                }
            }
        }
        assert!(differences.is_empty(), "{}", differences.join("\n"));
        for (file, at, ..) in KNOWN {
            assert!(used.contains(&(*file, *at)), "KNOWN: {file} {at:?} is not a difference");
        }
        for group in ["compiled", "skipped", "opted-out"] {
            assert!(counts.get(group).copied().unwrap_or(0) > 0, "no function is {group}: {counts:?}");
        }
    }

    #[test]
    fn an_app_name_c_does_not_collide() {
        let source = format!("const _c = 1\nexport const one = _c\n{COMPONENT}");
        let Outcome::Compiled { code, .. } = run("app/hello.tsx", &source) else { panic!("not compiled") };
        assert!(code.contains("const _c = 1"), "{code}");
        // The printed code parses again: no name is declared two times.
        reprint("app/hello.tsx", &code).unwrap();
    }

    fn places(skipped: &Skipped) -> Vec<(u32, u32)> {
        skipped.diagnostics.iter().map(|d| (d.line, d.column)).collect()
    }

    #[test]
    fn a_broken_rule_leaves_the_function_and_names_its_place() {
        // The first component writes a ref during render, and reads it; the second is correct.
        let source = BAD.to_string() + COMPONENT;
        let Outcome::Compiled { code, skipped, .. } = run("app/two.tsx", &source) else { panic!("not compiled") };
        assert_eq!(code.matches("_c(").count(), 1, "only Hello has a cache: {code}");
        assert!(code.contains("renders.current += 1"), "Bad stays as written: {code}");
        assert_eq!(skipped.len(), 1, "{skipped:?}");
        assert_eq!((skipped[0].name.as_deref(), skipped[0].line), (Some("Bad"), 2), "{skipped:?}");
        assert_eq!(places(&skipped[0]), [(4, 5), (4, 12), (5, 16)], "{skipped:?}");
        // The reason names the category of the rule: the port gives it as the diagnostic's code.
        assert!(skipped[0].diagnostics.iter().all(|d| d.reason.starts_with("[ReactCompiler] Refs: ")), "{skipped:?}");
    }

    #[test]
    fn two_broken_functions_are_two_entries() {
        let source = format!("{BAD}{}", BAD.replace("import { useRef } from 'react'\n", "").replace("Bad", "Worse"));
        let Outcome::Unchanged { skipped, .. } = run("app/two.tsx", &source) else { panic!("changed") };
        let names: Vec<_> = skipped.iter().map(|s| (s.name.as_deref(), s.line, s.diagnostics.len())).collect();
        assert_eq!(names, [(Some("Bad"), 2, 3), (Some("Worse"), 7, 3)], "{skipped:?}");
    }

    #[test]
    fn a_broken_function_inside_a_component_is_one_entry_for_the_component() {
        // The diagnostic is inside the inner function `bump` (line 4), and the entry is for `Outer`.
        let source = "let count = 0\nexport function Outer() {\n    const bump = () => {\n        count += 1\n    }\n    bump()\n    return <p>{count}</p>\n}\n";
        let Outcome::Unchanged { skipped, .. } = run("app/outer.tsx", source) else { panic!("changed") };
        assert_eq!(skipped.len(), 1, "{skipped:?}");
        assert_eq!((skipped[0].name.as_deref(), skipped[0].line, skipped[0].column), (Some("Outer"), 2, 8), "{skipped:?}");
        assert_eq!(places(&skipped[0]), [(4, 9)], "{skipped:?}");
    }

    #[test]
    fn an_arrow_component_has_the_name_of_its_constant() {
        let source = "import { useRef } from 'react'\nexport const Bad = () => {\n    const renders = useRef(0)\n    renders.current += 1\n    return <p>{renders.current}</p>\n}\n";
        let Outcome::Unchanged { skipped, .. } = run("app/arrow.tsx", source) else { panic!("changed") };
        assert_eq!(skipped.len(), 1, "{skipped:?}");
        assert_eq!((skipped[0].name.as_deref(), skipped[0].line), (Some("Bad"), 2), "{skipped:?}");
        assert_eq!(places(&skipped[0]), [(4, 5), (4, 12), (5, 16)], "{skipped:?}");
    }

    #[test]
    fn a_component_in_memo_or_forward_ref_has_the_name_of_its_constant() {
        // The port takes the function as a nameless callback of `memo`; the crate shows the constant's name.
        for wrapped in ["memo(() => {", "memo(forwardRef((props, ref) => {"] {
            let close = if wrapped.contains("forwardRef") { "}))" } else { "})" };
            let source = format!(
                "import {{ forwardRef, memo, useRef }} from 'react'\nexport const Bad = {wrapped}\n    const renders = useRef(0)\n    renders.current = 1\n    return <p/>\n{close}\n"
            );
            let Outcome::Unchanged { skipped, .. } = run("app/memo.tsx", &source) else { panic!("changed: {source}") };
            assert_eq!(skipped.iter().map(|s| s.name.as_deref()).collect::<Vec<_>>(), [Some("Bad")], "{source}");
        }
    }

    #[test]
    fn a_parse_error_is_a_failure_with_the_line() {
        let Outcome::Failed { reason } = run("app/x.tsx", "export const = 1\n") else { panic!("not failed") };
        assert!(reason.starts_with("cannot parse: line 1, column "), "{reason}");
    }

    #[test]
    fn the_map_names_the_file_and_holds_no_absolute_path() {
        let Outcome::Compiled { map: Some(map), .. } =
            compile(&Input { name: "app/hello.tsx", source: COMPONENT, map: true, options: OPTIONS })
        else {
            panic!("no map")
        };
        assert!(map.contains("\"app/hello.tsx\""), "{map}");
        assert!(!map.contains("/Users/") && !map.contains("/home/"), "{map}");
    }

    #[test]
    fn two_runs_give_equal_bytes() {
        let input = Input { name: "app/hello.tsx", source: COMPONENT, map: true, options: OPTIONS };
        assert_eq!(compile(&input), compile(&input));
    }

    #[test]
    fn the_version_is_the_vendored_oxc_version_and_the_only_oxc_version() {
        let root = concat!(env!("CARGO_MANIFEST_DIR"), "/../../");
        let vendored = std::fs::read_to_string(format!("{root}vendor/{COMPILER_CRATE}/VENDORED.md")).unwrap();
        assert!(
            vendored.contains(&format!("- Tag: `crates_v{COMPILER_VERSION}`")),
            "VENDORED.md names another tag: change COMPILER_VERSION"
        );
        let lock = std::fs::read_to_string(format!("{root}Cargo.lock")).unwrap();
        // The vendored crate is a path dependency: its entry has no source.
        let entry = lock.split("[[package]]").find(|entry| entry.contains(&format!("name = \"{COMPILER_CRATE}\"\n"))).unwrap();
        assert!(!entry.contains("source = "), "{COMPILER_CRATE} does not come from vendor/: {entry}");
        // The compiler's Oxc crates have the vendored version, and no other version is in the lock.
        for name in ["oxc_allocator", "oxc_ast", "oxc_codegen", "oxc_parser", "oxc_semantic", "oxc_span"] {
            let versions: Vec<&str> = lock
                .split("[[package]]")
                .filter(|entry| entry.contains(&format!("name = \"{name}\"\n")))
                .filter_map(|entry| entry.split("version = \"").nth(1)?.split('"').next())
                .collect();
            assert_eq!(versions, [COMPILER_VERSION], "Cargo.lock has these versions of {name}");
        }
    }

    #[test]
    fn the_release_profile_does_not_abort_on_a_panic() {
        let manifest = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../Cargo.toml")).unwrap();
        // The manifest's comment names the setting, so only the text before a `#` counts.
        let settings = manifest.lines().map(|line| line.split('#').next().unwrap_or_default().replace(' ', ""));
        assert!(!settings.into_iter().any(|line| line == "panic=\"abort\""), "with panic = abort the guard catches nothing");
    }
}
