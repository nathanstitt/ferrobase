//! The member check of spec 14.4.4 (rulings 11 and 12): each member that a module uses of an optional import (`x.a`,
//! `x?.a`, `<x.A />`), and of an `import * as` of a peer entry, must be an export of the entry. Rolldown gives only a
//! warning for such a member (`IMPORT_IS_UNDEFINED`), and none at all in the run with shims, so each build checks it
//! itself, from the export list of the entry that this module reads with the build's own Oxc parse.
//!
//! The list holds the names of declarations, `export { … }`, `export { … } from`, `export default`, `export * as n from`
//! and the names that `export * from '<relative>'` brings from a file inside the package (the walk reads at most
//! [`MAX_FILES`] files for one entry, each once). A type-only export is no name. A bare `export *` (an npm module or
//! another package), CommonJS exports, a file that does not parse and a walk over the limit make the list unknown, and
//! the members of such an entry are not checked (owner item 4).
use std::{
    collections::{BTreeSet, HashMap},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError},
};

use oxc::{
    allocator::Allocator,
    ast::ast::{Declaration, ExportDefaultDeclarationKind, ModuleDeclaration, ModuleExportName},
    parser::Parser,
    semantic::SemanticBuilder,
};

use super::optional::MemberUse;
use crate::error::BuildError;
use crate::sources::in_package_source;

/// The most files that the walk of one entry reads, the entry included.
pub(crate) const MAX_FILES: usize = 64;

/// The export names of an entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ExportList {
    /// Each name that the entry exports (`default` too).
    Known(BTreeSet<String>),
    /// The build cannot know the names: no member of the entry is checked.
    Unknown,
}

/// The export list of an entry, and the canonical files that the walk read for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Walked {
    pub(crate) list: ExportList,
    pub(crate) files: BTreeSet<PathBuf>,
}

/// The member check of one build plugin: the members that each module uses of its imports by npm name (from the
/// `transform` hook, which runs before the module's imports resolve), and the export list of each entry that the check
/// read. Hooks run in parallel, so both are behind a lock.
#[derive(Debug)]
pub(crate) struct MemberCheck {
    /// The resolve extensions of the build, for a relative `export *`.
    extensions: Vec<String>,
    /// The member uses of each module, by module id.
    uses: Mutex<HashMap<String, Vec<MemberUse>>>,
    /// The export list of each canonical entry file.
    lists: Mutex<HashMap<PathBuf, Arc<Walked>>>,
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl MemberCheck {
    /// The check of a build that resolves a relative `export *` with `extensions`.
    pub(crate) fn new<S: AsRef<str>>(extensions: &[S]) -> Self {
        Self {
            extensions: extensions.iter().map(|extension| extension.as_ref().to_string()).collect(),
            uses: Mutex::default(),
            lists: Mutex::default(),
        }
    }

    /// The `transform` hook read the module `id` (again): `members` are its member uses now, and each export list that
    /// read its file is dropped, so that a dev build reads a changed file again.
    pub(crate) fn transformed(&self, id: &str, members: Vec<MemberUse>) {
        {
            let mut uses = lock(&self.uses);
            if members.is_empty() {
                uses.remove(id);
            } else {
                uses.insert(id.to_string(), members);
            }
        }
        let mut lists = lock(&self.lists);
        if lists.is_empty() {
            return;
        }
        let file = Path::new(crate::web::split_query(id).0);
        let canonical = file.canonicalize().unwrap_or_else(|_| file.to_path_buf());
        lists.retain(|_, walked| !walked.files.contains(&canonical));
    }

    /// Each member that the module `importer` (`label` in an error) uses of its import `specifier` must be an export of
    /// the canonical entry file `entry` of the package `peer`, whose canonical directory is `package_dir`. An entry that
    /// is no script, or whose list is unknown, is not checked.
    ///
    /// # Errors
    ///
    /// `PackageExportMissing` for the first missing member, by its place.
    pub(crate) fn check(
        &self,
        importer: &str,
        specifier: &str,
        label: &str,
        peer: &str,
        entry: &Path,
        package_dir: &Path,
    ) -> Result<(), BuildError> {
        let mut used: Vec<MemberUse> =
            lock(&self.uses).get(importer).into_iter().flatten().filter(|used| used.specifier == specifier).cloned().collect();
        if used.is_empty() {
            return Ok(());
        }
        used.sort_by_key(|used| (used.line, used.column));
        let cached = lock(&self.lists).get(entry).cloned();
        let walked = match cached {
            Some(walked) => walked,
            None => {
                // The walk reads files, so it runs with no lock held; two hooks may both walk one entry, with one result.
                let walked = Arc::new(export_list(entry, package_dir, &self.extensions));
                lock(&self.lists).insert(entry.to_path_buf(), walked.clone());
                walked
            }
        };
        let ExportList::Known(names) = &walked.list else { return Ok(()) };
        match used.iter().find(|used| !names.contains(&used.member)) {
            Some(missing) => Err(super::member_missing(label, specifier, peer, missing)),
            None => Ok(()),
        }
    }
}

/// The export list of the canonical entry file `entry` of the package at the canonical directory `package_dir`. A
/// relative `export *` resolves with `extensions` (the resolve extensions of the build, platform files first) and must
/// lead to a file inside the package.
pub(crate) fn export_list(entry: &Path, package_dir: &Path, extensions: &[String]) -> Walked {
    let resolver = oxc_resolver::Resolver::new(oxc_resolver::ResolveOptions {
        extensions: extensions.to_vec(),
        // `tsc` maps `./x.js` to `./x.ts`, as the server build's own walk does.
        extension_alias: vec![(".js".to_string(), [".ts", ".tsx", ".js"].map(String::from).to_vec())],
        ..oxc_resolver::ResolveOptions::default()
    });
    let mut names = BTreeSet::new();
    let mut files = BTreeSet::new();
    // `(file, whether it is the entry)`: `default` comes only from the entry.
    let mut pending = vec![(entry.to_path_buf(), true)];
    while let Some((file, is_entry)) = pending.pop() {
        if !files.insert(file.clone()) {
            continue;
        }
        if files.len() > MAX_FILES {
            return Walked { list: ExportList::Unknown, files };
        }
        let Some(stars) = file_exports(&file, is_entry, &mut names) else {
            return Walked { list: ExportList::Unknown, files };
        };
        for specifier in stars {
            let next = (specifier.starts_with("./") || specifier.starts_with("../"))
                .then(|| file.parent().and_then(|dir| resolver.resolve(dir, &specifier).ok()))
                .flatten()
                .map(oxc_resolver::Resolution::into_path_buf)
                .filter(|next| in_package_source(package_dir, next));
            let Some(next) = next else {
                return Walked { list: ExportList::Unknown, files };
            };
            pending.push((next, false));
        }
    }
    Walked { list: ExportList::Known(names), files }
}

/// Adds the export names of the module `file` to `names` (`default` only for the entry), and returns the specifiers of
/// its `export * from`. `None`: the names cannot be known (no script, no parse, CommonJS, `export =`).
fn file_exports(file: &Path, is_entry: bool, names: &mut BTreeSet<String>) -> Option<Vec<String>> {
    let path = file.to_str()?;
    if !crate::web::is_script(path) {
        return None;
    }
    let source_type = crate::syntax::source_type(path)?;
    let code = std::fs::read_to_string(file).ok()?;
    let allocator = Allocator::default();
    let parsed = Parser::new(&allocator, &code, source_type).parse();
    if !parsed.diagnostics.is_empty() {
        return None;
    }
    let semantic = SemanticBuilder::new().build(&parsed.program).semantic;
    // A free `module` or `exports` is CommonJS: Rolldown then gives the module the names it finds at run time.
    if semantic.scoping().root_unresolved_references().keys().any(|name| name.as_str() == "module" || name.as_str() == "exports") {
        return None;
    }
    let mut add = |name: String| {
        if is_entry || name != "default" {
            names.insert(name);
        }
    };
    let mut stars = Vec::new();
    for statement in &parsed.program.body {
        let Some(declaration) = statement.as_module_declaration() else { continue };
        match declaration {
            ModuleDeclaration::ExportDeclaration(export) => declared(&export.declaration, &mut add),
            ModuleDeclaration::ExportNamedDeclaration(export) if !export.export_kind.is_type() => {
                export.specifiers.iter().filter(|item| !item.export_kind.is_type()).for_each(|item| add(export_name(&item.exported)));
            }
            ModuleDeclaration::ExportFromDeclaration(export) if !export.export_kind.is_type() => {
                export.specifiers.iter().filter(|item| !item.export_kind.is_type()).for_each(|item| add(export_name(&item.exported)));
            }
            ModuleDeclaration::ExportDefaultDeclaration(export)
                if !matches!(export.declaration, ExportDefaultDeclarationKind::TSInterfaceDeclaration(_)) =>
            {
                add("default".to_string());
            }
            ModuleDeclaration::ExportAllDeclaration(export) if !export.export_kind.is_type() => match &export.exported {
                Some(exported) => add(export_name(exported)),
                None => stars.push(export.source.value.as_str()?.to_string()),
            },
            ModuleDeclaration::TSExportAssignment(_) => return None,
            _ => {}
        }
    }
    Some(stars)
}

/// The names of an exported declaration that has a value at run time (no type, no `declare`).
fn declared(declaration: &Declaration<'_>, add: &mut impl FnMut(String)) {
    match declaration {
        Declaration::VariableDeclaration(variables) if !variables.declare => {
            for declarator in &variables.declarations {
                declarator.id.get_binding_identifiers().iter().for_each(|id| add(id.name.to_string()));
            }
        }
        Declaration::FunctionDeclaration(function) if !function.declare => function.id.iter().for_each(|id| add(id.name.to_string())),
        Declaration::ClassDeclaration(class) if !class.declare => class.id.iter().for_each(|id| add(id.name.to_string())),
        Declaration::TSEnumDeclaration(enumeration) if !enumeration.declare => add(enumeration.id.name.to_string()),
        Declaration::TSNamespaceDeclaration(namespace) if !namespace.declare => add(namespace.id.name.to_string()),
        Declaration::TSImportEqualsDeclaration(import) if !import.import_kind.is_type() => add(import.id.name.to_string()),
        _ => {}
    }
}

fn export_name(name: &ModuleExportName<'_>) -> String {
    name.name().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    const SOURCE: [&str; 5] = [".ts", ".tsx", ".mjs", ".js", ".json"];

    fn extensions() -> Vec<String> {
        SOURCE.map(String::from).to_vec()
    }

    fn write(dir: &Path, relative: &str, text: &str) {
        let file = dir.join(relative);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, text).unwrap();
    }

    fn names(list: &ExportList) -> BTreeSet<&str> {
        match list {
            ExportList::Known(names) => names.iter().map(String::as_str).collect(),
            ExportList::Unknown => panic!("an unknown list"),
        }
    }

    #[test]
    fn the_export_list_of_each_form() {
        let temp = ferrobase_testlog::private_tempdir();
        let dir = temp.path().canonicalize().unwrap();
        write(
            &dir,
            "api.ts",
            "const d = 1, e = 2\n\
             export const a = 1\n\
             export function b() {}\n\
             export class C {}\n\
             export { d, e as f }\n\
             export { g } from './g'\n\
             export default 1\n\
             export * as ns from './n'\n\
             export * from './more'\n\
             export type T = number\n\
             export interface I { x: number }\n\
             export type { d as td }\n\
             export { type e as te }\n\
             export declare const ambient: number\n\
             export type * from './types'\n",
        );
        write(&dir, "g.ts", "export const g = 1\n");
        write(&dir, "n.ts", "export const inner = 1\n");
        // A cycle: `more` re-exports itself. `default` never passes `export *`.
        write(&dir, "more.ts", "export const m = 1\nexport default 2\nexport * from './more'\n");
        write(&dir, "types.ts", "export type Hidden = 1\n");
        let walked = export_list(&dir.join("api.ts"), &dir, &extensions());
        assert_eq!(names(&walked.list), BTreeSet::from(["a", "b", "C", "d", "f", "g", "default", "ns", "m"]));
        assert_eq!(walked.files, BTreeSet::from([dir.join("api.ts"), dir.join("more.ts")]));

        // A platform file of a relative `export *` wins, as in the build.
        write(&dir, "p/index.ts", "export * from './impl'\n");
        write(&dir, "p/impl.ts", "export const plain = 1\n");
        write(&dir, "p/impl.web.ts", "export const web = 1\n");
        let web: Vec<String> = [".web.ts", ".ts"].map(String::from).to_vec();
        assert_eq!(names(&export_list(&dir.join("p/index.ts"), &dir, &web).list), BTreeSet::from(["web"]));

        // A chain of exactly the limit is known.
        for index in 0..MAX_FILES {
            let next = if index + 1 < MAX_FILES { format!("export * from './c{}'\n", index + 1) } else { String::new() };
            write(&dir, &format!("chain/c{index}.ts"), &format!("export const n{index} = 1\n{next}"));
        }
        assert_eq!(names(&export_list(&dir.join("chain/c0.ts"), &dir, &extensions()).list).len(), MAX_FILES);
    }

    #[test]
    fn an_unknown_list() {
        let temp = ferrobase_testlog::private_tempdir();
        let dir = temp.path().canonicalize().unwrap();
        write(&dir, "cjs.js", "module.exports = {}\n");
        write(&dir, "exports.js", "exports.a = 1\n");
        write(&dir, "bare.ts", "export const a = 1\nexport * from 'left-pad'\n");
        write(&dir, "peer.ts", "export * from '@t/other/x'\n");
        write(&dir, "assign.ts", "const a = 1\nexport = a\n");
        write(&dir, "broken.ts", "export const = \n");
        for index in 0..=MAX_FILES {
            write(&dir, &format!("chain/c{index}.ts"), &format!("export const n{index} = 1\nexport * from './c{}'\n", index + 1));
        }
        // A relative `export *` that leaves the package.
        let outside = ferrobase_testlog::private_tempdir();
        let outside = outside.path().canonicalize().unwrap();
        write(&outside, "x.ts", "export const x = 1\n");
        write(&dir, "pkg/out.ts", &format!("export * from '{}'\n", pathdiff(&dir.join("pkg"), &outside.join("x"))));
        for entry in ["cjs.js", "exports.js", "bare.ts", "peer.ts", "assign.ts", "broken.ts", "chain/c0.ts"] {
            assert_eq!(export_list(&dir.join(entry), &dir, &extensions()).list, ExportList::Unknown, "{entry}");
        }
        let pkg = dir.join("pkg");
        assert_eq!(export_list(&pkg.join("out.ts"), &pkg, &extensions()).list, ExportList::Unknown, "out.ts");
    }

    /// The relative path from the directory `from` to `to`, with `./` or `../` first.
    fn pathdiff(from: &Path, to: &Path) -> String {
        let common = from.ancestors().find(|ancestor| to.starts_with(ancestor)).unwrap();
        let ups = from.strip_prefix(common).unwrap().components().count();
        let rest = to.strip_prefix(common).unwrap().display().to_string();
        if ups == 0 { format!("./{rest}") } else { format!("{}{rest}", "../".repeat(ups)) }
    }
}
