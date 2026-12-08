//! The importer of a missing export in a run with shims.
//!
//! The dev build always shims a missing export, and Rolldown then reports it only as `SHIMMED_EXPORT`, which names
//! the exporter and the name, never the importer (fact U4). `ferrobase build` reports the same input as `MISSING_EXPORT`
//! at the importer: an error when the importer is app code, a warning when it is library code. This module finds the
//! importers in the engine's graph and makes the diagnostics that `ferrobase build` gives, with Rolldown's own
//! constructors, so that the code, the message, the file, the line and the column are the same:
//!
//! - `import { name }`, `import { name as other }` and a default import (`name` is `default`): `MISSING_EXPORT` at
//!   the imported name.
//! - `export { name } from`: `MISSING_EXPORT` at the name, and the search goes on with the importers of the module
//!   that re-exports it (Rolldown follows the re-export to the exporter, so the shim names only the last module).
//! - `import * as ns` and `ns.name`: `IMPORT_IS_UNDEFINED`, a warning, at the member expression, as `ferrobase build`
//!   gives it.
//! - A type-only import is removed before the link, so it has no shim.
//!
//! A shim whose importer the search does not find stays a diagnostic, never a silent pass: see [`Explained`].
use std::{
    collections::{BTreeSet, HashMap},
    path::Path,
    sync::Arc,
};

use oxc::{
    allocator::Allocator,
    ast::ast::{Expression, ImportDeclarationSpecifier, ModuleDeclaration, StaticMemberExpression},
    ast_visit::{Visit, walk},
    parser::Parser,
    span::{GetSpan, Span},
};
use rolldown_error::BuildDiagnostic;
use rolldown_utils::stabilize_id::stabilize_id;

use crate::diagnostic::Diagnostic;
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
    /// `import { name }` (also `as`), or a default import (`default`).
    Named(String),
    /// `export { local as exported } from`.
    ReExport { local: String, exported: String },
    /// `import * as local`.
    Namespace(String),
}

#[derive(Debug, Clone)]
struct Import {
    specifier: String,
    kind: Kind,
    span: Span,
}

/// What a module imports, and its static member expressions on a name (`ns.name`).
#[derive(Debug, Default)]
struct Facts {
    imports: Vec<Import>,
    /// `(object, property, span of the member expression)`.
    members: Vec<(String, String, Span)>,
}

struct Members(Vec<(String, String, Span)>);

impl<'a> Visit<'a> for Members {
    fn visit_static_member_expression(&mut self, it: &StaticMemberExpression<'a>) {
        if let Expression::Identifier(object) = &it.object {
            self.0.push((object.name.to_string(), it.property.name.to_string(), it.span));
        }
        walk::walk_static_member_expression(self, it);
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
    let mut imports = Vec::new();
    for statement in &parsed.program.body {
        let Some(declaration) = statement.as_module_declaration() else { continue };
        match declaration {
            ModuleDeclaration::ImportDeclaration(import) if !import.import_kind.is_type() => {
                let Some(specifier) = import.source.value.as_str() else { continue };
                for item in import.specifiers.iter().flatten() {
                    let (kind, span) = match item {
                        ImportDeclarationSpecifier::ImportSpecifier(named) if !named.import_kind.is_type() => {
                            (Kind::Named(named.imported.name().to_string()), named.imported.span())
                        }
                        ImportDeclarationSpecifier::ImportSpecifier(_) => continue,
                        ImportDeclarationSpecifier::ImportDefaultSpecifier(default) => (Kind::Named("default".into()), default.local.span),
                        ImportDeclarationSpecifier::ImportNamespaceSpecifier(namespace) => {
                            (Kind::Namespace(namespace.local.name.to_string()), namespace.local.span)
                        }
                    };
                    imports.push(Import { specifier: specifier.to_string(), kind, span });
                }
            }
            ModuleDeclaration::ExportFromDeclaration(export) if !export.export_kind.is_type() => {
                let Some(specifier) = export.source.value.as_str() else { continue };
                for item in export.specifiers.iter().filter(|item| !item.export_kind.is_type()) {
                    imports.push(Import {
                        specifier: specifier.to_string(),
                        kind: Kind::ReExport { local: item.local.name().to_string(), exported: item.exported.name().to_string() },
                        span: item.local.span(),
                    });
                }
            }
            _ => {}
        }
    }
    let mut members = Members(Vec::new());
    members.visit_program(&parsed.program);
    Facts { imports, members: members.0 }
}

/// The facts of each module that the search read, by id, with the text that they come from.
#[derive(Default)]
pub(crate) struct Cache {
    modules: HashMap<String, (String, Arc<Facts>)>,
    /// The count of the parses since the start.
    pub(crate) parses: usize,
}

impl Cache {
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
    /// The errors for a shim of app code whose importer was not found: they name the exporter and the name. This
    /// happens when the import has a form that the search does not read (a TypeScript `import x = require()`), when
    /// the graph has no importer of the exporter, or when the record of the resolutions has no entry for the import
    /// (an import that another plugin resolved).
    pub(crate) unexplained: Vec<Diagnostic>,
    /// The shims of library code whose importer was not found: Rolldown's `SHIMMED_EXPORT` warnings.
    pub(crate) shims: Vec<(String, String)>,
}

/// The diagnostics for `shims` (`(exporter id, name)`), from the graph of the app `app`.
pub(crate) fn explain(shims: &[(String, String)], graph: &impl Graph, app: &Path, cache: &mut Cache) -> Explained {
    let mut explained = Explained::default();
    let mut queue: Vec<(String, String, bool)> = shims.iter().map(|(exporter, name)| (exporter.clone(), name.clone(), true)).collect();
    let mut seen: BTreeSet<(String, String)> = BTreeSet::new();
    let mut places: BTreeSet<(String, u32)> = BTreeSet::new();
    let mut index = 0;
    while let Some((exporter, name, from_shim)) = queue.get(index).cloned() {
        index += 1;
        if !seen.insert((exporter.clone(), name.clone())) {
            continue;
        }
        let stable_exporter = stabilize_id(&exporter, app);
        let mut found_one = false;
        let mut importers = graph.importers(&exporter).unwrap_or_default();
        importers.sort();
        for importer in importers {
            let Some(code) = graph.code(&importer) else { continue };
            let facts = cache.facts(&importer, code.clone());
            let stable_importer = stabilize_id(&importer, app);
            for import in &facts.imports {
                if graph.resolved(&importer, &import.specifier).as_deref() != Some(exporter.as_str()) {
                    continue;
                }
                match &import.kind {
                    Kind::Named(imported) if *imported == name => {}
                    Kind::ReExport { local, exported } if *local == name => {
                        queue.push((importer.clone(), exported.clone(), false));
                    }
                    Kind::Namespace(local) => {
                        for (_, _, span) in facts.members.iter().filter(|(object, property, _)| object == local && *property == name) {
                            found_one = true;
                            if places.insert((importer.clone(), span.start)) {
                                explained.found.push(
                                    BuildDiagnostic::import_is_undefined(
                                        importer.as_str().into(),
                                        code.clone().into(),
                                        *span,
                                        name.as_str().into(),
                                        stable_exporter.clone(),
                                    )
                                    .with_severity_warning(),
                                );
                            }
                        }
                        continue;
                    }
                    _ => continue,
                }
                found_one = true;
                if places.insert((importer.clone(), import.span.start)) {
                    explained.found.push(BuildDiagnostic::missing_export(
                        importer.clone(),
                        stable_importer.clone(),
                        exporter.clone(),
                        stable_exporter.clone(),
                        code.clone().into(),
                        name.clone(),
                        import.span,
                        None,
                    ));
                }
            }
        }
        if !found_one && from_shim {
            if is_app_code(app, split_query(&exporter).0) {
                explained.unexplained.push(
                    Diagnostic::new(
                        "missing_export",
                        format!("\"{name}\" is not exported by \"{stable_exporter}\"; the dev build found no import of it to name"),
                    )
                    .in_file(stable_exporter),
                );
            } else {
                explained.shims.push((exporter, name));
            }
        }
    }
    explained
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A graph of three modules: `x` imports `nope` from `y` (resolved), and `w` imports from a specifier that the
    /// record does not hold.
    struct Fake;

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
                "/app/lib/x.ts" => Some("import { nope } from './y'\nexport const x = nope\n".into()),
                "/app/lib/w.ts" => Some("import { gone } from './v'\nexport const w = gone\n".into()),
                _ => None,
            }
        }

        fn resolved(&self, importer: &str, specifier: &str) -> Option<String> {
            (importer == "/app/lib/x.ts" && specifier == "./y").then(|| "/app/lib/y.ts".into())
        }
    }

    #[test]
    fn a_found_importer_gives_the_error_of_production() {
        let mut cache = Cache::default();
        let explained = explain(&[("/app/lib/y.ts".into(), "nope".into())], &Fake, Path::new("/app"), &mut cache);
        let found: Vec<Diagnostic> = explained.found.iter().map(|d| Diagnostic::from_rolldown(d, Path::new("/app"))).collect();
        assert_eq!(
            found,
            [Diagnostic::new("missing_export", "\"nope\" is not exported by \"lib/y.ts\", imported by \"lib/x.ts\".")
                .in_file("lib/x.ts")
                .at(1, 10)]
        );
        assert!(explained.unexplained.is_empty() && explained.shims.is_empty());
        // The same text is not parsed again.
        explain(&[("/app/lib/y.ts".into(), "nope".into())], &Fake, Path::new("/app"), &mut cache);
        assert_eq!(cache.parses, 1);
    }

    #[test]
    fn a_shim_of_app_code_with_no_importer_found_is_an_error_that_names_the_exporter() {
        let shims = [("/app/lib/v.ts".to_string(), "gone".to_string()), ("/app/lib/none.ts".to_string(), "lost".to_string())];
        let explained = explain(&shims, &Fake, Path::new("/app"), &mut Cache::default());
        assert!(explained.found.is_empty());
        let files: Vec<(Option<&str>, &str)> = explained.unexplained.iter().map(|d| (d.file.as_deref(), d.code.as_str())).collect();
        assert_eq!(files, [(Some("lib/v.ts"), "missing_export"), (Some("lib/none.ts"), "missing_export")]);
    }

    #[test]
    fn a_shim_of_library_code_with_no_importer_found_stays_a_shim() {
        let shims = [("/app/node_modules/p/index.js".to_string(), "gone".to_string())];
        let explained = explain(&shims, &Fake, Path::new("/app"), &mut Cache::default());
        assert!(explained.found.is_empty() && explained.unexplained.is_empty());
        assert_eq!(explained.shims, shims);
    }

    #[test]
    fn the_parse_reads_each_form_and_skips_types() {
        let facts = parse(
            "/app/a.ts",
            "import d, { a, b as c, type T } from './m'\nimport type { U } from './m'\nimport * as ns from './n'\nexport { e as f } from './m'\nexport type { G } from './m'\nns.k\n",
        );
        let kinds: Vec<&Kind> = facts.imports.iter().map(|i| &i.kind).collect();
        assert_eq!(
            kinds,
            [
                &Kind::Named("default".into()),
                &Kind::Named("a".into()),
                &Kind::Named("b".into()),
                &Kind::Namespace("ns".into()),
                &Kind::ReExport { local: "e".into(), exported: "f".into() },
            ]
        );
        assert_eq!(facts.members.iter().map(|(o, p, _)| (o.as_str(), p.as_str())).collect::<Vec<_>>(), [("ns", "k")]);
    }
}
