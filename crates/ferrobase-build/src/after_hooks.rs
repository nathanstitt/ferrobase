//! The fingerprints of the `after` hooks of a module (plan g88, ruling B): the step of the `transform` hook of the server
//! build that gives each `hooks.after(collection, operation, run)` call of a package file the hex SHA-256 of the source
//! text of its function, as a fourth argument: `hooks.after(collection, operation, run, "<hash>")`. The runtime stores
//! the hash with the registration, and a stored `after` run finds its hook by it. So an edit of the body of a hook gives
//! another hash (its pending runs end as gone), and an edit outside the function (an import, a comment, another hook)
//! keeps it.
//!
//! The function is the third argument when it is a function or an arrow function, or the function of a declaration of the
//! module that the argument names (`function onCreate() {}`, `const onCreate = () => {}`). For any other argument (an
//! import, a call, a member), and for a call that the step does not see as `hooks.after` (another name of the method,
//! another number of arguments), the call gets no hash: the runtime then runs no stored run of that hook.
//!
//! `hooks` is the `hooks` import of `ferrobase:server` (by its local name), or `<namespace>.hooks` of an
//! `import * as <namespace> from 'ferrobase:server'`.
//!
//! No edit adds or removes a line: the positions of the lines that follow stay as they are (the `depfix` precedent).
use std::collections::{BTreeMap, BTreeSet};

use oxc::{
    allocator::Allocator,
    ast::ast::{
        Argument, BindingPattern, CallExpression, Declaration, Expression, ImportDeclarationSpecifier, ModuleDeclaration, Statement,
    },
    ast_visit::{Visit, walk},
    parser::Parser,
    span::{GetSpan, SourceType, Span},
};
use sha2::{Digest, Sha256};

/// The module of the server's own API.
const SERVER_MODULE: &str = "ferrobase:server";

/// The hex SHA-256 of `text`: the fingerprint of a hook whose function has the source text `text`.
#[must_use]
pub fn after_hook_fingerprint(text: &str) -> String {
    Sha256::digest(text.as_bytes()).iter().map(|byte| format!("{byte:02x}")).collect()
}

/// The step on the module text `code`, read with `source_type`: the text with the hash of each `hooks.after` call that
/// has a function; `None` when there is nothing to change. A module that does not parse is left as it is: the bundler
/// reports the error itself.
#[must_use]
pub fn fingerprint_after_hooks(source_type: SourceType, code: &str) -> Option<String> {
    if !code.contains(SERVER_MODULE) || !code.contains("after") {
        return None;
    }
    let allocator = Allocator::default();
    let parsed = Parser::new(&allocator, code, source_type).parse();
    if !parsed.diagnostics.is_empty() {
        return None;
    }
    let mut scan = Scan { code, hooks: BTreeSet::new(), namespaces: BTreeSet::new(), functions: BTreeMap::new(), edits: Vec::new() };
    for statement in &parsed.program.body {
        scan.declarations_of(statement);
    }
    if scan.hooks.is_empty() && scan.namespaces.is_empty() {
        return None;
    }
    scan.visit_program(&parsed.program);
    if scan.edits.is_empty() {
        return None;
    }
    let mut text = code.to_string();
    // From the end, so that each offset is still the offset of the original text.
    scan.edits.sort_unstable_by_key(|(offset, _)| std::cmp::Reverse(*offset));
    for (offset, hash) in scan.edits {
        text.insert_str(offset, &format!(", \"{hash}\""));
    }
    Some(text)
}

/// The step on a JavaScript module that the engine runs as it is (the module of a test, with no build): the text with
/// the hashes, or the text unchanged.
#[must_use]
pub fn fingerprint_server_code(code: &str) -> String {
    fingerprint_after_hooks(SourceType::mjs(), code).unwrap_or_else(|| code.to_string())
}

struct Scan<'c> {
    code: &'c str,
    /// The local names of the `hooks` import of `ferrobase:server`.
    hooks: BTreeSet<String>,
    /// The local names of `import * as n from 'ferrobase:server'`.
    namespaces: BTreeSet<String>,
    /// The span of the function of each declaration of the module, by its name.
    functions: BTreeMap<String, Span>,
    /// The offset after the third argument of each call, and the hash of its function.
    edits: Vec<(usize, String)>,
}

impl Scan<'_> {
    /// Reads the imports of `ferrobase:server` and the function declarations of one statement of the module.
    fn declarations_of(&mut self, statement: &Statement<'_>) {
        if let Some(ModuleDeclaration::ImportDeclaration(import)) = statement.as_module_declaration() {
            if import.source.value.as_str() != Some(SERVER_MODULE) {
                return;
            }
            for specifier in import.specifiers.iter().flatten() {
                match specifier {
                    ImportDeclarationSpecifier::ImportSpecifier(named) if named.imported.name() == "hooks" => {
                        self.hooks.insert(named.local.name.as_str().to_string());
                    }
                    ImportDeclarationSpecifier::ImportNamespaceSpecifier(namespace) => {
                        self.namespaces.insert(namespace.local.name.as_str().to_string());
                    }
                    _ => {}
                }
            }
            return;
        }
        let declaration = match statement {
            Statement::ExportDeclaration(export) => Some(&export.declaration),
            other => other.as_declaration(),
        };
        match declaration {
            Some(Declaration::FunctionDeclaration(function)) => {
                if let Some(id) = &function.id {
                    self.functions.insert(id.name.as_str().to_string(), function.span);
                }
            }
            Some(Declaration::VariableDeclaration(variables)) => {
                for declarator in &variables.declarations {
                    if let (BindingPattern::BindingIdentifier(id), Some(init)) = (&declarator.id, &declarator.init)
                        && let Some(span) = function_span(init)
                    {
                        self.functions.insert(id.name.as_str().to_string(), span);
                    }
                }
            }
            _ => {}
        }
    }

    /// True when `callee` is `hooks.after` (or `<namespace>.hooks.after`).
    fn is_hooks_after(&self, callee: &Expression<'_>) -> bool {
        let Expression::StaticMemberExpression(member) = callee else { return false };
        if member.property.name.as_str() != "after" {
            return false;
        }
        match &member.object {
            Expression::Identifier(object) => self.hooks.contains(object.name.as_str()),
            Expression::StaticMemberExpression(inner) => {
                inner.property.name.as_str() == "hooks"
                    && matches!(&inner.object, Expression::Identifier(namespace) if self.namespaces.contains(namespace.name.as_str()))
            }
            _ => false,
        }
    }

    /// The span of the function that the third argument of a call gives.
    fn function_of(&self, argument: &Argument<'_>) -> Option<Span> {
        let expression = argument.as_expression()?;
        if let Expression::Identifier(name) = expression.without_parentheses() {
            return self.functions.get(name.name.as_str()).copied();
        }
        function_span(expression)
    }
}

/// The span of `expression` when it is a function or an arrow function (in parentheses too).
fn function_span(expression: &Expression<'_>) -> Option<Span> {
    match expression.without_parentheses() {
        Expression::ArrowFunctionExpression(arrow) => Some(arrow.span),
        Expression::FunctionExpression(function) => Some(function.span),
        _ => None,
    }
}

impl<'a> Visit<'a> for Scan<'_> {
    fn visit_call_expression(&mut self, it: &CallExpression<'a>) {
        if it.arguments.len() == 3
            && self.is_hooks_after(&it.callee)
            && let Some(argument) = it.arguments.get(2)
            && let Some(span) = self.function_of(argument)
            && let Some(text) = self.code.get(span.start as usize..span.end as usize)
        {
            self.edits.push((argument.span().end as usize, after_hook_fingerprint(text)));
        }
        walk::walk_call_expression(self, it);
    }
}

#[cfg(test)]
mod tests {
    use super::{after_hook_fingerprint, fingerprint_after_hooks};
    use oxc::span::SourceType;

    const HOOK: &str = "async ({ record }) => { await db.create('notes/authors', { name: record.title }) }";

    fn module(above: &str, hook: &str) -> String {
        format!("import {{ hooks, db }} from 'ferrobase:server'\n{above}hooks.after('notes/notes', 'create', {hook})\n")
    }

    fn hashes(code: &str) -> Vec<String> {
        let text = fingerprint_after_hooks(SourceType::ts(), code).unwrap_or_default();
        text.match_indices(", \"").map(|(at, _)| text[at + 3..at + 3 + 64].to_string()).collect()
    }

    /// Ruling B of g88: one function's source text gives one hash, and a change outside the function (whitespace, a
    /// comment, an import line above it) gives the same hash. Mutation: the hash of the call (its whole text) → the call
    /// text is the same here, so the mutation is the span of the module → another hash for the line above.
    #[test]
    fn one_function_text_gives_one_hash_and_a_change_outside_it_keeps_it() {
        let plain = hashes(&module("", HOOK));
        assert_eq!(plain, [after_hook_fingerprint(HOOK)]);
        let above = hashes(&module("// a comment\nimport { other } from './other'\n\n   \n", HOOK));
        assert_eq!(above, plain, "a change outside the function keeps the hash");
        let spaced =
            hashes(&module("", HOOK).replace("hooks.after('notes/notes', 'create', ", "hooks.after(  'notes/notes',\n    'create',\n    "));
        assert_eq!(spaced, plain, "whitespace in the call around the function keeps the hash");
        let edited = hashes(&module("", &HOOK.replace("record.title", "record.title + '!'")));
        assert_ne!(edited, plain, "an edit of the body gives another hash");
    }

    /// The function of a declaration that the argument names has its own text; an import or a call gets no hash, nor does
    /// a module with no import of `hooks`.
    #[test]
    fn a_named_function_has_its_text_and_other_arguments_have_none() {
        let named = format!(
            "import {{ hooks, db }} from 'ferrobase:server'\nconst onCreate = {HOOK}\nhooks.after('notes/notes', 'create', onCreate)\n"
        );
        assert_eq!(hashes(&named), [after_hook_fingerprint(HOOK)]);
        let imported = "import { hooks } from 'ferrobase:server'\nimport { onCreate } from './other'\nhooks.after('notes/notes', 'create', onCreate)\n";
        assert_eq!(fingerprint_after_hooks(SourceType::ts(), imported), None);
        let no_import = format!("const hooks = {{ after() {{}} }}\nhooks.after('notes/notes', 'create', {HOOK})\n// ferrobase:server\n");
        assert_eq!(fingerprint_after_hooks(SourceType::ts(), &no_import), None);
    }

    /// The other names of `hooks`: an alias and a namespace. No line is added, and the module still parses.
    #[test]
    fn an_alias_and_a_namespace_are_hooks_too_and_no_line_is_added() {
        let alias = format!("import {{ hooks as h, db }} from 'ferrobase:server'\nh.after('notes/notes', 'create', {HOOK})\n");
        assert_eq!(hashes(&alias).len(), 1);
        let namespace = format!(
            "import * as server from 'ferrobase:server'\nconst db = server.db\nserver.hooks.after('notes/notes', 'create', {HOOK},)\n"
        );
        let text = fingerprint_after_hooks(SourceType::ts(), &namespace).unwrap_or_default();
        assert_eq!(text.lines().count(), namespace.lines().count());
        assert!(text.contains(&format!("{HOOK}, \"{}\",)", after_hook_fingerprint(HOOK))), "{text}");
        let allocator = oxc::allocator::Allocator::default();
        assert!(oxc::parser::Parser::new(&allocator, &text, SourceType::ts()).parse().diagnostics.is_empty(), "{text}");
    }
}
