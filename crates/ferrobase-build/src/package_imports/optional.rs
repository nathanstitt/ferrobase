//! The `?optional` import of a package (spec 14.4.4, rulings 10 and 18): the step of the `transform` hook of each build
//! that gives the default binding of `import x from '<npm name>/<entry>?optional'` its value before the import resolves.
//!
//! - The package is installed: the import becomes `import * as x from '<s>?optional'`, and each presence test of `x`
//!   becomes `true`, so that tree shaking keeps only the members in use (a presence test of a namespace keeps all its
//!   exports).
//! - The package is absent: the import becomes `const x = undefined;`, so nothing of the package is in the output.
//! - A type-only import of a package of the map (`import type …`, or an import whose names are all `type`) is blanked in
//!   each build: the server build keeps `import { type X } from '<s>'` as `import '<s>'` (ruling 18).
//!
//! Each use of `x` must be a member with a fixed name (`x.a`, `x?.a`, `<x.A />`) or a presence test; any other use is
//! `package_import_optional_use`. A `?optional` import that is not one default import is `package_import_optional_form`.
//! A use is found through Oxc's scope analysis, so a parameter or a variable with the name of the binding is no use.
//!
//! The members that a module uses of each `?optional` binding, and of each `import * as n from '<a package of the
//! map>/…'` (any other use of `n` is allowed), are returned for the member check (`super::exports_list`).
//!
//! No edit adds or removes a line: the positions of the lines that follow stay as they are (the `depfix` precedent).
use oxc::{
    allocator::Allocator,
    ast::{
        AstKind,
        ast::{
            ExportFromDeclaration, Expression, ImportDeclaration, ImportDeclarationSpecifier, ImportExpression, JSXMemberExpressionObject,
            ModuleDeclaration,
        },
    },
    ast_visit::{Visit, walk},
    parser::Parser,
    semantic::{AstNodes, NodeId, Scoping, SemanticBuilder, SymbolId},
    span::{GetSpan, SourceType, Span},
    syntax::operator::{LogicalOperator, UnaryOperator},
};

use crate::error::{BuildError, OptionalForm, OptionalUse};

/// The query of an optional import.
pub const QUERY: &str = "?optional";

/// A member of the binding of a `?optional` import that the code uses (`x.a`, `x?.a`, `<x.A />`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct MemberUse {
    /// The binding.
    pub(crate) binding: String,
    /// The import as written.
    pub(crate) specifier: String,
    /// The member name.
    pub(crate) member: String,
    /// The line of the use, from 1.
    pub(crate) line: usize,
    /// The column of the use, from 1.
    pub(crate) column: usize,
}

/// The module text after the step, and the members of each `?optional` binding that it uses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Rewritten {
    pub(crate) code: String,
    pub(crate) members: Vec<MemberUse>,
}

/// What the step asks the build about one import.
pub(crate) trait OptionalJudge {
    /// The `?optional` import `specifier` (with its query): `Some(Ok(true))` when its package is installed,
    /// `Some(Ok(false))` when it is absent, an error when the import rule refuses it. `None`: the map judges no such
    /// import, and the step leaves it to the resolve step.
    fn presence(&self, specifier: &str) -> Option<Result<bool, BuildError>>;
    /// Whether `npm` names a package of the map: an installed package, a `peerSources` entry or an entry of the shell's
    /// `optionalPackages`.
    fn names_package(&self, npm: &str) -> bool;
    /// Whether the import `specifier` names client code that this build refuses (plan wrong-side-imports, ruling 8): a
    /// fixed client module, or a relative path into a client-only folder. A type-only import or re-export of it is
    /// blanked, as no import.
    fn is_client_code(&self, specifier: &str) -> bool;
}

/// The step on the module text `code` (`label` in an error), read with `source_type`: the syntax that the build's
/// bundler reads the file with. `None`: nothing to change.
///
/// # Errors
///
/// The refusal of the import rule, `PackageImportOptionalForm` or `PackageImportOptionalUse`.
pub(crate) fn rewrite(
    source_type: SourceType,
    label: &str,
    code: &str,
    judge: &dyn OptionalJudge,
) -> Result<Option<Rewritten>, BuildError> {
    let allocator = Allocator::default();
    let parsed = Parser::new(&allocator, code, source_type).parse();
    // Rolldown parses the module again and reports the error itself.
    if let Some(diagnostic) = parsed.diagnostics.first() {
        // With no `?optional` import the bundler reports the syntax error itself. With one, the import must not reach the
        // resolve step unchecked, whatever the bundler then reads (fail closed).
        if !code.contains(QUERY) {
            return Ok(None);
        }
        return Err(BuildError::UnsupportedImport {
            importer: label.to_string(),
            import: QUERY.to_string(),
            reason: format!("the file does not parse ({}), so the build cannot check its ?optional imports", diagnostic.message),
        });
    }
    let semantic = SemanticBuilder::new().with_build_nodes(true).build(&parsed.program).semantic;
    let step = Step { label, code, judge };
    let mut edits: Vec<Edit> = Vec::new();
    let mut bindings: Vec<Binding> = Vec::new();
    for statement in &parsed.program.body {
        let Some(declaration) = statement.as_module_declaration() else { continue };
        match declaration {
            ModuleDeclaration::ImportDeclaration(import) => step.import(import, &mut edits, &mut bindings)?,
            ModuleDeclaration::ExportAllDeclaration(export) if !export.export_kind.is_type() => {
                let form = if export.exported.is_some() { "export * as" } else { "export *" };
                step.no_form(export.source.value.as_str(), export.source.span, form)?;
            }
            ModuleDeclaration::ExportFromDeclaration(export) => {
                let specifier = export.source.value.as_str();
                // Ruling 8: the step does not rely on the TypeScript step to remove a re-export whose names are all
                // `type` (that step keeps `import { type X } from 's'` as `import 's'`).
                if is_type_only_export(export) && specifier.is_some_and(|specifier| step.judge.is_client_code(specifier)) {
                    edits.push(step.blank(export.span, ""));
                } else if !export.export_kind.is_type() {
                    step.no_form(specifier, export.source.span, "export { … } from")?;
                }
            }
            _ => {}
        }
    }
    let mut dynamic = DynamicImports::default();
    dynamic.visit_program(&parsed.program);
    for (specifier, span) in dynamic.found {
        step.no_form(Some(specifier.as_str()), span, "import()")?;
    }
    let scoping = semantic.scoping();
    let nodes = semantic.nodes();
    let mut members = Vec::new();
    for binding in &bindings {
        step.uses(scoping, nodes, binding, &mut edits, &mut members)?;
    }
    if edits.is_empty() && members.is_empty() {
        return Ok(None);
    }
    edits.sort_by_key(|edit| std::cmp::Reverse(edit.start));
    let mut text = code.to_string();
    for edit in edits {
        text.replace_range(edit.start as usize..edit.end as usize, &edit.text);
    }
    Ok(Some(Rewritten { code: text, members }))
}

/// The `?optional` imports of the script `path` (its text `code`), as written, with the query, in the order of the file:
/// what `ferrobase types` declares (spec 14.4.6). A file that is no script or does not parse has none; the build reports
/// the error.
pub fn optional_specifiers(path: &str, code: &str) -> Vec<String> {
    let Some(source_type) = crate::syntax::source_type(path).filter(|_| code.contains(QUERY)) else { return Vec::new() };
    let allocator = Allocator::default();
    let parsed = Parser::new(&allocator, code, source_type).parse();
    if !parsed.diagnostics.is_empty() {
        return Vec::new();
    }
    let mut found = Vec::new();
    for statement in &parsed.program.body {
        // A specifier with a lone surrogate has no `&str`: it names no package.
        if let Some(ModuleDeclaration::ImportDeclaration(import)) = statement.as_module_declaration()
            && let Some(specifier) = import.source.value.as_str()
            && specifier.ends_with(QUERY)
        {
            found.push(specifier.to_string());
        }
    }
    found
}

/// One replacement of the text `start..end`.
struct Edit {
    start: u32,
    end: u32,
    text: String,
}

/// The default binding of a `?optional` import.
struct Binding {
    symbol: SymbolId,
    name: String,
    specifier: String,
    installed: bool,
    /// A `?optional` binding: each use must be a member or a presence test. Else the namespace of a plain import, whose
    /// members only are recorded.
    optional: bool,
}

/// How a reference uses a binding.
enum Use {
    /// A member with a fixed name.
    Member(String),
    /// A presence test.
    Presence,
    /// Any other use: the span of the expression that uses it.
    Other(Span),
}

struct Step<'s> {
    label: &'s str,
    code: &'s str,
    judge: &'s dyn OptionalJudge,
}

impl Step<'_> {
    /// The edits of one import declaration: the type-only drop, or the `?optional` rewrite.
    fn import(&self, import: &ImportDeclaration<'_>, edits: &mut Vec<Edit>, bindings: &mut Vec<Binding>) -> Result<(), BuildError> {
        let Some(specifier) = import.source.value.as_str() else { return Ok(()) };
        let bare = specifier.strip_suffix(QUERY).unwrap_or(specifier);
        if is_type_only(import) {
            if crate::sources::package_name(bare).is_some_and(|npm| self.judge.names_package(npm)) || self.judge.is_client_code(specifier) {
                edits.push(self.blank(import.span, ""));
            }
            return Ok(());
        }
        if !specifier.ends_with(QUERY) {
            // `import * as n from '<a package of the map>/…'`: its members are recorded for the member check, and any
            // other use of `n` is allowed.
            let namespace = import.specifiers.iter().flatten().find_map(|specifier| match specifier {
                ImportDeclarationSpecifier::ImportNamespaceSpecifier(namespace) => Some(namespace),
                _ => None,
            });
            if let Some(namespace) = namespace
                && crate::sources::package_name(specifier).is_some_and(|npm| self.judge.names_package(npm))
                && let Some(symbol) = namespace.local.symbol_id.get()
            {
                let name = namespace.local.name.to_string();
                bindings.push(Binding { symbol, name, specifier: specifier.to_string(), installed: true, optional: false });
            }
            return Ok(());
        }
        let Some(presence) = self.judge.presence(specifier) else { return Ok(()) };
        let installed = presence?;
        let default = match import.specifiers.as_ref().map(|specifiers| specifiers.as_slice()) {
            Some([ImportDeclarationSpecifier::ImportDefaultSpecifier(default)]) => default,
            other => return Err(self.form_error(specifier, import.source.span, form_of(other))),
        };
        // The semantic builder gives each binding a symbol; with none, the uses cannot be checked (fail closed).
        let Some(symbol) = default.local.symbol_id.get() else {
            return Err(BuildError::UnsupportedImport {
                importer: self.label.to_string(),
                import: specifier.to_string(),
                reason: "the build cannot follow the binding of this ?optional import".to_string(),
            });
        };
        let name = default.local.name.to_string();
        if installed {
            edits.push(Edit { start: default.local.span.start, end: default.local.span.end, text: format!("* as {name}") });
        } else {
            edits.push(self.blank(import.span, &format!("const {name} = undefined;")));
        }
        bindings.push(Binding { symbol, name, specifier: specifier.to_string(), installed, optional: true });
        Ok(())
    }

    /// The refusal of a `?optional` import `specifier` (at `span`) whose form allows no binding.
    fn no_form(&self, specifier: Option<&str>, span: Span, form: &str) -> Result<(), BuildError> {
        let Some(specifier) = specifier.filter(|specifier| specifier.ends_with(QUERY)) else { return Ok(()) };
        match self.judge.presence(specifier) {
            None => Ok(()),
            Some(Err(error)) => Err(error),
            Some(Ok(_)) => Err(self.form_error(specifier, span, form)),
        }
    }

    /// The text `with` in place of `span`, with the line breaks of `span`, so that no line moves.
    fn blank(&self, span: Span, with: &str) -> Edit {
        let breaks = "\n".repeat(span.source_text(self.code).matches('\n').count());
        Edit { start: span.start, end: span.end, text: format!("{with}{breaks}") }
    }

    fn form_error(&self, specifier: &str, span: Span, form: &str) -> BuildError {
        let (line, column) = crate::env::position(self.code, span.start as usize);
        BuildError::PackageImportOptionalForm(Box::new(OptionalForm {
            importer: self.label.to_string(),
            import: specifier.to_string(),
            line,
            column,
            form: form.to_string(),
        }))
    }

    /// The uses of `binding`: a member is recorded, a presence test of an installed package becomes `true`, any other
    /// use is refused. A use in a type (`typeof x` in an annotation) is no use: the TypeScript step removes it.
    fn uses(
        &self,
        scoping: &Scoping,
        nodes: &AstNodes<'_>,
        binding: &Binding,
        edits: &mut Vec<Edit>,
        members: &mut Vec<MemberUse>,
    ) -> Result<(), BuildError> {
        for &reference_id in scoping.get_resolved_reference_ids(binding.symbol) {
            let reference = scoping.get_reference(reference_id);
            let flags = reference.flags();
            if flags.is_type() || flags.is_value_as_type() {
                continue;
            }
            let node = reference.node_id();
            let span = nodes.kind(node).span();
            let found = if flags.is_write() || flags.is_member_write_target() {
                Use::Other(nodes.parent_kind(node).span())
            } else {
                classify(nodes, node, span)
            };
            let (line, column) = crate::env::position(self.code, span.start as usize);
            match found {
                Use::Member(member) => {
                    members.push(MemberUse { binding: binding.name.clone(), specifier: binding.specifier.clone(), member, line, column });
                }
                _ if !binding.optional => {}
                Use::Presence if binding.installed => edits.push(Edit { start: span.start, end: span.end, text: "true".into() }),
                Use::Presence => {}
                Use::Other(used) => {
                    return Err(BuildError::PackageImportOptionalUse(Box::new(OptionalUse {
                        importer: self.label.to_string(),
                        import: binding.specifier.clone(),
                        binding: binding.name.clone(),
                        line,
                        column,
                        form: shortened(used.source_text(self.code)),
                    })));
                }
            }
        }
        Ok(())
    }
}

/// Whether the re-export gives types only: `export type { … } from`, or named re-exports that are all `type`.
pub(crate) fn is_type_only_export(export: &ExportFromDeclaration<'_>) -> bool {
    export.export_kind.is_type()
        || (!export.specifiers.is_empty() && export.specifiers.iter().all(|specifier| specifier.export_kind.is_type()))
}

/// Whether the import declaration gives types only: `import type …`, or named imports that are all `type`.
pub(crate) fn is_type_only(import: &ImportDeclaration<'_>) -> bool {
    if import.import_kind.is_type() {
        return true;
    }
    match import.specifiers.as_ref().map(|specifiers| specifiers.as_slice()) {
        Some(specifiers) if !specifiers.is_empty() => specifiers
            .iter()
            .all(|specifier| matches!(specifier, ImportDeclarationSpecifier::ImportSpecifier(named) if named.import_kind.is_type())),
        _ => false,
    }
}

/// The form of a `?optional` import that is not one default import, in words.
fn form_of(specifiers: Option<&[ImportDeclarationSpecifier<'_>]>) -> &'static str {
    let specifiers = specifiers.unwrap_or_default();
    let has = |test: fn(&ImportDeclarationSpecifier<'_>) -> bool| specifiers.iter().any(test);
    if specifiers.is_empty() {
        "an import with no binding"
    } else if has(|specifier| matches!(specifier, ImportDeclarationSpecifier::ImportNamespaceSpecifier(_))) {
        "import * as"
    } else if has(|specifier| matches!(specifier, ImportDeclarationSpecifier::ImportDefaultSpecifier(_))) {
        "a default import with named imports"
    } else {
        "a named import"
    }
}

/// How the reference `node` (an identifier at `span`) uses its binding, by the expression around it (parentheses are
/// passed through).
fn classify(nodes: &AstNodes<'_>, node: NodeId, span: Span) -> Use {
    let mut child = span;
    let mut parent = nodes.parent_id(node);
    while let AstKind::ParenthesizedExpression(parenthesized) = nodes.kind(parent) {
        child = parenthesized.span;
        parent = nodes.parent_id(parent);
    }
    let is = |expression: &Expression<'_>| expression.span() == child;
    let kind = nodes.kind(parent);
    match kind {
        AstKind::StaticMemberExpression(member) if is(&member.object) => Use::Member(member.property.name.to_string()),
        AstKind::JSXMemberExpression(member) if matches!(&member.object, JSXMemberExpressionObject::IdentifierReference(object) if object.span == span) => {
            Use::Member(member.property.name.to_string())
        }
        AstKind::ConditionalExpression(conditional) if is(&conditional.test) => Use::Presence,
        AstKind::IfStatement(statement) if is(&statement.test) => Use::Presence,
        AstKind::WhileStatement(statement) if is(&statement.test) => Use::Presence,
        AstKind::DoWhileStatement(statement) if is(&statement.test) => Use::Presence,
        AstKind::ForStatement(statement) if statement.test.as_ref().is_some_and(is) => Use::Presence,
        AstKind::UnaryExpression(unary) if unary.operator == UnaryOperator::LogicalNot => Use::Presence,
        // Only `&&`: the value of `x || y` and `x ?? y` is `x` itself when it is present, not a boolean.
        AstKind::LogicalExpression(logical) if logical.operator == LogicalOperator::And && is(&logical.left) => Use::Presence,
        AstKind::BinaryExpression(binary) if binary.operator.is_equality() => {
            let other = if is(&binary.left) { &binary.right } else { &binary.left };
            if other.without_parentheses().is_null_or_undefined() { Use::Presence } else { Use::Other(binary.span) }
        }
        _ => Use::Other(kind.span()),
    }
}

/// `text` on one line, at most 60 characters.
fn shortened(text: &str) -> String {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if line.chars().count() <= 60 {
        return line;
    }
    let mut short: String = line.chars().take(59).collect();
    short.push('…');
    short
}

/// The `import('<string>')` expressions of a module, with the span of the string.
#[derive(Default)]
struct DynamicImports {
    found: Vec<(String, Span)>,
}

impl<'a> Visit<'a> for DynamicImports {
    fn visit_import_expression(&mut self, it: &ImportExpression<'a>) {
        match &it.source {
            Expression::StringLiteral(source) => {
                if let Some(value) = source.value.as_str() {
                    self.found.push((value.to_string(), source.span));
                }
            }
            Expression::TemplateLiteral(template) if template.expressions.is_empty() => {
                if let Some(value) = template.quasis.first().and_then(|quasi| quasi.value.cooked).and_then(oxc::str::JSStr::as_str) {
                    self.found.push((value.to_string(), template.span));
                }
            }
            _ => {}
        }
        walk::walk_import_expression(self, it);
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;

    /// `ferrobase types` reads the `?optional` imports of a file from its syntax: text in a string or a comment is none,
    /// and a file that does not parse has none (the build reports it).
    #[test]
    fn the_optional_specifiers_of_a_file() {
        let code = "// import x from '@t/no/a?optional'\nimport cal from '@t/cal/api?optional'\nimport { y } from '@t/notes/ui/a'\nimport z from '@t/z?optional'\nconst s = \"import q from '@t/q?optional'\"\n";
        assert_eq!(optional_specifiers("a/b.tsx", code), ["@t/cal/api?optional", "@t/z?optional"]);
        assert_eq!(optional_specifiers("a/b.ts", "import cal from '@t/cal/api'\n"), Vec::<String>::new());
        assert_eq!(optional_specifiers("a/b.ts", "import cal from '@t/cal/api?optional'\nconst = \n"), Vec::<String>::new());
        assert_eq!(optional_specifiers("a/b.css", "import cal from '@t/cal/api?optional'\n"), Vec::<String>::new());
    }

    const ID: SourceType = SourceType::tsx();
    const LABEL: &str = "packages/extra/routes/index.tsx";

    /// `@t/cal` is a package of the map; a `?optional` import of it is `installed`; `@t/gone` is refused.
    struct Judge {
        installed: bool,
    }

    impl OptionalJudge for Judge {
        fn presence(&self, specifier: &str) -> Option<Result<bool, BuildError>> {
            if specifier.starts_with("@t/gone/") {
                return Some(Err(BuildError::UnsupportedImport {
                    importer: LABEL.into(),
                    import: specifier.into(),
                    reason: "refused".into(),
                }));
            }
            specifier.starts_with("@t/cal/").then_some(Ok(self.installed))
        }

        fn names_package(&self, npm: &str) -> bool {
            npm == "@t/cal"
        }

        fn is_client_code(&self, specifier: &str) -> bool {
            specifier == "client-mod"
        }
    }

    const INSTALLED: Judge = Judge { installed: true };
    const ABSENT: Judge = Judge { installed: false };

    fn lines(text: &str) -> usize {
        text.matches('\n').count()
    }

    #[test]
    fn the_permitted_uses() {
        let code = "import x from '@t/cal/api?optional'\n\
            export const a = x ? x.a : 0\n\
            if (x) {}\n\
            export const n = !x\n\
            x && x.b()\n\
            export const u = x === undefined\n\
            export const v = x != null\n\
            export const c = x?.c\n\
            x?.d?.()\n\
            export const p = <x.Picker />\n\
            export const r = x ? <x.Row /> : null\n\
            export const s = <div>{x && <x.Cell a={1} />}</div>\n";
        let rewritten = rewrite(ID, LABEL, code, &INSTALLED).unwrap().expect("a rewrite");
        for text in ["import * as x from '@t/cal/api?optional'", "true ? x.a", "if (true)", "!true", "true ? <x.Row />", "{true && <x.Cell"]
        {
            assert!(rewritten.code.contains(text), "{text} is not in\n{}", rewritten.code);
        }
        let members: BTreeSet<&str> = rewritten.members.iter().map(|used| used.member.as_str()).collect();
        assert_eq!(members, BTreeSet::from(["a", "b", "c", "d", "Picker", "Row", "Cell"]));
        assert!(rewritten.members.iter().all(|used| used.binding == "x" && used.specifier == "@t/cal/api?optional"));
        let picker = rewritten.members.iter().find(|used| used.member == "Picker").unwrap();
        assert_eq!((picker.line, picker.column), (10, 19));
        assert_eq!(lines(&rewritten.code), lines(code));
    }

    #[test]
    fn a_type_only_import_is_dropped() {
        for import in ["import type { X } from '@t/cal/api'", "import { type X, type Y } from '@t/cal/api'"] {
            let code = format!("const before = 1\n{import}\nexport const after: X = before\n");
            let rewritten = rewrite(ID, LABEL, &code, &ABSENT).unwrap().expect("a rewrite");
            let lines: Vec<&str> = rewritten.code.lines().collect();
            assert_eq!(lines, ["const before = 1", "", "export const after: X = before"], "{import}");
        }
        for import in ["import { type X, y } from '@t/cal/api'", "import type { X } from 'left-pad'"] {
            let code = format!("{import}\nexport const after: X = 1\n");
            assert_eq!(rewrite(ID, LABEL, &code, &ABSENT).unwrap(), None, "{import}");
        }
    }

    /// Plan wrong-side-imports, ruling 8: each type-only form of client code is blanked, with its lines; a value form
    /// stays for the resolve step to refuse.
    #[test]
    fn a_type_only_form_of_client_code_is_blanked() {
        for form in [
            "import type { X } from 'client-mod'",
            "import { type X } from 'client-mod'",
            "export type { X } from 'client-mod'",
            "export { type X,\n    type Y } from 'client-mod'",
        ] {
            let code = format!("const before = 1\n{form}\nexport const after = before\n");
            let rewritten = rewrite(ID, LABEL, &code, &ABSENT).unwrap();
            let text = rewritten.map_or_default(|rewritten| rewritten.code);
            assert!(!text.contains("client-mod"), "{form}: {text:?}");
            assert_eq!(lines(&text), lines(&code), "{form}");
        }
        for form in ["import { X } from 'client-mod'", "export { X } from 'client-mod'", "export { type X, y } from 'client-mod'"] {
            let code = format!("{form}\nexport const after = 1\n");
            assert_eq!(rewrite(ID, LABEL, &code, &ABSENT).unwrap(), None, "{form}");
        }
    }

    #[test]
    fn each_other_use_is_refused() {
        let rows = [
            ("const { a } = x", 15),
            // The value of `x || y` and `x ?? y` is `x` itself, so neither is a presence test.
            ("x || 1", 1),
            ("x ?? 1", 1),
            ("const m = x || stub", 11),
            ("x[name]", 1),
            ("f(x)", 3),
            ("export { x }", 10),
            ("export default x", 16),
            ("x = 1", 1),
            ("x.a = 1", 1),
            ("typeof x", 8),
            ("`${x}`", 4),
            ("const y = cond ? x : 0", 18),
            ("x > 1", 1),
        ];
        for judge in [&INSTALLED, &ABSENT] {
            for (used, column) in rows {
                let code = format!("import x from '@t/cal/api?optional'\n{used}\n");
                let error = rewrite(ID, LABEL, &code, judge).expect_err(used);
                assert_eq!(error.code(), "package_import_optional_use", "{used}: {error}");
                let BuildError::PackageImportOptionalUse(found) = &error else { panic!("{error:?}") };
                assert_eq!((found.line, found.column, found.binding.as_str()), (2, column, "x"), "{used}");
                assert_eq!((found.importer.as_str(), found.import.as_str()), (LABEL, "@t/cal/api?optional"), "{used}");
                let diagnostic = &error.diagnostics()[0];
                assert_eq!(
                    (diagnostic.file.as_deref(), diagnostic.line, diagnostic.column),
                    (Some(LABEL), Some(2), Some(column)),
                    "{used}"
                );
            }
        }
    }

    #[test]
    fn each_other_form_is_refused() {
        let rows = [
            ("import { a } from '@t/cal/api?optional'", "a named import"),
            ("import * as x from '@t/cal/api?optional'", "import * as"),
            ("import x, { a } from '@t/cal/api?optional'", "a default import with named imports"),
            ("import '@t/cal/api?optional'", "an import with no binding"),
            ("export * from '@t/cal/api?optional'", "export *"),
            ("export * as n from '@t/cal/api?optional'", "export * as"),
            ("export { a } from '@t/cal/api?optional'", "export { … } from"),
            ("export const m = () => import('@t/cal/api?optional')", "import()"),
        ];
        for judge in [&INSTALLED, &ABSENT] {
            for (code, form) in rows {
                let error = rewrite(ID, LABEL, &format!("const a = 1\n{code}\n"), judge).expect_err(code);
                assert_eq!(error.code(), "package_import_optional_form", "{code}: {error}");
                let BuildError::PackageImportOptionalForm(found) = &error else { panic!("{error:?}") };
                assert_eq!((found.form.as_str(), found.line), (form, 2), "{code}");
                assert!(error.to_string().contains("@t/cal/api?optional"), "{error}");
            }
        }
    }

    #[test]
    fn a_shadowing_name_is_no_use() {
        let code = "import x from '@t/cal/api?optional'\nexport function f(x) { return x[0] }\nexport const g = () => { const x = [1]; return f(x) }\n";
        for judge in [&INSTALLED, &ABSENT] {
            let rewritten = rewrite(ID, LABEL, code, judge).unwrap().expect("a rewrite of the import");
            assert_eq!(rewritten.code.lines().skip(1).collect::<Vec<_>>(), code.lines().skip(1).collect::<Vec<_>>());
            assert!(rewritten.members.is_empty());
        }
    }

    #[test]
    fn absent_gives_undefined() {
        let code = "import x from '@t/cal/api?optional'\nexport const y = x ? x.a : 0\n";
        let rewritten = rewrite(ID, LABEL, code, &ABSENT).unwrap().expect("a rewrite");
        assert_eq!(rewritten.code, "const x = undefined;\nexport const y = x ? x.a : 0\n");
        assert!(!rewritten.code.contains("@t/cal"));
        let multi = "import x from\n    '@t/cal/api?optional';\nexport const y = x?.a\n";
        let rewritten = rewrite(ID, LABEL, multi, &ABSENT).unwrap().expect("a rewrite");
        assert_eq!(rewritten.code, "const x = undefined;\n\nexport const y = x?.a\n");
    }

    #[test]
    fn the_judge_decides_which_imports_are_the_step_s() {
        // No package of the map: left to the resolve step.
        let code = "import x from 'other/api?optional'\nexport const y = String(x)\n";
        assert_eq!(rewrite(ID, LABEL, code, &INSTALLED).unwrap(), None);
        // A refusal of the import rule stops the step.
        let code = "import x from '@t/gone/api?optional'\nexport const y = x?.a\n";
        let error = rewrite(ID, LABEL, code, &INSTALLED).unwrap_err();
        assert_eq!(error.code(), "unsupported_import");
        // A file with no `?optional` import and no type-only import of the map: nothing to change.
        assert_eq!(rewrite(ID, LABEL, "import { a } from '@t/cal/api'\nexport const b = a\n", &INSTALLED).unwrap(), None);
    }

    /// Spec 14.4.4, the member check: the members of an `import * as` of a package of the map are recorded, the text
    /// stays, and any other use of the namespace is allowed.
    #[test]
    fn the_members_of_a_namespace_import_are_recorded() {
        let code = "import * as n from '@t/cal/api'\nexport const a = n.a\nexport const all = String(n)\nexport const b = <n.B />\nexport const c = n?.c\n";
        let rewritten = rewrite(ID, LABEL, code, &INSTALLED).unwrap().expect("the members");
        assert_eq!(rewritten.code, code);
        let members: Vec<(&str, &str, usize)> =
            rewritten.members.iter().map(|used| (used.member.as_str(), used.specifier.as_str(), used.line)).collect();
        assert_eq!(members, [("a", "@t/cal/api", 2), ("B", "@t/cal/api", 4), ("c", "@t/cal/api", 5)]);
        // Not a package of the map, and a named import: nothing to record.
        assert_eq!(rewrite(ID, LABEL, "import * as n from 'left-pad'\nexport const a = n.a\n", &INSTALLED).unwrap(), None);
        assert_eq!(rewrite(ID, LABEL, "import { a } from '@t/cal/api'\nexport const b = a.x\n", &INSTALLED).unwrap(), None);
    }

    /// M2: a file with a `?optional` import that the step cannot parse is refused (no unchecked import gets through);
    /// with no `?optional` import, the bundler reports the syntax error itself.
    #[test]
    fn a_parse_failure_with_an_optional_import_is_an_error() {
        let code = "import x from '@t/cal/api?optional'\nexport const y = <x.Row />\n";
        let error = rewrite(SourceType::mjs(), LABEL, code, &INSTALLED).unwrap_err();
        assert_eq!(error.code(), "unsupported_import", "{error}");
        assert!(error.to_string().contains(LABEL), "{error}");
        assert_eq!(rewrite(SourceType::mjs(), LABEL, "export const y = <div />\n", &INSTALLED).unwrap(), None);
    }
}
