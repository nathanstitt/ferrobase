// Copyright (c) Meta Platforms, Inc. and affiliates.
// Copyright (c) 2026-present VoidZero Inc. & Contributors
//
// Copied from oxc_react_compiler as vendored from Oxc 0.158.0 (`vendor/oxc_react_compiler/src/react_compiler/
// entrypoint/program.rs`) and changed. That source is licensed under the MIT license in
// `LICENSE-oxc_react_compiler` at the root of this crate.

//! The compile candidates of the React Compiler in mode `infer`: the functions that the compiler compiles,
//! in source order. A candidate's body is not searched again, so two candidates never nest.
//!
//! The port (`oxc_react_compiler`, vendored from Oxc 0.158.0) keeps its list private, so this module is a copy
//! of its discovery (`react_compiler/entrypoint/program.rs`: `DiscoveryWalker`, `getReactFunctionType` in mode
//! `infer`, and its helpers), with the code of the other modes removed. The test of this module compares it
//! with what the port compiles on a table of inputs, so a change of the port fails there. Copy it again at
//! each upgrade.
//!
//! Two names are this crate's additions; the port's name, which decides if a function is a candidate, has
//! none there: `default` for a nameless `export default`, and the name of the variable that holds a
//! `memo(…)` or `forwardRef(…)` call for the function in that call (the port takes such a function as a
//! nameless callback).
use oxc_allocator::Vec as ArenaVec;
use oxc_ast::ast::*;
use oxc_span::Span;

/// Directives that opt a function into memoization.
const OPT_IN_DIRECTIVES: &[&str] = &["use forget", "use memo"];
/// Directives that opt a function out of memoization.
pub(crate) const OPT_OUT_DIRECTIVES: &[&str] = &["use no forget", "use no memo"];

/// The directive's text is one of `list`. A directive with a lone surrogate has no text, and is none of them
/// (the port's `body_directive_values` drops it).
pub(crate) fn directive_is(directive: &Directive<'_>, list: &[&str]) -> bool {
    directive.expression.value.as_str().is_some_and(|value| list.contains(&value))
}

/// A function that the compiler compiles.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Candidate {
    pub(crate) start: u32,
    pub(crate) end: u32,
    /// The port's name of the function; `default` for a nameless `export default`.
    pub(crate) name: Option<String>,
    /// The function's body has an opt-out directive.
    pub(crate) opts_out: bool,
}

/// The compile candidates of `program`, in source order.
pub(crate) fn candidates(program: &Program<'_>) -> Vec<Candidate> {
    let mut walker = DiscoveryWalker::new();
    walker.walk_program(program);
    walker.queue
}

// -----------------------------------------------------------------------
// Name helpers
// -----------------------------------------------------------------------

/// Check if a string follows the React hook naming convention (use[A-Z0-9]...).
fn is_hook_name(s: &str) -> bool {
    let bytes = s.as_bytes();
    bytes.len() >= 4
        && bytes[0] == b'u'
        && bytes[1] == b's'
        && bytes[2] == b'e'
        && bytes.get(3).is_some_and(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
}

/// Check if a name looks like a React component (starts with uppercase letter).
fn is_component_name(name: &str) -> bool {
    name.as_bytes().first().is_some_and(u8::is_ascii_uppercase)
}

/// Check if an expression is a hook call (identifier with hook name, or
/// member expression `PascalCase.useHook`).
fn expr_is_hook(expr: &Expression) -> bool {
    match expr {
        Expression::Identifier(id) => is_hook_name(&id.name),
        Expression::StaticMemberExpression(member) => {
            // Property must be a hook name
            if !is_hook_name(&member.property.name) {
                return false;
            }
            // Object must be a PascalCase identifier
            if let Expression::Identifier(obj) = &member.object {
                obj.name.chars().next().is_some_and(|c| c.is_ascii_uppercase())
            } else {
                false
            }
        }
        _ => false,
    }
}

/// Whether an expression's sub-tree contains any optional chaining link. Mirrors
/// `convert_ast::ConvertCtx::expr_contains_optional`, used to decide whether a
/// `CallExpression` inside a `ChainExpression` was a regular call (before the
/// first `?.`, hook-checkable) or an optional call (not a hook).
fn expr_contains_optional(expr: &Expression) -> bool {
    match expr {
        Expression::CallExpression(c) => c.optional || expr_contains_optional(&c.callee),
        Expression::StaticMemberExpression(m) => m.optional || expr_contains_optional(&m.object),
        Expression::ComputedMemberExpression(m) => m.optional || expr_contains_optional(&m.object),
        Expression::PrivateFieldExpression(p) => p.optional || expr_contains_optional(&p.object),
        _ => false,
    }
}

/// Whether a `CallExpression` is a "regular" (non-optional) call. In Babel such a
/// call was a `CallExpression` (hook-checkable); optional / post-`?.` calls were
/// `OptionalCallExpression` (never treated as hooks). Matches the Babel-bridge
/// chain flattening exactly.
fn is_regular_call(call: &CallExpression) -> bool {
    !call.optional && !expr_contains_optional(&call.callee)
}

/// Get the inferred function name from a function's context.
///
/// For FunctionDeclaration: uses the `id` field.
/// For FunctionExpression/ArrowFunctionExpression: infers from parent context
/// (VariableDeclarator, etc.) which is passed explicitly since we don't have Babel paths.
fn get_function_name_from_id<'ast>(id: Option<&BindingIdentifier<'ast>>) -> Option<&'ast str> {
    id.map(|id| id.name.as_str())
}

// -----------------------------------------------------------------------
// AST traversal helpers
// -----------------------------------------------------------------------

/// Check if an expression is a "non-node" return value (indicating the function
/// is not a React component). This matches the TS `isNonNode` function.
fn is_non_node(expr: &Expression) -> bool {
    if let Expression::ParenthesizedExpression(parenthesized) = expr {
        return is_non_node(&parenthesized.expression);
    }
    matches!(
        expr,
        Expression::ObjectExpression(_)
            | Expression::ArrowFunctionExpression(_)
            | Expression::FunctionExpression(_)
            | Expression::BigIntLiteral(_)
            | Expression::ClassExpression(_)
            | Expression::NewExpression(_)
    )
}

/// Recursively check if a function body returns a non-React-node value.
/// Walks all return statements in the function (not in nested functions).
/// The last return statement visited (in DFS order) determines the result,
/// rather than short-circuiting on the first non-node return.
fn returns_non_node_in_stmts(stmts: &[Statement]) -> bool {
    let mut result = false;
    for stmt in stmts {
        returns_non_node_in_stmt(stmt, &mut result);
    }
    result
}

fn returns_non_node_in_stmt(stmt: &Statement, result: &mut bool) {
    match stmt {
        Statement::ReturnStatement(ret) => {
            *result = match &ret.argument {
                Some(arg) => is_non_node(arg),
                None => true, // bare `return;` with no argument is a non-node value
            };
        }
        Statement::BlockStatement(block) => {
            for s in &block.body {
                returns_non_node_in_stmt(s, result);
            }
        }
        Statement::IfStatement(if_stmt) => {
            returns_non_node_in_stmt(&if_stmt.consequent, result);
            if let Some(ref alt) = if_stmt.alternate {
                returns_non_node_in_stmt(alt, result);
            }
        }
        Statement::ForStatement(for_stmt) => returns_non_node_in_stmt(&for_stmt.body, result),
        Statement::WhileStatement(while_stmt) => returns_non_node_in_stmt(&while_stmt.body, result),
        Statement::DoWhileStatement(do_while) => returns_non_node_in_stmt(&do_while.body, result),
        Statement::ForInStatement(for_in) => returns_non_node_in_stmt(&for_in.body, result),
        Statement::ForOfStatement(for_of) => returns_non_node_in_stmt(&for_of.body, result),
        Statement::SwitchStatement(switch) => {
            for case in &switch.cases {
                for s in &case.consequent {
                    returns_non_node_in_stmt(s, result);
                }
            }
        }
        Statement::TryStatement(try_stmt) => {
            for s in &try_stmt.block.body {
                returns_non_node_in_stmt(s, result);
            }
            if let Some(ref handler) = try_stmt.handler {
                for s in &handler.body.body {
                    returns_non_node_in_stmt(s, result);
                }
            }
            if let Some(ref finalizer) = try_stmt.finalizer {
                for s in &finalizer.body {
                    returns_non_node_in_stmt(s, result);
                }
            }
        }
        Statement::LabeledStatement(labeled) => returns_non_node_in_stmt(&labeled.body, result),
        Statement::WithStatement(with) => returns_non_node_in_stmt(&with.body, result),
        // Skip nested function/class declarations -- they have their own returns.
        // All other statements (incl. TS-only declarations) are opaque here.
        _ => {}
    }
}

/// Check if a function returns non-node values.
/// For arrow functions with expression body, checks the expression directly.
/// For block bodies, walks the statements.
fn returns_non_node_fn(body: &FnBody) -> bool {
    match body {
        FnBody::Block(block) => returns_non_node_in_stmts(&block.statements),
        FnBody::Expression(expr) => is_non_node(expr),
    }
}

/// Check if a function body calls hooks or creates JSX.
/// Traverses the function body (not nested functions) looking for:
/// - CallExpression where callee is a hook
/// - JSXElement or JSXFragment
fn calls_hooks_or_creates_jsx_in_stmts(stmts: &[Statement]) -> bool {
    for stmt in stmts {
        if calls_hooks_or_creates_jsx_in_stmt(stmt) {
            return true;
        }
    }
    false
}

fn calls_hooks_or_creates_jsx_in_stmt(stmt: &Statement) -> bool {
    match stmt {
        Statement::ExpressionStatement(expr_stmt) => calls_hooks_or_creates_jsx_in_expr(&expr_stmt.expression),
        Statement::ReturnStatement(ret) => {
            if let Some(ref arg) = ret.argument {
                calls_hooks_or_creates_jsx_in_expr(arg)
            } else {
                false
            }
        }
        Statement::VariableDeclaration(var_decl) => {
            for decl in &var_decl.declarations {
                if let Some(ref init) = decl.init
                    && calls_hooks_or_creates_jsx_in_expr(init)
                {
                    return true;
                }
            }
            false
        }
        Statement::BlockStatement(block) => calls_hooks_or_creates_jsx_in_stmts(&block.body),
        Statement::IfStatement(if_stmt) => {
            calls_hooks_or_creates_jsx_in_expr(&if_stmt.test)
                || calls_hooks_or_creates_jsx_in_stmt(&if_stmt.consequent)
                || if_stmt.alternate.as_ref().is_some_and(|alt| calls_hooks_or_creates_jsx_in_stmt(alt))
        }
        Statement::ForStatement(for_stmt) => {
            if let Some(ref init) = for_stmt.init {
                match init {
                    ForStatementInit::VariableDeclaration(var_decl) => {
                        for decl in &var_decl.declarations {
                            if let Some(ref init) = decl.init
                                && calls_hooks_or_creates_jsx_in_expr(init)
                            {
                                return true;
                            }
                        }
                    }
                    // An expression `ForStatementInit` is an `Expression` (the
                    // enum inherits the Expression variants).
                    expr => {
                        if let Some(expr) = expr.as_expression()
                            && calls_hooks_or_creates_jsx_in_expr(expr)
                        {
                            return true;
                        }
                    }
                }
            }
            if let Some(ref test) = for_stmt.test
                && calls_hooks_or_creates_jsx_in_expr(test)
            {
                return true;
            }
            if let Some(ref update) = for_stmt.update
                && calls_hooks_or_creates_jsx_in_expr(update)
            {
                return true;
            }
            calls_hooks_or_creates_jsx_in_stmt(&for_stmt.body)
        }
        Statement::WhileStatement(while_stmt) => {
            calls_hooks_or_creates_jsx_in_expr(&while_stmt.test) || calls_hooks_or_creates_jsx_in_stmt(&while_stmt.body)
        }
        Statement::DoWhileStatement(do_while) => {
            calls_hooks_or_creates_jsx_in_stmt(&do_while.body) || calls_hooks_or_creates_jsx_in_expr(&do_while.test)
        }
        Statement::ForInStatement(for_in) => {
            calls_hooks_or_creates_jsx_in_expr(&for_in.right) || calls_hooks_or_creates_jsx_in_stmt(&for_in.body)
        }
        Statement::ForOfStatement(for_of) => {
            calls_hooks_or_creates_jsx_in_expr(&for_of.right) || calls_hooks_or_creates_jsx_in_stmt(&for_of.body)
        }
        Statement::SwitchStatement(switch) => {
            if calls_hooks_or_creates_jsx_in_expr(&switch.discriminant) {
                return true;
            }
            for case in &switch.cases {
                if let Some(ref test) = case.test
                    && calls_hooks_or_creates_jsx_in_expr(test)
                {
                    return true;
                }
                if calls_hooks_or_creates_jsx_in_stmts(&case.consequent) {
                    return true;
                }
            }
            false
        }
        Statement::ThrowStatement(throw) => calls_hooks_or_creates_jsx_in_expr(&throw.argument),
        Statement::TryStatement(try_stmt) => {
            if calls_hooks_or_creates_jsx_in_stmts(&try_stmt.block.body) {
                return true;
            }
            if let Some(ref handler) = try_stmt.handler
                && calls_hooks_or_creates_jsx_in_stmts(&handler.body.body)
            {
                return true;
            }
            if let Some(ref finalizer) = try_stmt.finalizer
                && calls_hooks_or_creates_jsx_in_stmts(&finalizer.body)
            {
                return true;
            }
            false
        }
        Statement::LabeledStatement(labeled) => calls_hooks_or_creates_jsx_in_stmt(&labeled.body),
        Statement::WithStatement(with) => {
            calls_hooks_or_creates_jsx_in_expr(&with.object) || calls_hooks_or_creates_jsx_in_stmt(&with.body)
        }
        // Nested function declarations have their own returns; class bodies in the
        // Babel bridge carried no extracted hook/JSX metadata (always `false`), so
        // class declarations never contributed here. All other statements (incl.
        // TS-only declarations) are opaque.
        _ => false,
    }
}

fn calls_hooks_or_creates_jsx_in_expr(expr: &Expression) -> bool {
    /// Whether an argument expression is a nested function (skipped by the walk).
    fn is_nested_fn(arg: &Expression) -> bool {
        matches!(arg, Expression::ArrowFunctionExpression(_) | Expression::FunctionExpression(_))
    }

    match expr {
        // JSX creates
        Expression::JSXElement(_) | Expression::JSXFragment(_) => true,

        // Hook calls. Only a "regular" (non-optional) call's callee is hook-checked;
        // optional calls (Babel `OptionalCallExpression`) never count as hooks, but
        // their callee/args are still searched.
        Expression::CallExpression(call) => {
            if is_regular_call(call) && expr_is_hook(&call.callee) {
                return true;
            }
            // Also check arguments for JSX/hooks (but not nested functions)
            if calls_hooks_or_creates_jsx_in_expr(&call.callee) {
                return true;
            }
            for arg in &call.arguments {
                // Skip function arguments -- they are nested functions
                if let Some(arg) = arg.as_expression() {
                    if is_nested_fn(arg) {
                        continue;
                    }
                    if calls_hooks_or_creates_jsx_in_expr(arg) {
                        return true;
                    }
                } else if let Argument::SpreadElement(s) = arg
                    && calls_hooks_or_creates_jsx_in_expr(&s.argument)
                {
                    return true;
                }
            }
            false
        }
        // Optional chaining (`a?.b`, `a?.()`): Babel modeled these as
        // Optional{Member,Call}Expression. Recurse into the inner element, where
        // per-call hook checks honor the optional flag via `is_regular_call`.
        Expression::ChainExpression(chain) => calls_hooks_or_creates_jsx_in_chain_element(&chain.expression),

        // Binary/logical
        Expression::BinaryExpression(bin) => {
            calls_hooks_or_creates_jsx_in_expr(&bin.left) || calls_hooks_or_creates_jsx_in_expr(&bin.right)
        }
        Expression::LogicalExpression(log) => {
            calls_hooks_or_creates_jsx_in_expr(&log.left) || calls_hooks_or_creates_jsx_in_expr(&log.right)
        }
        Expression::ConditionalExpression(cond) => {
            calls_hooks_or_creates_jsx_in_expr(&cond.test)
                || calls_hooks_or_creates_jsx_in_expr(&cond.consequent)
                || calls_hooks_or_creates_jsx_in_expr(&cond.alternate)
        }
        Expression::AssignmentExpression(assign) => calls_hooks_or_creates_jsx_in_expr(&assign.right),
        Expression::SequenceExpression(seq) => seq.expressions.iter().any(calls_hooks_or_creates_jsx_in_expr),
        Expression::UnaryExpression(unary) => calls_hooks_or_creates_jsx_in_expr(&unary.argument),
        Expression::UpdateExpression(update) => match &update.argument {
            SimpleAssignmentTarget::AssignmentTargetIdentifier(_) => false,
            target => target.as_member_expression().is_some_and(calls_hooks_or_creates_jsx_in_member),
        },
        Expression::StaticMemberExpression(member) => calls_hooks_or_creates_jsx_in_expr(&member.object),
        Expression::ComputedMemberExpression(member) => {
            calls_hooks_or_creates_jsx_in_expr(&member.object) || calls_hooks_or_creates_jsx_in_expr(&member.expression)
        }
        Expression::PrivateFieldExpression(member) => calls_hooks_or_creates_jsx_in_expr(&member.object),
        Expression::AwaitExpression(await_expr) => calls_hooks_or_creates_jsx_in_expr(&await_expr.argument),
        Expression::YieldExpression(yield_expr) => yield_expr.argument.as_ref().is_some_and(|arg| calls_hooks_or_creates_jsx_in_expr(arg)),
        Expression::TaggedTemplateExpression(tagged) => {
            calls_hooks_or_creates_jsx_in_expr(&tagged.tag) || tagged.quasi.expressions.iter().any(calls_hooks_or_creates_jsx_in_expr)
        }
        Expression::TemplateLiteral(tl) => tl.expressions.iter().any(calls_hooks_or_creates_jsx_in_expr),
        Expression::ArrayExpression(arr) => arr.elements.iter().any(|e| match e {
            ArrayExpressionElement::SpreadElement(s) => calls_hooks_or_creates_jsx_in_expr(&s.argument),
            ArrayExpressionElement::Elision(_) => false,
            other => other.as_expression().is_some_and(calls_hooks_or_creates_jsx_in_expr),
        }),
        Expression::ObjectExpression(obj) => obj.properties.iter().any(|prop| match prop {
            ObjectPropertyKind::SpreadProperty(s) => calls_hooks_or_creates_jsx_in_expr(&s.argument),
            // Object methods (`{ foo() {} }`, getters/setters): Babel modeled these
            // as `ObjectMethod` and traversed their body statements. Regular
            // properties traverse their value (nested functions are skipped).
            ObjectPropertyKind::ObjectProperty(p) => {
                if p.method || matches!(p.kind, PropertyKind::Get | PropertyKind::Set) {
                    if let Expression::FunctionExpression(func) = &p.value
                        && let Some(body) = &func.body
                    {
                        return calls_hooks_or_creates_jsx_in_stmts(&body.statements);
                    }
                    false
                } else {
                    calls_hooks_or_creates_jsx_in_expr(&p.value)
                }
            }
        }),
        Expression::ParenthesizedExpression(paren) => calls_hooks_or_creates_jsx_in_expr(&paren.expression),
        Expression::TSAsExpression(ts) => calls_hooks_or_creates_jsx_in_expr(&ts.expression),
        Expression::TSSatisfiesExpression(ts) => calls_hooks_or_creates_jsx_in_expr(&ts.expression),
        Expression::TSNonNullExpression(ts) => calls_hooks_or_creates_jsx_in_expr(&ts.expression),
        Expression::TSTypeAssertion(ts) => calls_hooks_or_creates_jsx_in_expr(&ts.expression),
        Expression::TSInstantiationExpression(ts) => calls_hooks_or_creates_jsx_in_expr(&ts.expression),
        Expression::NewExpression(new) => {
            if calls_hooks_or_creates_jsx_in_expr(&new.callee) {
                return true;
            }
            new.arguments.iter().any(|a| {
                if let Some(a) = a.as_expression() {
                    if is_nested_fn(a) {
                        return false;
                    }
                    calls_hooks_or_creates_jsx_in_expr(a)
                } else if let Argument::SpreadElement(s) = a {
                    calls_hooks_or_creates_jsx_in_expr(&s.argument)
                } else {
                    false
                }
            })
        }

        // Nested functions are skipped; class expressions carried no extracted
        // hook/JSX metadata in the Babel bridge (always `false`). Leaf expressions
        // fall through to `false`.
        _ => false,
    }
}

/// Search a `ChainElement` (`a?.b`, `a?.()`, ...) for hook calls / JSX, mirroring
/// the Babel `Optional{Member,Call}Expression` traversal. Optional calls never
/// count as hooks, but their callee/args are searched.
fn calls_hooks_or_creates_jsx_in_chain_element(element: &ChainElement) -> bool {
    match element {
        ChainElement::CallExpression(call) => {
            if is_regular_call(call) && expr_is_hook(&call.callee) {
                return true;
            }
            if calls_hooks_or_creates_jsx_in_expr(&call.callee) {
                return true;
            }
            call.arguments.iter().any(|arg| {
                if let Some(arg) = arg.as_expression() {
                    !matches!(arg, Expression::ArrowFunctionExpression(_) | Expression::FunctionExpression(_))
                        && calls_hooks_or_creates_jsx_in_expr(arg)
                } else if let Argument::SpreadElement(s) = arg {
                    calls_hooks_or_creates_jsx_in_expr(&s.argument)
                } else {
                    false
                }
            })
        }
        ChainElement::StaticMemberExpression(m) => calls_hooks_or_creates_jsx_in_expr(&m.object),
        ChainElement::ComputedMemberExpression(m) => {
            calls_hooks_or_creates_jsx_in_expr(&m.object) || calls_hooks_or_creates_jsx_in_expr(&m.expression)
        }
        ChainElement::PrivateFieldExpression(m) => calls_hooks_or_creates_jsx_in_expr(&m.object),
        ChainElement::TSNonNullExpression(t) => calls_hooks_or_creates_jsx_in_expr(&t.expression),
    }
}

/// Search a member expression (object side) for hook calls / JSX.
fn calls_hooks_or_creates_jsx_in_member(member: &MemberExpression) -> bool {
    match member {
        MemberExpression::StaticMemberExpression(m) => calls_hooks_or_creates_jsx_in_expr(&m.object),
        MemberExpression::ComputedMemberExpression(m) => {
            calls_hooks_or_creates_jsx_in_expr(&m.object) || calls_hooks_or_creates_jsx_in_expr(&m.expression)
        }
        MemberExpression::PrivateFieldExpression(m) => calls_hooks_or_creates_jsx_in_expr(&m.object),
    }
}

/// Check if a function body calls hooks or creates JSX.
fn calls_hooks_or_creates_jsx(params: &FormalParameters, body: &FnBody) -> bool {
    // Check default param values (TS traverses the whole function node including params)
    if calls_hooks_or_creates_jsx_in_params(params) {
        return true;
    }
    match body {
        FnBody::Block(block) => calls_hooks_or_creates_jsx_in_stmts(&block.statements),
        FnBody::Expression(expr) => calls_hooks_or_creates_jsx_in_expr(expr),
    }
}

/// Check if any parameter default values contain hooks or JSX.
///
/// Babel traversed the whole function node including params; default values live
/// on `FormalParameter.initializer`, and the binding pattern may itself contain
/// nested defaults.
fn calls_hooks_or_creates_jsx_in_params(params: &FormalParameters) -> bool {
    for param in &params.items {
        if let Some(init) = &param.initializer
            && calls_hooks_or_creates_jsx_in_expr(init)
        {
            return true;
        }
        if calls_hooks_or_creates_jsx_in_binding(&param.pattern) {
            return true;
        }
    }
    if let Some(rest) = &params.rest
        && calls_hooks_or_creates_jsx_in_binding(&rest.rest.argument)
    {
        return true;
    }
    false
}

fn calls_hooks_or_creates_jsx_in_binding(pattern: &BindingPattern) -> bool {
    match pattern {
        BindingPattern::BindingIdentifier(_) => false,
        BindingPattern::ObjectPattern(obj) => {
            obj.properties.iter().any(|p| calls_hooks_or_creates_jsx_in_binding(&p.value))
                || obj.rest.as_ref().is_some_and(|r| calls_hooks_or_creates_jsx_in_binding(&r.argument))
        }
        BindingPattern::ArrayPattern(arr) => {
            arr.elements.iter().any(|e| e.as_ref().is_some_and(calls_hooks_or_creates_jsx_in_binding))
                || arr.rest.as_ref().is_some_and(|r| calls_hooks_or_creates_jsx_in_binding(&r.argument))
        }
        BindingPattern::AssignmentPattern(assign) => {
            calls_hooks_or_creates_jsx_in_expr(&assign.right) || calls_hooks_or_creates_jsx_in_binding(&assign.left)
        }
    }
}

/// Check if a parameter's type annotation is valid for a React component prop.
/// Returns false for primitive type annotations that indicate this is NOT a component.
fn is_valid_props_annotation(type_annotation: Option<&TSTypeAnnotation>) -> bool {
    let Some(annotation) = type_annotation else {
        return true; // No annotation = valid
    };
    // Mirrors the Babel-bridge `babel_ts_type_name` of the param's annotation; the
    // disallowed TS keyword/type set. (Flow types never appear in the oxc AST.)
    !matches!(
        &annotation.type_annotation,
        TSType::TSArrayType(_)
            | TSType::TSBigIntKeyword(_)
            | TSType::TSBooleanKeyword(_)
            | TSType::TSConstructorType(_)
            | TSType::TSFunctionType(_)
            | TSType::TSLiteralType(_)
            | TSType::TSNeverKeyword(_)
            | TSType::TSNumberKeyword(_)
            | TSType::TSStringKeyword(_)
            | TSType::TSSymbolKeyword(_)
            | TSType::TSTupleType(_)
    )
}

/// Check if the function parameters are valid for a React component.
/// Components can have 0 params, 1 param (props), or 2 params (props + ref).
///
/// The Babel reference treated the rest parameter as a trailing `RestElement` in
/// the flat params list; in oxc the rest lives in `params.rest`. So the logical
/// param count is `items.len() + rest.is_some()`.
fn is_valid_component_params(params: &FormalParameters) -> bool {
    let logical_len = params.parameters_count();
    if logical_len == 0 {
        return true;
    }
    if logical_len > 2 {
        return false;
    }
    // First param cannot be a rest element. If there are no `items`, the only param
    // is the rest -> invalid.
    let Some(first) = params.items.first() else {
        return false;
    };
    // Check type annotation on first param.
    if !is_valid_props_annotation(first.type_annotation.as_deref()) {
        return false;
    }
    if logical_len == 1 {
        return true;
    }
    // Second param: either a second `item` or the rest. The rest is not an
    // identifier, so it never looks like a ref.
    match params.items.get(1) {
        Some(second) => match &second.pattern {
            BindingPattern::BindingIdentifier(id) => id.name.contains("ref") || id.name.contains("Ref"),
            _ => false,
        },
        None => false,
    }
}

// -----------------------------------------------------------------------
// Unified function body type for traversal
// -----------------------------------------------------------------------

/// Abstraction over function body types to simplify traversal code
enum FnBody<'a> {
    Block(&'a FunctionBody<'a>),
    Expression(&'a Expression<'a>),
}

// -----------------------------------------------------------------------
// Function type detection (the `infer` mode of `getReactFunctionType`)
// -----------------------------------------------------------------------

/// Whether the compiler takes a function as a compile candidate in mode `infer`: a body with an opt-in
/// directive, or a function that looks like a component or a hook.
fn is_candidate(name: Option<&str>, params: &FormalParameters, body: &FnBody, parent_callee_name: Option<&str>) -> bool {
    if let FnBody::Block(block) = body
        && block.directives.iter().any(|d| directive_is(d, OPT_IN_DIRECTIVES))
    {
        return true;
    }
    is_component_or_hook_like(name, params, body, parent_callee_name)
}

/// Determine if a function looks like a React component or hook based on
/// naming conventions and code patterns.
fn is_component_or_hook_like(name: Option<&str>, params: &FormalParameters, body: &FnBody, parent_callee_name: Option<&str>) -> bool {
    if let Some(fn_name) = name {
        if is_component_name(fn_name) {
            // Check if it actually looks like a component
            return is_valid_component_params(params) && calls_hooks_or_creates_jsx(params, body) && !returns_non_node_fn(body);
        } else if is_hook_name(fn_name) {
            // Hooks have hook invocations or JSX, but can take any # of arguments
            return calls_hooks_or_creates_jsx(params, body);
        }
    }

    // For unnamed functions, check if they are forwardRef/memo callbacks
    if let Some(callee_name) = parent_callee_name
        && (callee_name == "forwardRef" || callee_name == "memo")
    {
        return calls_hooks_or_creates_jsx(params, body);
    }

    false
}

/// Extract the callee name from a CallExpression if it's a React API call
/// (forwardRef, memo, React.forwardRef, React.memo).
fn get_callee_name_if_react_api<'ast>(callee: &Expression<'ast>) -> Option<&'ast str> {
    match callee {
        Expression::Identifier(id) => {
            if id.name == "forwardRef" || id.name == "memo" {
                Some(id.name.as_str())
            } else {
                None
            }
        }
        Expression::StaticMemberExpression(member) => {
            if let Expression::Identifier(obj) = &member.object
                && obj.name == "React"
                && (member.property.name == "forwardRef" || member.property.name == "memo")
            {
                return Some(member.property.name.as_str());
            }
            None
        }
        _ => None,
    }
}

fn get_declarator_name<'ast>(decl: &VariableDeclarator<'ast>) -> Option<&'ast str> {
    match &decl.id {
        BindingPattern::BindingIdentifier(id) => Some(id.name.as_str()),
        _ => None,
    }
}

/// Walks the oxc `Program` to find compilable functions, mirroring the
/// TypeScript compiler's Babel `program.traverse` behavior one-for-one.
///
/// Replicates the former Babel `AstWalker` + `FunctionDiscoveryVisitor`:
/// - scope tracking via `ScopeInfo` (`node_id_to_scope`, keyed by `span.start`);
/// - `loop_expression_depth` for loop test/right positions (while.test,
///   do-while.test, for-in.right, for-of.right), which Babel treats as
///   non-program-scope in 'all' mode;
/// - parent context: `current_declarator_name` for `const Foo = () => {}` and
///   `parent_callee_stack` for forwardRef/memo wrappers;
/// - in 'all' mode, rejects functions whose scope depth `> 2` (program +
///   function) or that sit in a loop expression position.
///
/// Compiled functions have their bodies skipped (Babel's `fn.skip()`); other
/// functions are descended to find nested component/hook declarations. Classes
/// are entered only structurally (their bodies carry no compilable functions for
/// discovery — matching the Babel bridge, which extracted no metadata for them).
pub(crate) struct DiscoveryWalker<'ast> {
    pub(crate) queue: Vec<Candidate>,
    current_declarator_name: Option<&'ast str>,
    parent_callee_stack: Vec<Option<&'ast str>>,
    /// Set while the walk is at the value of `export default`: a nameless candidate there is `default`.
    in_default_export: bool,
    /// The crate's name for a function in a `memo(…)` or `forwardRef(…)` call that is the value of a variable:
    /// the variable's name. It goes through nested `memo` and `forwardRef` calls, and only there.
    wrapper_name: Option<&'ast str>,
}

impl<'b, 'ast: 'b> DiscoveryWalker<'ast> {
    pub(crate) fn new() -> Self {
        Self {
            queue: Vec::new(),
            current_declarator_name: None,
            parent_callee_stack: Vec::new(),
            in_default_export: false,
            wrapper_name: None,
        }
    }

    /// Adds a candidate to the queue, and gives whether it is one. `name` is the port's name, which decides;
    /// `shown` is the name that the crate shows.
    fn try_candidate(
        &mut self,
        name: Option<&str>,
        shown: Option<&str>,
        params: &FormalParameters,
        body: &FnBody,
        directives: &[Directive],
        span: Span,
    ) -> bool {
        let default_export = std::mem::take(&mut self.in_default_export);
        if !is_candidate(name, params, body, self.current_parent_callee()) {
            return false;
        }
        let name = shown.map(str::to_string).or_else(|| default_export.then(|| "default".to_string()));
        let opts_out = directives.iter().any(|d| directive_is(d, OPT_OUT_DIRECTIVES));
        self.queue.push(Candidate { start: span.start, end: span.end, name, opts_out });
        true
    }

    fn current_parent_callee(&self) -> Option<&'ast str> {
        self.parent_callee_stack.last().copied().flatten()
    }

    pub(crate) fn walk_program(&mut self, program: &'b Program<'ast>) {
        for stmt in &program.body {
            self.walk_statement(stmt);
        }
    }

    fn walk_block(&mut self, block: &'b BlockStatement<'ast>) {
        for stmt in &block.body {
            self.walk_statement(stmt);
        }
    }

    fn walk_function_body_block(&mut self, body: &'b FunctionBody<'ast>) {
        // A function body BlockStatement shares the function's scope in the Babel
        // model and never gets its own scope entry, so do not push a scope here.
        for stmt in &body.statements {
            self.walk_statement(stmt);
        }
    }

    fn walk_statement(&mut self, stmt: &'b Statement<'ast>) {
        match stmt {
            Statement::BlockStatement(node) => self.walk_block(node),
            Statement::ReturnStatement(node) => {
                if let Some(arg) = &node.argument {
                    self.walk_expression(arg);
                }
            }
            Statement::ExpressionStatement(node) => self.walk_expression(&node.expression),
            Statement::IfStatement(node) => {
                self.walk_expression(&node.test);
                self.walk_statement(&node.consequent);
                if let Some(alt) = &node.alternate {
                    self.walk_statement(alt);
                }
            }
            Statement::ForStatement(node) => {
                if let Some(init) = &node.init {
                    match init {
                        ForStatementInit::VariableDeclaration(decl) => {
                            self.walk_variable_declaration(decl);
                        }
                        expr => {
                            if let Some(expr) = expr.as_expression() {
                                self.walk_expression(expr);
                            }
                        }
                    }
                }
                if let Some(test) = &node.test {
                    self.walk_expression(test);
                }
                if let Some(update) = &node.update {
                    self.walk_expression(update);
                }
                self.walk_statement(&node.body);
            }
            Statement::WhileStatement(node) => {
                self.walk_expression(&node.test);
                self.walk_statement(&node.body);
            }
            Statement::DoWhileStatement(node) => {
                self.walk_statement(&node.body);
                self.walk_expression(&node.test);
            }
            Statement::ForInStatement(node) => {
                self.walk_for_left(&node.left);
                self.walk_expression(&node.right);
                self.walk_statement(&node.body);
            }
            Statement::ForOfStatement(node) => {
                self.walk_for_left(&node.left);
                self.walk_expression(&node.right);
                self.walk_statement(&node.body);
            }
            Statement::SwitchStatement(node) => {
                self.walk_expression(&node.discriminant);
                for case in &node.cases {
                    if let Some(test) = &case.test {
                        self.walk_expression(test);
                    }
                    for consequent in &case.consequent {
                        self.walk_statement(consequent);
                    }
                }
            }
            Statement::ThrowStatement(node) => self.walk_expression(&node.argument),
            Statement::TryStatement(node) => {
                self.walk_block(&node.block);
                if let Some(handler) = &node.handler {
                    self.walk_block(&handler.body);
                }
                if let Some(finalizer) = &node.finalizer {
                    self.walk_block(finalizer);
                }
            }
            Statement::LabeledStatement(node) => self.walk_statement(&node.body),
            Statement::VariableDeclaration(node) => self.walk_variable_declaration(node),
            Statement::FunctionDeclaration(node) => self.walk_function(node, None),
            Statement::WithStatement(node) => {
                self.walk_expression(&node.object);
                self.walk_statement(&node.body);
            }
            Statement::ExportDeclaration(node) => {
                self.walk_declaration(&node.declaration);
            }
            Statement::ExportDefaultDeclaration(node) => {
                self.walk_export_default(&node.declaration);
            }
            // Classes are not descended into (their bodies hold no functions for
            // discovery); all remaining statements (TS-only declarations, imports,
            // break/continue, etc.) carry no compilable functions.
            _ => {}
        }
    }

    fn walk_for_left(&mut self, left: &'b ForStatementLeft<'ast>) {
        if let ForStatementLeft::VariableDeclaration(decl) = left {
            self.walk_variable_declaration(decl);
        }
        // Assignment-target lefts contain no functions to discover.
    }

    fn walk_variable_declaration(&mut self, decl: &'b VariableDeclaration<'ast>) {
        for declarator in &decl.declarations {
            // Ignore parenthesis nodes when deciding whether the declarator name
            // flows into a function expression.
            if let Some(init) = &declarator.init {
                match init.without_parentheses() {
                    Expression::FunctionExpression(_) | Expression::ArrowFunctionExpression(_) => {
                        self.current_declarator_name = get_declarator_name(declarator);
                    }
                    // The crate's name for the function in a memo or forwardRef call (not the port's).
                    Expression::CallExpression(_) => self.wrapper_name = get_declarator_name(declarator),
                    _ => {}
                }
                self.walk_expression(init);
            }
            self.current_declarator_name = None;
            self.wrapper_name = None;
        }
    }

    fn walk_declaration(&mut self, decl: &'b Declaration<'ast>) {
        match decl {
            Declaration::FunctionDeclaration(node) => self.walk_function(node, None),
            Declaration::VariableDeclaration(node) => self.walk_variable_declaration(node),
            // TS-only declarations have no runtime expressions / functions.
            _ => {}
        }
    }

    fn walk_export_default(&mut self, decl: &'b ExportDefaultDeclarationKind<'ast>) {
        self.in_default_export = true;
        match decl {
            ExportDefaultDeclarationKind::FunctionDeclaration(node) => self.walk_function(node, None),
            other => {
                if let Some(expr) = other.as_expression() {
                    self.walk_expression(expr);
                }
            }
        }
        // The flag is for the exported value only: no later statement can take it (an exported interface
        // is not walked, so nothing takes the flag there).
        self.in_default_export = false;
    }

    /// Walk an oxc `Function` node (declaration or expression). `inferred_name`,
    /// when `Some`, supplies the name from the enclosing variable declarator (for
    /// function expressions); `None` means use the function's own id.
    fn walk_function(&mut self, func: &'b Function<'ast>, inferred_name: Option<&'ast str>) {
        // The crate's name through a memo or forwardRef call; nested functions do not get it.
        let wrapper_name = self.wrapper_name.take();
        // TS `getFunctionName` for FunctionDeclaration uses the node's own id;
        // for FunctionExpression it uses only the parent context (declarator).
        let name = match func.r#type {
            FunctionType::FunctionDeclaration | FunctionType::TSDeclareFunction => get_function_name_from_id(func.id.as_ref()),
            _ => inferred_name,
        };
        // Bodyless functions (`declare function`, overload signatures) are never compiled.
        let compiled = func.body.as_deref().is_some_and(|body| {
            // The port decides by `name`; the crate shows the function's own name first, as the plugin does.
            let shown = get_function_name_from_id(func.id.as_ref()).or(name).or(wrapper_name);
            self.try_candidate(name, shown, &func.params, &FnBody::Block(body), &body.directives, func.span)
        });
        self.in_default_export = false;
        if !compiled {
            // Babel `fn.skip()` is only called for compiled functions; other
            // functions are descended to find nested declarations. Parameters
            // are visited before the body because their defaults may contain a
            // compilable function (for example, `Wrapper = memo(() => ...)`).
            // The enclosing call identifies only its direct function argument;
            // nested functions must not inherit `memo` / `forwardRef` context.
            self.parent_callee_stack.push(None);
            self.walk_formal_parameters(&func.params);
            if let Some(body) = &func.body {
                self.walk_function_body_block(body);
            }
            self.parent_callee_stack.pop();
        }
    }

    fn walk_arrow(&mut self, arrow: &'b ArrowFunctionExpression<'ast>, inferred_name: Option<&'ast str>) {
        let wrapper_name = self.wrapper_name.take();
        let (body, directives) = match (arrow.get_expression(), arrow.get_function_body()) {
            (Some(expression), _) => (FnBody::Expression(expression), &[][..]),
            (None, Some(block)) => (FnBody::Block(block), &block.directives[..]),
            (None, None) => return,
        };
        let compiled = self.try_candidate(inferred_name, inferred_name.or(wrapper_name), &arrow.params, &body, directives, arrow.span);
        if !compiled {
            // The enclosing call identifies only its direct function argument;
            // nested functions must not inherit `memo` / `forwardRef` context.
            self.parent_callee_stack.push(None);
            self.walk_formal_parameters(&arrow.params);
            if let Some(expression) = arrow.get_expression() {
                self.walk_expression(expression);
            } else if let Some(block) = arrow.get_function_body() {
                for stmt in &block.statements {
                    self.walk_statement(stmt);
                }
            }
            self.parent_callee_stack.pop();
        }
    }

    fn walk_formal_parameters(&mut self, params: &'b FormalParameters<'ast>) {
        for param in &params.items {
            for decorator in &param.decorators {
                self.walk_expression(&decorator.expression);
            }
            self.walk_binding_pattern(&param.pattern);
            if let Some(initializer) = &param.initializer {
                self.walk_expression(initializer);
            }
        }
        if let Some(rest) = &params.rest {
            for decorator in &rest.decorators {
                self.walk_expression(&decorator.expression);
            }
            self.walk_binding_pattern(&rest.rest.argument);
        }
    }

    fn walk_binding_pattern(&mut self, pattern: &'b BindingPattern<'ast>) {
        match pattern {
            BindingPattern::BindingIdentifier(_) => {}
            BindingPattern::ObjectPattern(object) => {
                for property in &object.properties {
                    if property.computed {
                        self.walk_property_key(&property.key);
                    }
                    self.walk_binding_pattern(&property.value);
                }
                if let Some(rest) = &object.rest {
                    self.walk_binding_pattern(&rest.argument);
                }
            }
            BindingPattern::ArrayPattern(array) => {
                for element in array.elements.iter().flatten() {
                    self.walk_binding_pattern(element);
                }
                if let Some(rest) = &array.rest {
                    self.walk_binding_pattern(&rest.argument);
                }
            }
            BindingPattern::AssignmentPattern(assignment) => {
                self.walk_binding_pattern(&assignment.left);
                self.walk_expression(&assignment.right);
            }
        }
    }

    fn walk_expression(&mut self, expr: &'b Expression<'ast>) {
        // The value of `export default` is the function itself, or the first argument of a `memo` or
        // `forwardRef` call that is the value; each other expression clears the flag for what is inside it.
        let default_export = std::mem::take(&mut self.in_default_export);
        match expr {
            Expression::FunctionExpression(node) => {
                // The declarator name flows into the function expression and is
                // consumed here (so siblings don't inherit it).
                let name = self.current_declarator_name.take();
                self.in_default_export = default_export;
                self.walk_function(node, name);
            }
            Expression::ArrowFunctionExpression(node) => {
                let name = self.current_declarator_name.take();
                self.in_default_export = default_export;
                self.walk_arrow(node, name);
            }
            Expression::CallExpression(node) => {
                let callee_name = get_callee_name_if_react_api(&node.callee);
                // Upstream `getFunctionName` only consults a function's direct parent
                // (declarator/assignment/property), so a declarator name never names
                // a function nested in call arguments; forwardRef/memo callbacks are
                // detected as anonymous functions via `parent_callee_stack` instead,
                // which skips the component-name param/return checks.
                self.current_declarator_name = None;
                // The crate's name goes only through forwardRef/memo calls.
                let wrapper_name = if callee_name.is_some() { self.wrapper_name.take() } else { None };
                self.wrapper_name = None;
                self.parent_callee_stack.push(callee_name);
                self.walk_expression(&node.callee);
                for (index, arg) in node.arguments.iter().enumerate() {
                    self.in_default_export = default_export && callee_name.is_some() && index == 0;
                    let takes_name = index == 0
                        && matches!(
                            arg.as_expression().map(Expression::without_parentheses),
                            Some(
                                Expression::FunctionExpression(_) | Expression::ArrowFunctionExpression(_) | Expression::CallExpression(_)
                            )
                        );
                    self.wrapper_name = if takes_name { wrapper_name } else { None };
                    self.walk_argument(arg);
                }
                self.in_default_export = false;
                self.wrapper_name = None;
                self.parent_callee_stack.pop();
            }
            Expression::ChainExpression(node) => self.walk_chain_element(&node.expression),
            Expression::StaticMemberExpression(node) => self.walk_expression(&node.object),
            Expression::ComputedMemberExpression(node) => {
                self.walk_expression(&node.object);
                self.walk_expression(&node.expression);
            }
            Expression::PrivateFieldExpression(node) => self.walk_expression(&node.object),
            Expression::BinaryExpression(node) => {
                self.walk_expression(&node.left);
                self.walk_expression(&node.right);
            }
            Expression::LogicalExpression(node) => {
                self.walk_expression(&node.left);
                self.walk_expression(&node.right);
            }
            Expression::UnaryExpression(node) => self.walk_expression(&node.argument),
            Expression::UpdateExpression(node) => {
                if let Some(member) = node.argument.as_member_expression() {
                    self.walk_member_expression(member);
                }
            }
            Expression::ConditionalExpression(node) => {
                self.walk_expression(&node.test);
                self.walk_expression(&node.consequent);
                self.walk_expression(&node.alternate);
            }
            Expression::AssignmentExpression(node) => self.walk_expression(&node.right),
            Expression::SequenceExpression(node) => {
                for e in &node.expressions {
                    self.walk_expression(e);
                }
            }
            Expression::ObjectExpression(node) => {
                for prop in &node.properties {
                    self.walk_object_property(prop);
                }
            }
            Expression::ArrayExpression(node) => {
                for el in &node.elements {
                    match el {
                        ArrayExpressionElement::SpreadElement(s) => self.walk_expression(&s.argument),
                        ArrayExpressionElement::Elision(_) => {}
                        other => {
                            if let Some(e) = other.as_expression() {
                                self.walk_expression(e);
                            }
                        }
                    }
                }
            }
            Expression::NewExpression(node) => {
                self.walk_expression(&node.callee);
                for arg in &node.arguments {
                    self.walk_argument(arg);
                }
            }
            Expression::TemplateLiteral(node) => {
                for e in &node.expressions {
                    self.walk_expression(e);
                }
            }
            Expression::TaggedTemplateExpression(node) => {
                self.walk_expression(&node.tag);
                for e in &node.quasi.expressions {
                    self.walk_expression(e);
                }
            }
            Expression::AwaitExpression(node) => self.walk_expression(&node.argument),
            Expression::YieldExpression(node) => {
                if let Some(arg) = &node.argument {
                    self.walk_expression(arg);
                }
            }
            Expression::ParenthesizedExpression(node) => {
                self.in_default_export = default_export;
                self.walk_expression(&node.expression);
            }
            Expression::JSXElement(node) => self.walk_jsx_element(node),
            Expression::JSXFragment(node) => self.walk_jsx_children(&node.children),
            Expression::TSAsExpression(node) => {
                self.in_default_export = default_export;
                self.walk_expression(&node.expression);
            }
            Expression::TSSatisfiesExpression(node) => {
                self.in_default_export = default_export;
                self.walk_expression(&node.expression);
            }
            Expression::TSNonNullExpression(node) => self.walk_expression(&node.expression),
            Expression::TSTypeAssertion(node) => self.walk_expression(&node.expression),
            Expression::TSInstantiationExpression(node) => self.walk_expression(&node.expression),
            // ClassExpression bodies and leaf expressions are not descended.
            _ => {}
        }
    }

    fn walk_argument(&mut self, arg: &'b Argument<'ast>) {
        if let Some(expr) = arg.as_expression() {
            self.walk_expression(expr);
        } else if let Argument::SpreadElement(s) = arg {
            self.walk_expression(&s.argument);
        }
    }

    fn walk_member_expression(&mut self, member: &'b MemberExpression<'ast>) {
        match member {
            MemberExpression::StaticMemberExpression(m) => self.walk_expression(&m.object),
            MemberExpression::ComputedMemberExpression(m) => {
                self.walk_expression(&m.object);
                self.walk_expression(&m.expression);
            }
            MemberExpression::PrivateFieldExpression(m) => self.walk_expression(&m.object),
        }
    }

    fn walk_chain_element(&mut self, element: &'b ChainElement<'ast>) {
        match element {
            ChainElement::CallExpression(node) => {
                self.walk_expression(&node.callee);
                for arg in &node.arguments {
                    self.walk_argument(arg);
                }
            }
            ChainElement::StaticMemberExpression(m) => self.walk_expression(&m.object),
            ChainElement::ComputedMemberExpression(m) => {
                self.walk_expression(&m.object);
                self.walk_expression(&m.expression);
            }
            ChainElement::PrivateFieldExpression(m) => self.walk_expression(&m.object),
            ChainElement::TSNonNullExpression(t) => self.walk_expression(&t.expression),
        }
    }

    fn walk_object_property(&mut self, prop: &'b ObjectPropertyKind<'ast>) {
        match prop {
            ObjectPropertyKind::SpreadProperty(s) => self.walk_expression(&s.argument),
            ObjectPropertyKind::ObjectProperty(p) => {
                if p.computed {
                    self.walk_property_key(&p.key);
                }
                // Object methods (`{ foo() {} }`, getters/setters): Babel modeled
                // these as `ObjectMethod` and walked the body without queuing the
                // method itself; the body is the value FunctionExpression's body.
                let is_method = p.method || matches!(p.kind, PropertyKind::Get | PropertyKind::Set);
                if is_method {
                    if let Expression::FunctionExpression(func) = &p.value {
                        self.walk_formal_parameters(&func.params);
                        if let Some(body) = &func.body {
                            self.walk_function_body_block(body);
                        }
                    }
                } else {
                    self.walk_expression(&p.value);
                }
            }
        }
    }

    fn walk_property_key(&mut self, key: &'b PropertyKey<'ast>) {
        if let Some(expr) = key.as_expression() {
            self.walk_expression(expr);
        }
    }

    fn walk_jsx_element(&mut self, node: &'b JSXElement<'ast>) {
        for attr in &node.opening_element.attributes {
            match attr {
                JSXAttributeItem::Attribute(a) => {
                    if let Some(value) = &a.value {
                        match value {
                            JSXAttributeValue::ExpressionContainer(c) => self.walk_jsx_container(c),
                            JSXAttributeValue::Element(el) => self.walk_jsx_element(el),
                            JSXAttributeValue::Fragment(f) => self.walk_jsx_children(&f.children),
                            JSXAttributeValue::StringLiteral(_) => {}
                        }
                    }
                }
                JSXAttributeItem::SpreadAttribute(a) => self.walk_expression(&a.argument),
            }
        }
        self.walk_jsx_children(&node.children);
    }

    fn walk_jsx_children(&mut self, children: &'b ArenaVec<'ast, JSXChild<'ast>>) {
        for child in children {
            match child {
                JSXChild::Element(el) => self.walk_jsx_element(el),
                JSXChild::Fragment(f) => self.walk_jsx_children(&f.children),
                JSXChild::ExpressionContainer(c) => self.walk_jsx_container(c),
                JSXChild::Spread(s) => self.walk_expression(&s.expression),
                JSXChild::Text(_) => {}
            }
        }
    }

    fn walk_jsx_container(&mut self, container: &'b JSXExpressionContainer<'ast>) {
        if let Some(expr) = container.expression.as_expression() {
            self.walk_expression(expr);
        }
    }
}

/// Find all functions in the program that should be compiled by walking the oxc
#[cfg(test)]
pub(crate) mod tests {
    use oxc_allocator::Allocator;
    use oxc_parser::Parser;
    use oxc_span::SourceType;

    use super::candidates;
    use crate::{Input, NO_REASON, Outcome, Skipped, compile};

    /// Each source, the names of its candidates (`""` for no name), and the names of the candidates that the
    /// port skips with no diagnostic (it gives them [`crate::NO_REASON`]). Each candidate of the table that the
    /// port compiles has one memo cache, so the count of `_c(` in the output is the port's count of compiled
    /// functions. The names for the Babel plugin's names come from the plugin (`fnName` of its events).
    pub(crate) const TABLE: &[(&str, &[&str], &[&str])] = &[
        ("function Foo() { return <p/> }", &["Foo"], &[]),
        ("function foo() { return <p/> }", &[], &[]),
        ("import { useState } from 'react'\nfunction useCount() { const [n] = useState(0); return [n] }", &["useCount"], &[]),
        ("function useX() { return 1 }", &[], &[]),
        ("const Foo = () => <p/>", &["Foo"], &[]),
        ("export const Foo = function () { return <p/> }", &["Foo"], &[]),
        ("export default function () { return <p/> }", &[], &[]),
        ("export default function Foo() { return <p/> }", &["Foo"], &[]),
        ("import { memo } from 'react'\nexport default memo(() => <p/>)", &["default"], &[]),
        ("export const Screens = { Home: () => <p/>, About: () => <i/> }", &[], &[]),
        ("export function Point() { return { x: <p/> } }", &[], &[]),
        ("function Foo(a, b, c) { return <p/> }", &[], &[]),
        ("function Foo(props, ref) { return <p ref={ref}/> }", &["Foo"], &[]),
        ("function Foo(props, other) { return <p/> }", &[], &[]),
        ("function Foo(n: number) { return <p/> }", &[], &[]),
        ("import { forwardRef } from 'react'\nconst Foo = forwardRef((props, ref) => <p ref={ref}/>)", &["Foo"], &[]),
        ("function make() { const Inner = () => <p/>; return Inner }", &["Inner"], &[]),
        ("function make() { return function Inner() { return <p/> } }", &[], &[]),
        ("function x() { 'use memo'; return <p/> }", &["x"], &[]),
        ("class A { render() { return <p/> } }", &[], &[]),
        ("function Outer() { const Inner = () => <p/>; return <Inner/> }", &["Outer"], &[]),
        ("import React from 'react'\nconst Foo = React.memo(() => <p/>)", &["Foo"], &[]),
        ("import React from 'react'\nconst Foo = React.forwardRef((props, ref) => <p ref={ref}/>)", &["Foo"], &[]),
        // A function expression with a name of its own has that name, as in the plugin.
        ("import { memo } from 'react'\nconst X = memo(function F() { return <p/> })", &["F"], &[]),
        ("import { memo } from 'react'\nmemo(function F() { return <p/> })", &["F"], &[]),
        ("const o = { render() { return <p/> } }", &[], &[]),
        ("const o = { make() { const Inner = () => <p/>; return Inner } }", &["Inner"], &[]),
        ("export default () => <p/>", &[], &[]),
        ("function Foo() { 'use no memo'; return <p/> }", &["Foo"], &[]),
        ("import React from 'react'\nfunction useCount() { const [n] = React.useState(0); return [n] }", &["useCount"], &[]),
        ("import { useState } from 'react'\nfunction useCount() { const n = useState?.(0); return [n] }", &[], &[]),
        // JSX only in a parameter default: a candidate that the compiler skips with a diagnostic.
        ("function Foo({ icon = <p/> }) { return icon }", &["Foo"], &[]),
        ("function A() { return <p/> }\nfunction B() { return <i/> }", &["A", "B"], &[]),
        // The name `default` is only for the value of `export default`, not for a later statement.
        ("export default {a: 1}\nregister(memo(() => <p>{r.current = 1}</p>))", &[""], &[]),
        ("export default {a: 1}\nregister(memo(() => <p/>))", &[""], &[]),
        ("export default {a: 1}\nmemo(() => <p/>)", &[""], &[]),
        ("export default interface P {}\nmemo(() => <p/>)", &[""], &[]),
        ("import { memo } from 'react'\nexport default memo(function () { return <p/> })", &["default"], &[]),
        ("import { memo } from 'react'\nexport default wrap(memo(() => <p/>))", &[""], &[]),
        // The port skips these with no diagnostic: `using`, and an inline `enum` in an inner block. An inline
        // `enum` in the function's body was a silent skip in 0.143.0, and is compiled now.
        ("function useThing() { using r = useOpen(); return [r.x] }\nfunction Foo() { return <p/> }", &["useThing", "Foo"], &["useThing"]),
        ("function Foo() { enum E { A } return <p>{E.A}</p> }", &["Foo"], &[]),
        ("function Foo({ a }) { if (a) { enum E { A } return <p>{E.A}</p> } return null }", &["Foo"], &["Foo"]),
        // The function in `memo` is a nameless callback for the port: its parameters are not checked as a
        // component's (in 0.143.0 it had the constant's name, and three parameters made it no candidate).
        ("import { memo } from 'react'\nconst Foo = memo((a, b, c) => <p/>)", &["Foo"], &[]),
        // The port walks the parameters of a function that it does not compile: a default value can hold one.
        ("import { memo } from 'react'\nfunction wrap(C = memo(() => <p/>)) { return C }", &[""], &[]),
        ("const Foo = (() => <p/>)", &["Foo"], &[]),
        // A returned object in parentheses is a non-node, as without them.
        ("function Foo() { useX(); return ({ a: 1 }) }", &[], &[]),
    ];

    /// Compares the candidates with what the port did: each candidate that the port did not compile has a
    /// diagnostic, is opted out, or is in the row's list of silent skips; and the silent skips are exactly
    /// that list. A discovery that is too wide makes a candidate that the port does not compile and that has
    /// no diagnostic: a silent skip that the row does not list.
    #[test]
    fn the_candidates_are_the_functions_that_the_port_compiles() {
        for (source, names, silent) in TABLE {
            let allocator = Allocator::default();
            let program = Parser::new(&allocator, source, SourceType::tsx()).parse().program;
            let ours: Vec<_> = candidates(&program).into_iter().map(|c| c.name.unwrap_or_default()).collect();
            assert_eq!(ours, *names, "ours: {source}");
            let (caches, skipped, opted_out) =
                match compile(&Input { name: "x.tsx", source, map: false, jsx_in_js: true, outlining: crate::Outlining::On }) {
                    Outcome::Compiled { code, skipped, opted_out, .. } => (code.matches("_c(").count(), skipped, opted_out),
                    Outcome::Unchanged { skipped, opted_out, .. } => (0, skipped, opted_out),
                    other => panic!("{source}: {other:?}"),
                };
            let no_reason = |entry: &&Skipped| entry.diagnostics.iter().any(|d| d.reason == NO_REASON);
            let found_silent: Vec<_> = skipped.iter().filter(no_reason).map(|s| s.name.clone().unwrap_or_default()).collect();
            assert_eq!(found_silent, *silent, "the silent skips: {source}");
            let with_reason = skipped.iter().filter(|entry| !no_reason(entry)).count();
            assert_eq!(caches, names.len() - with_reason - opted_out - silent.len(), "the port: {source}");
        }
    }
}
