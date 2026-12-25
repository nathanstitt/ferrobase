//! The server code of a package in a test app: the file `packages/<p>/server/<relative>`, and the build of the packages of
//! an app as one bundle (plan 4a-2: each package has its own `server/` and its own entry module).
//!
//! A test binary includes this file with `#[path = "common/package_server.rs"] mod package_server;` (`server_code.rs`
//! includes it for the binaries that use that file), and uses a part of it.
#![allow(dead_code, reason = "each test binary that includes this file uses a part of it")]
use std::path::{Path, PathBuf};

use ferrobase_data::{PackageAccess, PackageName, Peers};
use ferrobase_js::{Bundle, BundleModule, BundlePackage};

/// The manifest that a test package gets when the test writes server code into a package with none: a name and an entry.
fn manifest_text(package: &str) -> String {
    format!(
        "export default {{ name: '{package}', version: '1.0.0', description: 'Test package {package}', peerVersions: {{ ferrobase: '*' }}, server: 'server/index.ts' }}\n"
    )
}

/// Writes `packages/<package>/server/<relative>` in `app`, and the manifest of the package when it has none (a package
/// with server code needs one, and its `server` names `server/index.ts`).
pub fn write_server(app: &Path, package: &str, relative: &str, text: &str) {
    let dir = app.join("packages").join(package);
    let manifest = dir.join("manifest.ts");
    if !manifest.exists() {
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(&manifest, manifest_text(package)).unwrap();
    }
    let file = dir.join("server").join(relative);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(file, text).unwrap();
}

/// The packages of `app` with server code (a `server/index.ts`, a data step or a `seed.ts`), by name, with whether each
/// has the entry file and the seed.
fn server_packages(app: &Path) -> Vec<(String, PathBuf, bool, bool)> {
    let mut found = Vec::new();
    let Ok(entries) = std::fs::read_dir(app.join("packages")) else { return found };
    for entry in entries.map(|entry| entry.unwrap()) {
        let dir = entry.path();
        let index = dir.join("server/index.ts").is_file();
        let seed = dir.join("seed.ts").is_file();
        if index || seed || ferrobase_build::has_data_steps(&dir) {
            found.push((entry.file_name().to_string_lossy().into_owned(), dir, index, seed));
        }
    }
    found.sort();
    found
}

/// The bundle of the packages of `app` with server code, in the order of their names, built as `ferrobase build` builds
/// them: one entry module for each package, and the chunks that they share. A package can address its own collections
/// and core's.
pub async fn built_bundle(app: &Path) -> Bundle {
    built_bundle_with_imports(app, &ferrobase_build::PackageImports::default()).await
}

/// As `built_bundle`, with the map `imports` of the imports between packages (a file of a package imports an entry of a
/// required peer by its npm name).
pub async fn built_bundle_with_imports(app: &Path, imports: &ferrobase_build::PackageImports) -> Bundle {
    let found = server_packages(app);
    let inputs: Vec<ferrobase_build::ServerPackageInput<'_>> = found
        .iter()
        .map(|(name, dir, index, seed)| ferrobase_build::ServerPackageInput {
            name,
            dir,
            entry: index.then_some("server/index.ts"),
            version: "1.0.0",
            fields_module: None,
            seed: seed.then_some("seed.ts"),
        })
        .collect();
    let server =
        ferrobase_build::build_server_bundle_with_imports(app, &inputs, imports, "app").await.0.unwrap_or_else(|error| panic!("{error}"));
    let modules = server
        .modules
        .iter()
        .map(|module| BundleModule { name: module.file.clone(), code: module.code.clone(), map: Some(module.map.clone()) })
        .collect();
    let mut packages = Vec::new();
    let mut access = std::collections::BTreeMap::new();
    for built in &server.packages {
        let package = PackageName::parse(&built.name).unwrap();
        access.insert(package.clone(), Peers::default());
        packages.push(BundlePackage { package, entry: built.entry.clone() });
    }
    let step_modules = server.step_modules.iter().map(|step| (step.key.clone(), step.code.clone())).collect();
    // The server code of a test app is the app's own: it gets each capability.
    let grants = ferrobase_data::PackageGrants::app_code(packages.iter().map(|entry| entry.package.clone()));
    let route_memory = Default::default();
    Bundle {
        modules,
        packages,
        access: PackageAccess::new(access),
        grants,
        build_id: "built".to_string(),
        build: ferrobase_data::BuildIdentity::unknown(),
        step_modules,
        route_memory,
    }
}
