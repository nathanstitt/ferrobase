//! The fingerprints of the `after` hooks of a module (plan g88, ruling B): the step of the `transform` hook of the server
//! build that gives each `hooks.after(collection, operation, run)` call of a package file the hex SHA-256 of the source
//! text of its function, as a fourth argument: `hooks.after(collection, operation, run, "<hash>")`. The runtime stores
//! the hash with the registration, and a stored `after` run finds its hook by it. So an edit of the body of a hook gives
//! another hash (its pending runs end as gone), and an edit outside the function (an import, a comment, another hook)
//! keeps it.
//!
//! The text that the step hashes (fix round 2 of Task 3):
//! - an inline function or arrow function: `module:<name of the module>\n` and its own text (item m5 of the branch
//!   review). The name of the module is the name of the file in a reason: `packages/<package>/<path>` for a file of a
//!   package, so it is the same on each machine. Two modules of one package can thus register the same wrapper text,
//!   and a move of the file ends the waiting runs of its hooks as gone;
//! - a name of a function declaration, or of a `const` with a function or an arrow function, of this module: the name
//!   of the module and the text of that function, as for an inline function. The binding is found with its scope (oxc
//!   semantic), so a name that hides another finds its own;
//! - a name of an import that resolves to a file of the app or of a package: the text of the declaration of the export
//!   in that file, through re-exports (`export { x } from`, `export { x as y }`, `export *`). The import resolves as
//!   the bundle resolves it, so an entry of a peer by its npm name is its file on the server (fix round 3). Each star
//!   module is searched, and a loop of re-exports gives no export;
//! - a name of an import that resolves under `node_modules` (an npm dependency): `import:<source>#<name>@<version>`, with
//!   the version of the `package.json` of the dependency.
//!
//! Any other argument stops the build: a call, a member, a `let`, a parameter, a name that does not resolve, and a call
//! with another number of arguments (a fourth argument of the app too). So no `hooks.after` call of the build has no
//! hash. A call that the step does not see as `hooks.after` (for example `const { after } = hooks`) gets no hash, and
//! the runtime refuses its registration at the load.
//!
//! `hooks` is the binding of the `hooks` import of `ferrobase:server`, or `<namespace>.hooks` of an
//! `import * as <namespace> from 'ferrobase:server'`. A local value with the same name is not `hooks`.
//!
//! No edit adds or removes a line: the positions of the lines that follow stay as they are (the `depfix` precedent).
use std::collections::BTreeSet;
use std::path::{Component, Path, PathBuf};

use oxc::{
    allocator::Allocator,
    ast::{
        AstKind,
        ast::{
            Argument, BindingPattern, CallExpression, Declaration, ExportDefaultDeclarationKind, Expression, ImportDeclarationSpecifier,
            ModuleDeclaration, ModuleExportName, Program,
        },
    },
    ast_visit::{Visit, walk},
    parser::Parser,
    semantic::{Semantic, SemanticBuilder, SymbolId},
    span::{GetSpan, SourceType, Span},
};
use sha2::{Digest, Sha256};

/// The words of each refusal of the step: what it takes, and the form that always works.
const AFTER_HOOK_NEEDS: &str = "hooks.after needs an inline function, or the name of a function of this module or of an import; \
                                    write hooks.after(collection, operation, (ctx) => handler(ctx))";

/// The most modules that the step follows through imports and re-exports for one name: a longer chain is a loop.
const MAX_HOPS: usize = 32;

/// The module of the server's own API.
const SERVER_MODULE: &str = "ferrobase:server";

/// The hex SHA-256 of `text`: the fingerprint of a hook whose function has the source text `text`.
#[must_use]
pub fn after_hook_fingerprint(text: &str) -> String {
    Sha256::digest(text.as_bytes()).iter().map(|byte| format!("{byte:02x}")).collect()
}

/// The text that the step hashes for the function text `text` of an inline function, or of a function of the module
/// `label` (the name of the file, `packages/<package>/<path>` for a file of a package): the label and the text.
fn module_hook_text(label: &str, text: &str) -> String {
    format!("module:{label}\n{text}")
}

/// The step on the module text `code` of the file `file`, read with `source_type`: the text with the hash of each
/// `hooks.after` call; `None` when there is nothing to change. `resolve` gives the file that an import of a module names
/// (the resolver of the build), `read` the text of a file, and `name` the name of a file in a reason (relative to the
/// app, as the `file` of the error). A module that does not parse is left as it is: the bundler reports the error
/// itself.
///
/// # Errors
/// A call whose function the step cannot name (see the module comment).
pub fn fingerprint_after_hooks(
    source_type: SourceType,
    code: &str,
    file: &Path,
    resolve: &dyn Fn(&Path, &str) -> Option<PathBuf>,
    read: &dyn Fn(&Path) -> Option<String>,
    name: &dyn Fn(&Path) -> String,
) -> Result<Option<String>, AfterHookRefusal> {
    if !code.contains(SERVER_MODULE) || !code.contains("after") {
        return Ok(None);
    }
    let allocator = Allocator::default();
    let parsed = Parser::new(&allocator, code, source_type).parse();
    if !parsed.diagnostics.is_empty() {
        return Ok(None);
    }
    // The bindings get their symbols in the semantic step: it goes first.
    let semantic = SemanticBuilder::new().with_build_nodes(true).build(&parsed.program).semantic;
    let (hooks, namespaces) = server_bindings(&parsed.program);
    if hooks.is_empty() && namespaces.is_empty() {
        return Ok(None);
    }
    let files = Files { resolve, read, name };
    let trail = vec![file.to_path_buf()];
    let module = Module { label: name(file), trail, code, program: &parsed.program, semantic: &semantic };
    let mut scan = Scan { module: &module, files: &files, hooks, namespaces, edits: Vec::new(), refusal: None };
    scan.visit_program(&parsed.program);
    if let Some(refusal) = scan.refusal {
        return Err(refusal);
    }
    if scan.edits.is_empty() {
        return Ok(None);
    }
    let mut text = code.to_string();
    // From the end, so that each offset is still the offset of the original text.
    scan.edits.sort_unstable_by_key(|(offset, _)| std::cmp::Reverse(*offset));
    for (offset, hash) in scan.edits {
        text.insert_str(offset, &format!(", \"{hash}\""));
    }
    Ok(Some(text))
}

/// Why the step refused a call: the line and the column (from 1) of the argument, and the reason.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AfterHookRefusal {
    pub line: usize,
    pub column: usize,
    pub reason: String,
}

/// The step on a JavaScript module that the engine runs as it is (the module of a test, with no build): the text with
/// the hashes, or the text unchanged.
///
/// # Errors
/// The refusal of the step, as text.
pub fn fingerprint_server_code(code: &str) -> Result<String, String> {
    let name = |path: &Path| path.display().to_string();
    match fingerprint_after_hooks(SourceType::mjs(), code, Path::new("server/index.js"), &|_, _| None, &|_| None, &name) {
        Ok(text) => Ok(text.unwrap_or_else(|| code.to_string())),
        Err(refusal) => Err(format!("{}:{}: {}", refusal.line, refusal.column, refusal.reason)),
    }
}

/// The symbols of the `hooks` imports of `ferrobase:server`, and of its namespace imports.
fn server_bindings(program: &Program<'_>) -> (BTreeSet<SymbolId>, BTreeSet<SymbolId>) {
    let (mut hooks, mut namespaces) = (BTreeSet::new(), BTreeSet::new());
    for statement in &program.body {
        let Some(ModuleDeclaration::ImportDeclaration(import)) = statement.as_module_declaration() else { continue };
        if import.source.value.as_str() != Some(SERVER_MODULE) {
            continue;
        }
        for specifier in import.specifiers.iter().flatten() {
            match specifier {
                ImportDeclarationSpecifier::ImportSpecifier(named) if named.imported.name() == "hooks" => {
                    hooks.extend(named.local.symbol_id.get());
                }
                ImportDeclarationSpecifier::ImportNamespaceSpecifier(namespace) => namespaces.extend(namespace.local.symbol_id.get()),
                _ => {}
            }
        }
    }
    (hooks, namespaces)
}

/// The resolver, the reader and the names of the files of the build.
struct Files<'f> {
    resolve: &'f dyn Fn(&Path, &str) -> Option<PathBuf>,
    read: &'f dyn Fn(&Path) -> Option<String>,
    name: &'f dyn Fn(&Path) -> String,
}

/// One parsed module, with its scopes and bindings.
struct Module<'m, 'a> {
    /// The name of the file in a reason.
    label: String,
    /// The chain of modules from the module of the call to this one (this one last).
    trail: Vec<PathBuf>,
    code: &'m str,
    program: &'m Program<'a>,
    semantic: &'m Semantic<'a>,
}

impl Module<'_, '_> {
    fn text(&self, span: Span) -> Result<String, String> {
        self.code
            .get(span.start as usize..span.end as usize)
            .map(str::to_string)
            .ok_or_else(|| format!("the build cannot read the text of a function of {}", self.label))
    }

    /// True when `expression` is a name of an import of this module.
    fn is_import(&self, expression: &Expression<'_>) -> bool {
        let Expression::Identifier(name) = expression.get_inner_expression() else { return false };
        let Some(symbol) = self.symbol_of(name) else { return false };
        matches!(self.semantic.symbol_declaration(symbol).kind(), AstKind::ImportSpecifier(_) | AstKind::ImportDefaultSpecifier(_))
    }

    /// The symbol of the binding that the identifier `reference` of this module names, when it names one.
    fn symbol_of(&self, reference: &oxc::ast::ast::IdentifierReference<'_>) -> Option<SymbolId> {
        self.semantic.scoping().get_reference(reference.reference_id.get()?).symbol_id()
    }

    /// The text to hash for the expression `expression`: an inline function or arrow function, or a name.
    fn expression_text(&self, expression: &Expression<'_>, files: &Files<'_>) -> Result<String, String> {
        match expression.get_inner_expression() {
            Expression::ArrowFunctionExpression(arrow) => self.text(arrow.span),
            Expression::FunctionExpression(function) => self.text(function.span),
            Expression::Identifier(name) => {
                let symbol = self.symbol_of(name).ok_or_else(|| format!("{} is no binding of {}", name.name, self.label))?;
                self.binding_text(symbol, files)
            }
            _ => Err("the function is not an inline function or a name".to_string()),
        }
    }

    /// The text to hash for the binding `symbol` of this module: the text of its function, or of the export that its
    /// import names.
    fn binding_text(&self, symbol: SymbolId, files: &Files<'_>) -> Result<String, String> {
        let scoping = self.semantic.scoping();
        let name = scoping.symbol_name(symbol);
        let node = self.semantic.symbol_declaration(symbol);
        match node.kind() {
            AstKind::Function(function) => self.text(function.span),
            AstKind::VariableDeclarator(declarator) => {
                let function = declarator.init.as_ref().and_then(function_span);
                match function {
                    Some(span)
                        if scoping.symbol_flags(symbol).is_const_variable()
                            && matches!(declarator.id, BindingPattern::BindingIdentifier(_)) =>
                    {
                        self.text(span)
                    }
                    _ => Err(format!("{name} is not a const with a function")),
                }
            }
            AstKind::ImportSpecifier(specifier) => self.imported(specifier.span, &export_name(&specifier.imported), files),
            AstKind::ImportDefaultSpecifier(specifier) => self.imported(specifier.span, "default", files),
            _ => Err(format!("{name} is not a function of {} or an import", self.label)),
        }
    }

    /// The text to hash for the export `name` of the import whose specifier has the span `specifier`.
    fn imported(&self, specifier: Span, name: &str, files: &Files<'_>) -> Result<String, String> {
        let source = self
            .program
            .body
            .iter()
            .filter_map(|statement| match statement.as_module_declaration() {
                Some(ModuleDeclaration::ImportDeclaration(import)) => Some(import),
                _ => None,
            })
            .find(|import| import.span.start <= specifier.start && specifier.end <= import.span.end)
            .and_then(|import| import.source.value.as_str())
            .ok_or_else(|| format!("the build cannot find the import of {name} in {}", self.label))?;
        follow(&self.trail, source, name, files)
    }

    /// The text to hash for the export `name` of this module; `None` when the module has no such export.
    fn export_text(&self, name: &str, files: &Files<'_>) -> Result<Option<String>, String> {
        let mut stars = Vec::new();
        for statement in &self.program.body {
            let Some(declaration) = statement.as_module_declaration() else { continue };
            match declaration {
                ModuleDeclaration::ExportDeclaration(export) => {
                    if let Some(symbol) = declared_symbol(&export.declaration, name) {
                        return self.binding_text(symbol, files).map(Some);
                    }
                }
                ModuleDeclaration::ExportNamedDeclaration(export) => {
                    if let Some(item) = export.specifiers.iter().find(|item| export_name(&item.exported) == name) {
                        let ModuleExportName::IdentifierReference(local) = &item.local else {
                            return Err(format!("the export {name} of {} is no binding", self.label));
                        };
                        let symbol = self.symbol_of(local).ok_or_else(|| format!("{} is no binding of {}", local.name, self.label))?;
                        return self.binding_text(symbol, files).map(Some);
                    }
                }
                ModuleDeclaration::ExportFromDeclaration(export) => {
                    if let Some(item) = export.specifiers.iter().find(|item| export_name(&item.exported) == name) {
                        let source = export.source.value.as_str().ok_or_else(|| format!("an export of {} has no source", self.label))?;
                        return follow(&self.trail, source, &export_name(&item.local), files).map(Some);
                    }
                }
                ModuleDeclaration::ExportDefaultDeclaration(export) if name == "default" => {
                    return match &export.declaration {
                        ExportDefaultDeclarationKind::FunctionDeclaration(function) => self.text(function.span).map(Some),
                        other => match other.as_expression() {
                            Some(expression) => self.expression_text(expression, files).map(Some),
                            None => Err(format!("the default export of {} is not a function", self.label)),
                        },
                    };
                }
                ModuleDeclaration::ExportAllDeclaration(export) if export.exported.is_none() && name != "default" => {
                    stars.extend(export.source.value.as_str());
                }
                _ => {}
            }
        }
        // Each star module is searched before the step fails: an error of one does not hide the export of the next.
        let mut failed = None;
        for source in stars {
            match follow_export(&self.trail, source, name, files) {
                Ok(Some(text)) => return Ok(Some(text)),
                Ok(None) => {}
                Err(reason) => {
                    failed.get_or_insert(reason);
                }
            }
        }
        failed.map_or(Ok(None), Err)
    }
}

/// The text to hash for the export `name` of the module that the last module of `trail` imports as `source`.
fn follow(trail: &[PathBuf], source: &str, name: &str, files: &Files<'_>) -> Result<String, String> {
    follow_export(trail, source, name, files)?.ok_or_else(|| format!("the module {source} has no export {name}"))
}

/// As `follow`; `None` when the module has no export `name`. `trail` is the chain of modules from the module of the
/// call to the importer.
fn follow_export(trail: &[PathBuf], source: &str, name: &str, files: &Files<'_>) -> Result<Option<String>, String> {
    let Some(importer) = trail.last() else { return Ok(None) };
    if trail.len() > MAX_HOPS {
        return Err(format!("the imports of {name} go through more than {MAX_HOPS} modules"));
    }
    let path = (files.resolve)(importer, source).ok_or_else(|| format!("the import {source} of {name} does not resolve"))?;
    if path.components().any(|component| component == Component::Normal("node_modules".as_ref())) {
        let version = dependency_version(&path, files).ok_or_else(|| format!("the package of the import {source} has no version"))?;
        return Ok(Some(format!("import:{source}#{name}@{version}")));
    }
    // A module that is on the chain already is a loop of re-exports, which gives no export.
    if trail.contains(&path) {
        return Ok(None);
    }
    let label = (files.name)(&path);
    let code = (files.read)(&path).ok_or_else(|| format!("the build cannot read {label}"))?;
    let source_type = SourceType::from_path(&path).map_err(|_| format!("the build cannot parse {label}"))?;
    let allocator = Allocator::default();
    let parsed = Parser::new(&allocator, &code, source_type).parse();
    if !parsed.diagnostics.is_empty() {
        return Err(format!("{label} does not parse"));
    }
    let semantic = SemanticBuilder::new().with_build_nodes(true).build(&parsed.program).semantic;
    let trail = trail.iter().cloned().chain(std::iter::once(path.clone())).collect();
    let module = Module { label, trail, code: &code, program: &parsed.program, semantic: &semantic };
    module.export_text(name, files)
}

/// The `version` of the `package.json` of the npm package that holds `file`: the nearest one above it that has a
/// version (a `package.json` of a subdirectory can hold only `type`).
fn dependency_version(file: &Path, files: &Files<'_>) -> Option<String> {
    for dir in file.ancestors().skip(1) {
        if dir.file_name() == Some("node_modules".as_ref()) {
            return None;
        }
        let Some(text) = (files.read)(&dir.join("package.json")) else { continue };
        if let Ok(json) = ferrobase_json::from_str::<serde_json::Value>(&text)
            && let Some(version) = json.get("version").and_then(serde_json::Value::as_str)
        {
            return Some(version.to_string());
        }
    }
    None
}

/// The symbol of the binding `name` that the exported declaration `declaration` makes.
fn declared_symbol(declaration: &Declaration<'_>, name: &str) -> Option<SymbolId> {
    match declaration {
        Declaration::FunctionDeclaration(function) => function.id.as_ref().filter(|id| id.name.as_str() == name)?.symbol_id.get(),
        Declaration::VariableDeclaration(variables) => variables.declarations.iter().find_map(|declarator| match &declarator.id {
            BindingPattern::BindingIdentifier(id) if id.name.as_str() == name => id.symbol_id.get(),
            _ => None,
        }),
        _ => None,
    }
}

fn export_name(name: &ModuleExportName<'_>) -> String {
    name.name().to_string()
}

/// The span of `expression` when it is a function or an arrow function (in parentheses or a TypeScript wrapper too).
fn function_span(expression: &Expression<'_>) -> Option<Span> {
    match expression.get_inner_expression() {
        Expression::ArrowFunctionExpression(arrow) => Some(arrow.span),
        Expression::FunctionExpression(function) => Some(function.span),
        _ => None,
    }
}

struct Scan<'s, 'm, 'a> {
    module: &'s Module<'m, 'a>,
    files: &'s Files<'s>,
    /// The symbols of the `hooks` imports of `ferrobase:server`.
    hooks: BTreeSet<SymbolId>,
    /// The symbols of `import * as n from 'ferrobase:server'`.
    namespaces: BTreeSet<SymbolId>,
    /// The offset after the third argument of each call, and the hash of its function.
    edits: Vec<(usize, String)>,
    /// The first call that the step refuses.
    refusal: Option<AfterHookRefusal>,
}

impl Scan<'_, '_, '_> {
    /// True when `callee` is `hooks.after` (or `<namespace>.hooks.after`) of the import of `ferrobase:server`.
    fn is_hooks_after(&self, callee: &Expression<'_>) -> bool {
        let Expression::StaticMemberExpression(member) = callee else { return false };
        if member.property.name.as_str() != "after" {
            return false;
        }
        let names = |expression: &Expression<'_>, set: &BTreeSet<SymbolId>| match expression {
            Expression::Identifier(name) => self.module.symbol_of(name).is_some_and(|symbol| set.contains(&symbol)),
            _ => false,
        };
        match &member.object {
            Expression::StaticMemberExpression(inner) => inner.property.name.as_str() == "hooks" && names(&inner.object, &self.namespaces),
            object => names(object, &self.hooks),
        }
    }

    /// The offset after the function of the call and its hash, or the span and the reason of a refusal.
    fn hash_of(&self, call: &CallExpression<'_>) -> Result<(usize, String), (Span, String)> {
        let spread = call.arguments.iter().find(|argument| matches!(argument, Argument::SpreadElement(_)));
        if let Some(argument) = spread.or_else(|| call.arguments.get(3)) {
            return Err((argument.span(), "the call has an argument after its function".to_string()));
        }
        let Some(argument) = call.arguments.get(2) else {
            return Err((call.span, format!("the call has {} arguments, not 3", call.arguments.len())));
        };
        let Some(expression) = argument.as_expression() else {
            return Err((argument.span(), "the function is not an expression".to_string()));
        };
        let text = self.module.expression_text(expression, self.files).map_err(|reason| (argument.span(), reason))?;
        // An inline function and a function of this module hold the name of the module (item m5 of the branch review):
        // two modules of one package can register the same wrapper text, each on its own import. An import keeps the
        // hash of the declaration that it resolves to, so a handler that two modules import is one hook.
        let input = if self.module.is_import(expression) { text } else { module_hook_text(&self.module.label, &text) };
        Ok((argument.span().end as usize, after_hook_fingerprint(&input)))
    }
}

impl<'a> Visit<'a> for Scan<'_, '_, 'a> {
    fn visit_call_expression(&mut self, it: &CallExpression<'a>) {
        if self.refusal.is_some() {
            return;
        }
        if self.is_hooks_after(&it.callee) {
            match self.hash_of(it) {
                Ok(edit) => self.edits.push(edit),
                Err((span, reason)) => {
                    let (line, column) = crate::env::position(self.module.code, span.start as usize);
                    self.refusal = Some(AfterHookRefusal { line, column, reason: format!("{reason}; {AFTER_HOOK_NEEDS}") });
                    return;
                }
            }
        }
        walk::walk_call_expression(self, it);
    }
}

#[cfg(test)]
mod tests {
    use super::{AfterHookRefusal, after_hook_fingerprint, fingerprint_after_hooks};
    use oxc::span::SourceType;
    use std::path::{Path, PathBuf};

    const HOOK: &str = "async ({ record }) => { await db.create('notes/authors', { name: record.title }) }";

    /// The words that each refusal of the step gives.
    const NEEDS: &str = "hooks.after needs an inline function, or the name of a function of this module or of an import; write \
                         hooks.after(collection, operation, (ctx) => handler(ctx))";

    /// The hash of the inline function or the function of the module `server/index.ts` (the file of `step`) with the
    /// text `text`.
    fn local(text: &str) -> String {
        after_hook_fingerprint(&super::module_hook_text("server/index.ts", text))
    }

    fn module(above: &str, hook: &str) -> String {
        format!("import {{ hooks, db }} from 'ferrobase:server'\n{above}hooks.after('notes/notes', 'create', {hook})\n")
    }

    /// The step on `code`, a module with no file around it: no import resolves.
    fn step(code: &str) -> Result<Option<String>, AfterHookRefusal> {
        let name = |path: &Path| path.display().to_string();
        fingerprint_after_hooks(SourceType::ts(), code, Path::new("server/index.ts"), &|_, _| None, &|_| None, &name)
    }

    /// The hashes that the step added, in the order of the text.
    fn hashes_of(text: &str) -> Vec<String> {
        text.match_indices(", \"").map(|(at, _)| text[at + 3..at + 3 + 64].to_string()).collect()
    }

    fn hashes(code: &str) -> Vec<String> {
        hashes_of(&step(code).unwrap_or_else(|refusal| panic!("{refusal:?}")).unwrap_or_default())
    }

    /// A refusal of `code`: its line, its column and its reason.
    fn refused(code: &str) -> AfterHookRefusal {
        match step(code) {
            Err(refusal) => refusal,
            Ok(text) => panic!("the step took the module: {text:?}"),
        }
    }

    /// A resolver of the files of `root`: a relative path with `.ts`, `.js` or none, and a bare name in
    /// `root/node_modules/<name>/index.js`.
    fn resolver(root: &Path) -> impl Fn(&Path, &str) -> Option<PathBuf> + '_ {
        move |importer, specifier| {
            if specifier.starts_with('.') {
                let base = importer.parent()?.join(specifier.trim_start_matches("./"));
                ["", ".ts", ".js"]
                    .iter()
                    .map(|extension| PathBuf::from(format!("{}{extension}", base.display())))
                    .find(|path| path.is_file())
            } else {
                Some(root.join("node_modules").join(specifier).join("index.js")).filter(|path| path.is_file())
            }
        }
    }

    /// The step on `<root>/server/index.ts` with the resolver of `root`; a file in a reason is named relative to `root`.
    fn step_files(root: &Path) -> Result<Option<String>, AfterHookRefusal> {
        let file = root.join("server/index.ts");
        let code = std::fs::read_to_string(&file).unwrap();
        let name = |path: &Path| path.strip_prefix(root).unwrap_or(path).display().to_string();
        fingerprint_after_hooks(SourceType::ts(), &code, &file, &resolver(root), &|path| std::fs::read_to_string(path).ok(), &name)
    }

    /// The import of `onCreate` from `./all`.
    const IMPORTS_ALL: &str =
        "import { hooks } from 'ferrobase:server'\nimport { onCreate } from './all'\nhooks.after('notes/notes', 'create', onCreate)\n";

    /// Minor 3 of fix round 3: a reason names a file as the `file` of the error does, relative to the app. Red before
    /// the fix: the absolute path.
    #[test]
    fn a_reason_names_a_file_relative_to_the_app() {
        let root = files(&[("server/index.ts", IMPORTS_ALL), ("server/all.ts", "export const onCreate = (\n")]);
        let refusal = step_files(root.path()).unwrap_err();
        assert!(refusal.reason.contains("server/all.ts does not parse"), "{refusal:?}");
        assert!(!refusal.reason.contains(&root.path().display().to_string()), "{refusal:?}");
    }

    /// Minor 4 of fix round 3: `export *` searches each star module before it fails, so a broken star module does not hide
    /// the export of the next one. Red before the fix: the error of the first star.
    #[test]
    fn a_star_search_reads_each_star_module() {
        let root = files(&[
            ("server/index.ts", IMPORTS_ALL),
            ("server/all.ts", "export * from './broken'\nexport * from './good'\n"),
            ("server/broken.ts", "export * from './missing'\n"),
            ("server/good.ts", HANDLER),
        ]);
        let text = step_files(root.path()).unwrap_or_else(|refusal| panic!("{refusal:?}")).unwrap_or_default();
        assert_eq!(hashes_of(&text), [after_hook_fingerprint(handler_text())]);
    }

    /// Minor 4 of fix round 3: a loop of stars has no export. Red before the fix: "more than 32 modules".
    #[test]
    fn a_loop_of_stars_has_no_export() {
        let root = files(&[
            ("server/index.ts", IMPORTS_ALL),
            ("server/all.ts", "export * from './loop'\n"),
            ("server/loop.ts", "export * from './all'\n"),
        ]);
        let refusal = step_files(root.path()).unwrap_err();
        assert!(refusal.reason.contains("the module ./all has no export onCreate"), "{refusal:?}");
        assert!(!refusal.reason.contains("more than"), "{refusal:?}");
    }

    /// Writes the files `files` (path, text) under a new private directory.
    fn files(files: &[(&str, &str)]) -> tempfile::TempDir {
        let root = ferrobase_testlog::private_tempdir();
        for (path, text) in files {
            let path = root.path().join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        root
    }

    const HANDLER: &str = "export async function onCreate({ record }) {\n    await db.create('notes/authors', { name: record.title })\n}\n";

    /// The text of the declaration in `HANDLER`, with no `export `.
    fn handler_text() -> &'static str {
        HANDLER.trim_start_matches("export ").trim_end()
    }

    const IMPORTS_HANDLER: &str =
        "import { hooks } from 'ferrobase:server'\nimport { onCreate } from './handlers'\nhooks.after('notes/notes', 'create', onCreate)\n";

    /// Controller ruling (fix round 2): a name of a file of the app hashes the text of its declaration there. Red before
    /// the fix: an imported name got no hash.
    #[test]
    fn an_imported_app_handler_gets_the_hash_of_its_declaration() {
        let root = files(&[
            ("server/index.ts", IMPORTS_HANDLER),
            ("server/handlers.ts", &format!("import {{ db }} from 'ferrobase:server'\n{HANDLER}")),
        ]);
        let text = step_files(root.path()).unwrap().unwrap_or_default();
        assert_eq!(hashes_of(&text), [after_hook_fingerprint(handler_text())]);
    }

    /// Controller ruling (fix round 2): a re-export is followed to the declaration: `export { x } from`, a rename, and
    /// `export *`. Red before the fix: no hash.
    #[test]
    fn an_imported_app_handler_through_a_reexport_gets_the_hash_of_its_declaration() {
        let index = "import { hooks } from 'ferrobase:server'\nimport { onCreate, renamed, starred } from './all'\n\
                     hooks.after('notes/notes', 'create', onCreate)\nhooks.after('notes/notes', 'update', renamed)\n\
                     hooks.after('notes/notes', 'delete', starred)\n";
        let root = files(&[
            ("server/index.ts", index),
            (
                "server/all.ts",
                "export { onCreate } from './handlers'\nexport { onCreate as renamed } from './handlers'\nexport * from './star'\n",
            ),
            ("server/handlers.ts", HANDLER),
            ("server/star.ts", "import { onCreate } from './handlers'\nexport { onCreate as starred }\n"),
        ]);
        let text = step_files(root.path()).unwrap().unwrap_or_default();
        let hash = after_hook_fingerprint(handler_text());
        assert_eq!(hashes_of(&text), [hash.clone(), hash.clone(), hash]);
    }

    /// Controller ruling (fix round 2): a name of an npm dependency hashes `import:<source>#<name>@<version>`, so a new
    /// version gives a new hash. Red before the fix: no hash.
    #[test]
    fn an_npm_handlers_hash_changes_with_the_dependencys_version() {
        let index =
            "import { hooks } from 'ferrobase:server'\nimport { handle } from 'notify-lib'\nhooks.after('notes/notes', 'create', handle)\n";
        let package = |version: &str| format!("{{\"name\":\"notify-lib\",\"version\":\"{version}\"}}");
        let first = package("1.0.0");
        let second = package("1.1.0");
        let lib = "export function handle() {}\n";
        let one = files(&[
            ("server/index.ts", index),
            ("node_modules/notify-lib/package.json", &first),
            ("node_modules/notify-lib/index.js", lib),
        ]);
        let two = files(&[
            ("server/index.ts", index),
            ("node_modules/notify-lib/package.json", &second),
            ("node_modules/notify-lib/index.js", lib),
        ]);
        let hash_one = hashes_of(&step_files(one.path()).unwrap().unwrap_or_default());
        assert_eq!(hash_one, [after_hook_fingerprint("import:notify-lib#handle@1.0.0")]);
        let hash_two = hashes_of(&step_files(two.path()).unwrap().unwrap_or_default());
        assert_eq!(hash_two, [after_hook_fingerprint("import:notify-lib#handle@1.1.0")]);
    }

    /// Controller ruling (fix round 2): a name that does not resolve stops the build. Red before the fix: no change and
    /// no error.
    #[test]
    fn a_name_that_does_not_resolve_stops_the_build() {
        let root = files(&[("server/index.ts", IMPORTS_HANDLER)]);
        let refusal = step_files(root.path()).unwrap_err();
        assert_eq!((refusal.line, refusal.column), (3, 38), "{refusal:?}");
        assert!(refusal.reason.contains(NEEDS), "{refusal:?}");
    }

    /// Review minor 1 of fix round 1: a local object named `hooks` is not the import, and its call is not changed. Red
    /// before the fix: the step gave it a fourth argument.
    #[test]
    fn a_shadowed_hooks_is_not_changed() {
        let code = "import { hooks } from 'ferrobase:server'\nfunction setup() {\n    const hooks = { after() {} }\n    \
                    hooks.after('notes/notes', 'create', () => {})\n}\n";
        assert_eq!(step(code), Ok(None));
    }

    /// The binding of a name is found with its scope: a local `handle` hides the one of the module. Red before the fix:
    /// the hash of the module's `handle`.
    #[test]
    fn a_shadowed_name_finds_its_own_binding() {
        let code = "import { hooks } from 'ferrobase:server'\nconst handle = () => 1\nfunction setup() {\n    \
                    const handle = () => 2\n    hooks.after('notes/notes', 'create', handle)\n}\n";
        assert_eq!(hashes(code), [local("() => 2")]);
    }

    /// Controller ruling (fix round 2): a helper that registers its parameter stops the build, with the file, the line
    /// and the column of the argument. Red before the fix: no error.
    #[test]
    fn a_helper_that_registers_its_parameter_fails_the_build() {
        let code = "import { hooks } from 'ferrobase:server'\nfunction register(run) {\n    hooks.after('notes/notes', 'create', run)\n}\n";
        let refusal = refused(code);
        assert_eq!((refusal.line, refusal.column), (3, 42), "{refusal:?}");
        assert!(refusal.reason.contains(NEEDS), "{refusal:?}");
    }

    /// Controller ruling (fix round 2): a call result, a member, a `let`, a fourth argument and a spread stop the build.
    /// Red before the fix: no error.
    #[test]
    fn other_arguments_stop_the_build() {
        for call in [
            "hooks.after('notes/notes', 'create', wrap(() => {}))",
            "hooks.after('notes/notes', 'create', handlers.onCreate)",
            "hooks.after('notes/notes', 'create', later)",
            "hooks.after('notes/notes', 'create', () => {}, 'feedfeed')",
            "hooks.after(...args)",
        ] {
            let code = format!(
                "import {{ hooks }} from 'ferrobase:server'\nconst wrap = (f) => f\nconst handlers = {{}}\nlet later = () => {{}}\nconst args = []\n{call}\n"
            );
            assert!(refused(&code).reason.contains(NEEDS), "{call}");
        }
    }

    /// `export default function` used by its name has the text of the function. Red before the fix: no hash.
    #[test]
    fn an_export_default_function_by_its_name_has_its_text() {
        let code = "import { hooks } from 'ferrobase:server'\nexport default function onCreate() {}\nhooks.after('notes/notes', 'create', onCreate)\n";
        assert_eq!(hashes(code), [local("function onCreate() {}")]);
    }

    /// The TinyCld form: one inline arrow in a loop of a function, with the operation a value of run time. The arrow has
    /// one hash, whatever the loop gives.
    #[test]
    fn an_arrow_registered_in_a_loop_has_one_hash() {
        let arrow = "(args) => onChange(collection, args)";
        let code = format!(
            "import {{ hooks }} from 'ferrobase:server'\nconst onChange = () => {{}}\nexport function register(collection, entries) {{\n    \
             for (const on of entries) hooks.after(collection, on as 'update', {arrow})\n}}\n"
        );
        assert_eq!(hashes(&code), [local(arrow)]);
    }

    /// Ruling B of g88: one function's source text gives one hash, and a change outside the function (whitespace, a
    /// comment, an import line above it) gives the same hash. Mutation: the hash of the call (its whole text) → the call
    /// text is the same here, so the mutation is the span of the module → another hash for the line above.
    #[test]
    fn one_function_text_gives_one_hash_and_a_change_outside_it_keeps_it() {
        let plain = hashes(&module("", HOOK));
        assert_eq!(plain, [local(HOOK)]);
        let above = hashes(&module("// a comment\nimport { other } from './other'\n\n   \n", HOOK));
        assert_eq!(above, plain, "a change outside the function keeps the hash");
        let spaced =
            hashes(&module("", HOOK).replace("hooks.after('notes/notes', 'create', ", "hooks.after(  'notes/notes',\n    'create',\n    "));
        assert_eq!(spaced, plain, "whitespace in the call around the function keeps the hash");
        let edited = hashes(&module("", &HOOK.replace("record.title", "record.title + '!'")));
        assert_ne!(edited, plain, "an edit of the body gives another hash");
    }

    /// Item m5 of the branch review: the hash of an inline function holds the name of its module. The same text in two
    /// files gives two hashes, and the same text in one file gives one. Mutation: no name of the module in the hashed
    /// text → one hash for the two files.
    #[test]
    fn the_same_inline_text_in_two_modules_has_two_hashes() {
        let code = module("", HOOK);
        let in_file = |file: &str| {
            let name = |path: &Path| path.display().to_string();
            let text = fingerprint_after_hooks(SourceType::ts(), &code, Path::new(file), &|_, _| None, &|_| None, &name);
            hashes_of(&text.unwrap_or_else(|refusal| panic!("{refusal:?}")).unwrap_or_default())
        };
        let (first, second) = (in_file("packages/notes/server/a.ts"), in_file("packages/notes/server/b.ts"));
        assert_eq!(first, [after_hook_fingerprint(&super::module_hook_text("packages/notes/server/a.ts", HOOK))]);
        assert_ne!(first, second);
        assert_eq!(in_file("packages/notes/server/a.ts"), first, "the same file gives the same hash");
    }

    /// The function of a declaration that the argument names has its own text; a module with no import of `hooks` is not
    /// changed.
    #[test]
    fn a_named_function_has_its_text_and_a_module_with_no_hooks_import_is_not_changed() {
        let named = format!(
            "import {{ hooks, db }} from 'ferrobase:server'\nconst onCreate = {HOOK}\nhooks.after('notes/notes', 'create', onCreate)\n"
        );
        assert_eq!(hashes(&named), [local(HOOK)]);
        let no_import = format!("const hooks = {{ after() {{}} }}\nhooks.after('notes/notes', 'create', {HOOK})\n// ferrobase:server\n");
        assert_eq!(step(&no_import), Ok(None));
    }

    /// The other names of `hooks`: an alias and a namespace. No line is added, and the module still parses.
    #[test]
    fn an_alias_and_a_namespace_are_hooks_too_and_no_line_is_added() {
        let alias = format!("import {{ hooks as h, db }} from 'ferrobase:server'\nh.after('notes/notes', 'create', {HOOK})\n");
        assert_eq!(hashes(&alias).len(), 1);
        let namespace = format!(
            "import * as server from 'ferrobase:server'\nconst db = server.db\nserver.hooks.after('notes/notes', 'create', {HOOK},)\n"
        );
        let text = step(&namespace).unwrap().unwrap_or_default();
        assert_eq!(text.lines().count(), namespace.lines().count());
        assert!(text.contains(&format!("{HOOK}, \"{}\",)", local(HOOK))), "{text}");
        let allocator = oxc::allocator::Allocator::default();
        assert!(oxc::parser::Parser::new(&allocator, &text, SourceType::ts()).parse().diagnostics.is_empty(), "{text}");
    }
}
