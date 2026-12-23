//! The importer of a missing export in a run with shims.
//!
//! The dev build always shims a missing export, and Rolldown then reports it only as `SHIMMED_EXPORT`, which names
//! the exporter and the name, never the importer (fact U4). `ferrobase build` reports the same input as `MISSING_EXPORT`
//! at the importer, or as `IMPORT_IS_UNDEFINED` at a member of a namespace. This module walks the engine's graph from
//! each shim and makes the diagnostics that `ferrobase build` gives, with Rolldown's own constructors, so that the
//! code, the message, the file, the line and the column are the same. From a module `m` that lacks the name `n`:
//!
//! - `import { n }`, `import { n as other }`, `import { 'n' as other }` and a default import (`n` is `default`) of
//!   `m`: `MISSING_EXPORT` at the imported name.
//! - `export { n as e } from m`: `MISSING_EXPORT` at `n`, and the walk goes on: the re-exporter lacks `e`.
//! - `export * from m`: no diagnostic there; the walk goes on, because the module lacks `n` too, unless it has an
//!   export `n` of its own. `default` never passes `export *`.
//! - `import * as ns from m` and `ns.n` or `ns['n']`: `IMPORT_IS_UNDEFINED` at the member expression. A member is
//!   one of the namespace binding: Oxc's scope analysis resolves each reference, so a parameter `ns` is no member.
//! - `export * as ns from m`: the walk goes on to the importers of `ns` of the re-exporter, and their members `n`.
//! - A type-only import is removed before the link, so it has no shim.
//!
//! A member of an import by npm name whose exporter is a file of another package than the importer is the error of the
//! member check, `package_export_missing`, not `IMPORT_IS_UNDEFINED` (ruling 12 of plan package-imports): a later edit of
//! a peer's file that removes a member reaches its importer this way, as the dev build does not resolve the importer's
//! imports again.
//!
//! Never a silent pass, by construction: each shim of Rolldown is a root of the walk, and a root from which the walk
//! makes no diagnostic is itself a diagnostic (see [`Explained`]). So each shim gives one diagnostic or more.
use std::{
    collections::{BTreeSet, HashMap},
    path::Path,
    sync::Arc,
};

use oxc::{
    allocator::Allocator,
    ast::ast::{
        ComputedMemberExpression, Declaration, ExportDefaultDeclarationKind, Expression, ImportDeclarationSpecifier, ModuleDeclaration,
        StaticMemberExpression,
    },
    ast_visit::{Visit, walk},
    parser::Parser,
    semantic::{Scoping, SemanticBuilder, SymbolId},
    span::{GetSpan, Span},
};
use rolldown_error::BuildDiagnostic;
use rolldown_utils::stabilize_id::stabilize_id;

use crate::client_packages::ClientOwners;
use crate::diagnostic::Diagnostic;
use crate::package_imports::{PackageImports, optional::MemberUse};
use crate::web::{is_app_code, split_query};

/// What the search reads of the engine's graph.
pub(crate) trait Graph {
    /// The ids of the modules that import the module `id`; `None` when the graph has no such module.
    fn importers(&self, id: &str) -> Option<Vec<String>>;
    /// The text of the module `id` as Rolldown parsed it (after the plugins' `transform`).
    fn code(&self, id: &str) -> Option<String>;
    /// The module id that `specifier` of the module `importer` resolved to.
    fn resolved(&self, importer: &str, specifier: &str) -> Option<String>;
}

/// How a module imports from a specifier.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Kind {
    /// `import { imported as local }` (also `imported` alone), or a default import (`default`).
    Named { imported: String, local: Option<SymbolId> },
    /// `export { local as exported } from`.
    ReExport { local: String, exported: String },
    /// `export * from`.
    Star,
    /// `import * as local`.
    Namespace(Option<SymbolId>),
    /// `export * as exported from`.
    NamespaceReExport(String),
}

#[derive(Debug, Clone)]
struct Import {
    specifier: String,
    kind: Kind,
    span: Span,
}

/// What a module imports, its own export names, and its member expressions on a binding (`ns.name`, `ns['name']`).
#[derive(Debug, Default)]
struct Facts {
    imports: Vec<Import>,
    /// The names that the module exports by a declaration, a list or a re-export of a name (not by `export *`).
    exports: BTreeSet<String>,
    /// `(binding, property, span of the member expression)`.
    members: Vec<(SymbolId, String, Span)>,
}

struct Members<'s> {
    scoping: &'s Scoping,
    found: Vec<(SymbolId, String, Span)>,
}

impl Members<'_> {
    fn symbol(&self, object: &Expression<'_>) -> Option<SymbolId> {
        let Expression::Identifier(identifier) = object else { return None };
        identifier.reference_id.get().and_then(|reference| self.scoping.get_reference(reference).symbol_id())
    }
}

impl<'a> Visit<'a> for Members<'_> {
    fn visit_static_member_expression(&mut self, it: &StaticMemberExpression<'a>) {
        if let Some(symbol) = self.symbol(&it.object) {
            self.found.push((symbol, it.property.name.to_string(), it.span));
        }
        walk::walk_static_member_expression(self, it);
    }

    fn visit_computed_member_expression(&mut self, it: &ComputedMemberExpression<'a>) {
        if let (Some(symbol), Expression::StringLiteral(property)) = (self.symbol(&it.object), &it.expression)
            && let Some(name) = property.value.as_str()
        {
            self.found.push((symbol, name.to_string(), it.span));
        }
        walk::walk_computed_member_expression(self, it);
    }
}

/// The facts of the module text `code` of the file `id`; none when it does not parse.
fn parse(id: &str, code: &str) -> Facts {
    let Some(source_type) = crate::syntax::source_type(split_query(id).0) else { return Facts::default() };
    let allocator = Allocator::default();
    let parsed = Parser::new(&allocator, code, source_type).parse();
    if !parsed.diagnostics.is_empty() {
        return Facts::default();
    }
    let semantic = SemanticBuilder::new().build(&parsed.program).semantic;
    let mut facts = Facts::default();
    for statement in &parsed.program.body {
        let Some(declaration) = statement.as_module_declaration() else { continue };
        match declaration {
            ModuleDeclaration::ImportDeclaration(import) if !import.import_kind.is_type() => {
                let Some(specifier) = import.source.value.as_str() else { continue };
                for item in import.specifiers.iter().flatten() {
                    let (kind, span) = match item {
                        ImportDeclarationSpecifier::ImportSpecifier(named) if !named.import_kind.is_type() => (
                            Kind::Named { imported: named.imported.name().to_string(), local: named.local.symbol_id.get() },
                            named.imported.span(),
                        ),
                        ImportDeclarationSpecifier::ImportSpecifier(_) => continue,
                        ImportDeclarationSpecifier::ImportDefaultSpecifier(default) => {
                            (Kind::Named { imported: "default".into(), local: default.local.symbol_id.get() }, default.local.span)
                        }
                        ImportDeclarationSpecifier::ImportNamespaceSpecifier(namespace) => {
                            (Kind::Namespace(namespace.local.symbol_id.get()), namespace.local.span)
                        }
                    };
                    facts.imports.push(Import { specifier: specifier.to_string(), kind, span });
                }
            }
            ModuleDeclaration::ExportFromDeclaration(export) if !export.export_kind.is_type() => {
                let Some(specifier) = export.source.value.as_str() else { continue };
                for item in export.specifiers.iter().filter(|item| !item.export_kind.is_type()) {
                    let exported = item.exported.name().to_string();
                    facts.exports.insert(exported.clone());
                    facts.imports.push(Import {
                        specifier: specifier.to_string(),
                        kind: Kind::ReExport { local: item.local.name().to_string(), exported },
                        span: item.local.span(),
                    });
                }
            }
            ModuleDeclaration::ExportAllDeclaration(export) if !export.export_kind.is_type() => {
                let Some(specifier) = export.source.value.as_str() else { continue };
                let kind = match &export.exported {
                    Some(exported) => {
                        facts.exports.insert(exported.name().to_string());
                        Kind::NamespaceReExport(exported.name().to_string())
                    }
                    None => Kind::Star,
                };
                facts.imports.push(Import { specifier: specifier.to_string(), kind, span: export.span });
            }
            ModuleDeclaration::ExportNamedDeclaration(export) if !export.export_kind.is_type() => {
                facts.exports.extend(
                    export.specifiers.iter().filter(|item| !item.export_kind.is_type()).map(|item| item.exported.name().to_string()),
                );
            }
            ModuleDeclaration::ExportDeclaration(export) => match &export.declaration {
                Declaration::VariableDeclaration(variables) => {
                    for declarator in &variables.declarations {
                        facts.exports.extend(declarator.id.get_binding_identifiers().iter().map(|id| id.name.to_string()));
                    }
                }
                Declaration::FunctionDeclaration(function) => facts.exports.extend(function.id.iter().map(|id| id.name.to_string())),
                Declaration::ClassDeclaration(class) => facts.exports.extend(class.id.iter().map(|id| id.name.to_string())),
                Declaration::TSEnumDeclaration(enumeration) => {
                    facts.exports.insert(enumeration.id.name.to_string());
                }
                _ => {}
            },
            ModuleDeclaration::ExportDefaultDeclaration(export)
                if !matches!(export.declaration, ExportDefaultDeclarationKind::TSInterfaceDeclaration(_)) =>
            {
                facts.exports.insert("default".into());
            }
            _ => {}
        }
    }
    let mut members = Members { scoping: semantic.scoping(), found: Vec::new() };
    members.visit_program(&parsed.program);
    facts.members = members.found;
    facts
}

/// The facts of each module that the search read, by id, with the text that they come from.
#[derive(Default)]
pub(crate) struct Cache {
    modules: HashMap<String, (String, Arc<Facts>)>,
    /// The count of the parses since the start.
    pub(crate) parses: usize,
}

impl Cache {
    /// The count of the modules in the cache (for a measurement test).
    #[cfg(feature = "test-support")]
    pub(crate) fn len(&self) -> usize {
        self.modules.len()
    }

    fn facts(&mut self, id: &str, code: String) -> Arc<Facts> {
        if let Some((text, facts)) = self.modules.get(id)
            && *text == code
        {
            return facts.clone();
        }
        self.parses += 1;
        let facts = Arc::new(parse(id, &code));
        self.modules.insert(id.to_string(), (code, facts.clone()));
        facts
    }
}

/// What the search found for the shims of one task.
#[derive(Debug, Default)]
pub(crate) struct Explained {
    /// The diagnostics of `ferrobase build` (Rolldown's `MISSING_EXPORT` and `IMPORT_IS_UNDEFINED`).
    pub(crate) found: Vec<BuildDiagnostic>,
    /// The errors for a shim of app code from which the walk made no diagnostic: they name the exporter and the name.
    /// The walk does not read these forms, so a shim that only they explain comes here: a TypeScript
    /// `import x = require()`; a member of a namespace inside a namespace (`import * as s` and `s.ns.name`, where `ns`
    /// is `export * as ns`); and an import whose resolution the plugin did not record (another plugin resolved it).
    /// Also a shim whose exporter the graph does not hold.
    pub(crate) unexplained: Vec<Diagnostic>,
    /// The shims of library code from which the walk made no diagnostic: they stay Rolldown's `SHIMMED_EXPORT`.
    pub(crate) shims: Vec<(String, String)>,
    /// The members of an import by npm name that the entry of a peer no longer exports (ruling 12):
    /// `package_export_missing`, an error of the build.
    pub(crate) peer_missing: Vec<Diagnostic>,
}

/// One step of the walk.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Want {
    /// The module lacks the export `name`: its importers of that name are diagnostics.
    Missing { module: String, name: String },
    /// The export `export` of `module` is the namespace of `target`, which lacks `member`: its members are diagnostics.
    Member { module: String, export: String, member: String, target: String },
}

/// A member of a namespace that the walk found: `name` at `span` of the module `importer` (whose text is `code`), of
/// its import `specifier`.
struct Member<'a> {
    importer: &'a str,
    code: &'a str,
    span: Span,
    name: &'a str,
    specifier: &'a str,
}

impl Member<'_> {
    /// Ruling 12: the error of the member check (`package_export_missing`) when the import is by the npm name of a
    /// package of the map `imports` and the module `exporter`, which lacks the member, is a file of another package than
    /// the importer. A later edit of a peer's file reaches its importer this way, as the dev build does not resolve the
    /// importer's imports again. `None`: Rolldown's `IMPORT_IS_UNDEFINED`, as `ferrobase build` gives it.
    fn of_peer(&self, exporter: &str, owners: &ClientOwners, imports: &PackageImports) -> Option<Diagnostic> {
        let bare = self.specifier.strip_suffix(crate::package_imports::optional::QUERY).unwrap_or(self.specifier);
        if !crate::sources::package_name(bare).is_some_and(|npm| imports.names_package(npm)) {
            return None;
        }
        let canonical = |id: &str| Path::new(split_query(id).0).canonicalize().ok();
        let exporter_package = imports.owner_of(&canonical(exporter)?)?.package();
        let importer_file = canonical(self.importer)?;
        if imports.owner_of(&importer_file).is_some_and(|package| package.package().name == exporter_package.name) {
            return None;
        }
        let (line, column) = crate::env::position(self.code, self.span.start as usize);
        let used = MemberUse { binding: String::new(), specifier: self.specifier.to_string(), member: self.name.to_string(), line, column };
        let error =
            crate::package_imports::member_missing(&owners.file_label(&importer_file), self.specifier, &exporter_package.name, &used);
        error.diagnostics().into_iter().next()
    }
}

/// The diagnostics for `shims` (`(exporter id, name)`), from the graph of the app `app`. `imports` is the map of the
/// imports between packages of the build (ruling 12).
pub(crate) fn explain(
    shims: &[(String, String)],
    graph: &impl Graph,
    app: &Path,
    owners: &ClientOwners,
    imports: &PackageImports,
    cache: &mut Cache,
) -> Explained {
    let mut explained = Explained::default();
    let mut queue: Vec<(Want, usize)> = shims
        .iter()
        .enumerate()
        .map(|(root, (module, name))| (Want::Missing { module: module.clone(), name: name.clone() }, root))
        .collect();
    // The cycle guard: each step once for each root.
    let mut seen: BTreeSet<(Want, usize)> = BTreeSet::new();
    let mut places: BTreeSet<(String, u32)> = BTreeSet::new();
    let mut found_roots: BTreeSet<usize> = BTreeSet::new();
    let mut index = 0;
    while let Some((want, root)) = queue.get(index).cloned() {
        index += 1;
        if !seen.insert((want.clone(), root)) {
            continue;
        }
        let module = match &want {
            Want::Missing { module, .. } | Want::Member { module, .. } => module.clone(),
        };
        let mut importers = graph.importers(&module).unwrap_or_default();
        importers.sort();
        for importer in importers {
            let Some(code) = graph.code(&importer) else { continue };
            let facts = cache.facts(&importer, code.clone());
            for import in &facts.imports {
                if graph.resolved(&importer, &import.specifier).as_deref() != Some(module.as_str()) {
                    continue;
                }
                let mut push = |want: Want| queue.push((want, root));
                let diagnostic = match (&want, &import.kind) {
                    (Want::Missing { name, .. }, Kind::Named { imported, .. }) if imported == name => {
                        Some(missing_export(&importer, &module, name, &code, import.span, app))
                    }
                    (Want::Missing { name, .. }, Kind::ReExport { local, exported }) if local == name => {
                        push(Want::Missing { module: importer.clone(), name: exported.clone() });
                        Some(missing_export(&importer, &module, name, &code, import.span, app))
                    }
                    (Want::Missing { name, .. }, Kind::Star) if name != "default" && !facts.exports.contains(name) => {
                        push(Want::Missing { module: importer.clone(), name: name.clone() });
                        None
                    }
                    (Want::Missing { name, .. }, Kind::Namespace(Some(binding))) => {
                        for (_, _, span) in facts.members.iter().filter(|(symbol, property, _)| symbol == binding && property == name) {
                            if places.insert((importer.clone(), span.start)) {
                                let member = Member { importer: &importer, code: &code, span: *span, name, specifier: &import.specifier };
                                match member.of_peer(&module, owners, imports) {
                                    Some(error) => explained.peer_missing.push(error),
                                    None => explained.found.push(import_is_undefined(&importer, &code, *span, name, &module, app)),
                                }
                            }
                            found_roots.insert(root);
                        }
                        None
                    }
                    (Want::Missing { name, .. }, Kind::NamespaceReExport(exported)) => {
                        push(Want::Member {
                            module: importer.clone(),
                            export: exported.clone(),
                            member: name.clone(),
                            target: module.clone(),
                        });
                        None
                    }
                    (Want::Member { export, member, target, .. }, Kind::Named { imported, local: Some(binding) }) if imported == export => {
                        for (_, _, span) in facts.members.iter().filter(|(symbol, property, _)| symbol == binding && property == member) {
                            if places.insert((importer.clone(), span.start)) {
                                let used =
                                    Member { importer: &importer, code: &code, span: *span, name: member, specifier: &import.specifier };
                                match used.of_peer(target, owners, imports) {
                                    Some(error) => explained.peer_missing.push(error),
                                    None => explained.found.push(import_is_undefined(&importer, &code, *span, member, target, app)),
                                }
                            }
                            found_roots.insert(root);
                        }
                        None
                    }
                    (Want::Member { export, member, target, .. }, Kind::ReExport { local, exported }) if local == export => {
                        push(Want::Member {
                            module: importer.clone(),
                            export: exported.clone(),
                            member: member.clone(),
                            target: target.clone(),
                        });
                        None
                    }
                    (Want::Member { export, member, target, .. }, Kind::Star) if export != "default" && !facts.exports.contains(export) => {
                        push(Want::Member {
                            module: importer.clone(),
                            export: export.clone(),
                            member: member.clone(),
                            target: target.clone(),
                        });
                        None
                    }
                    _ => None,
                };
                if let Some(diagnostic) = diagnostic {
                    found_roots.insert(root);
                    if places.insert((importer.clone(), import.span.start)) {
                        explained.found.push(diagnostic);
                    }
                }
            }
        }
    }
    for (root, (exporter, name)) in shims.iter().enumerate() {
        if found_roots.contains(&root) {
            continue;
        }
        let stable_exporter = stabilize_id(exporter, app);
        if is_app_code(app, split_query(exporter).0) || owners.owns(exporter) {
            explained.unexplained.push(
                Diagnostic::new(
                    "missing_export",
                    format!("\"{name}\" is not exported by \"{stable_exporter}\"; the dev build found no import of it to name"),
                )
                .in_file(stable_exporter),
            );
        } else {
            explained.shims.push((exporter.clone(), name.clone()));
        }
    }
    explained
}

/// Rolldown's `MISSING_EXPORT`: `importer` (whose text is `code`) imports `name` of `exporter` at `span`.
fn missing_export(importer: &str, exporter: &str, name: &str, code: &str, span: Span, app: &Path) -> BuildDiagnostic {
    BuildDiagnostic::missing_export(
        importer.to_string(),
        stabilize_id(importer, app),
        exporter.to_string(),
        stabilize_id(exporter, app),
        code.into(),
        name.to_string(),
        span,
        None,
    )
}

/// Rolldown's `IMPORT_IS_UNDEFINED`: the member `name` at `span` of `importer` is of the namespace of `exporter`.
fn import_is_undefined(importer: &str, code: &str, span: Span, name: &str, exporter: &str, app: &Path) -> BuildDiagnostic {
    BuildDiagnostic::import_is_undefined(importer.into(), code.into(), span, name.into(), stabilize_id(exporter, app))
        .with_severity_warning()
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;

    /// A graph of four modules: `x` imports `nope` from `y` (resolved), and `w` imports from a specifier that the
    /// record does not hold. The text of `x` can change.
    struct Fake {
        x: RefCell<String>,
    }

    impl Fake {
        fn new() -> Self {
            Self { x: RefCell::new("import { nope } from './y'\nexport const x = nope\n".into()) }
        }
    }

    impl Graph for Fake {
        fn importers(&self, id: &str) -> Option<Vec<String>> {
            match id {
                "/app/lib/y.ts" => Some(vec!["/app/lib/x.ts".into()]),
                "/app/lib/v.ts" => Some(vec!["/app/lib/w.ts".into()]),
                _ => None,
            }
        }

        fn code(&self, id: &str) -> Option<String> {
            match id {
                "/app/lib/x.ts" => Some(self.x.borrow().clone()),
                "/app/lib/w.ts" => Some("import { gone } from './v'\nexport const w = gone\n".into()),
                _ => None,
            }
        }

        fn resolved(&self, importer: &str, specifier: &str) -> Option<String> {
            (importer == "/app/lib/x.ts" && specifier == "./y").then(|| "/app/lib/y.ts".into())
        }
    }

    fn found(explained: &Explained) -> Vec<Diagnostic> {
        explained.found.iter().map(|d| Diagnostic::from_rolldown(d, Path::new("/app"))).collect()
    }

    #[test]
    fn a_found_importer_gives_the_error_of_production() {
        let mut cache = Cache::default();
        let shims = [("/app/lib/y.ts".to_string(), "nope".to_string())];
        let explained = explain(&shims, &Fake::new(), Path::new("/app"), &ClientOwners::default(), &PackageImports::default(), &mut cache);
        assert_eq!(
            found(&explained),
            [Diagnostic::new("missing_export", "\"nope\" is not exported by \"lib/y.ts\", imported by \"lib/x.ts\".")
                .in_file("lib/x.ts")
                .at(1, 10)]
        );
        assert!(explained.unexplained.is_empty() && explained.shims.is_empty());
        // The same text is not parsed again.
        explain(&shims, &Fake::new(), Path::new("/app"), &ClientOwners::default(), &PackageImports::default(), &mut cache);
        assert_eq!(cache.parses, 1);
    }

    #[test]
    fn a_changed_text_is_parsed_again() {
        let mut cache = Cache::default();
        let graph = Fake::new();
        let shims = [("/app/lib/y.ts".to_string(), "nope".to_string())];
        assert_eq!(
            found(&explain(&shims, &graph, Path::new("/app"), &ClientOwners::default(), &PackageImports::default(), &mut cache)).len(),
            1
        );
        // The import moved to the second line: the place must follow the new text, not the cached facts.
        *graph.x.borrow_mut() = "export const before = 1\nimport { nope } from './y'\nexport const x = nope\n".into();
        let explained = explain(&shims, &graph, Path::new("/app"), &ClientOwners::default(), &PackageImports::default(), &mut cache);
        assert_eq!(found(&explained).iter().map(|d| (d.line, d.column)).collect::<Vec<_>>(), [(Some(2), Some(10))]);
        assert_eq!(cache.parses, 2);
    }

    #[test]
    fn a_shim_of_app_code_with_no_importer_found_is_an_error_that_names_the_exporter() {
        let shims = [("/app/lib/v.ts".to_string(), "gone".to_string()), ("/app/lib/none.ts".to_string(), "lost".to_string())];
        let explained =
            explain(&shims, &Fake::new(), Path::new("/app"), &ClientOwners::default(), &PackageImports::default(), &mut Cache::default());
        assert!(explained.found.is_empty());
        let files: Vec<(Option<&str>, &str)> = explained.unexplained.iter().map(|d| (d.file.as_deref(), d.code.as_str())).collect();
        assert_eq!(files, [(Some("lib/v.ts"), "missing_export"), (Some("lib/none.ts"), "missing_export")]);
    }

    #[test]
    fn a_shim_of_library_code_with_no_importer_found_stays_a_shim() {
        let shims = [("/app/node_modules/p/index.js".to_string(), "gone".to_string())];
        let explained =
            explain(&shims, &Fake::new(), Path::new("/app"), &ClientOwners::default(), &PackageImports::default(), &mut Cache::default());
        assert!(explained.found.is_empty() && explained.unexplained.is_empty());
        assert_eq!(explained.shims, shims);
    }

    #[test]
    fn the_parse_reads_each_form_and_skips_types() {
        let facts = parse(
            "/app/a.ts",
            "import d, { a, b as c, type T } from './m'\nimport type { U } from './m'\nimport * as ns from './n'\nexport { e as f } from './m'\nexport type { G } from './m'\nexport * from './s'\nexport * as all from './s'\nexport const own = 1\nns.k\nns['l']\nfunction g(ns: any) { return ns.z }\n",
        );
        let kinds: Vec<String> = facts
            .imports
            .iter()
            .map(|i| match &i.kind {
                Kind::Named { imported, .. } => format!("named {imported}"),
                Kind::ReExport { local, exported } => format!("re-export {local} as {exported}"),
                Kind::Star => "star".into(),
                Kind::Namespace(_) => "namespace".into(),
                Kind::NamespaceReExport(exported) => format!("namespace re-export {exported}"),
            })
            .collect();
        assert_eq!(kinds, ["named default", "named a", "named b", "namespace", "re-export e as f", "star", "namespace re-export all"]);
        assert_eq!(facts.exports, BTreeSet::from(["all".to_string(), "f".to_string(), "own".to_string()]));
        // The members of the namespace binding only: the parameter `ns` of `g` is another binding.
        let namespace = facts.imports.iter().find_map(|i| match i.kind {
            Kind::Namespace(symbol) => symbol,
            _ => None,
        });
        let members: Vec<&str> =
            facts.members.iter().filter(|(symbol, _, _)| Some(*symbol) == namespace).map(|(_, property, _)| property.as_str()).collect();
        assert_eq!(members, ["k", "l"]);
    }
}
