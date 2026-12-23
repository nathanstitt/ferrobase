//! A name declared twice in a TypeScript module, where Metro (Babel) refuses the module (NB-2).
//!
//! Rolldown runs Oxc's semantic checks with syntax errors on, but Oxc 0.158 skips these redeclaration checks for
//! TypeScript: `check_import_value_redeclarations` returns at once for TypeScript, the class, function and variable
//! redeclaration checks run only for JavaScript, and the binder's exclude flags leave out an import against a value
//! and a function against a function or a class. So a `.ts`/`.tsx` module that Metro refuses built in Ferrobase.
//! JavaScript is left to Oxc, which refuses these pairs itself (`syntax_error`).
//!
//! The rules follow Babel as Metro runs it (`babel-preset-expo`, `sourceType: 'unambiguous'`):
//!
//! - Rule A, a value import against a top-level value declaration. A named import conflicts with a `let`, `const`,
//!   `using` or class (not `declare`) in both orders, and with a later `var` or function (with a body, not
//!   `declare`) only when no `var` or function of that name comes before the import: Babel's scope crawl flags only an
//!   earlier `let`/`const`/import binding or a new `let`-kind one. A default or namespace import conflicts with every
//!   one of those and with an enum, in both orders: Babel's parser refuses each pair. Type-only imports,
//!   `import a = require(..)`, types, interfaces, namespaces, overloads and `declare` functions and classes are no
//!   value declarations here.
//! - Rule B, only in a file with module syntax (Babel parses a file without it again as a script, which allows these
//!   pairs): in one scope (the top level, or a block reached from it without crossing a function, class, static
//!   block or namespace; all cases of a `switch` are one scope), a function declared twice, a function and a class,
//!   or a function and a `var` of that scope or of a block below it.
//!
//! The reported duplicate is the one whose second declaration comes first in the source.
//!
//! Known gaps (Babel refuses, the build accepts): type-only imports against `let` or a class, and `import type a` or
//! `import type * as a` against any value; `import a = require(..)` against `let`; a named import against
//! `import a = N.b`; the Rule B pairs in a block inside a function, arrow, method or static-block body, or inside a
//! namespace body; a catch parameter against a function in its catch block; the Rule B pairs in a file whose only
//! module syntax is `import x = N.b` or an `export` inside a `namespace` or `declare namespace` body (Babel takes both
//! as module syntax, the judge does not).
//!
//! Both client plugins judge each TypeScript module as it was loaded, never as a Ferrobase step changed it (R1): the
//! worklets strip hides a duplicate and makes an enum a `var`, React Compiler adds an import and the dev footer adds
//! `import.meta`. When the `transform` hook changed a module, [`judge_transformed`] parses the loaded text; else
//! [`judge_ast`] judges Rolldown's own AST of it in `transform_ast`, with no second parse. Each module is judged once.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::{Mutex, PoisonError};

use oxc::{
    allocator::Allocator,
    ast::ast::{
        ArrowFunctionExpression, AwaitExpression, BindingIdentifier, BlockStatement, Class, Declaration, ExportDefaultDeclarationKind,
        ForOfStatement, ForStatementInit, ForStatementLeft, Function, ImportDeclarationSpecifier, ImportMeta, Program, Statement,
        TSModuleReference, VariableDeclaration, VariableDeclarationKind,
    },
    ast_visit::{Visit, walk},
    parser::Parser,
    span::Span,
    syntax::scope::ScopeFlags,
};
use rolldown::{ModuleType, plugin::HookTransformAstArgs};

use crate::diagnostic::printable;
use crate::env::position;
use crate::error::BuildError;
use crate::{sources, syntax};

/// A name that a module declares twice: the spans of the two binding identifiers, in source order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Duplicate {
    pub(crate) name: String,
    pub(crate) first: Span,
    pub(crate) second: Span,
}

/// The first duplicate declaration of the TypeScript `program` in source order (by its second declaration), or
/// `None`. A program that is not TypeScript gives `None`.
pub(crate) fn find_duplicate(program: &Program<'_>) -> Option<Duplicate> {
    if !program.source_type.is_typescript() {
        return None;
    }
    let found = Declarations::collect(&program.body);
    let mut earliest = found.import_duplicate();
    if let Some(function) = found.function_duplicate()
        && (found.module_statement || has_module_expression(program))
    {
        earliest = first_of(earliest, function);
    }
    earliest.map(|pair| Duplicate { name: pair.name.to_string(), first: pair.first, second: pair.second })
}

/// The error for the first duplicate declaration of `program`, the parse of `source` (the text of the module `id`
/// as loaded). Each span becomes a line and column only with the text it came from.
pub(crate) fn check(app: &Path, id: &str, program: &Program<'_>, source: &str) -> Option<BuildError> {
    let found = find_duplicate(program)?;
    let (line, column) = position(source, found.second.start as usize);
    let (first_line, first_column) = position(source, found.first.start as usize);
    Some(BuildError::DuplicateDeclaration {
        file: printable(&sources::display(app, Path::new(id))),
        line,
        column,
        name: printable(&found.name),
        first_line,
        first_column,
    })
}

/// [`check`] on a parse of `source`, read as Rolldown reads a module (every `.ts`/`.tsx` file is a module there). A
/// text that does not parse is not judged: Rolldown or the step that changed it reports the syntax error itself.
pub(crate) fn check_text(app: &Path, id: &str, source: &str) -> Option<BuildError> {
    let source_type = syntax::source_type(id)?.with_module(true);
    let allocator = Allocator::default();
    let parsed = Parser::new(&allocator, source, source_type).parse();
    if !parsed.diagnostics.is_empty() {
        return None;
    }
    check(app, id, &parsed.program, source)
}

/// The modules that a plugin's `transform` hook judged (by id), which its `transform_ast` hook then skips.
pub(crate) type Judged = Mutex<HashSet<String>>;

/// Whether the module `id` of `module_type` is TypeScript code that the check judges (a `.d.ts` file is not).
fn is_typescript(id: &str, module_type: &ModuleType) -> bool {
    matches!(module_type, ModuleType::Ts | ModuleType::Tsx) && !id.ends_with(".d.ts")
}

/// In a `transform` hook, after its steps: when they `changed` the TypeScript module `id`, judges its loaded text
/// `code` and records the id in `judged`; else forgets the id, so that `transform_ast` judges Rolldown's AST (a dev
/// build transforms a module again after each change).
pub(crate) fn judge_transformed(
    judged: &Judged,
    app: &Path,
    id: &str,
    module_type: &ModuleType,
    code: &str,
    changed: bool,
) -> Option<BuildError> {
    let judge = changed && is_typescript(id, module_type);
    // The id is recorded before the parse, also when `check_text` then judges nothing (a text that does not parse, or an
    // id that `syntax::source_type` cannot read; today `ModuleType::Ts`/`Tsx` comes only from a `.ts`, `.tsx`, `.mts` or
    // `.cts` extension, which it reads). Rolldown's AST of a changed module is the steps' output, never the module as
    // loaded: judging it would refuse what Babel accepts (the worklets strip makes an enum a `var`), so such a module
    // stays unjudged rather than judged on the wrong text.
    {
        let mut judged = judged.lock().unwrap_or_else(PoisonError::into_inner);
        if judge {
            judged.insert(id.to_string());
        } else {
            judged.remove(id);
        }
    }
    if judge { check_text(app, id, code) } else { None }
}

/// In a `transform_ast` hook: judges Rolldown's AST of a TypeScript module that the `transform` hook left as loaded.
pub(crate) fn judge_ast(judged: &Judged, app: &Path, args: &HookTransformAstArgs<'_>) -> Option<BuildError> {
    if !is_typescript(args.id, args.module_type) || judged.lock().unwrap_or_else(PoisonError::into_inner).contains(args.id) {
        return None;
    }
    check(app, args.id, args.ast.program(), args.ast.source())
}

#[derive(Clone, Copy)]
struct Pair<'a> {
    name: &'a str,
    first: Span,
    second: Span,
}

impl<'a> Pair<'a> {
    fn new(name: &'a str, one: Span, other: Span) -> Self {
        let (first, second) = if one.start <= other.start { (one, other) } else { (other, one) };
        Pair { name, first, second }
    }
}

/// The pair whose second declaration comes first.
fn first_of<'a>(found: Option<Pair<'a>>, other: Pair<'a>) -> Option<Pair<'a>> {
    match found {
        Some(found) if found.second.start <= other.second.start => Some(found),
        _ => Some(other),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Function,
    Class,
    Var,
}

#[derive(Clone, Copy)]
struct Binding<'a> {
    name: &'a str,
    span: Span,
}

impl<'a> Binding<'a> {
    fn of(id: &BindingIdentifier<'a>) -> Self {
        Binding { name: id.name.as_str(), span: id.span }
    }
}

/// The first span of each kind of declaration of one name in one scope.
#[derive(Default)]
struct Firsts {
    function: Option<Span>,
    class: Option<Span>,
    var: Option<Span>,
}

/// One scope of Rule B: its parent and the functions and classes declared directly in it.
struct Scope<'a> {
    parent: Option<usize>,
    declared: Vec<(Kind, Binding<'a>)>,
}

/// What the statements of a module declare, as Rules A and B read it.
#[derive(Default)]
struct Declarations<'a> {
    /// Value import bindings; `true` for a default or namespace import.
    imports: Vec<(bool, Binding<'a>)>,
    /// Top-level `let`, `const`, `using` and classes.
    block_scoped: Vec<Binding<'a>>,
    /// Top-level enums.
    enums: Vec<Binding<'a>>,
    /// Each `var` with the scope that holds it. All are in the top-level scope or a block below it.
    vars: Vec<(usize, Binding<'a>)>,
    scopes: Vec<Scope<'a>>,
    /// A top-level statement marks the file as a module.
    module_statement: bool,
}

impl<'a> Declarations<'a> {
    fn collect<'b>(body: &'b [Statement<'a>]) -> Self {
        let mut found = Declarations { scopes: vec![Scope { parent: None, declared: Vec::new() }], ..Self::default() };
        for statement in body {
            found.top_level(statement);
        }
        // An explicit stack, not recursion: blocks can nest deeply.
        let mut stack: Vec<(usize, &'b Statement<'a>)> = body.iter().map(|statement| (0, statement)).collect();
        while let Some((scope, statement)) = stack.pop() {
            found.statement(scope, statement, &mut stack);
        }
        found
    }

    /// What only the top level holds: imports, Rule A's block-scoped declarations, enums and the module markers.
    fn top_level(&mut self, statement: &Statement<'a>) {
        if statement.is_module_declaration() {
            self.module_statement = true;
        }
        let declaration = match statement {
            Statement::ImportDeclaration(import) => {
                if import.import_kind.is_value() {
                    for specifier in import.specifiers.iter().flatten() {
                        self.import(specifier);
                    }
                }
                return;
            }
            Statement::TSImportEqualsDeclaration(import) => {
                if matches!(import.module_reference, TSModuleReference::ExternalModuleReference(_)) {
                    self.module_statement = true;
                }
                return;
            }
            Statement::TSExternalModuleDeclaration(module) => {
                let mut body = module.body.iter().flat_map(|block| block.body.iter());
                if body.any(Statement::is_module_declaration) {
                    self.module_statement = true;
                }
                return;
            }
            Statement::ExportDeclaration(export) => &export.declaration,
            Statement::ExportDefaultDeclaration(export) => {
                if let ExportDefaultDeclarationKind::ClassDeclaration(class) = &export.declaration {
                    self.block_scoped.extend(value_class(class));
                }
                return;
            }
            _ => match statement.as_declaration() {
                Some(declaration) => declaration,
                None => return,
            },
        };
        match declaration {
            Declaration::VariableDeclaration(variables) if variables.kind != VariableDeclarationKind::Var => {
                self.block_scoped.extend(bindings(variables));
            }
            Declaration::ClassDeclaration(class) => self.block_scoped.extend(value_class(class)),
            Declaration::TSEnumDeclaration(enumeration) => self.enums.push(Binding::of(&enumeration.id)),
            _ => {}
        }
    }

    fn import(&mut self, specifier: &ImportDeclarationSpecifier<'a>) {
        match specifier {
            ImportDeclarationSpecifier::ImportSpecifier(named) => {
                if named.import_kind.is_value() {
                    self.imports.push((false, Binding::of(&named.local)));
                }
            }
            ImportDeclarationSpecifier::ImportDefaultSpecifier(default) => {
                self.imports.push((true, Binding::of(&default.local)));
            }
            ImportDeclarationSpecifier::ImportNamespaceSpecifier(namespace) => {
                self.imports.push((true, Binding::of(&namespace.local)));
            }
        }
    }

    /// Rule B's scopes and the `var`s, functions and classes in them.
    fn statement<'b>(&mut self, scope: usize, statement: &'b Statement<'a>, stack: &mut Vec<(usize, &'b Statement<'a>)>) {
        match statement {
            Statement::VariableDeclaration(variables) => self.var(scope, variables),
            Statement::FunctionDeclaration(function) => self.function(scope, function),
            Statement::ClassDeclaration(class) => self.class(scope, class),
            Statement::ExportDeclaration(export) => match &export.declaration {
                Declaration::VariableDeclaration(variables) => self.var(scope, variables),
                Declaration::FunctionDeclaration(function) => self.function(scope, function),
                Declaration::ClassDeclaration(class) => self.class(scope, class),
                _ => {}
            },
            Statement::ExportDefaultDeclaration(export) => match &export.declaration {
                ExportDefaultDeclarationKind::FunctionDeclaration(function) => self.function(scope, function),
                ExportDefaultDeclarationKind::ClassDeclaration(class) => self.class(scope, class),
                _ => {}
            },
            Statement::BlockStatement(block) => self.block(scope, block, stack),
            Statement::IfStatement(branch) => {
                stack.push((scope, &branch.consequent));
                if let Some(alternate) = &branch.alternate {
                    stack.push((scope, alternate));
                }
            }
            Statement::ForStatement(each) => {
                if let Some(ForStatementInit::VariableDeclaration(variables)) = &each.init {
                    self.var(scope, variables);
                }
                stack.push((scope, &each.body));
            }
            Statement::ForInStatement(each) => {
                if let ForStatementLeft::VariableDeclaration(variables) = &each.left {
                    self.var(scope, variables);
                }
                stack.push((scope, &each.body));
            }
            Statement::ForOfStatement(each) => {
                if let ForStatementLeft::VariableDeclaration(variables) = &each.left {
                    self.var(scope, variables);
                }
                stack.push((scope, &each.body));
            }
            Statement::WhileStatement(each) => stack.push((scope, &each.body)),
            Statement::DoWhileStatement(each) => stack.push((scope, &each.body)),
            Statement::WithStatement(each) => stack.push((scope, &each.body)),
            Statement::LabeledStatement(labeled) => stack.push((scope, &labeled.body)),
            Statement::TryStatement(attempt) => {
                self.block(scope, &attempt.block, stack);
                if let Some(handler) = &attempt.handler {
                    self.block(scope, &handler.body, stack);
                }
                if let Some(finalizer) = &attempt.finalizer {
                    self.block(scope, finalizer, stack);
                }
            }
            Statement::SwitchStatement(switch) => {
                let inner = self.scope(scope);
                for case in &switch.cases {
                    stack.extend(case.consequent.iter().map(|statement| (inner, statement)));
                }
            }
            _ => {}
        }
    }

    fn scope(&mut self, parent: usize) -> usize {
        self.scopes.push(Scope { parent: Some(parent), declared: Vec::new() });
        self.scopes.len() - 1
    }

    fn block<'b>(&mut self, parent: usize, block: &'b BlockStatement<'a>, stack: &mut Vec<(usize, &'b Statement<'a>)>) {
        let inner = self.scope(parent);
        stack.extend(block.body.iter().map(|statement| (inner, statement)));
    }

    fn var(&mut self, scope: usize, variables: &VariableDeclaration<'a>) {
        if variables.kind == VariableDeclarationKind::Var {
            self.vars.extend(bindings(variables).into_iter().map(|binding| (scope, binding)));
        }
    }

    fn function(&mut self, scope: usize, function: &Function<'a>) {
        if let Some(id) = &function.id
            && function.body.is_some()
            && !function.declare
            && let Some(at) = self.scopes.get_mut(scope)
        {
            at.declared.push((Kind::Function, Binding::of(id)));
        }
    }

    fn class(&mut self, scope: usize, class: &Class<'a>) {
        if let Some(binding) = value_class(class)
            && let Some(at) = self.scopes.get_mut(scope)
        {
            at.declared.push((Kind::Class, binding));
        }
    }

    /// Rule A: the first value import that a top-level value declaration of its name conflicts with.
    fn import_duplicate(&self) -> Option<Pair<'a>> {
        let imported: HashSet<&str> = self.imports.iter().map(|(_, binding)| binding.name).collect();
        let mut block_scoped: HashMap<&str, Vec<Span>> = HashMap::new();
        let mut enums: HashMap<&str, Vec<Span>> = HashMap::new();
        let mut var_function: HashMap<&str, Vec<Span>> = HashMap::new();
        let file = |map: &mut HashMap<&'a str, Vec<Span>>, binding: &Binding<'a>| {
            if imported.contains(binding.name) {
                map.entry(binding.name).or_default().push(binding.span);
            }
        };
        self.block_scoped.iter().for_each(|binding| file(&mut block_scoped, binding));
        self.enums.iter().for_each(|binding| file(&mut enums, binding));
        self.vars.iter().for_each(|(_, binding)| file(&mut var_function, binding));
        let top = self.scopes.first().into_iter().flat_map(|scope| &scope.declared);
        top.filter(|(kind, _)| *kind == Kind::Function).for_each(|(_, binding)| file(&mut var_function, binding));

        let mut earliest = None;
        for (whole, import) in &self.imports {
            let spans = |map: &HashMap<&str, Vec<Span>>| map.get(import.name).cloned().unwrap_or_default();
            let mut conflicts = spans(&block_scoped);
            let hoisted = spans(&var_function);
            if *whole {
                conflicts.extend(spans(&enums));
                conflicts.extend(hoisted);
            } else if hoisted.iter().all(|span| span.start > import.span.start) {
                conflicts.extend(hoisted.iter().min_by_key(|span| span.start));
            }
            for span in conflicts {
                earliest = first_of(earliest, Pair::new(import.name, import.span, span));
            }
        }
        earliest
    }

    /// Rule B: the first function declared twice in one scope, or with a class or a `var` of that scope.
    fn function_duplicate(&self) -> Option<Pair<'a>> {
        let mut entries: Vec<Vec<(Kind, Binding<'a>)>> = self.scopes.iter().map(|scope| scope.declared.clone()).collect();
        let functions: Vec<HashSet<&str>> = self
            .scopes
            .iter()
            .map(|scope| {
                let functions = scope.declared.iter().filter(|(kind, _)| *kind == Kind::Function);
                functions.map(|(_, binding)| binding.name).collect()
            })
            .collect();
        // A `var` belongs to its own scope and to each scope above it; only a scope with a function of that name
        // needs it.
        for (scope, binding) in &self.vars {
            let mut at = Some(*scope);
            while let Some(index) = at {
                if functions.get(index).is_some_and(|names| names.contains(binding.name))
                    && let Some(list) = entries.get_mut(index)
                {
                    list.push((Kind::Var, *binding));
                }
                at = self.scopes.get(index).and_then(|scope| scope.parent);
            }
        }
        let mut earliest = None;
        for mut list in entries {
            list.sort_by_key(|(_, binding)| binding.span.start);
            let mut seen: HashMap<&str, Firsts> = HashMap::new();
            for (kind, binding) in list {
                let firsts = seen.entry(binding.name).or_default();
                let earlier = match kind {
                    Kind::Function => [firsts.function, firsts.class, firsts.var].into_iter().flatten().min_by_key(|span| span.start),
                    Kind::Class | Kind::Var => firsts.function,
                };
                if let Some(earlier) = earlier {
                    earliest = first_of(earliest, Pair::new(binding.name, earlier, binding.span));
                }
                let slot = match kind {
                    Kind::Function => &mut firsts.function,
                    Kind::Class => &mut firsts.class,
                    Kind::Var => &mut firsts.var,
                };
                slot.get_or_insert(binding.span);
            }
        }
        earliest
    }
}

/// The binding of a class declaration that is a value (not `declare`).
fn value_class<'a>(class: &Class<'a>) -> Option<Binding<'a>> {
    class.id.as_ref().filter(|_| !class.declare).map(Binding::of)
}

fn bindings<'a>(variables: &VariableDeclaration<'a>) -> Vec<Binding<'a>> {
    let ids = variables.declarations.iter().flat_map(|declarator| declarator.id.get_binding_identifiers());
    ids.map(Binding::of).collect()
}

/// `import.meta` anywhere, or an `await` (also `for await`) outside any function: Babel's other module markers.
fn has_module_expression(program: &Program<'_>) -> bool {
    let mut markers = Markers { functions: 0, found: false };
    markers.visit_program(program);
    markers.found
}

struct Markers {
    functions: usize,
    found: bool,
}

impl<'a> Visit<'a> for Markers {
    fn visit_import_meta(&mut self, _it: &ImportMeta) {
        self.found = true;
    }

    fn visit_await_expression(&mut self, it: &AwaitExpression<'a>) {
        self.found |= self.functions == 0;
        walk::walk_await_expression(self, it);
    }

    fn visit_for_of_statement(&mut self, it: &ForOfStatement<'a>) {
        self.found |= it.r#await && self.functions == 0;
        walk::walk_for_of_statement(self, it);
    }

    fn visit_function(&mut self, it: &Function<'a>, flags: ScopeFlags) {
        self.functions += 1;
        walk::walk_function(self, it, flags);
        self.functions -= 1;
    }

    fn visit_arrow_function_expression(&mut self, it: &ArrowFunctionExpression<'a>) {
        self.functions += 1;
        walk::walk_arrow_function_expression(self, it);
        self.functions -= 1;
    }
}

#[cfg(test)]
mod tests {
    use oxc::span::SourceType;

    use super::*;

    const X: &str = " from './x'";

    type Found = Option<(String, (usize, usize), (usize, usize))>;

    fn dup_as(src: &str, source_type: SourceType) -> Found {
        let allocator = Allocator::default();
        let parsed = Parser::new(&allocator, src, source_type).parse();
        assert!(parsed.diagnostics.is_empty(), "{src}: {:?}", parsed.diagnostics);
        find_duplicate(&parsed.program)
            .map(|found| (found.name, position(src, found.second.start as usize), position(src, found.first.start as usize)))
    }

    /// `(name, (line, column) of the second declaration, (line, column) of the first)`. Parsed as a module, as
    /// Rolldown parses every `.ts`/`.tsx` file.
    fn dup(src: &str) -> Found {
        dup_as(src, SourceType::tsx().with_module(true))
    }

    /// A source and its expected `(name, second, first)`.
    type Row<'a> = (String, &'a str, (usize, usize), (usize, usize));

    fn expect(rows: &[Row<'_>]) {
        for (src, name, second, first) in rows {
            assert_eq!(dup(src), Some(((*name).to_string(), *second, *first)), "{src}");
        }
    }

    #[test]
    fn a_value_import_and_a_local_value_declaration_are_a_duplicate() {
        let named = format!("import {{ a }}{X}");
        let mut rows =
            vec![(format!("{named}\nconst a = 1"), "a", (2, 7), (1, 10)), (format!("const a = 1\n{named}"), "a", (2, 10), (1, 7))];
        let after = [
            ("let a", 5),
            ("var a", 5),
            ("{ var a }", 7),
            ("for (var a of []) {}", 10),
            ("function a() {}", 10),
            ("class a {}", 7),
            ("abstract class a {}", 16),
            ("export const a = 1", 14),
            ("export function a() {}", 17),
            ("export default function a() {}", 25),
            ("export default class a {}", 22),
            ("const { a } = o", 9),
            ("declare const a: number", 15),
            ("declare let a: number", 13),
            ("declare var a: number", 13),
            ("using a = r", 7),
        ];
        for (declaration, column) in after {
            rows.push((format!("{named}\n{declaration}"), "a", (2, column), (1, 10)));
        }
        let before = [("let a", 5), ("class a {}", 7), ("using a = r", 7), ("declare const a: number", 15)];
        for (declaration, column) in before {
            rows.push((format!("{declaration}\n{named}"), "a", (2, 10), (1, column)));
        }
        rows.push((format!("import {{ x as b }}{X}; const b = 1"), "b", (1, 37), (1, 15)));
        let whole = [("import a", 8), ("import * as a", 13)];
        let declarations = [
            ("const a = 1", 7),
            ("var a", 5),
            ("function a() {}", 10),
            ("class a {}", 7),
            ("enum a {}", 6),
            ("const enum a {}", 12),
            ("declare enum a {}", 14),
        ];
        for (import, import_column) in whole {
            for (declaration, column) in declarations {
                rows.push((format!("{import}{X}\n{declaration}"), "a", (2, column), (1, import_column)));
                rows.push((format!("{declaration}\n{import}{X}"), "a", (2, import_column), (1, column)));
            }
        }
        rows.push((format!("import x, {{ a }}{X}; const x = 1"), "x", (1, 35), (1, 8)));
        rows.push((format!("/* ü */ import {{ a }}{X}; const a = 1"), "a", (1, 40), (1, 18)));
        rows.push((format!("\u{feff}import {{ a }}{X}\nconst a = 1"), "a", (2, 7), (1, 10)));
        expect(&rows);
    }

    #[test]
    fn two_functions_in_one_scope_of_a_module_are_a_duplicate() {
        let bodies = [
            ("function a() {}\nfunction a() {}", (2, 10), (1, 10)),
            ("async function a() {}\nfunction a() {}", (2, 10), (1, 16)),
            ("function* a() {}\nfunction a() {}", (2, 10), (1, 11)),
            ("function a() {}\nasync function a() {}", (2, 16), (1, 10)),
            ("function a() {}\nvar a", (2, 5), (1, 10)),
            ("var a\nfunction a() {}", (2, 10), (1, 5)),
            ("function a() {}\ndeclare var a: any", (2, 13), (1, 10)),
            ("class a {}\nfunction a() {}", (2, 10), (1, 7)),
            ("function a() {}\nclass a {}", (2, 7), (1, 10)),
            ("export function a() {}\nfunction a() {}", (2, 10), (1, 17)),
            ("export default function a() {}\nfunction a() {}", (2, 10), (1, 25)),
            ("function a(): void\nfunction a() {}\nfunction a() {}", (3, 10), (2, 10)),
            ("{ function a() {} function a() {} }", (1, 28), (1, 12)),
            ("{ function a() {} var a }", (1, 23), (1, 12)),
            ("{ function a() {} { var a } }", (1, 25), (1, 12)),
            ("switch (1) { case 1: function a() {} case 2: function a() {} }", (1, 55), (1, 31)),
            ("for (;;) { function a() {} function a() {} }", (1, 37), (1, 21)),
            ("l: { function a() {} function a() {} }", (1, 31), (1, 15)),
            ("try { function a() {} function a() {} } finally {}", (1, 32), (1, 16)),
        ];
        let mut rows = Vec::new();
        for (body, (line, column), (first_line, first_column)) in bodies {
            rows.push((format!("export {{}}\n{body}"), "a", (line + 1, column), (first_line + 1, first_column)));
        }
        let markers = [
            "import x = require('x')",
            "declare module 'm' { export const y: number }",
            "const u = import.meta.url",
            "await p",
            "for await (const q of r) {}",
        ];
        for marker in markers {
            rows.push((format!("{marker}\nfunction a() {{}}\nfunction a() {{}}"), "a", (3, 10), (2, 10)));
        }
        expect(&rows);
    }

    #[test]
    fn what_babel_accepts_is_no_duplicate() {
        let mut sources = Vec::new();
        let with_named = [
            "type a = 1",
            "interface a {}",
            "enum a {}",
            "const enum a {}",
            "declare enum a {}",
            "namespace a {}",
            "declare namespace a {}",
            "declare function a(): void",
            "function a(): void",
            "declare class a {}",
            "declare global { const a: number }",
            "function g() { var a }",
            "if (1) { function a() {} }",
            "try {} catch (a) {}",
            "class K { a = 1 }",
        ];
        for declaration in with_named {
            sources.push(format!("import {{ a }}{X}\n{declaration}"));
        }
        let before_named = [
            "function a() {}",
            "var a",
            "{ var a }",
            "for (var a of []) {}",
            "declare var a: any",
            "export function a() {}",
            "export default function a() {}",
        ];
        for declaration in before_named {
            sources.push(format!("{declaration}\nimport {{ a }}{X}"));
        }
        sources.push(format!("var a\nimport {{ a }}{X}\nvar a"));
        sources.push(format!("import {{ x as b }}{X}; const x = 1"));
        for declaration in ["type a = 1", "interface a {}", "namespace a {}", "declare function a(): void", "declare class a {}"] {
            sources.push(format!("import a{X}\n{declaration}"));
        }
        sources.push(format!("import type {{ a }}{X}; let a"));
        sources.push(format!("import {{ type a }}{X}; class a {{}}"));
        sources.push(format!("import type a{X}; const a = 1"));
        sources.push("import a = require('x'); let a".to_string());
        sources.push(format!("export {{ a }}{X}; const a = 1"));
        // No module syntax: Metro keeps such a file a script, where these pairs are allowed.
        for script in [
            "function a() {}\nfunction a() {}",
            "function a() {}\nvar a",
            "{ function a() {} function a() {} }",
            "async function f() { await p }\nfunction a() {}\nfunction a() {}",
        ] {
            sources.push(script.to_string());
        }
        for body in [
            "function a(): void\nfunction a() {}",
            "declare function a(): void\nfunction a() {}",
            "function a() {}\ndeclare class a {}",
            "class a {}\ndeclare function a(): void",
            "function a() {}\nnamespace a {}",
            "enum E {}\nenum E {}",
            "class C {}\ninterface C {}",
            "function f() { function a() {} function a() {} }",
            "function f() { function a() {} var a }",
            "const g = () => { function a() {} function a() {} }",
            "class K { m() { function a() {} function a() {} } }",
            "class K { static { function a() {} function a() {} } }",
            "{ var a; { function a() {} } }",
            "{ { function a() {} } var a }",
        ] {
            sources.push(format!("export {{}}\n{body}"));
        }
        // Known gaps: Babel refuses these, the build accepts them (see the module doc).
        for gap in [
            "export {}; () => { { function a() {} function a() {} } }",
            "export {}; namespace N { function a() {} function a() {} }",
            "export {}; try {} catch (a) { function a() {} }",
            "import x = N.b\nfunction a() {}\nfunction a() {}",
            "namespace N { export const x = 1 }\nfunction a() {}\nfunction a() {}",
            "declare namespace N { export const x: number }\nfunction a() {}\nfunction a() {}",
        ] {
            sources.push(gap.to_string());
        }
        for src in &sources {
            assert_eq!(dup(src), None, "{src}");
        }
    }

    #[test]
    fn the_first_duplicate_in_source_order_is_reported() {
        let src = format!("import {{ a, b }}{X}\nconst b = 1\nconst a = 2");
        assert_eq!(dup(&src), Some(("b".to_string(), (2, 7), (1, 13))));
    }

    #[test]
    fn a_javascript_program_is_left_to_oxc() {
        assert_eq!(dup_as(&format!("import {{ a }}{X}\nconst a = 1"), SourceType::mjs()), None);
    }

    const APP: &str = "/srv/app";

    #[test]
    fn the_error_names_the_file_line_and_column() {
        let id = format!("{APP}/lib/dup.ts");
        let found = check_text(Path::new(APP), &id, "// one\n// two\nimport { a } from './x'\nconst a = 1\n");
        let Some(BuildError::DuplicateDeclaration { file, line, column, name, first_line, first_column }) = found else {
            panic!("no duplicate_declaration: {found:?}");
        };
        assert_eq!((file.as_str(), line, column, name.as_str(), first_line, first_column), ("lib/dup.ts", 4, 7, "a", 3, 10));
    }

    #[test]
    fn a_virtual_id_is_printable() {
        let found = check_text(Path::new(APP), "\0virtual.ts", "import { a } from './x'\nconst a = 1\n");
        let Some(BuildError::DuplicateDeclaration { file, .. }) = found else {
            panic!("no duplicate_declaration: {found:?}");
        };
        assert!(!file.contains('\0'), "{file:?}");
        assert!(file.contains("\\u{0}virtual.ts"), "{file:?}");
    }

    #[test]
    fn a_text_that_does_not_parse_is_not_judged() {
        assert!(check_text(Path::new(APP), &format!("{APP}/lib/dup.ts"), "import { a").is_none());
    }
}
