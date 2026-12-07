//! A compile candidate (a component or a hook) in which a `catch` parameter is used, at any depth, is not compiled.
//!
//! The rule is one, because the compiler gives wrong output in more than one way, and the cases escaped two
//! narrower rules:
//! - The compiler (the port and the Babel plugin) does not take a catch parameter as a value that changes between
//!   renders. A memo block in the catch body that reads it is tested on the sentinel only, so a later render with
//!   another error shows the first one (checked with React 19.3). The compiler inlines a `useMemo` callback and an
//!   IIFE into the component, so a catch there is a catch of the component.
//! - When a nested function uses the parameter, the port's output can assign a name that it does not declare.
//!   Upstream's `lowerAssignment` refuses an assignment to a context variable of the kind `Catch`; the port's
//!   `lower_binding_assignment` does not, and its code generator drops the store (`catch (t1) { error = … }`): a
//!   `ReferenceError` at run time. The Babel plugin does not compile such a function either.
//!
//! The rule also declines a function whose catch is in a callback that runs later (an event handler, a
//! `useCallback` callback), where no memo block is: that is its cost. A catch with no parameter, or a parameter that
//! nothing uses, does not decline. A function declared at module level whose name is not a component name
//! (capitalised, and it gives JSX) or a hook name (`use…`) is not a candidate and is not inside one, so a
//! `try`/`catch` there keeps the components that call it compiled. A module-level function with such a name is a
//! candidate itself, and the rule declines it. The check runs before the port, with no change
//! of the vendored copy.
//!
//! The port has no list of functions to leave out. The way to keep one function from it is the port's own
//! opt-out: the crate writes a `"use no memo"` directive into the function's body before the compile
//! ([`shield`]), and removes it from the output after ([`unshield`]). The port then compiles the function only for
//! its diagnostics and keeps it as it is, as for a function that the app opted out; the other functions of the file
//! are compiled. The directive has no place in the source (an empty span), so no source map points at it.
use oxc_allocator::{Allocator, Vec as ArenaVec};
use oxc_ast::{
    AstKind,
    ast::{
        ArrowFunctionBody, ArrowFunctionExpression, Directive, Expression, Function, FunctionBody, Program, ReturnStatement, Statement,
        StringLiteral,
    },
    builder::AstBuilder,
};
use oxc_ast_visit::{VisitMut, walk_mut};
use oxc_semantic::{ScopeFlags, Semantic};
use oxc_span::{GetSpan, SPAN};

use crate::candidates::Candidate;

/// The directive of the port's opt-out that [`shield`] writes.
const SHIELD: &str = "use no memo";

/// The first use (in source order) of a catch parameter in a candidate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Captured {
    /// The offset of the reference.
    pub(crate) offset: u32,
    /// The name of the parameter's binding (one binding of a destructured parameter).
    pub(crate) name: String,
}

impl Captured {
    /// The reason of the skipped function. The category is `Invariant`, the plugin's category for a function whose
    /// catch parameter a nested function uses.
    pub(crate) fn reason(&self) -> String {
        format!(
            "[ReactCompiler] Invariant: a catch parameter (`{}`) is used in this function; the compiler can give a stale value for it, so the function is not compiled",
            self.name
        )
    }
}

/// For each candidate: the first use of a catch parameter (any binding of its pattern) inside the candidate, at any
/// depth, or none. The catch parameter's scope is its catch body, so each use is inside the candidate that holds
/// the clause.
pub(crate) fn captured(semantic: &Semantic<'_>, candidates: &[Candidate]) -> Vec<Option<Captured>> {
    let nodes = semantic.nodes();
    let mut found: Vec<Option<Captured>> = vec![None; candidates.len()];
    for node in nodes.iter() {
        let AstKind::CatchClause(clause) = node.kind() else { continue };
        let Some(parameter) = &clause.param else { continue };
        let Some(index) = candidates.iter().position(|c| c.start <= clause.span.start && clause.span.end <= c.end) else {
            continue;
        };
        for binding in parameter.pattern.get_binding_identifiers() {
            let Some(symbol) = binding.symbol_id.get() else { continue };
            for reference in semantic.symbol_references(symbol) {
                let offset = nodes.kind(reference.node_id()).span().start;
                if found[index].as_ref().is_none_or(|first| offset < first.offset) {
                    found[index] = Some(Captured { offset, name: binding.name.to_string() });
                }
            }
        }
    }
    found
}

/// Writes the port's opt-out directive at the start of the body of each function of `targets` (the spans of
/// candidates).
pub(crate) fn shield<'a>(allocator: &'a Allocator, program: &mut Program<'a>, targets: &[(u32, u32)]) {
    Shield { ast: AstBuilder::new(allocator), targets }.visit_program(program);
}

/// Removes each directive that [`shield`] wrote (the opt-out text with an empty span: a directive of the source has
/// a place in it).
pub(crate) fn unshield(program: &mut Program<'_>) {
    Unshield.visit_program(program);
}

struct Shield<'s, 'a> {
    ast: AstBuilder<'a>,
    targets: &'s [(u32, u32)],
}

impl<'a> Shield<'_, 'a> {
    fn directive(&self) -> Directive<'a> {
        Directive::new(SPAN, StringLiteral::new(SPAN, SHIELD, None, &self.ast), SHIELD, &self.ast)
    }
}

impl<'a> VisitMut<'a> for Shield<'_, 'a> {
    fn visit_function(&mut self, function: &mut Function<'a>, flags: ScopeFlags) {
        if self.targets.contains(&(function.span.start, function.span.end))
            && let Some(body) = function.body.as_mut()
        {
            body.directives.insert(0, self.directive());
        }
        walk_mut::walk_function(self, function, flags);
    }

    /// An arrow with an expression body has no place for a directive: it gets a block body with no place in the
    /// source, `{ "use no memo"; return <expression> }`, which [`unshield`] makes an expression body again.
    fn visit_arrow_function_expression(&mut self, arrow: &mut ArrowFunctionExpression<'a>) {
        if self.targets.contains(&(arrow.span.start, arrow.span.end)) {
            if let Some(body) = arrow.body.as_function_body_mut() {
                body.directives.insert(0, self.directive());
            } else {
                let block = FunctionBody::boxed(SPAN, ArenaVec::new_in(&self.ast), ArenaVec::new_in(&self.ast), &self.ast);
                if let Ok(expression) = Expression::try_from(std::mem::replace(&mut arrow.body, ArrowFunctionBody::FunctionBody(block))) {
                    let returned = Statement::ReturnStatement(ReturnStatement::boxed(SPAN, Some(expression), &self.ast));
                    if let Some(body) = arrow.body.as_function_body_mut() {
                        body.directives.push(self.directive());
                        body.statements.push(returned);
                    }
                }
            }
        }
        walk_mut::walk_arrow_function_expression(self, arrow);
    }
}

struct Unshield;

/// The directive is one that [`shield`] wrote.
fn is_shield(directive: &Directive<'_>) -> bool {
    directive.span.is_unspanned() && directive.expression.value.as_str() == Some(SHIELD)
}

impl<'a> VisitMut<'a> for Unshield {
    fn visit_function_body(&mut self, body: &mut FunctionBody<'a>) {
        body.directives.retain(|d| !is_shield(d));
        walk_mut::walk_function_body(self, body);
    }

    fn visit_arrow_function_expression(&mut self, arrow: &mut ArrowFunctionExpression<'a>) {
        walk_mut::walk_arrow_function_expression(self, arrow);
        // A block body with no place in the source is one that [`shield`] made from an expression body.
        let made = arrow.body.as_function_body_mut().filter(|body| body.span.is_unspanned() && body.directives.is_empty());
        if let Some(body) = made
            && let [Statement::ReturnStatement(returned)] = body.statements.as_mut_slice()
            && let Some(expression) = returned.argument.take()
        {
            arrow.body = ArrowFunctionBody::from(expression);
        }
    }
}
