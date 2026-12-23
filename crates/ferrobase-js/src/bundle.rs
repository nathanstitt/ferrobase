//! The server bundle of a pool: one ES module for each package with server code, and the chunks that they share (plan
//! 4a-2, ruling 2). The names of the modules and of the instances of `ferrobase:server` are made here, from a
//! [`PackageName`], by two fixed functions: no text of server code and no request holds a package name.
use std::collections::{BTreeMap, BTreeSet};

use ferrobase_data::{BuildIdentity, PackageAccess, PackageGrants, PackageName};

use crate::LoadError;

/// The prefix of the name of each module of the bundle.
pub(crate) const MODULE_DIRECTORY: &str = "server/";

/// The prefix of the name of the instance of `ferrobase:server` of a package.
pub(crate) const INSTANCE_PREFIX: &str = "ferrobase:server/";

/// The name of the module of the runtime, which each instance imports and no module of a package can import.
pub(crate) const RUNTIME_MODULE: &str = "ferrobase:runtime";

/// One ES module of the server bundle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BundleModule {
    /// `server/<file>`, `<file>` of `[A-Za-z0-9_-]+\.js`: the name in each import, message and stack frame.
    pub name: String,
    /// The text of the module.
    pub code: String,
    /// Its source map; `None` for none.
    pub map: Option<String>,
}

/// The entry module of one package.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BundlePackage {
    /// The package.
    pub package: PackageName,
    /// The name of its module: `module_of(&package)`.
    pub entry: String,
}

/// The server bundle that a pool loads (ruling 2).
#[derive(Debug, Clone)]
pub struct Bundle {
    /// The modules: the entry of each package and the shared chunks.
    pub modules: Vec<BundleModule>,
    /// The packages with server code, in dependency order: the load order.
    pub packages: Vec<BundlePackage>,
    /// The set that the bundle was built for.
    pub access: PackageAccess,
    /// The capabilities that each package has (plan 4f, ruling 9). A swap may change them: they are not in `access`.
    pub grants: PackageGrants,
    /// The build id of the build that holds the bundle.
    pub build_id: String,
    /// The identity of the build that holds the bundle: the export `build` of `ferrobase:server`, the same value for each
    /// package of the bundle.
    pub build: BuildIdentity,
    /// The standalone module of each data step that has a `down`, by the key of the step (`<package>/<file stem>`; plan 4c,
    /// ruling 32). A pool keeps them with the generation; the migration ledger stores them. The runtimes of the bundle do
    /// not load them.
    pub step_modules: BTreeMap<String, String>,
    /// The memory limit in bytes of the call of each route and `rpc.define` function of a package whose manifest gives
    /// `routeMemoryMb`. A package
    /// that is not here has the memory of a call of a shared thread. The pool cuts each value to
    /// `PoolSettings::call_memory_max_bytes` (ruling 16 of plan user-sql-read).
    pub route_memory: BTreeMap<PackageName, usize>,
}

impl Bundle {
    /// The bundle of an app with no server code.
    #[must_use]
    pub fn empty() -> Bundle {
        Bundle {
            modules: Vec::new(),
            packages: Vec::new(),
            access: PackageAccess::default(),
            grants: PackageGrants::default(),
            build_id: String::new(),
            build: BuildIdentity::unknown(),
            step_modules: BTreeMap::new(),
            route_memory: BTreeMap::new(),
        }
    }

    /// One package `package` whose entry is `code`, with no peers. The one package gets each capability: use it only for
    /// the app's own code (tests, a stored step, the empty core bundle).
    #[must_use]
    pub fn single(package: PackageName, code: impl Into<String>, map: Option<String>, build_id: impl Into<String>) -> Bundle {
        let entry = module_of(&package);
        Bundle {
            modules: vec![BundleModule { name: entry.clone(), code: code.into(), map }],
            packages: vec![BundlePackage { package: package.clone(), entry }],
            grants: PackageGrants::app_code([package.clone()]),
            access: PackageAccess::single(package),
            build_id: build_id.into(),
            build: BuildIdentity::unknown(),
            step_modules: BTreeMap::new(),
            route_memory: BTreeMap::new(),
        }
    }

    /// Checks the names: each module name has the form, no name twice, each package once, its entry is a module named
    /// `module_of(package)`, and each package of `packages` is installed in `access`.
    ///
    /// # Errors
    /// `LoadError::Glue` with the name.
    pub fn check(&self) -> Result<(), LoadError> {
        let mut names = BTreeSet::new();
        for module in &self.modules {
            if !module_name_ok(&module.name) {
                return Err(glue(format!("the module name {:?} is not server/<file>.js", module.name)));
            }
            if !names.insert(module.name.as_str()) {
                return Err(glue(format!("the module {:?} is in the bundle twice", module.name)));
            }
        }
        let mut seen = BTreeSet::new();
        for entry in &self.packages {
            if !seen.insert(&entry.package) {
                return Err(glue(format!("the package {} is in the bundle twice", entry.package)));
            }
            if entry.entry != module_of(&entry.package) {
                return Err(glue(format!(
                    "the entry {:?} of the package {} is not {:?}",
                    entry.entry,
                    entry.package,
                    module_of(&entry.package)
                )));
            }
            if !names.contains(entry.entry.as_str()) {
                return Err(glue(format!("the entry module {:?} of the package {} is not in the bundle", entry.entry, entry.package)));
            }
            if !self.access.is_installed(entry.package.as_str()) {
                return Err(glue(format!("the package {} of the bundle is not installed", entry.package)));
            }
        }
        Ok(())
    }

    /// The modules that are no entry: the chunks that the packages share.
    pub(crate) fn chunks(&self) -> impl Iterator<Item = &BundleModule> {
        self.modules.iter().filter(|module| !self.packages.iter().any(|entry| entry.entry == module.name))
    }
}

fn glue(message: String) -> LoadError {
    LoadError::Glue(message)
}

/// True when `name` is `server/<file>` with `<file>` of `[A-Za-z0-9_-]+\.js`.
pub(crate) fn module_name_ok(name: &str) -> bool {
    name.strip_prefix(MODULE_DIRECTORY).is_some_and(file_name_ok)
}

/// True when `file` is `[A-Za-z0-9_-]+\.js`.
pub(crate) fn file_name_ok(file: &str) -> bool {
    file.strip_suffix(".js")
        .is_some_and(|stem| !stem.is_empty() && stem.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-'))
}

/// `server/<package>.js`: the name of the entry module of `package`.
#[must_use]
pub fn module_of(package: &PackageName) -> String {
    format!("{MODULE_DIRECTORY}{package}.js")
}

/// `ferrobase:server/<package>`: the name of the instance of `ferrobase:server` of `package`.
#[must_use]
pub fn instance_of(package: &PackageName) -> String {
    format!("{INSTANCE_PREFIX}{package}")
}

#[cfg(test)]
mod tests {
    use super::{Bundle, BundleModule, BundlePackage, instance_of, module_of};
    use crate::LoadError;
    use ferrobase_data::{PackageAccess, PackageGrants, PackageName};

    fn name(text: &str) -> PackageName {
        PackageName::parse(text).unwrap()
    }

    fn module(name: &str) -> BundleModule {
        BundleModule { name: name.to_string(), code: String::new(), map: None }
    }

    fn two() -> Bundle {
        Bundle {
            modules: vec![module("server/notes.js"), module("server/crm.js"), module("server/chunk-a.js")],
            packages: vec![
                BundlePackage { package: name("notes"), entry: "server/notes.js".to_string() },
                BundlePackage { package: name("crm"), entry: "server/crm.js".to_string() },
            ],
            access: PackageAccess::new([(name("notes"), Default::default()), (name("crm"), Default::default())].into()),
            grants: PackageGrants::default(),
            build_id: "b".to_string(),
            build: ferrobase_data::BuildIdentity::unknown(),
            step_modules: Default::default(),
            route_memory: Default::default(),
        }
    }

    #[test]
    fn the_names_are_made_from_the_package() {
        assert_eq!(module_of(&name("notes")), "server/notes.js");
        assert_eq!(instance_of(&name("notes")), "ferrobase:server/notes");
    }

    /// The twin of each refusal below: the bundle that it changes passes.
    #[test]
    fn check_passes_a_good_bundle_and_refuses_each_fault_with_glue() {
        assert!(two().check().is_ok());
        assert!(Bundle::empty().check().is_ok());
        assert!(Bundle::single(name("notes"), "x", None, "b").check().is_ok());
        let refuse = |change: &dyn Fn(&mut Bundle)| {
            let mut bundle = two();
            change(&mut bundle);
            matches!(bundle.check(), Err(LoadError::Glue(_)))
        };
        assert!(refuse(&|bundle| bundle.modules[2].name = "server/chunk a.js".to_string()), "a bad file name");
        assert!(refuse(&|bundle| bundle.modules[2].name = "other/chunk-a.js".to_string()), "a bad directory");
        assert!(refuse(&|bundle| bundle.modules[2].name = "server/chunk-a.mjs".to_string()), "a bad extension");
        assert!(refuse(&|bundle| bundle.modules[2].name = "server/.js".to_string()), "an empty stem");
        assert!(refuse(&|bundle| bundle.modules[2].name = "server/notes.js".to_string()), "a module twice");
        assert!(refuse(&|bundle| bundle.packages[1].package = name("notes")), "a package twice");
        assert!(
            refuse(&|bundle| bundle.packages[1].entry = "server/chunk-a.js".to_string()),
            "an entry that is not the module of its package"
        );
        assert!(refuse(&|bundle| drop(bundle.modules.remove(1))), "an entry that is not a module");
        assert!(refuse(&|bundle| bundle.access = PackageAccess::single(name("notes"))), "a package that is not installed");
    }

    #[test]
    fn the_chunks_are_the_modules_that_are_no_entry() {
        let bundle = two();
        assert_eq!(bundle.chunks().map(|chunk| chunk.name.as_str()).collect::<Vec<_>>(), ["server/chunk-a.js"]);
    }
}
