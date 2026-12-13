//! A second general guard of the compiler's output, for the class of defect that escaped two narrower rules of
//! `catch_capture.rs`: no memo block whose test is only the sentinel comparison
//! (`if ($[n] === Symbol.for("react.memo_cache_sentinel"))`) may read a catch parameter, or a variable that a catch
//! body sets from one. Such a block keeps the value of the first render that ran it, and a later render with another
//! error shows the first one.
//!
//! The taint of a catch clause: its parameter's bindings, then each variable that the catch body declares or assigns
//! (`const m = e.message`, `m = e.message`, `m += e`, `({ m } = e)`) from a tainted value, to a fixed point. A
//! sentinel block fails when it reads a tainted name and is in the catch body, or is after the `try` statement in
//! the same function (a variable declared outside the catch and assigned in it).
//!
//! The suite proves that the guard works: with the crate's catch rule off
//! (`compile_without_catch_rule_for_tests`, behind the crate's feature `test-support`), it reports exactly the
//! expected corpus files; with the rule on, it reports nothing, and it counts the catch clauses that it read.
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
};

use ferrobase_react_compiler::{Input, Options, Outcome, Outlining, compile, compile_without_catch_rule_for_tests};
use oxc_allocator::Allocator;
use oxc_ast::ast::{
    ArrowFunctionExpression, AssignmentExpression, AssignmentTarget, BlockStatement, Function, IdentifierReference, IfStatement,
    TryStatement, VariableDeclarator,
};
use oxc_ast_visit::{Visit, walk};
use oxc_parser::Parser;
use oxc_semantic::ScopeFlags;
use oxc_span::{GetSpan, SourceType, Span};

/// The reference corpus, the apps whose files the reference test reads, and the lab fixture of the build.
const ROOTS: [&str; 8] = [
    "crates/ferrobase-react-compiler/tests/corpus",
    "example/app",
    "example/lib",
    "e2e-native/fixture/app",
    "e2e-native/fixture/lib",
    "crates/ferrobase-build/tests/fixture-routes/app",
    "crates/ferrobase-build/tests/fixture-routes/lib",
    "crates/ferrobase-build/tests/fixture-react-compiler",
];

const SENTINEL: &str = "Symbol.for(\"react.memo_cache_sentinel\")";

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn files(root: &Path, found: &mut Vec<PathBuf>) {
    let mut entries: Vec<_> = std::fs::read_dir(root).unwrap_or_else(|e| panic!("{}: {e}", root.display())).flatten().collect();
    entries.sort_by_key(std::fs::DirEntry::path);
    for entry in entries {
        let path = entry.path();
        if path.is_dir() {
            if entry.file_name() != "node_modules" {
                files(&path, found);
            }
        } else if path.extension().is_some_and(|e| ["ts", "tsx", "js", "jsx"].iter().any(|x| e == *x)) {
            found.push(path);
        }
    }
}

/// The names that a part of the tree reads or writes.
#[derive(Default)]
struct Uses(BTreeSet<String>);

impl<'a> Visit<'a> for Uses {
    fn visit_identifier_reference(&mut self, ident: &IdentifierReference<'a>) {
        self.0.insert(ident.name.to_string());
    }
}

fn uses_of(visit: impl FnOnce(&mut Uses)) -> BTreeSet<String> {
    let mut uses = Uses::default();
    visit(&mut uses);
    uses.0
}

/// One flow of a catch body: the names that it sets, and the names that the value reads.
type Flow = (Vec<String>, BTreeSet<String>);

/// The flows of a catch body: each declarator with an initial value, and each assignment (simple, compound or
/// destructuring).
#[derive(Default)]
struct Flows(Vec<Flow>);

impl<'a> Visit<'a> for Flows {
    fn visit_variable_declarator(&mut self, it: &VariableDeclarator<'a>) {
        if let Some(init) = &it.init {
            let names = it.id.get_binding_identifiers().iter().map(|b| b.name.to_string()).collect();
            self.0.push((names, uses_of(|u| u.visit_expression(init))));
        }
        walk::walk_variable_declarator(self, it);
    }

    fn visit_assignment_expression(&mut self, it: &AssignmentExpression<'a>) {
        let names: Vec<String> = match &it.left {
            AssignmentTarget::AssignmentTargetIdentifier(id) => vec![id.name.to_string()],
            target @ (AssignmentTarget::ArrayAssignmentTarget(_) | AssignmentTarget::ObjectAssignmentTarget(_)) => {
                uses_of(|u| u.visit_assignment_target(target)).into_iter().collect()
            }
            _ => Vec::new(),
        };
        let mut reads = uses_of(|u| u.visit_expression(&it.right));
        // A compound assignment (`m += e`) also reads its target.
        if !it.operator.is_assign() {
            reads.extend(names.iter().cloned());
        }
        self.0.push((names, reads));
        walk::walk_assignment_expression(self, it);
    }
}

/// The test of a sentinel-only memo block.
fn is_sentinel_only(test: &str) -> bool {
    test.contains(SENTINEL) && !test.contains("!==") && !test.contains("||")
}

/// The names that a catch body taints, from the parameter's bindings, to a fixed point.
fn taint(body: &BlockStatement<'_>, parameters: BTreeSet<String>) -> BTreeSet<String> {
    let mut flows = Flows::default();
    flows.visit_block_statement(body);
    let mut tainted = parameters;
    loop {
        let before = tainted.len();
        for (names, reads) in &flows.0 {
            if !reads.is_disjoint(&tainted) {
                tainted.extend(names.iter().cloned());
            }
        }
        if tainted.len() == before {
            return tainted;
        }
    }
}

/// A catch clause: the span of its `try` statement and of its catch body, its taint, and the function that holds it.
struct Catch {
    try_span: Span,
    body: Span,
    tainted: BTreeSet<String>,
    function: Option<Span>,
}

/// A sentinel-only memo block: its start, the names that its body reads, and the function that holds it.
struct Block {
    start: u32,
    reads: BTreeSet<String>,
    function: Option<Span>,
}

/// The walk of one output: each catch clause and each sentinel-only memo block.
struct Collect<'c> {
    code: &'c str,
    /// The span of each function that the walk is in, innermost last.
    functions: Vec<Span>,
    catches: Vec<Catch>,
    blocks: Vec<Block>,
    /// The catch clauses whose parameter the catch body uses.
    used_parameters: usize,
}

impl<'a> Visit<'a> for Collect<'_> {
    fn visit_function(&mut self, it: &Function<'a>, flags: ScopeFlags) {
        self.functions.push(it.span);
        walk::walk_function(self, it, flags);
        self.functions.pop();
    }

    fn visit_arrow_function_expression(&mut self, it: &ArrowFunctionExpression<'a>) {
        self.functions.push(it.span);
        walk::walk_arrow_function_expression(self, it);
        self.functions.pop();
    }

    fn visit_if_statement(&mut self, it: &IfStatement<'a>) {
        if is_sentinel_only(it.test.span().source_text(self.code)) {
            let reads = uses_of(|u| u.visit_statement(&it.consequent));
            self.blocks.push(Block { start: it.span.start, reads, function: self.functions.last().copied() });
        }
        walk::walk_if_statement(self, it);
    }

    fn visit_try_statement(&mut self, it: &TryStatement<'a>) {
        if let Some(handler) = &it.handler
            && let Some(parameter) = &handler.param
        {
            let parameters: BTreeSet<String> = parameter.pattern.get_binding_identifiers().iter().map(|b| b.name.to_string()).collect();
            if !uses_of(|u| u.visit_block_statement(&handler.body)).is_disjoint(&parameters) {
                self.used_parameters += 1;
            }
            let tainted = taint(&handler.body, parameters);
            self.catches.push(Catch { try_span: it.span, body: handler.body.span, tainted, function: self.functions.last().copied() });
        }
        walk::walk_try_statement(self, it);
    }
}

/// What the guard finds in one output: the failures, and the count of catch clauses whose parameter is used.
fn guard(name: &str, code: &str) -> (Vec<String>, usize) {
    let allocator = Allocator::default();
    let source_type = SourceType::from_path(name).unwrap_or_default().with_jsx(true);
    let parsed = Parser::new(&allocator, code, source_type).parse();
    assert!(parsed.diagnostics.is_empty(), "{name}: {:?}\n{code}", parsed.diagnostics);
    let mut collect = Collect { code, functions: Vec::new(), catches: Vec::new(), blocks: Vec::new(), used_parameters: 0 };
    collect.visit_program(&parsed.program);
    let mut failures = Vec::new();
    for catch in &collect.catches {
        for block in &collect.blocks {
            let inside = catch.body.start <= block.start && block.start < catch.body.end;
            // After the `try` statement, in the function of the `try`: a variable declared outside the catch.
            let after = block.start >= catch.try_span.end && block.function == catch.function;
            let read: Vec<&String> = block.reads.intersection(&catch.tainted).collect();
            if (inside || after) && !read.is_empty() {
                let line = code[..block.start as usize].matches('\n').count() + 1;
                let place = if inside { "in the catch body" } else { "after the try statement" };
                failures.push(format!("line {line}: a sentinel memo block {place} reads {read:?}, a catch parameter or a value from one"));
            }
        }
    }
    (failures, collect.used_parameters)
}

fn stale_reads(name: &str, code: &str) -> Vec<String> {
    guard(name, code).0
}

fn all_files() -> Vec<PathBuf> {
    let mut found = Vec::new();
    for root in ROOTS {
        files(&repo().join(root), &mut found);
    }
    found
}

/// Each compiled output of the files of [`ROOTS`] that `compile` gives: the file and its code.
fn outputs(compile: impl Fn(&Input<'_>) -> Outcome) -> Vec<(String, String)> {
    let options = Options { jsx_in_js: true, outlining: Outlining::On };
    let mut out = Vec::new();
    for path in all_files() {
        let name = path.strip_prefix(repo()).unwrap_or(&path).to_string_lossy().into_owned();
        let source = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{name}: {e}"));
        if let Outcome::Compiled { code, .. } = compile(&Input { name: &name, source: &source, map: false, options }) {
            out.push((name, code));
        }
    }
    out
}

/// The catch clauses with a used parameter in the compiled outputs, with the catch rule on, one entry for each clause.
/// The rule keeps from the port each candidate in which a catch parameter is used, so a compiled output holds such a
/// clause only in a function that the output prints as the app wrote it: a declined candidate in a file whose other
/// functions are compiled (`useWrap` of `catch-capture-mixed.tsx`), and a function that is not a candidate and is
/// not inside one (the module-level `parse` of `catch-module-helper.jsx`). Neither holds a memo block. The native dev
/// lab has two: `thrownPlace` of `e2e-native/fixture/app/dev.tsx`, a module-level async function (not a candidate) with
/// a `catch (error)` and a nested `catch (failure)`. It holds no memo block.
const USED_PARAMETERS_WITH_THE_RULE: &[&str] = &[
    "crates/ferrobase-react-compiler/tests/corpus/catch-capture-mixed.tsx",
    "crates/ferrobase-react-compiler/tests/corpus/catch-module-helper.jsx",
    "e2e-native/fixture/app/dev.tsx",
    "e2e-native/fixture/app/dev.tsx",
];

/// With the rule on: no failure, and the exact list of the catch clauses that the guard read, so a change is seen.
#[test]
fn no_sentinel_memo_block_reads_a_catch_parameter() {
    let outputs = outputs(compile);
    let (mut failures, mut used) = (Vec::new(), Vec::new());
    for (name, code) in &outputs {
        let (found, count) = guard(name, code);
        failures.extend(found.into_iter().map(|f| format!("{name}: {f}")));
        used.extend(std::iter::repeat_n(name.as_str(), count));
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
    assert!(outputs.len() >= 60, "only {} files were compiled", outputs.len());
    assert_eq!(used, USED_PARAMETERS_WITH_THE_RULE, "the catch clauses with a used parameter in a compiled output");
}

/// The inputs whose output, with the catch rule off, has a sentinel memo block that reads a catch value: the defect
/// that the rule prevents. A change of this list is a new case (or a lost one): review it.
const STALE_WITHOUT_THE_RULE: [&str; 8] = [
    // The value leaves the catch through an outer variable (`text`), which a sentinel block reads after the try.
    "e2e-native/fixture/app/depfix.tsx",
    "crates/ferrobase-react-compiler/tests/corpus/catch-iife.jsx",
    "crates/ferrobase-react-compiler/tests/corpus/catch-render-compound.jsx",
    "crates/ferrobase-react-compiler/tests/corpus/catch-render-derived.jsx",
    "crates/ferrobase-react-compiler/tests/corpus/catch-render-read.jsx",
    "crates/ferrobase-react-compiler/tests/corpus/catch-render-reassign.jsx",
    "crates/ferrobase-react-compiler/tests/corpus/catch-usememo-jsx.jsx",
    "crates/ferrobase-react-compiler/tests/corpus/catch-usememo-object.js",
];

#[test]
fn with_the_catch_rule_off_the_guard_reports_the_expected_files() {
    let outputs = outputs(compile_without_catch_rule_for_tests);
    let reported: BTreeSet<&str> =
        outputs.iter().filter(|(name, code)| !stale_reads(name, code).is_empty()).map(|(name, _)| name.as_str()).collect();
    let expected: BTreeSet<&str> = STALE_WITHOUT_THE_RULE.into_iter().collect();
    assert_eq!(reported, expected);
}

/// The shapes of the defect, written by hand in the form of the port's output, each reported; and two right
/// outputs, not reported.
#[test]
fn the_guard_finds_each_shape_of_a_stale_catch_value() {
    let wrap = |catch_body: &str, after: &str| {
        format!(
            "export function C(t0) {{\n\tconst $ = _c(2);\n\tlet shown;\n\ttry {{\n\t\tshown = t0.run();\n\t}} catch (t1) {{\n{catch_body}\n\t}}\n{after}\n}}\n"
        )
    };
    let block = |name: &str| {
        format!(
            "\tlet t2;\n\tif ($[0] === Symbol.for(\"react.memo_cache_sentinel\")) {{\n\t\tt2 = {{ error: {name} }};\n\t\t$[0] = t2;\n\t}} else {{\n\t\tt2 = $[0];\n\t}}\n\treturn t2;"
        )
    };
    let cases = [
        ("a const from the parameter", wrap(&format!("\t\tconst e = t1;\n\t\tconst m = e.message;\n{}", block("m")), "")),
        ("an assignment", wrap(&format!("\t\tlet m;\n\t\tm = t1.message;\n{}", block("m")), "")),
        ("a compound assignment", wrap(&format!("\t\tlet m = \"\";\n\t\tm += t1;\n{}", block("m")), "")),
        ("a destructuring assignment", wrap(&format!("\t\tlet m;\n\t\t({{ message: m }} = t1);\n{}", block("m")), "")),
        ("an outer variable read after the try", wrap("\t\tshown = String(t1);", &block("shown"))),
    ];
    for (what, code) in &cases {
        assert_eq!(stale_reads("app/x.js", code).len(), 1, "{what} is not reported:\n{code}");
    }
    // The value is in the block's test: right.
    let correct = cases[4].1.replace("$[0] === Symbol.for(\"react.memo_cache_sentinel\")", "$[0] !== shown");
    assert!(stale_reads("app/x.js", &correct).is_empty(), "{correct}");
    // A sentinel block in another function is not after the `try` of this one.
    let other = format!("{}export function D() {{\n{}\n}}\n", wrap("\t\tshown = String(t1);", "\treturn shown;"), block("shown"));
    assert!(stale_reads("app/x.js", &other).is_empty(), "{other}");
}
