//! Finds the compile candidates that the compiler compiled, in the syntax tree of the output.
//!
//! The port gives no list of the functions that it compiled, and it skips some functions with no diagnostic
//! (see "Functions that the compiler does not compile" in the crate's documentation). Its transform puts the
//! compiled function into the original function's node, which keeps its span (`ox_replace_function` and
//! `ox_replace_arrow` in the port's `program.rs`), and the compiled body is a new node with an empty span
//! (`codegen_reactive_function.rs`). A function of the output is compiled when its body has an empty span. A
//! compiled function with no memo slot has no cache call, so the cache call does not decide; the tests use it
//! as a second check.
//!
//! A file that imports the cache function is not read by the port at all ([`imports_cache`]).
use std::collections::HashMap;

use oxc_ast::ast::{
    ArrowFunctionExpression, Expression, Function, FunctionBody, ImportDeclarationSpecifier, ModuleExportName, Program, Statement,
};
use oxc_ast_visit::{Visit, walk};
use oxc_semantic::ScopeFlags;

use crate::{RUNTIME_MODULE, candidates::Candidate};

/// What the output holds for one candidate.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Found {
    /// The compiler put a body of its own into the function.
    pub(crate) replaced: bool,
    /// The body starts the memo cache: `const $ = _c(n)`.
    pub(crate) cache_call: bool,
}

impl Found {
    /// The function is compiled.
    pub(crate) fn compiled(self) -> bool {
        self.replaced
    }
}

/// The program imports the memo cache function `c` from the runtime module, as a value: the port's
/// `has_memo_cache_function_import`, after which it compiles nothing.
pub(crate) fn imports_cache(program: &Program<'_>) -> bool {
    cache_name(program).is_some()
}

/// For each of `candidates` (found in the program before the transform), what `program` (after the
/// transform) holds.
pub(crate) fn find(program: &Program<'_>, candidates: &[Candidate]) -> Vec<Found> {
    let mut finder = Finder {
        by_span: candidates.iter().enumerate().map(|(index, c)| ((c.start, c.end), index)).collect(),
        cache: cache_name(program),
        found: vec![Found::default(); candidates.len()],
    };
    finder.visit_program(program);
    finder.found
}

/// The local name of the memo cache function, when the program imports it.
fn cache_name<'a>(program: &Program<'a>) -> Option<&'a str> {
    program.body.iter().find_map(|statement| {
        let Statement::ImportDeclaration(import) = statement else { return None };
        if import.source.value != RUNTIME_MODULE || !import.import_kind.is_value() {
            return None;
        }
        import.specifiers.as_ref()?.iter().find_map(|specifier| match specifier {
            ImportDeclarationSpecifier::ImportSpecifier(s) if s.import_kind.is_value() && module_export_name(&s.imported) == "c" => {
                Some(s.local.name.as_str())
            }
            _ => None,
        })
    })
}

fn module_export_name<'a>(name: &ModuleExportName<'a>) -> &'a str {
    match name {
        ModuleExportName::IdentifierName(id) => id.name.as_str(),
        ModuleExportName::IdentifierReference(id) => id.name.as_str(),
        ModuleExportName::StringLiteral(s) => s.value.as_str(),
    }
}

struct Finder<'a> {
    by_span: HashMap<(u32, u32), usize>,
    cache: Option<&'a str>,
    found: Vec<Found>,
}

impl Finder<'_> {
    fn note(&mut self, start: u32, end: u32, body: &FunctionBody<'_>) {
        let Some(&index) = self.by_span.get(&(start, end)) else { return };
        self.found[index] = Found { replaced: body.span.is_empty(), cache_call: self.has_cache_call(body) };
    }

    /// A statement of the body (not of a nested function) declares a variable with a call of the cache.
    fn has_cache_call(&self, body: &FunctionBody<'_>) -> bool {
        let Some(cache) = self.cache else { return false };
        body.statements.iter().any(|statement| {
            let Statement::VariableDeclaration(declaration) = statement else { return false };
            declaration.declarations.iter().any(|declarator| {
                matches!(&declarator.init, Some(Expression::CallExpression(call))
                    if matches!(&call.callee, Expression::Identifier(id) if id.name == cache))
            })
        })
    }
}

impl<'a> Visit<'a> for Finder<'_> {
    fn visit_function(&mut self, it: &Function<'a>, flags: ScopeFlags) {
        if let Some(body) = &it.body {
            self.note(it.span.start, it.span.end, body);
        }
        walk::walk_function(self, it, flags);
    }

    fn visit_arrow_function_expression(&mut self, it: &ArrowFunctionExpression<'a>) {
        // An arrow with an expression body is as the app wrote it: the compiler gives a block body.
        if let Some(body) = it.get_function_body() {
            self.note(it.span.start, it.span.end, body);
        }
        walk::walk_arrow_function_expression(self, it);
    }
}
