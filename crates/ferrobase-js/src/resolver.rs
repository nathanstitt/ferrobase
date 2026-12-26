//! The module resolver of each runtime (plan 4a-2, ruling 3, and fact B8).
//!
//! QuickJS asks the resolver for each import of a module at the `Module::declare` of the importer, and for each `import()`
//! when it runs. This resolver permits only the imports of the graph that the bundle was built with:
//!
//! - `ferrobase:runtime` from an instance module `ferrobase:server/<p>`;
//! - `ferrobase:seed-clock` from `ferrobase:runtime` only (plan seed dates, ruling 11): the engine declares it before the
//!   runtime module, from the text that it embeds;
//! - `ferrobase:server`, and `ferrobase:server/<p>` of its own name, from the entry module of `p` (both give
//!   `ferrobase:server/<p>`), and the same from a chunk `server/<p>_<hash>.js` (a lazy `import()` of files of `p`);
//! - `./<file>` from a module of the bundle, when `server/<file>` is a chunk of the bundle.
//!
//! Each other import fails with a message that starts `import_refused:`. So no module of one package reaches the instance
//! of another package, and no module but an instance reaches the runtime module. A chunk that the bundle holds loads
//! when its first importer is declared: the loader serves the chunks of the bundle and nothing else.
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use ferrobase_data::PackageName;
use rquickjs::Ctx;
use rquickjs::loader::{ImportAttributes, Loader, Resolver};
use rquickjs::module::Declared;
use rquickjs::{Error, Module};

use crate::Bundle;
use crate::bundle::{INSTANCE_PREFIX, MODULE_DIRECTORY, RUNTIME_MODULE, file_name_ok, instance_of};
use crate::seed_clock::SEED_CLOCK_MODULE;

/// The prefix of the message of a refused import.
pub(crate) const REFUSED: &str = "import_refused:";

/// The longest import name that a refusal shows, in characters.
const MAX_SHOWN: usize = 96;

/// The names of a bundle that the resolver permits.
#[derive(Debug, Clone)]
pub(crate) struct ImportTable {
    /// The entry module of each package.
    entries: BTreeMap<String, PackageName>,
    /// The instance modules.
    instances: BTreeSet<String>,
    /// The code of each chunk, by module name.
    chunks: BTreeMap<String, String>,
}

impl ImportTable {
    /// The table of `bundle`.
    pub(crate) fn of(bundle: &Bundle) -> ImportTable {
        ImportTable {
            entries: bundle.packages.iter().map(|entry| (entry.entry.clone(), entry.package.clone())).collect(),
            instances: bundle.packages.iter().map(|entry| instance_of(&entry.package)).collect(),
            chunks: bundle.chunks().map(|chunk| (chunk.name.clone(), chunk.code.clone())).collect(),
        }
    }

    /// The module that the import `name` of the module `base` names, or the message of the refusal.
    pub(crate) fn resolve(&self, base: &str, name: &str) -> Result<String, String> {
        let allowed = if name == RUNTIME_MODULE {
            self.instances.contains(base).then(|| name.to_string())
        } else if name == SEED_CLOCK_MODULE {
            (base == RUNTIME_MODULE).then(|| name.to_string())
        } else if name == "ferrobase:server" {
            self.package_of(base).map(|package| instance_of(&package))
        } else if name.starts_with(INSTANCE_PREFIX) {
            self.package_of(base).map(|package| instance_of(&package)).filter(|own| own == name)
        } else {
            self.chunk_of(base, name)
        };
        allowed.ok_or_else(|| format!("{REFUSED} the module {} cannot import {}", shown(base), shown(name)))
    }

    /// The package whose instance the module `base` may import: the package of an entry module, or the package that a
    /// chunk of the bundle is named for (`server/<package>_<hash>.js`, a chunk that holds files of that package only; the
    /// build names it so, and no other chunk has a `_` after a package name).
    fn package_of(&self, base: &str) -> Option<PackageName> {
        if let Some(package) = self.entries.get(base) {
            return Some(package.clone());
        }
        let file = base.strip_prefix(MODULE_DIRECTORY)?;
        let (name, _) = file.split_once('_')?;
        self.chunks.contains_key(base).then(|| self.entries.values().find(|package| package.as_str() == name).cloned()).flatten()
    }

    /// `server/<file>` for the import `./<file>` of a module of the bundle, when it is a chunk.
    fn chunk_of(&self, base: &str, name: &str) -> Option<String> {
        let file = name.strip_prefix("./").filter(|file| file_name_ok(file))?;
        let chunk = format!("{MODULE_DIRECTORY}{file}");
        let from_the_bundle = self.entries.contains_key(base) || self.chunks.contains_key(base);
        (from_the_bundle && self.chunks.contains_key(&chunk)).then_some(chunk)
    }
}

/// A name of an import for a message: escaped, and cut.
fn shown(text: &str) -> String {
    let cut: String = text.chars().take(MAX_SHOWN).collect();
    let more = if cut.len() < text.len() { "..." } else { "" };
    format!("{cut:?}{more}")
}

/// The resolver of a runtime of the engine.
pub(crate) struct BundleResolver(Arc<ImportTable>, Arc<Refusals>);

impl Resolver for BundleResolver {
    fn resolve<'js>(
        &mut self,
        _ctx: &Ctx<'js>,
        base: &str,
        name: &str,
        _attributes: Option<ImportAttributes<'js>>,
    ) -> rquickjs::Result<String> {
        self.0.resolve(base, name).map_err(|message| {
            self.1.record(&message);
            Error::new_resolving_message(base, name, message)
        })
    }
}

/// The loader of a runtime of the engine: it declares a chunk of the bundle by its name, and refuses each other name
/// (the seed clock module, the runtime module, the instances and the entries are declared by the engine, in order).
pub(crate) struct ChunkLoader(Arc<ImportTable>, Arc<Refusals>, Arc<AtomicUsize>);

impl Loader for ChunkLoader {
    fn load<'js>(
        &mut self,
        ctx: &Ctx<'js>,
        name: &str,
        _attributes: Option<ImportAttributes<'js>>,
    ) -> rquickjs::Result<Module<'js, Declared>> {
        match self.0.chunks.get(name) {
            Some(code) => {
                let module = Module::declare(ctx.clone(), name, code.as_str())?;
                self.2.fetch_add(1, Ordering::SeqCst);
                Ok(module)
            }
            None => {
                let message = format!("{REFUSED} the loader has no module {}", shown(name));
                self.1.record(&message);
                Err(Error::new_loading_message(name, message))
            }
        }
    }
}

/// The resolver and the loader of a runtime for `table`, which the runtimes of a thread share, so that no runtime has a
/// copy of the text of the chunks. Each refusal they make goes to `refusals`, and each chunk that the loader declares
/// adds 1 to `declared`.
pub(crate) fn for_table(table: &Arc<ImportTable>, refusals: Arc<Refusals>, declared: Arc<AtomicUsize>) -> (BundleResolver, ChunkLoader) {
    (BundleResolver(table.clone(), refusals.clone()), ChunkLoader(table.clone(), refusals, declared))
}

/// The refusals that the resolver and the loader of a load made. A load error is an `ImportRefused` only when it holds the
/// text of one of them, so a user error that only looks like a refusal stays a bundle error. The record is a value of
/// Rust that the module code cannot write.
#[derive(Debug, Default)]
pub(crate) struct Refusals(Mutex<Vec<String>>);

impl Refusals {
    fn list(&self) -> MutexGuard<'_, Vec<String>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn record(&self, message: &str) {
        self.list().push(message.to_string());
    }

    /// Forgets the refusals of an earlier load.
    pub(crate) fn clear(&self) {
        self.list().clear();
    }

    /// True when `thrown` holds the text of a refusal that was made.
    pub(crate) fn hold(&self, thrown: &str) -> bool {
        self.list().iter().any(|message| thrown.contains(message.as_str()))
    }
}

#[cfg(test)]
mod tests {
    use ferrobase_data::{PackageAccess, PackageName};

    use super::ImportTable;
    use crate::bundle::RUNTIME_MODULE;
    use crate::seed_clock::SEED_CLOCK_MODULE;
    use crate::{Bundle, BundleModule, BundlePackage};

    fn name(text: &str) -> PackageName {
        PackageName::parse(text).unwrap()
    }

    fn table() -> ImportTable {
        let module = |name: &str| BundleModule { name: name.to_string(), code: String::new(), map: None };
        let entry = |package: &str| BundlePackage { package: name(package), entry: format!("server/{package}.js") };
        ImportTable::of(&Bundle {
            modules: vec![
                module("server/notes.js"),
                module("server/crm.js"),
                module("server/chunk-a.js"),
                module("server/chunk-b.js"),
                module("server/notes_h1.js"),
                module("server/chunk-a_b.js"),
                module("server/other_h1.js"),
            ],
            packages: vec![entry("notes"), entry("crm")],
            access: PackageAccess::new([(name("notes"), Default::default()), (name("crm"), Default::default())].into()),
            grants: ferrobase_data::PackageGrants::default(),
            build_id: String::new(),
            build: ferrobase_data::BuildIdentity::unknown(),
            step_modules: Default::default(),
            route_memory: Default::default(),
        })
    }

    /// The imports that the rules permit give the module that they name, and each twin of a refusal below is among them.
    #[test]
    fn the_permitted_imports_resolve() {
        let table = table();
        assert_eq!(table.resolve("ferrobase:server/notes", "ferrobase:runtime"), Ok("ferrobase:runtime".to_string()));
        assert_eq!(table.resolve("server/notes.js", "ferrobase:server"), Ok("ferrobase:server/notes".to_string()));
        assert_eq!(table.resolve("server/crm.js", "ferrobase:server"), Ok("ferrobase:server/crm".to_string()));
        assert_eq!(table.resolve("server/crm.js", "ferrobase:server/crm"), Ok("ferrobase:server/crm".to_string()));
        assert_eq!(table.resolve("server/notes.js", "./chunk-a.js"), Ok("server/chunk-a.js".to_string()));
        assert_eq!(table.resolve("server/chunk-a.js", "./chunk-b.js"), Ok("server/chunk-b.js".to_string()));
        // A chunk named `<package>_<hash>.js` holds files of that package: it gets the instance of that package.
        assert_eq!(table.resolve("server/notes_h1.js", "ferrobase:server"), Ok("ferrobase:server/notes".to_string()));
        assert_eq!(table.resolve("server/notes_h1.js", "ferrobase:server/notes"), Ok("ferrobase:server/notes".to_string()));
        assert_eq!(table.resolve("server/notes.js", "./notes_h1.js"), Ok("server/notes_h1.js".to_string()));
    }

    #[test]
    fn a_chunk_gets_only_the_instance_of_the_package_that_it_is_named_for() {
        let table = table();
        let refused = [
            ("server/notes_h1.js", "ferrobase:server/crm", "the instance of another package"),
            ("server/notes_h1.js", "ferrobase:runtime", "the runtime module"),
            ("server/chunk-a_b.js", "ferrobase:server", "a shared chunk, whose name holds a `_`"),
            ("server/other_h1.js", "ferrobase:server", "a chunk named for no package of the bundle"),
        ];
        for (base, name, why) in refused {
            let message = table.resolve(base, name).unwrap_err();
            assert!(message.starts_with("import_refused:"), "{why}: {message}");
        }
    }

    #[test]
    fn each_other_import_is_refused_with_the_base_and_the_name() {
        let table = table();
        let refused = [
            ("server/crm.js", "ferrobase:server/notes", "an instance of another package"),
            ("server/notes.js", "ferrobase:server/crm", "an instance of another package"),
            ("server/crm.js", "ferrobase:runtime", "the runtime module from an entry"),
            ("server/chunk-a.js", "ferrobase:runtime", "the runtime module from a chunk"),
            ("server/chunk-a.js", "ferrobase:server", "the server module from a chunk"),
            ("server/chunk-a.js", "ferrobase:server/notes", "an instance from a chunk"),
            ("ferrobase:server/notes", "ferrobase:server", "the server module from an instance"),
            ("server/notes.js", "./notes.js", "an entry by a relative name"),
            ("server/notes.js", "./crm.js", "an entry of another package"),
            ("server/notes.js", "./chunk-z.js", "a chunk that the bundle does not have"),
            ("server/notes.js", "./../chunk-a.js", "a name with a parent"),
            ("server/notes.js", "./sub/chunk-a.js", "a name in a directory"),
            ("server/notes.js", "server/chunk-a.js", "a name with no dot"),
            ("server/notes.js", "chunk-a.js", "a bare name"),
            ("server/notes.js", "node:fs", "a built-in"),
            ("server/notes.js", "ferrobase:other", "another ferrobase name"),
            ("eval", "./chunk-a.js", "a base that is no module of the bundle"),
            ("ferrobase:server/notes", "./chunk-a.js", "a relative name from an instance"),
        ];
        for (base, name, why) in refused {
            let message = table.resolve(base, name).unwrap_err();
            assert!(message.starts_with("import_refused:"), "{why}: {message}");
            assert!(message.contains(&format!("{base:?}")) && message.contains(&format!("{name:?}")), "{why}: {message}");
        }
    }

    /// Ruling 11 of the seed dates plan: only `ferrobase:runtime` imports `ferrobase:seed-clock`.
    #[test]
    fn only_the_runtime_module_imports_the_seed_clock() {
        let table = table();
        assert_eq!(table.resolve(RUNTIME_MODULE, SEED_CLOCK_MODULE), Ok(SEED_CLOCK_MODULE.to_string()));
        let refused = [
            ("server/notes.js", "an entry"),
            ("server/chunk-a.js", "a shared chunk"),
            ("server/notes_h1.js", "a chunk of a package"),
            ("ferrobase:server/notes", "an instance"),
            (SEED_CLOCK_MODULE, "the module itself"),
            ("eval", "a base that is no module of the bundle"),
        ];
        for (base, why) in refused {
            let message = table.resolve(base, SEED_CLOCK_MODULE).unwrap_err();
            assert!(message.starts_with("import_refused:"), "{why}: {message}");
        }
        // The runtime module imports nothing else: an instance, a chunk or the module itself.
        for name in ["ferrobase:server", "ferrobase:server/notes", "./chunk-a.js", RUNTIME_MODULE] {
            let message = table.resolve(RUNTIME_MODULE, name).unwrap_err();
            assert!(message.starts_with("import_refused:"), "{name}: {message}");
        }
    }

    #[test]
    fn a_long_name_is_cut_in_the_message() {
        let long = format!("./{}", "x".repeat(500));
        let message = table().resolve("server/notes.js", &long).unwrap_err();
        assert!(message.len() < 300, "{}", message.len());
        assert!(message.ends_with("..."));
    }
}
