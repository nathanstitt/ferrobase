//! A general guard of the compiler's output: each name that the output reads or writes resolves to the same kind
//! of binding as in the source.
//!
//! Two checks, over the reference corpus and the lab fixtures:
//! - No compiled file uses a name that no scope declares, unless the source does too. An undeclared name in the
//!   output is a `ReferenceError` (or a write to a global) at run time that the source does not have: the class of
//!   the port's catch-parameter defect (`catch_capture.rs`).
//! - In each top-level declaration, a name whose references resolve to a binding of the function in the source does
//!   not resolve to a module binding or to nothing in the output. An output that drops a local declaration can else
//!   resolve the name to a module binding with the same name and pass the first check.
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

use ferrobase_react_compiler::{Input, Options, Outcome, Outlining, compile};
use oxc_allocator::Allocator;
use oxc_ast::ast::{Declaration, ExportDefaultDeclarationKind, IdentifierReference, Program, Statement};
use oxc_ast_visit::Visit;
use oxc_parser::Parser;
use oxc_semantic::{Scoping, SemanticBuilder};
use oxc_span::{GetSpan, SourceType, Span};

/// The reference corpus and the apps whose files the reference test reads, and the lab fixture of the build.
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

/// The globals of the language that the compiler writes itself: `Symbol.for("react.memo_cache_sentinel")` in a memo
/// slot, and `undefined` in the lowering of a default value. Each one is defined in every JavaScript engine.
const COMPILER_GLOBALS: [&str; 2] = ["Symbol", "undefined"];

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// The `.ts`, `.tsx`, `.js` and `.jsx` files below `root`, with no `node_modules` directory.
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

/// How a reference resolves.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Binding {
    /// To a binding inside a function (not at module level).
    Local,
    /// To a binding at module level.
    Module,
    /// To nothing: a global, or an undeclared name.
    Unresolved,
}

/// What one file's code says about its names.
struct Names {
    /// The names that no scope declares.
    unresolved: BTreeSet<String>,
    /// For each top-level declaration (by its name), each name that it uses, and the count of its uses by how they
    /// resolve.
    by_declaration: BTreeMap<String, BTreeMap<String, BTreeMap<Binding, usize>>>,
}

/// The name of a top-level statement that declares one thing: a function, a class, the first variable, or
/// `default`.
fn declared_name(statement: &Statement<'_>) -> Option<String> {
    let declaration = |d: &Declaration<'_>| match d {
        Declaration::FunctionDeclaration(f) => f.id.as_ref().map(|id| id.name.to_string()),
        Declaration::ClassDeclaration(c) => c.id.as_ref().map(|id| id.name.to_string()),
        Declaration::VariableDeclaration(v) => {
            v.declarations.first().and_then(|d| d.id.get_binding_identifiers().first().map(|id| id.name.to_string()))
        }
        _ => None,
    };
    match statement {
        Statement::ExportDeclaration(e) => declaration(&e.declaration),
        Statement::ExportDefaultDeclaration(e) => match &e.declaration {
            ExportDefaultDeclarationKind::FunctionDeclaration(f) => f.id.as_ref().map(|id| id.name.to_string()),
            _ => Some("default".to_string()),
        },
        other => other.as_declaration().and_then(declaration),
    }
}

struct Collect<'s> {
    scoping: &'s Scoping,
    /// The span and the name of each top-level declaration.
    declarations: Vec<(Span, String)>,
    found: BTreeMap<String, BTreeMap<String, BTreeMap<Binding, usize>>>,
}

impl<'a> Visit<'a> for Collect<'_> {
    fn visit_identifier_reference(&mut self, ident: &IdentifierReference<'a>) {
        let span = ident.span();
        let Some((_, owner)) = self.declarations.iter().find(|(at, _)| at.start <= span.start && span.end <= at.end) else {
            return;
        };
        let symbol = ident.reference_id.get().and_then(|id| self.scoping.get_reference(id).symbol_id());
        let binding = match symbol {
            None => Binding::Unresolved,
            Some(symbol) if self.scoping.symbol_scope_id(symbol) == self.scoping.root_scope_id() => Binding::Module,
            Some(_) => Binding::Local,
        };
        *self.found.entry(owner.clone()).or_default().entry(ident.name.to_string()).or_default().entry(binding).or_default() += 1;
    }
}

fn names(name: &str, code: &str) -> Names {
    let allocator = Allocator::default();
    let source_type = SourceType::from_path(name).unwrap_or_default().with_jsx(true);
    let parsed = Parser::new(&allocator, code, source_type).parse();
    assert!(parsed.diagnostics.is_empty(), "{name}: {:?}\n{code}", parsed.diagnostics);
    let program: &Program<'_> = &parsed.program;
    let semantic = SemanticBuilder::new().build(program).semantic;
    let scoping = semantic.scoping();
    let declarations = program.body.iter().filter_map(|s| declared_name(s).map(|n| (s.span(), n))).collect();
    let mut collect = Collect { scoping, declarations, found: BTreeMap::new() };
    collect.visit_program(program);
    Names { unresolved: scoping.root_unresolved_references().keys().map(ToString::to_string).collect(), by_declaration: collect.found }
}

/// Each name of `output` that resolves to another kind of binding than in `source`, as text.
fn changed_bindings(name: &str, source: &str, output: &str) -> Vec<String> {
    let (before, after) = (names(name, source), names(name, output));
    let mut changed: Vec<String> = after
        .unresolved
        .difference(&before.unresolved)
        .filter(|n| !COMPILER_GLOBALS.contains(&n.as_str()))
        .map(|n| format!("`{n}` is used, and nothing declares it"))
        .collect();
    for (declaration, uses) in &after.by_declaration {
        let Some(source_uses) = before.by_declaration.get(declaration) else { continue };
        for (used, bindings) in uses {
            // A name that the source uses as a local and as an outer binding keeps its count of outer uses: the
            // compiler adds uses of locals (the tests of a memo block), not of outer bindings.
            let outer =
                |counts: &BTreeMap<Binding, usize>| counts.iter().filter(|(b, _)| **b != Binding::Local).map(|(_, n)| n).sum::<usize>();
            let Some(source_counts) = source_uses.get(used) else { continue };
            let was_local = source_counts.contains_key(&Binding::Local);
            if was_local && outer(bindings) > outer(source_counts) && !COMPILER_GLOBALS.contains(&used.as_str()) {
                let kinds: Vec<_> = bindings.keys().collect();
                changed.push(format!("in `{declaration}`, `{used}` resolved to a local binding and now resolves to {kinds:?}"));
            }
        }
    }
    changed
}

#[test]
fn no_compiled_output_resolves_a_name_to_another_binding() {
    let mut found = Vec::new();
    for root in ROOTS {
        files(&repo().join(root), &mut found);
    }
    let options = Options { jsx_in_js: true, outlining: Outlining::On };
    let (mut compiled, mut failures) = (0, Vec::new());
    for path in &found {
        let name = path.strip_prefix(repo()).unwrap_or(path).to_string_lossy().into_owned();
        let source = std::fs::read_to_string(path).unwrap_or_else(|e| panic!("{name}: {e}"));
        let Outcome::Compiled { code, .. } = compile(&Input { name: &name, source: &source, map: false, options }) else {
            continue;
        };
        compiled += 1;
        failures.extend(changed_bindings(&name, &source, &code).into_iter().map(|c| format!("{name}: {c}")));
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
    // The guard read compiled output: a corpus that compiles nothing proves nothing.
    assert!(compiled >= 60, "only {compiled} of {} files were compiled", found.len());
}

/// The guard finds an output that drops the declaration of a catch parameter, also when a module binding has its
/// name (the shape of the port's defect, written by hand).
#[test]
fn the_guard_finds_a_dropped_local_that_a_module_binding_shadows() {
    let source = std::fs::read_to_string(repo().join("crates/ferrobase-react-compiler/tests/corpus/catch-capture-shadow.jsx"))
        .unwrap_or_else(|e| panic!("{e}"));
    let broken = "const e = 5;\nexport function useShadow(send) {\n\tconst run = () => {\n\t\ttry {\n\t\t\tsend();\n\t\t} catch (t1) {\n\t\t\te = 1;\n\t\t\tconst f = () => e;\n\t\t\treturn f;\n\t\t}\n\t\treturn () => e;\n\t};\n\treturn run;\n}\n";
    let changed = changed_bindings("app/x.jsx", &source, broken);
    assert_eq!(changed, ["in `useShadow`, `e` resolved to a local binding and now resolves to [Module]"]);
    // The first check alone does not find it: `e` resolves to the module binding.
    assert!(names("app/x.jsx", broken).unresolved.is_empty());
    // The source against itself: no change.
    assert!(changed_bindings("app/x.jsx", &source, &source).is_empty());
}
