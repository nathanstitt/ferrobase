//! Finds the compile candidates that the compiler compiled, in the syntax tree of the output.
//!
//! The port gives no list of the functions that it compiled, and it skips some functions with no diagnostic
//! (see "Functions that the compiler does not compile" in the crate's documentation). Its transform puts the
//! compiled function into the original function's node, which keeps its span (`ox_replace_function` and
//! `ox_replace_arrow` in the port's `program.rs`), and gives that node the body that its code generator made:
//! a new node in the arena. The new body keeps the span of the source body (so that a source map has places),
//! so the span does not tell a compiled body from the source body. Its arena address does: a node in an
//! arena box never moves, and the arena never gives the memory of a node to another node. So the crate
//! records the address of each candidate's body before the transform ([`bodies`]), and a function of the
//! output is compiled when its body is at another address ([`find`]). A compiled function with no memo slot
//! has no cache call, so the cache call does not decide; the tests use it as a second check.
//!
//! A file that imports the cache function is not read by the port at all ([`imports_cache`]).
use std::collections::HashMap;

use oxc_allocator::{Address, UnstableAddress};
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

/// The arena address of the body of each of `candidates`, in `program` before the transform: `None` for an
/// arrow with an expression body (the compiler gives it a block body).
pub(crate) fn bodies(program: &Program<'_>, candidates: &[Candidate]) -> Vec<Option<Address>> {
    visit(program, candidates).into_iter().map(|(address, _)| address).collect()
}

/// For each of `candidates` (found in the program before the transform, with the addresses of their bodies
/// from [`bodies`]), what `program` (after the transform) holds.
pub(crate) fn find(program: &Program<'_>, candidates: &[Candidate], before: &[Option<Address>]) -> Vec<Found> {
    visit(program, candidates)
        .into_iter()
        .zip(before)
        .map(|((after, cache_call), before)| Found { replaced: after.is_some() && after != *before, cache_call })
        .collect()
}

/// For each candidate, by its span: the address of its body, and whether the body starts the memo cache.
fn visit(program: &Program<'_>, candidates: &[Candidate]) -> Vec<(Option<Address>, bool)> {
    let mut finder = Finder {
        by_span: candidates.iter().enumerate().map(|(index, c)| ((c.start, c.end), index)).collect(),
        cache: cache_name(program),
        found: vec![(None, false); candidates.len()],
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
            ImportDeclarationSpecifier::ImportSpecifier(s) if s.import_kind.is_value() && module_export_name(&s.imported) == Some("c") => {
                Some(s.local.name.as_str())
            }
            _ => None,
        })
    })
}

/// The text of an imported name; `None` for a string name with a lone surrogate (no text, so not `c`).
fn module_export_name<'a>(name: &ModuleExportName<'a>) -> Option<&'a str> {
    match name {
        ModuleExportName::IdentifierName(id) => Some(id.name.as_str()),
        ModuleExportName::IdentifierReference(id) => Some(id.name.as_str()),
        ModuleExportName::StringLiteral(s) => s.value.as_str(),
    }
}

struct Finder<'a> {
    by_span: HashMap<(u32, u32), usize>,
    cache: Option<&'a str>,
    found: Vec<(Option<Address>, bool)>,
}

impl Finder<'_> {
    fn note(&mut self, start: u32, end: u32, body: &FunctionBody<'_>) {
        let Some(&index) = self.by_span.get(&(start, end)) else { return };
        // The body is the content of an arena box (`Function::body`, `ArrowFunctionBody::FunctionBody`), so its
        // address is the box's address, which is stable.
        self.found[index] = (Some(body.unstable_address()), self.has_cache_call(body));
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
