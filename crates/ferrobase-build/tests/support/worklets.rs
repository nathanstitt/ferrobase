//! Checks of a module after the worklets transform, by its syntax tree (SWC, with its resolver): the worklets
//! that it made, the names that each worklet's factory gets as its closure, and the `'worklet'` directives of the
//! compiler's output.
use swc_common::{FileName, GLOBALS, Globals, Mark, SourceMap, SyntaxContext, sync::Lrc};
use swc_ecma_ast::{
    ArrayLit, AssignTarget, BlockStmt, CallExpr, Callee, EsVersion, Expr, ExprStmt, Lit, MemberProp, Module, Pass, SimpleAssignTarget, Stmt,
};
use swc_ecma_parser::{Syntax, TsSyntax, parse_file_as_module};
use swc_ecma_transforms_base::resolver;
use swc_ecma_visit::{Visit, VisitWith};

/// What [`check`] found in a module.
#[derive(Debug, Default)]
pub struct Found {
    /// The worklets: each `<name>.__workletHash = …` assignment.
    pub worklets: usize,
    /// The names that the factories get, in order.
    pub closures: Vec<Vec<String>>,
    /// Each problem, as text.
    pub problems: Vec<String>,
}

fn parse(code: &str) -> Module {
    let cm: Lrc<SourceMap> = Lrc::default();
    let source = cm.new_source_file(FileName::Custom("check.tsx".into()).into(), code.to_string());
    let syntax = Syntax::Typescript(TsSyntax { tsx: true, ..Default::default() });
    parse_file_as_module(&source, syntax, EsVersion::latest(), None, &mut Vec::new()).unwrap_or_else(|e| panic!("{e:?}: {code}"))
}

/// The worklets of `code` (the output of the worklets transform), and a problem for each name of a factory's closure
/// that is not bound where the factory is called, and for each `'worklet'` directive that stays (a function that the
/// transform did not make a worklet).
pub fn check(code: &str) -> Found {
    GLOBALS.set(&Globals::new(), || {
        let mut module = parse(code);
        let unresolved = Mark::new();
        let mut program = swc_ecma_ast::Program::Module(module);
        resolver(unresolved, Mark::new(), true).process(&mut program);
        let swc_ecma_ast::Program::Module(resolved) = program else { unreachable!() };
        module = resolved;
        let mut found = Found::default();
        module.visit_with(&mut Checker { unresolved: SyntaxContext::empty().apply_mark(unresolved), found: &mut found });
        found
    })
}

struct Checker<'a> {
    unresolved: SyntaxContext,
    found: &'a mut Found,
}

impl Visit for Checker<'_> {
    fn visit_call_expr(&mut self, call: &CallExpr) {
        call.visit_children_with(self);
        let Callee::Expr(callee) = &call.callee else { return };
        let callee = match &**callee {
            Expr::Paren(inner) => &*inner.expr,
            other => other,
        };
        let Expr::Fn(function) = callee else { return };
        if !function.ident.as_ref().is_some_and(|name| name.sym.ends_with("Factory")) {
            return;
        }
        // A worklet that reads no outer name, in a build with no init data (the web option of the plugin): its factory
        // has no parameter, so its call has no closure array, and no name can be unbound.
        if call.args.is_empty() && function.function.params.is_empty() {
            self.found.closures.push(Vec::new());
            return;
        }
        let Some(Expr::Array(ArrayLit { elems, .. })) = call.args.first().map(|a| &*a.expr) else {
            self.found.problems.push("a factory call has no closure array".into());
            return;
        };
        let mut names = Vec::new();
        for element in elems.iter().flatten() {
            match &*element.expr {
                Expr::Ident(ident) => {
                    if ident.ctxt == self.unresolved {
                        self.found.problems.push(format!("the closure name {} is not bound where its factory is called", ident.sym));
                    }
                    names.push(ident.sym.to_string());
                }
                other => self.found.problems.push(format!("a closure element is no name: {other:?}")),
            }
        }
        self.found.closures.push(names);
    }

    fn visit_assign_expr(&mut self, assign: &swc_ecma_ast::AssignExpr) {
        assign.visit_children_with(self);
        if let AssignTarget::Simple(SimpleAssignTarget::Member(member)) = &assign.left
            && let MemberProp::Ident(prop) = &member.prop
            && prop.sym == "__workletHash"
        {
            self.found.worklets += 1;
        }
    }

    fn visit_block_stmt(&mut self, block: &BlockStmt) {
        block.visit_children_with(self);
        if block.stmts.iter().any(is_worklet_directive) {
            self.found.problems.push("a 'worklet' directive stays: its function is not a worklet".into());
        }
    }
}

fn is_worklet_directive(stmt: &Stmt) -> bool {
    matches!(stmt, Stmt::Expr(ExprStmt { expr, .. }) if matches!(&**expr, Expr::Lit(Lit::Str(s)) if s.value.as_str() == Some("worklet")))
}

/// A problem for each `'worklet'` directive of `code` (the compiler's output) that is not the first statement of
/// its function body.
pub fn misplaced_directives(code: &str) -> Vec<String> {
    struct Directives(Vec<String>);
    impl Visit for Directives {
        fn visit_block_stmt(&mut self, block: &BlockStmt) {
            block.visit_children_with(self);
            if block.stmts.iter().skip(1).any(is_worklet_directive) {
                self.0.push("a 'worklet' directive is not the first statement of its function".into());
            }
        }
    }
    GLOBALS.set(&Globals::new(), || {
        let mut found = Directives(Vec::new());
        parse(code).visit_with(&mut found);
        found.0
    })
}
