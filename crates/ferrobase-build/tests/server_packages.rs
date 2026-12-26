//! The server build of an app with several packages (plan 4a-2, Task 2): one entry module for each package, the chunks that
//! they share, and the refusals that keep the code of one package from the code of another.
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

use ferrobase_build::{
    BuildError, ImportingPackage, PackageExports, PackageImports, ServerBundle, ServerPackageInput, build_server_bundle_with_files,
    build_server_bundle_with_imports, parse_exports,
};

fn write(app: &Path, relative: &str, text: &str) {
    let file = app.join(relative);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(file, text).unwrap();
}

/// An app in a temporary directory with the files `files` (path relative to the app, text), and the npm module
/// `left-pad-fixture` that two packages share.
fn app(files: &[(&str, &str)]) -> tempfile::TempDir {
    let dir = ferrobase_testlog::private_tempdir();
    write(dir.path(), "node_modules/left-pad-fixture/package.json", r#"{"name":"left-pad-fixture","version":"1.0.0","main":"index.js"}"#);
    write(
        dir.path(),
        "node_modules/left-pad-fixture/index.js",
        "export function pad(text) {\n    return ' ' + text + ' ' + 'from-left-pad-fixture'\n}\n",
    );
    for (relative, text) in files {
        write(dir.path(), relative, text);
    }
    dir
}

/// The server build of `names` (in this order) of the app at `app`: each has `packages/<name>/server/index.ts` or no
/// entry file.
async fn build(app: &Path, names: &[&str]) -> Result<ServerBundle, BuildError> {
    build_with_files(app, names).await.0
}

async fn build_with_files(app: &Path, names: &[&str]) -> (Result<ServerBundle, BuildError>, Vec<PathBuf>) {
    let dirs: Vec<PathBuf> = names.iter().map(|name| app.join("packages").join(name)).collect();
    let inputs: Vec<ServerPackageInput<'_>> = names
        .iter()
        .zip(&dirs)
        .map(|(name, dir)| ServerPackageInput {
            name,
            dir,
            entry: dir.join("server/index.ts").is_file().then_some("server/index.ts"),
            version: "1.2.3",
            fields_module: None,
            seed: None,
        })
        .collect();
    build_server_bundle_with_files(app, &inputs, "app").await
}

async fn built(app: &Path, names: &[&str]) -> ServerBundle {
    match build(app, names).await {
        Ok(bundle) => bundle,
        Err(error) => panic!("the build of {names:?} failed: {error}"),
    }
}

async fn refused(app: &Path, names: &[&str]) -> BuildError {
    match build(app, names).await {
        Ok(bundle) => {
            panic!("the build of {names:?} must fail; files {:?}", bundle.modules.iter().map(|m| m.file.as_str()).collect::<Vec<_>>())
        }
        Err(error) => error,
    }
}

const NOTES_INDEX: &str =
    "import { hooks } from 'ferrobase:server'\nimport { pad } from 'left-pad-fixture'\nhooks.use(pad('notes-code'))\n";
const CRM_INDEX: &str = "import { hooks } from 'ferrobase:server'\nimport { pad } from 'left-pad-fixture'\nhooks.use(pad('crm-code'))\n";

fn code_of<'a>(bundle: &'a ServerBundle, file: &str) -> &'a str {
    match bundle.modules.iter().find(|module| module.file == file) {
        Some(module) => &module.code,
        None => panic!("no module {file}; the modules are {:?}", bundle.modules.iter().map(|m| m.file.as_str()).collect::<Vec<_>>()),
    }
}

/// B1: two packages that share an npm module give one entry file for each package and one shared chunk.
#[tokio::test]
async fn two_packages_and_a_shared_npm_module() {
    let dir = app(&[("packages/notes/server/index.ts", NOTES_INDEX), ("packages/crm/server/index.ts", CRM_INDEX)]);
    let bundle = built(dir.path(), &["notes", "crm"]).await;
    assert_eq!(
        bundle.packages.iter().map(|p| (p.name.as_str(), p.entry.as_str(), p.version.as_str())).collect::<Vec<_>>(),
        [("notes", "server/notes.js", "1.2.3"), ("crm", "server/crm.js", "1.2.3")],
        "the packages in the order of the input, with their versions"
    );
    let files: Vec<&str> = bundle.modules.iter().map(|module| module.file.as_str()).collect();
    let chunks: Vec<&str> = files.iter().copied().filter(|file| file.starts_with("server/chunk-")).collect();
    assert_eq!(chunks.len(), 1, "one shared chunk: {files:?}");
    assert_eq!(files.len(), 3, "the two entries and the chunk: {files:?}");
    assert!(files.contains(&"server/notes.js") && files.contains(&"server/crm.js"), "{files:?}");
    assert!(code_of(&bundle, chunks[0]).contains("from-left-pad-fixture"), "the shared module is in the chunk");
    for (file, package, other) in [("server/notes.js", "notes", "crm"), ("server/crm.js", "crm", "notes")] {
        let code = code_of(&bundle, file);
        assert!(code.contains(&format!("from \"ferrobase:server/{package}\"")), "{file} imports its instance:\n{code}");
        assert!(code.contains(&format!("from \"./{}\"", chunks[0].trim_start_matches("server/"))), "{file} imports the chunk:\n{code}");
        assert!(!code.contains(&format!("ferrobase:server/{other}")), "{file} does not name the other instance");
        assert!(!code.contains("from-left-pad-fixture"), "{file} holds no code of the shared module");
    }
    assert!(bundle.modules.iter().all(|module| serde_json::from_str::<serde_json::Value>(&module.map).is_ok()), "each map is JSON");
}

const HELPERS: &str = "export const helper = (): string => 'from-the-helper-of-notes'\n";

/// B2: a file of a package that imports a file of another package is refused, by a path, by a link and through a
/// file that is no package's; the twin that imports its own helper builds.
#[tokio::test]
async fn an_import_across_packages_is_refused() {
    let own = "import { hooks } from 'ferrobase:server'\nimport { helper } from './helpers.ts'\nhooks.use(helper())\n";
    let across = "import { hooks } from 'ferrobase:server'\nimport { helper } from '../../notes/server/helpers.ts'\nhooks.use(helper())\n";
    let notes = [("packages/notes/server/index.ts", NOTES_INDEX), ("packages/notes/server/helpers.ts", HELPERS)];

    // The twin: its own `./helpers.ts`.
    let mut files = notes.to_vec();
    files.extend([("packages/crm/server/index.ts", own), ("packages/crm/server/helpers.ts", HELPERS)]);
    built(app(&files).path(), &["notes", "crm"]).await;

    let mut files = notes.to_vec();
    files.push(("packages/crm/server/index.ts", across));
    let error = refused(app(&files).path(), &["notes", "crm"]).await;
    assert!(
        matches!(&error, BuildError::ServerCrossPackageImport(found)
            if found.importer == "packages/crm/server/index.ts" && found.import == "../../notes/server/helpers.ts" && found.package == "crm" && found.other == "notes"),
        "{error:?}"
    );
    let message = error.to_string();
    assert!(message.starts_with("server_cross_package_import:") && message.contains("crm") && message.contains("notes"), "{message}");
    // Spec 14.4: the message names the way that works.
    assert!(message.contains("import a published pure module of a peer by its npm name"), "{message}");
    assert!(!message.contains("; packages meet through collections and registries"), "{message}");

    // Through a link: `packages/crm/server/h.ts` is the file of `notes`.
    let dir = app(&[
        ("packages/notes/server/index.ts", NOTES_INDEX),
        ("packages/notes/server/helpers.ts", HELPERS),
        (
            "packages/crm/server/index.ts",
            "import { hooks } from 'ferrobase:server'\nimport { helper } from './h.ts'\nhooks.use(helper())\n",
        ),
    ]);
    std::os::unix::fs::symlink("../../notes/server/helpers.ts", dir.path().join("packages/crm/server/h.ts")).unwrap();
    let error = refused(dir.path(), &["notes", "crm"]).await;
    assert!(matches!(&error, BuildError::ServerCrossPackageImport(found) if found.package == "crm" && found.other == "notes"), "{error:?}");

    // Through a file of the app that is no package's: `crm` reaches the file of `notes`, and that is refused too.
    let files = [
        ("packages/notes/server/index.ts", NOTES_INDEX),
        ("packages/notes/server/helpers.ts", HELPERS),
        ("lib/x.ts", "export { helper } from '../packages/notes/server/helpers.ts'\n"),
        (
            "packages/crm/server/index.ts",
            "import { hooks } from 'ferrobase:server'\nimport { helper } from '../../../lib/x.ts'\nhooks.use(helper())\n",
        ),
    ];
    let error = refused(app(&files).path(), &["notes", "crm"]).await;
    assert!(
        matches!(&error, BuildError::ServerCrossPackageImport(found)
            if found.importer == "lib/x.ts" && found.package == "crm" && found.other == "notes"),
        "{error:?}"
    );
}

/// B3: `ferrobase:server` is for the files of a package: a file of the app outside `packages/` and an npm module are
/// refused; the twin that has no such import is shared by both packages.
#[tokio::test]
async fn ferrobase_server_outside_a_package_is_refused() {
    let uses = |path: &str| format!("import {{ hooks }} from 'ferrobase:server'\nimport {{ mark }} from '{path}'\nhooks.use(mark())\n");
    let (via_lib_y, via_lib_x) = (uses("../../../lib/y.ts"), uses("../../../lib/x.ts"));
    let twin = [
        ("lib/y.ts", "export const mark = (): string => 'mark-of-the-shared-lib-file'\n"),
        ("packages/notes/server/index.ts", via_lib_y.as_str()),
        ("packages/crm/server/index.ts", via_lib_y.as_str()),
    ];
    let bundle = built(app(&twin).path(), &["notes", "crm"]).await;
    assert!(bundle.modules.iter().any(|module| module.code.contains("mark-of-the-shared-lib-file")), "the shared file is in the output");

    let files = [
        ("lib/x.ts", "import { hooks } from 'ferrobase:server'\nexport const mark = (): string => String(hooks)\n"),
        ("packages/notes/server/index.ts", via_lib_x.as_str()),
    ];
    let error = refused(app(&files).path(), &["notes"]).await;
    assert!(matches!(&error, BuildError::ServerImportOutsidePackage { importer } if importer == "lib/x.ts"), "{error:?}");
    assert!(error.to_string().starts_with("server_import_outside_package:"), "{error}");

    let via_module = uses("fixture-with-the-import");
    let dir = app(&[("packages/notes/server/index.ts", via_module.as_str()), ("packages/crm/server/index.ts", CRM_INDEX)]);
    write(
        dir.path(),
        "node_modules/fixture-with-the-import/package.json",
        r#"{"name":"fixture-with-the-import","version":"1.0.0","main":"index.js"}"#,
    );
    write(
        dir.path(),
        "node_modules/fixture-with-the-import/index.js",
        "import { hooks } from 'ferrobase:server'\nexport const mark = () => String(hooks)\n",
    );
    let error = refused(dir.path(), &["notes", "crm"]).await;
    assert!(
        matches!(&error, BuildError::ServerImportOutsidePackage { importer } if importer == "node_modules/fixture-with-the-import/index.js"),
        "{error:?}"
    );
}

/// B3, the other names: a source that names the instance of a package itself is no import that the build gives.
#[tokio::test]
async fn a_source_that_names_an_instance_is_an_external_import() {
    let own = "import { hooks } from 'ferrobase:server/notes'\nhooks.use(1)\n";
    let error = refused(app(&[("packages/notes/server/index.ts", own)]).path(), &["notes"]).await;
    assert!(matches!(&error, BuildError::ServerExternalImport { import, .. } if import == "ferrobase:server/notes"), "{error:?}");
    built(app(&[("packages/notes/server/index.ts", "import { hooks } from 'ferrobase:server'\nhooks.use(1)\n")]).path(), &["notes"]).await;
}

/// B4: the directory `<app>/server/` is removed.
#[tokio::test]
async fn the_old_server_directory_is_refused() {
    let files = [("server/index.ts", "import 'ferrobase:server'\n"), ("packages/notes/server/index.ts", NOTES_INDEX)];
    let error = refused(app(&files).path(), &["notes"]).await;
    assert!(matches!(error, BuildError::ServerDirRemoved), "{error:?}");
    assert!(error.to_string().starts_with("server_dir_removed:"), "{error}");
    built(app(&files[1..]).path(), &["notes"]).await;
}

/// B5: the entry of a package registers the data steps of its own migrations only.
#[tokio::test]
async fn data_steps_by_package() {
    let dir = app(&[
        ("packages/notes/server/index.ts", NOTES_INDEX),
        ("packages/notes/migrations/0002_x.data.ts", "export default { up: () => 'step-x-of-notes' }\n"),
        ("packages/crm/server/index.ts", CRM_INDEX),
        ("packages/crm/migrations/0001_y.data.ts", "export default { up: () => 'step-y-of-crm' }\n"),
    ]);
    let bundle = built(dir.path(), &["notes", "crm"]).await;
    let notes = code_of(&bundle, "server/notes.js");
    let crm = code_of(&bundle, "server/crm.js");
    assert!(notes.contains("\"notes/0002_x\"") && notes.contains("step-x-of-notes"), "{notes}");
    assert!(!notes.contains("crm/0001_y") && !notes.contains("step-y-of-crm"), "{notes}");
    assert!(crm.contains("\"crm/0001_y\"") && crm.contains("step-y-of-crm"), "{crm}");
    assert!(!crm.contains("notes/0002_x") && !crm.contains("step-x-of-notes"), "{crm}");
}

/// A package with no server file and no step gets an entry with no code, so that the order of the packages holds.
#[tokio::test]
async fn a_package_with_no_server_code_gets_an_empty_entry() {
    let dir = app(&[("packages/notes/server/index.ts", NOTES_INDEX), ("packages/crm/manifest.ts", "export default {}\n")]);
    let bundle = built(dir.path(), &["crm", "notes"]).await;
    assert_eq!(bundle.packages.iter().map(|package| package.name.as_str()).collect::<Vec<_>>(), ["crm", "notes"]);
    assert!(!code_of(&bundle, "server/crm.js").contains("notes-code"));
    assert!(code_of(&bundle, "server/notes.js").contains("notes-code"));
}

/// Rule 19: a name that breaks the grammar of a package is refused before the build makes a module name of it.
#[tokio::test]
async fn a_package_name_that_breaks_the_grammar_is_refused_at_input() {
    let dir = app(&[("packages/notes/server/index.ts", NOTES_INDEX)]);
    let notes = dir.path().join("packages/notes");
    for bad in ["Notes", "no tes", "notes/../x", "app", "ferrobase", "", "9notes", "a\"b"] {
        let input = ServerPackageInput {
            name: bad,
            dir: &notes,
            entry: Some("server/index.ts"),
            version: "1.0.0",
            fields_module: None,
            seed: None,
        };
        let (result, _) = build_server_bundle_with_files(dir.path(), &[input], "app").await;
        let error = result.expect_err(bad);
        assert!(matches!(&error, BuildError::ServerBundle(diagnostics) if diagnostics.len() == 1), "{bad:?}: {error:?}");
        assert!(error.to_string().contains("package name"), "{bad:?}: {error}");
    }
    let input = ServerPackageInput {
        name: "notes",
        dir: &notes,
        entry: Some("server/index.ts"),
        version: "1.0.0",
        fields_module: None,
        seed: None,
    };
    assert!(build_server_bundle_with_files(dir.path(), &[input], "app").await.0.is_ok());
}

/// Ruling 15: the entry of a package is the file that its manifest names.
#[tokio::test]
async fn the_entry_is_the_file_of_the_manifest() {
    let dir = app(&[
        ("packages/notes/src/main.ts", "import { hooks } from 'ferrobase:server'\nhooks.use('code-of-the-manifest-entry')\n"),
        ("packages/notes/server/index.ts", "import { hooks } from 'ferrobase:server'\nhooks.use('code-of-the-default-entry')\n"),
    ]);
    let notes = dir.path().join("packages/notes");
    let input =
        ServerPackageInput { name: "notes", dir: &notes, entry: Some("src/main.ts"), version: "1.0.0", fields_module: None, seed: None };
    let bundle = build_server_bundle_with_files(dir.path(), &[input], "app").await.0.unwrap();
    assert!(code_of(&bundle, "server/notes.js").contains("code-of-the-manifest-entry"));
    assert!(!code_of(&bundle, "server/notes.js").contains("code-of-the-default-entry"));
}

/// Ruling 13: the files of a package that the app links from outside it are readable for that package, and a file
/// outside its directory is not.
#[tokio::test]
async fn a_linked_package_builds_and_its_import_outside_its_directory_is_refused() {
    let elsewhere = ferrobase_testlog::private_tempdir();
    let real = elsewhere.path().join("crm");
    write(&real, "server/index.ts", "import { hooks } from 'ferrobase:server'\nimport { own } from './own.ts'\nhooks.use(own())\n");
    write(&real, "server/own.ts", "export const own = (): string => 'own-file-of-the-linked-package'\n");
    let dir =
        app(&[("packages/notes/server/index.ts", NOTES_INDEX), ("lib/y.ts", "export const mark = (): string => 'a-file-of-the-app'\n")]);
    std::os::unix::fs::symlink(&real, dir.path().join("packages/crm")).unwrap();
    let bundle = built(dir.path(), &["notes", "crm"]).await;
    assert!(code_of(&bundle, "server/crm.js").contains("own-file-of-the-linked-package"));
    let map: serde_json::Value = serde_json::from_str(&bundle.modules.iter().find(|m| m.file == "server/crm.js").unwrap().map).unwrap();
    let sources: Vec<&str> = map["sources"].as_array().unwrap().iter().map(|s| s.as_str().unwrap()).collect();
    assert!(!sources.is_empty() && sources.iter().all(|source| !source.starts_with('/')), "no absolute path in the map: {sources:?}");

    let outside = dir.path().join("lib/y.ts");
    write(
        &real,
        "server/index.ts",
        &format!("import {{ hooks }} from 'ferrobase:server'\nimport {{ mark }} from '{}'\nhooks.use(mark())\n", outside.display()),
    );
    let error = refused(dir.path(), &["notes", "crm"]).await;
    assert!(matches!(&error, BuildError::FileRefused { .. }), "{error:?}");
}

/// The check of `server/ferrobase-fields.ts` runs for each package with the text of that package.
#[tokio::test]
async fn the_fields_module_is_checked_for_each_package_with_its_own_text() {
    let uses = "import { hooks } from 'ferrobase:server'\nimport { fields } from './ferrobase-fields.ts'\nhooks.use(fields)\n";
    let dir = app(&[
        ("packages/notes/server/index.ts", uses),
        ("packages/notes/server/ferrobase-fields.ts", "export const fields = 'the-text-of-notes'\n"),
        ("packages/crm/server/index.ts", uses),
        ("packages/crm/server/ferrobase-fields.ts", "export const fields = 'the-text-of-crm'\n"),
    ]);
    let notes = dir.path().join("packages/notes");
    let crm = dir.path().join("packages/crm");
    let run = |notes_text: &'static str, crm_text: &'static str| {
        let inputs = [
            ServerPackageInput {
                name: "notes",
                dir: &notes,
                entry: Some("server/index.ts"),
                version: "1.0.0",
                fields_module: Some(notes_text),
                seed: None,
            },
            ServerPackageInput {
                name: "crm",
                dir: &crm,
                entry: Some("server/index.ts"),
                version: "1.0.0",
                fields_module: Some(crm_text),
                seed: None,
            },
        ];
        let root = dir.path().to_path_buf();
        async move { build_server_bundle_with_files(&root, &inputs, "my-app").await.0 }
    };
    assert!(run("export const fields = 'the-text-of-notes'\n", "export const fields = 'the-text-of-crm'\n").await.is_ok());
    // The text of `notes` for `crm` too: only `crm` is stale.
    let error = run("export const fields = 'the-text-of-notes'\n", "export const fields = 'the-text-of-notes'\n").await.unwrap_err();
    assert!(
        matches!(&error, BuildError::ServerFieldsStale { reason, file, .. } if *reason == "differs" && file == "packages/crm/server/ferrobase-fields.ts"),
        "{error:?}"
    );
    assert!(error.to_string().contains("packages/crm/server/ferrobase-fields.ts") && error.to_string().contains("--app my-app"), "{error}");
}

/// The files that the build read name the entry file of a package and an npm module, for the watch of the dev session.
#[tokio::test]
async fn the_files_that_the_build_read_name_each_entry_file() {
    let dir = app(&[("packages/notes/server/index.ts", NOTES_INDEX), ("packages/crm/manifest.ts", "export default {}\n")]);
    let (result, files) = build_with_files(dir.path(), &["notes", "crm"]).await;
    result.unwrap();
    let root = dir.path().canonicalize().unwrap();
    assert!(files.contains(&root.join("packages/notes/server/index.ts")), "{files:?}");
    assert!(files.contains(&root.join("node_modules/left-pad-fixture/index.js")), "{files:?}");
}

/// P7: a literal `import()` of a file of the package that uses `ferrobase:server` builds. The file is a module of its own
/// that only its package loads, and it gets the instance of its package.
#[tokio::test]
async fn a_lazy_import_of_a_package_file_that_uses_the_instance_builds() {
    let index = "import { hooks } from 'ferrobase:server'\nimport { both } from './both.ts'\nhooks.use(both())\nexport const later = () => import('./lazy.ts')\n";
    let lazy = "import { hooks } from 'ferrobase:server'\nimport { both } from './both.ts'\nhooks.use('lazy-code-of-notes' + both())\n";
    let dir = app(&[
        ("packages/notes/server/index.ts", index),
        ("packages/notes/server/lazy.ts", lazy),
        ("packages/notes/server/both.ts", "export const both = (): string => 'code-of-both'\n"),
        ("packages/crm/server/index.ts", CRM_INDEX),
    ]);
    let bundle = built(dir.path(), &["notes", "crm"]).await;
    let lazy_modules: Vec<&str> =
        bundle.modules.iter().filter(|module| module.code.contains("lazy-code-of-notes")).map(|module| module.file.as_str()).collect();
    assert_eq!(lazy_modules.len(), 1, "one module holds the lazy file: {lazy_modules:?}");
    assert!(lazy_modules[0].starts_with("server/notes_"), "a module of one package is named for it: {lazy_modules:?}");
    assert!(code_of(&bundle, lazy_modules[0]).contains("from \"ferrobase:server/notes\""), "it imports the instance of its package");
    assert!(!code_of(&bundle, "server/crm.js").contains("lazy-code-of-notes"), "the other entry has no code of it");
    assert!(!code_of(&bundle, "server/crm.js").contains("ferrobase:server/notes"));
}

/// An entry file with no `export` that shares a module with a lazy `import()`: the shared module goes into a chunk of
/// the package, and no module imports an entry.
#[tokio::test]
async fn a_lazy_import_from_an_entry_with_no_export_builds() {
    let index = "import { hooks } from 'ferrobase:server'\nimport { both } from './both.ts'\nhooks.use(both())\nhooks.use(() => import('./lazy.ts'))\n";
    let lazy = "import { hooks } from 'ferrobase:server'\nimport { both } from './both.ts'\nhooks.use('lazy-code-of-notes' + both())\n";
    let dir = app(&[
        ("packages/notes/server/index.ts", index),
        ("packages/notes/server/lazy.ts", lazy),
        ("packages/notes/server/both.ts", "export const both = (): string => 'code-of-both'\n"),
        ("packages/crm/server/index.ts", CRM_INDEX),
    ]);
    for names in [&["notes", "crm"][..], &["notes"]] {
        let bundle = built(dir.path(), names).await;
        for module in &bundle.modules {
            assert!(!module.code.contains("\"./notes.js\"") && !module.code.contains("\"./crm.js\""), "{}:\n{}", module.file, module.code);
        }
        let shared = files_with(&bundle, "code-of-both");
        assert_eq!(shared.len(), 1, "{names:?}: {shared:?}");
        assert!(shared[0].starts_with("server/notes_") && shared[0] != "server/notes.js", "{names:?}: {shared:?}");
        let lazy_modules = files_with(&bundle, "lazy-code-of-notes");
        assert_eq!(lazy_modules.len(), 1, "{names:?}: {lazy_modules:?}");
        assert!(lazy_modules[0].starts_with("server/notes_"), "{lazy_modules:?}");
        assert!(code_of(&bundle, lazy_modules[0]).contains("from \"ferrobase:server/notes\""), "it imports the instance of its package");
    }
}

/// A lazy `import()` of the package's own entry file builds, with and without an `export` in it: the file is one module
/// of the bundle, and no module imports the entry module.
#[tokio::test]
async fn a_lazy_import_of_the_own_entry_file_builds() {
    let plain = "import { hooks } from 'ferrobase:server'\nhooks.use('code-of-index')\nhooks.use(() => import('./index.ts'))\n";
    let exporting = format!("{plain}export const later = 1\n");
    for index in [plain, exporting.as_str()] {
        let dir = app(&[("packages/notes/server/index.ts", index), ("packages/crm/server/index.ts", CRM_INDEX)]);
        for names in [&["notes", "crm"][..], &["notes"]] {
            let bundle = built(dir.path(), names).await;
            for module in &bundle.modules {
                assert!(!module.code.contains("\"./notes.js\""), "{}:\n{}", module.file, module.code);
            }
            let holding = files_with(&bundle, "code-of-index");
            assert_eq!(holding.len(), 1, "{names:?}: {holding:?}");
        }
    }
}

/// The one rule that chooses the packages with server code, and their entry file: the `server` of the manifest, else
/// `server/index.ts` when it exists; a package with a data step and no entry file still has server code.
#[test]
fn one_rule_chooses_the_server_entry_of_a_package() {
    let step = ("packages/steps/migrations/0001_x.data.ts", "export default { up: () => 1 }\n");
    let dir = app(&[
        ("packages/plain/server/index.ts", NOTES_INDEX),
        ("packages/moved/src/main.ts", NOTES_INDEX),
        ("packages/moved/server/index.ts", NOTES_INDEX),
        step,
        ("packages/none/manifest.ts", "export default {}\n"),
    ]);
    let at = |name: &str| dir.path().join("packages").join(name);
    let entry = |name: &str, declared: Option<&str>| ferrobase_build::server_entry(&at(name), declared, None);
    assert_eq!(entry("plain", None), Some(ferrobase_build::ServerEntry::File("server/index.ts".to_string())));
    assert_eq!(entry("moved", Some("src/main.ts")), Some(ferrobase_build::ServerEntry::File("src/main.ts".to_string())));
    assert_eq!(entry("moved", None), Some(ferrobase_build::ServerEntry::File("server/index.ts".to_string())));
    assert_eq!(entry("steps", None), Some(ferrobase_build::ServerEntry::Generated));
    assert_eq!(entry("none", None), None);
    assert_eq!(ferrobase_build::ServerEntry::Generated.file(), None);
    assert_eq!(ferrobase_build::ServerEntry::File("a.ts".to_string()).file(), Some("a.ts"));
}

/// B3: the files under `packages/<p>/node_modules/` are no files of `p`. An npm module there that imports
/// `ferrobase:server` is refused, as one of the `node_modules` of the app is.
#[tokio::test]
async fn an_npm_module_inside_a_package_gets_no_instance() {
    let own = "import { hooks } from 'ferrobase:server'\nimport { mark } from 'inner-fixture'\nhooks.use(mark())\n";
    let inner_package = r#"{"name":"inner-fixture","version":"1.0.0","main":"index.js"}"#;
    let importing = "import { hooks } from 'ferrobase:server'\nexport const mark = () => String(hooks)\n";
    let dir = app(&[
        ("packages/notes/server/index.ts", own),
        ("packages/notes/node_modules/inner-fixture/package.json", inner_package),
        ("packages/notes/node_modules/inner-fixture/index.js", importing),
    ]);
    let error = refused(dir.path(), &["notes"]).await;
    assert!(
        matches!(&error, BuildError::ServerImportOutsidePackage { importer } if importer == "node_modules/inner-fixture/index.js"),
        "{error:?}"
    );
    // The twin: the same module with no such import builds.
    write(dir.path(), "packages/notes/node_modules/inner-fixture/index.js", "export const mark = () => 'inner-module-code'\n");
    let bundle = built(dir.path(), &["notes"]).await;
    assert!(code_of(&bundle, "server/notes.js").contains("inner-module-code"));
}

/// Plan 4e, P6 (ruling 20): `ferrobase:packages` is a module of the client builds only. Server code that imports it
/// fails the server bundle, and the message names the module; so does an import of its slots or of
/// `ferrobase:packages/schemas` (spec 14.5). The twin with no such import builds.
#[tokio::test]
async fn server_code_cannot_import_the_module() {
    let importing = "import { hooks } from 'ferrobase:server'\nimport { packages } from 'ferrobase:packages'\nhooks.use(packages)\n";
    let dir = app(&[("packages/notes/server/index.ts", importing)]);
    let error = refused(dir.path(), &["notes"]).await;
    assert!(error.to_string().contains("ferrobase:packages"), "{error}");
    let slots = "import { hooks } from 'ferrobase:server'\nimport { slot, slots } from 'ferrobase:packages'\nhooks.use(slot, slots)\n";
    write(dir.path(), "packages/notes/server/index.ts", slots);
    let error = refused(dir.path(), &["notes"]).await;
    assert!(error.to_string().contains("ferrobase:packages"), "{error}");
    let schemas = "import { hooks } from 'ferrobase:server'\nimport { schemas } from 'ferrobase:packages/schemas'\nhooks.use(schemas)\n";
    write(dir.path(), "packages/notes/server/index.ts", schemas);
    let error = refused(dir.path(), &["notes"]).await;
    assert!(error.to_string().contains("ferrobase:packages/schemas"), "{error}");
    write(dir.path(), "packages/notes/server/index.ts", NOTES_INDEX);
    let bundle = built(dir.path(), &["notes"]).await;
    assert!(code_of(&bundle, "server/notes.js").contains("notes-code"));
}

// Plan package-imports, Task 3 (G50): a server file imports the published modules of a required peer by its npm name,
// and its own files by its own npm name. The entry must be pure (spec 14.4.3).

const NORM: &str = "export const norm = (text: string): string => text + ' MARKER_NORM'\n";

/// The package `name` of the map: the npm name `@t/<name>`, the exports `{"./lib/*": "./lib/*"}`, and the peers.
fn map_package(app: &Path, name: &str, required: &[&str], optional: &[&str]) -> ImportingPackage {
    let dir = app.join("packages").join(name);
    std::fs::create_dir_all(&dir).unwrap();
    ImportingPackage {
        name: name.to_string(),
        npm: Some(format!("@t/{name}")),
        dir: dir.canonicalize().unwrap(),
        schema: None,
        exports: parse_exports(&serde_json::json!({"./lib/*": "./lib/*"})).unwrap(),
        required_peers: required.iter().map(|peer| (*peer).to_string()).collect(),
        optional_peers: optional.iter().map(|peer| (*peer).to_string()).collect(),
        peer_sources: BTreeMap::new(),
        client_only: Vec::new(),
    }
}

/// The map of `a` (no peers) and `b` (requires `a`).
fn a_and_b(app: &Path) -> PackageImports {
    PackageImports::new(vec![map_package(app, "a", &[], &[]), map_package(app, "b", &["a"], &[])], BTreeMap::new(), Vec::new()).unwrap()
}

/// The server build of `names` with the map `imports`. A package with `seed.ts` has it as its seed.
async fn build_imports(app: &Path, names: &[&str], imports: &PackageImports) -> Result<ServerBundle, BuildError> {
    let dirs: Vec<PathBuf> = names.iter().map(|name| app.join("packages").join(name)).collect();
    let inputs: Vec<ServerPackageInput<'_>> = names
        .iter()
        .zip(&dirs)
        .map(|(name, dir)| ServerPackageInput {
            name,
            dir,
            entry: dir.join("server/index.ts").is_file().then_some("server/index.ts"),
            version: "1.2.3",
            fields_module: None,
            seed: dir.join("seed.ts").is_file().then_some("seed.ts"),
        })
        .collect();
    build_server_bundle_with_imports(app, &inputs, imports, "app").await.0
}

async fn built_imports(app: &Path, names: &[&str], imports: &PackageImports) -> ServerBundle {
    build_imports(app, names, imports).await.unwrap_or_else(|error| panic!("the build of {names:?} failed: {error}"))
}

async fn refused_imports(app: &Path, names: &[&str], imports: &PackageImports) -> BuildError {
    match build_imports(app, names, imports).await {
        Ok(bundle) => {
            panic!("the build of {names:?} must fail; files {:?}", bundle.modules.iter().map(|m| m.file.as_str()).collect::<Vec<_>>())
        }
        Err(error) => error,
    }
}

/// A server index that imports `norm` from `specifier`.
fn uses_norm(specifier: &str) -> String {
    format!("import {{ hooks }} from 'ferrobase:server'\nimport {{ norm }} from '{specifier}'\nhooks.use(norm('x'))\n")
}

fn files_with<'a>(bundle: &'a ServerBundle, text: &str) -> Vec<&'a str> {
    bundle.modules.iter().filter(|module| module.code.contains(text)).map(|module| module.file.as_str()).collect()
}

/// A pure module of `a` that `a` and `b` reach is in one shared chunk `chunk-<hash>.js`, which has no instance.
#[tokio::test]
async fn a_pure_entry_shared_by_two_packages_is_a_shared_chunk() {
    let (own, by_name) = (uses_norm("../lib/norm"), uses_norm("@t/a/lib/norm"));
    let dir = app(&[("packages/a/lib/norm.ts", NORM), ("packages/a/server/index.ts", &own), ("packages/b/server/index.ts", &by_name)]);
    let bundle = built_imports(dir.path(), &["a", "b"], &a_and_b(dir.path())).await;
    let holding = files_with(&bundle, "MARKER_NORM");
    assert_eq!(holding.len(), 1, "one module holds the pure module: {holding:?}");
    assert!(holding[0].starts_with("server/chunk-"), "the module is in a shared chunk: {holding:?}");
    assert!(!holding.iter().any(|file| file.starts_with("server/a_")), "no chunk of a holds it: {holding:?}");
    for module in bundle.modules.iter().filter(|module| module.file.starts_with("server/chunk-")) {
        assert!(!module.code.contains("ferrobase:server"), "{} imports no instance:\n{}", module.file, module.code);
    }
}

/// A pure module of `a` that only `b` reaches is inlined into `b.js`.
#[tokio::test]
async fn a_pure_entry_only_b_reaches_is_inlined() {
    let by_name = uses_norm("@t/a/lib/norm");
    let dir =
        app(&[("packages/a/lib/norm.ts", NORM), ("packages/a/server/index.ts", NOTES_INDEX), ("packages/b/server/index.ts", &by_name)]);
    let bundle = built_imports(dir.path(), &["a", "b"], &a_and_b(dir.path())).await;
    assert_eq!(files_with(&bundle, "MARKER_NORM"), ["server/b.js"]);
}

/// Ruling 13: a package with no server code, which is no input of the build, publishes a pure module.
#[tokio::test]
async fn a_package_with_no_server_code_exports_a_pure_module() {
    let by_name = uses_norm("@t/a/lib/norm");
    let dir = app(&[("packages/a/lib/norm.ts", NORM), ("packages/b/server/index.ts", &by_name)]);
    let bundle = built_imports(dir.path(), &["b"], &a_and_b(dir.path())).await;
    let files: Vec<&str> = bundle.modules.iter().map(|module| module.file.as_str()).collect();
    assert!(!files.contains(&"server/a.js"), "no entry of a: {files:?}");
    assert!(code_of(&bundle, "server/b.js").contains("MARKER_NORM"));
}

/// Ruling 7: a package imports its own server files by its own npm name, with no `exports`.
#[tokio::test]
async fn a_package_imports_its_own_server_files_by_its_npm_name() {
    let index = "import { hooks } from 'ferrobase:server'\nimport { parse } from '@t/core/lib/emoji/parse'\nhooks.use(parse())\n";
    let dir = app(&[
        ("packages/core/lib/emoji/parse.ts", "export const parse = (): string => 'MARKER_PARSE'\n"),
        ("packages/core/server/index.ts", index),
    ]);
    let mut core = map_package(dir.path(), "core", &[], &[]);
    core.exports = PackageExports::default();
    let imports = PackageImports::new(vec![core], BTreeMap::new(), Vec::new()).unwrap();
    let bundle = built_imports(dir.path(), &["core"], &imports).await;
    assert!(code_of(&bundle, "server/core.js").contains("MARKER_PARSE"));
}

/// Task 8b, item 1: a folder target with no extension (TinyCld's map) gives the `index` file of a directory to a server
/// file.
#[tokio::test]
async fn a_folder_target_gives_an_index_file_to_a_server_file() {
    let by_name = uses_norm("@t/a/shared/baz");
    let dir = app(&[("packages/a/shared/baz/index.ts", NORM), ("packages/b/server/index.ts", &by_name)]);
    let mut a = map_package(dir.path(), "a", &[], &[]);
    a.exports =
        parse_exports(&serde_json::json!({"./client/*": "./client/*", "./server/*": "./server/*", "./shared/*": "./shared/*"})).unwrap();
    let imports = PackageImports::new(vec![a, map_package(dir.path(), "b", &["a"], &[])], BTreeMap::new(), Vec::new()).unwrap();
    let bundle = built_imports(dir.path(), &["b"], &imports).await;
    assert!(code_of(&bundle, "server/b.js").contains("MARKER_NORM"), "{}", code_of(&bundle, "server/b.js"));
}

/// Task 8b, item 2: on the server too, a `null` key keeps its subpath private, and a sibling path of the wider pattern
/// builds.
#[tokio::test]
async fn a_null_target_keeps_a_subpath_private_on_the_server() {
    for (specifier, private) in [("@t/a/client/ok", false), ("@t/a/client/internal/x", true)] {
        let by_name = uses_norm(specifier);
        let dir =
            app(&[("packages/a/client/ok.ts", NORM), ("packages/a/client/internal/x.ts", NORM), ("packages/b/server/index.ts", &by_name)]);
        let mut a = map_package(dir.path(), "a", &[], &[]);
        a.exports = parse_exports(&serde_json::json!({"./client/*": "./client/*", "./client/internal/*": null})).unwrap();
        let imports = PackageImports::new(vec![a, map_package(dir.path(), "b", &["a"], &[])], BTreeMap::new(), Vec::new()).unwrap();
        if private {
            let error = refused_imports(dir.path(), &["b"], &imports).await;
            assert_eq!(error.code(), "package_export_missing", "{error}");
            let message = error.to_string();
            assert!(message.contains("packages/b/server/index.ts") && message.contains(specifier), "{message}");
        } else {
            let bundle = built_imports(dir.path(), &["b"], &imports).await;
            assert!(code_of(&bundle, "server/b.js").contains("MARKER_NORM"));
        }
    }
}

/// Review Focus 2: an entry that re-exports a private file whose closure reaches `ferrobase:server` is not pure.
#[tokio::test]
async fn an_entry_that_reaches_the_instance_is_not_pure() {
    let by_name = "import { hooks } from 'ferrobase:server'\nimport { db } from '@t/a/lib/norm'\nhooks.use(db())\n";
    let dir = app(&[
        ("packages/a/lib/norm.ts", "export { db } from '../private/db.ts'\n"),
        ("packages/a/private/db.ts", "import { hooks } from 'ferrobase:server'\nexport const db = (): string => String(hooks)\n"),
        ("packages/a/server/index.ts", NOTES_INDEX),
        ("packages/b/server/index.ts", by_name),
    ]);
    let error = refused_imports(dir.path(), &["a", "b"], &a_and_b(dir.path())).await;
    assert_eq!(error.code(), "package_import_not_pure", "{error}");
    assert!(error.to_string().contains("packages/a/lib/norm.ts -> packages/a/private/db.ts"), "{error}");
}

/// Ruling 19: a wildcard can cover a file that imports `ferrobase:server`; only a server import of it is an error.
#[tokio::test]
async fn a_wildcard_may_cover_an_impure_file() {
    let impure = "import { hooks } from 'ferrobase:server'\nexport const db = (): string => String(hooks)\n";
    let route = "import { fmt } from '@t/a/lib/fmt'\nexport default function Index() { return fmt() }\n";
    let by_name = uses_norm("@t/a/lib/norm");
    let dir = app(&[
        ("packages/a/lib/norm.ts", NORM),
        ("packages/a/lib/db.ts", impure),
        ("packages/a/lib/fmt.ts", "export const fmt = (): string => 'MARKER_FMT'\n"),
        ("packages/a/server/index.ts", NOTES_INDEX),
        ("packages/b/routes/index.tsx", route),
        ("packages/b/server/index.ts", &by_name),
    ]);
    built_imports(dir.path(), &["a", "b"], &a_and_b(dir.path())).await;

    let by_db = "import { hooks } from 'ferrobase:server'\nimport { db } from '@t/a/lib/db'\nhooks.use(db())\n";
    write(dir.path(), "packages/b/server/index.ts", by_db);
    let error = refused_imports(dir.path(), &["a", "b"], &a_and_b(dir.path())).await;
    assert_eq!(error.code(), "package_import_not_pure", "{error}");
    assert!(error.to_string().contains("packages/a/lib/db.ts"), "{error}");
}

/// The refusals of an import by npm name in a server file, each naming the importer.
#[tokio::test]
async fn the_server_refusals() {
    let rows: [(&str, &[&str], &[&str], &str); 4] = [
        ("@t/a/lib/norm", &[], &[], "package_not_a_peer"),
        ("@t/a/lib/norm", &[], &["a"], "package_import_optional"),
        ("@t/a/nope", &["a"], &[], "package_export_missing"),
        ("@t/a/lib/missing", &["a"], &[], "package_export_missing"),
    ];
    for (specifier, required, optional, code) in rows {
        let by_name = uses_norm(specifier);
        let dir = app(&[("packages/a/lib/norm.ts", NORM), ("packages/b/server/index.ts", &by_name)]);
        let imports = PackageImports::new(
            vec![map_package(dir.path(), "a", &[], &[]), map_package(dir.path(), "b", required, optional)],
            BTreeMap::new(),
            Vec::new(),
        )
        .unwrap();
        let error = refused_imports(dir.path(), &["b"], &imports).await;
        assert_eq!(error.code(), code, "{specifier}: {error}");
        assert!(error.to_string().contains("packages/b/server/index.ts"), "{specifier}: {error}");
    }
}

/// A seed imports a pure entry of a required peer.
#[tokio::test]
async fn a_seed_imports_a_pure_entry() {
    let seed = "import { norm } from '@t/a/lib/norm'\nexport default async (ctx) => { ctx.log.info('s', norm('x')) }\n";
    let dir = app(&[("packages/a/lib/norm.ts", NORM), ("packages/b/seed.ts", seed)]);
    let bundle = built_imports(dir.path(), &["b"], &a_and_b(dir.path())).await;
    // The seed is a lazy chunk of the entry, so what it imports is there.
    assert!(!code_of(&bundle, "server/b.js").contains("MARKER_NORM"), "{}", code_of(&bundle, "server/b.js"));
    let marked: Vec<&str> =
        bundle.modules.iter().filter(|module| module.code.contains("MARKER_NORM")).map(|module| module.file.as_str()).collect();
    assert!(marked.len() == 1 && marked[0].starts_with("server/b_"), "{marked:?}");
}

/// A package of the map whose directory holds the app (the link of a Rust companion that leads to the app) owns no file:
/// a file of the app that imports `ferrobase:server` gets no instance.
#[tokio::test]
async fn a_map_package_whose_directory_holds_the_app_owns_no_file() {
    let uses = "import { hooks } from 'ferrobase:server'\nimport { mark } from '../../../lib/y.ts'\nhooks.use(mark())\n";
    let dir = app(&[
        ("lib/y.ts", "import { hooks } from 'ferrobase:server'\nexport const mark = (): string => String(hooks)\n"),
        ("packages/b/server/index.ts", uses),
    ]);
    let mut companion = map_package(dir.path(), "fbclient", &[], &[]);
    companion.dir = dir.path().canonicalize().unwrap();
    companion.exports = PackageExports::default();
    let imports = PackageImports::new(vec![companion, map_package(dir.path(), "b", &[], &[])], BTreeMap::new(), Vec::new()).unwrap();
    let error = refused_imports(dir.path(), &["b"], &imports).await;
    assert!(matches!(&error, BuildError::ServerImportOutsidePackage { importer } if importer == "lib/y.ts"), "{error:?}");

    // The companion requires `a`, but a file of the app is no file of the companion: its import of an entry of `a` is
    // judged by no package, so `b` (no peer of `a`) does not reach `a` through it.
    let uses = "import { hooks } from 'ferrobase:server'\nimport { mark } from '../../../lib/y.ts'\nhooks.use(mark('x'))\n";
    let dir = app(&[
        ("packages/a/lib/norm.ts", NORM),
        ("lib/y.ts", "export { norm as mark } from '@t/a/lib/norm'\n"),
        ("packages/b/server/index.ts", uses),
    ]);
    let mut companion = map_package(dir.path(), "fbclient", &["a"], &[]);
    companion.dir = dir.path().canonicalize().unwrap();
    companion.exports = PackageExports::default();
    let map = vec![companion, map_package(dir.path(), "a", &[], &[]), map_package(dir.path(), "b", &[], &[])];
    let imports = PackageImports::new(map, BTreeMap::new(), Vec::new()).unwrap();
    let error = refused_imports(dir.path(), &["b"], &imports).await;
    let codes: Vec<String> = error.diagnostics().into_iter().map(|diagnostic| diagnostic.code).collect();
    assert_eq!(codes, ["unresolved_import"], "{error}");
    assert!(error.to_string().contains("@t/a/lib/norm") && error.to_string().contains("lib/y.ts"), "{error}");
}

/// A data step imports a pure entry of a required peer, in the build of the packages and in its stored module; an impure
/// entry is `package_import_not_pure`.
#[tokio::test]
async fn a_data_step_imports_a_pure_entry() {
    let impure = "import { hooks } from 'ferrobase:server'\nexport const norm = (): string => String(hooks)\n";
    let step =
        |entry: &str| format!("import {{ norm }} from '{entry}'\nexport default {{ up: () => norm('up'), down: () => norm('down') }}\n");
    let pure_step = step("@t/a/lib/norm");
    let dir =
        app(&[("packages/a/lib/norm.ts", NORM), ("packages/a/lib/db.ts", impure), ("packages/b/migrations/0001_x.data.ts", &pure_step)]);
    let bundle = built_imports(dir.path(), &["b"], &a_and_b(dir.path())).await;
    assert!(code_of(&bundle, "server/b.js").contains("MARKER_NORM"), "{}", code_of(&bundle, "server/b.js"));
    let stored: Vec<&str> = bundle.step_modules.iter().map(|module| module.key.as_str()).collect();
    assert_eq!(stored, ["b/0001_x"]);
    assert!(bundle.step_modules[0].code.contains("MARKER_NORM"), "{}", bundle.step_modules[0].code);

    write(dir.path(), "packages/b/migrations/0001_x.data.ts", &step("@t/a/lib/db"));
    let error = refused_imports(dir.path(), &["b"], &a_and_b(dir.path())).await;
    assert_eq!(error.code(), "package_import_not_pure", "{error}");
    assert!(error.to_string().contains("packages/a/lib/db.ts"), "{error}");
}

/// A file of `a` (no input: it has no server code) that an npm module or a file of the app reaches by a path is no
/// entry: the old rules refuse it. The npm module may not read a file of the app (`file_refused`); the file of the app
/// may, and then `b` reaches a file of `a` (`server_cross_package_import`).
#[tokio::test]
async fn a_reach_through_an_npm_file_stays_refused() {
    let index = "import { hooks } from 'ferrobase:server'\nimport { pad } from 'left-pad-fixture'\nhooks.use(pad('x'))\n";
    let dir = app(&[("packages/a/lib/norm.ts", NORM), ("packages/b/server/index.ts", index)]);
    write(dir.path(), "node_modules/left-pad-fixture/index.js", "export { norm as pad } from '../../packages/a/lib/norm.ts'\n");
    let error = refused_imports(dir.path(), &["b"], &a_and_b(dir.path())).await;
    assert_eq!(error.code(), "file_refused", "{error}");

    let index = "import { hooks } from 'ferrobase:server'\nimport { norm } from '../../../lib/x.ts'\nhooks.use(norm('x'))\n";
    let dir = app(&[
        ("packages/a/lib/norm.ts", NORM),
        ("lib/x.ts", "export { norm } from '../packages/a/lib/norm.ts'\n"),
        ("packages/b/server/index.ts", index),
    ]);
    let error = refused_imports(dir.path(), &["b"], &a_and_b(dir.path())).await;
    assert!(
        matches!(&error, BuildError::ServerCrossPackageImport(found)
            if found.importer == "lib/x.ts" && found.import == "packages/a/lib/norm.ts" && found.package == "b" && found.other == "a"),
        "{error:?}"
    );
}

/// A dev dependency `node_modules/@t/c` with the entry `./api` (`used` gives `MARKER_USED`).
fn dev_dependency_c(app: &Path) {
    write(app, "node_modules/@t/c/package.json", r#"{"name":"@t/c","version":"1.0.0","exports":{"./api":"./api.js"}}"#);
    write(app, "node_modules/@t/c/api.js", "export const used = () => 'MARKER_USED'\n");
}

/// `b` with the optional peer `c` (source `@t/c`), and `c` (`@t/c`, the entry `./api`) when `c_installed`.
fn b_with_optional_c(app: &Path, c_installed: bool) -> PackageImports {
    b_with_optional_c_and_shell(app, c_installed, &[])
}

/// As [`b_with_optional_c`], with the shell's `optionalPackages` `shell`.
fn b_with_optional_c_and_shell(app: &Path, c_installed: bool, shell: &[(&str, &str)]) -> PackageImports {
    let mut b = map_package(app, "b", &[], &["c"]);
    b.peer_sources = BTreeMap::from([("c".to_string(), "@t/c".to_string())]);
    let mut packages = vec![b];
    if c_installed {
        let mut c = map_package(app, "c", &[], &[]);
        c.exports = parse_exports(&serde_json::json!({"./api": "./api"})).unwrap();
        packages.push(c);
    }
    let shell = shell.iter().map(|(name, npm)| ((*name).to_string(), (*npm).to_string())).collect();
    PackageImports::new(packages, shell, Vec::new()).unwrap()
}

/// Spec 14.4.4 on the server: an absent optional peer is `undefined`; an installed pure one is its namespace; an
/// installed one whose entry reaches `ferrobase:server` is not pure.
#[tokio::test]
async fn an_optional_server_import() {
    let index = "import { hooks } from 'ferrobase:server'\nimport c from '@t/c/api?optional'\nhooks.use(c ? c.used() : 'MARKER_NONE')\n";
    // Review Focus 5: a dev dependency with the npm name of the absent peer stays out.
    let dir = app(&[("packages/b/server/index.ts", index)]);
    dev_dependency_c(dir.path());
    let bundle = built_imports(dir.path(), &["b"], &b_with_optional_c(dir.path(), false)).await;
    assert!(code_of(&bundle, "server/b.js").contains("MARKER_NONE"));
    assert!(bundle.modules.iter().all(|module| !module.code.contains("@t/c") && !module.code.contains("MARKER_USED")), "the absent c");

    let dir = app(&[("packages/b/server/index.ts", index), ("packages/c/api.ts", "export const used = (): string => 'MARKER_USED'\n")]);
    let bundle = built_imports(dir.path(), &["b"], &b_with_optional_c(dir.path(), true)).await;
    assert!(!files_with(&bundle, "MARKER_USED").is_empty(), "the installed c is in the output");

    let impure = "import { hooks } from 'ferrobase:server'\nexport const used = (): string => String(hooks)\n";
    let dir = app(&[("packages/b/server/index.ts", index), ("packages/c/api.ts", impure)]);
    let error = refused_imports(dir.path(), &["b"], &b_with_optional_c(dir.path(), true)).await;
    assert_eq!(error.code(), "package_import_not_pure", "{error}");
    assert!(error.to_string().contains("packages/c/api.ts"), "{error}");
}

/// Review Focus 6: both type-only forms of an import of an absent optional peer, with no `?optional`, in a server file:
/// the server build keeps `import { type X } from '<s>'` as `import '<s>'`, so the step blanks them first.
#[tokio::test]
async fn a_type_only_server_import_needs_no_optional() {
    let index = "import { hooks } from 'ferrobase:server'\nimport type { Ev } from '@t/c/api'\nimport { type Ev2 } from '@t/c/api'\nconst a: Ev | undefined = undefined\nconst b: Ev2 | undefined = undefined\nhooks.use(String(a) + String(b) + 'MARKER_TYPES')\n";
    let dir = app(&[("packages/b/server/index.ts", index)]);
    let bundle = built_imports(dir.path(), &["b"], &b_with_optional_c(dir.path(), false)).await;
    assert!(code_of(&bundle, "server/b.js").contains("MARKER_TYPES"));
    assert!(bundle.modules.iter().all(|module| !module.code.contains("@t/c")), "no text of c");
}

/// Review I1, spec 14.4.5: a server file of the app outside `packages/` (the shell) judges its `?optional` imports by
/// `optionalPackages`, never by `node_modules`, and drops its type-only imports of a package of the map.
#[tokio::test]
async fn an_optional_import_in_a_server_shell_file() {
    let lib = "import c from '@t/c/api?optional'\nexport const mark = (): string => (c ? c.used() : 'MARKER_NONE')\n";
    let index = "import { hooks } from 'ferrobase:server'\nimport { mark } from '../../../lib/x.ts'\nhooks.use(mark())\n";
    let api = "export const used = (): string => 'MARKER_USED'\n";

    // Not in `optionalPackages`: unknown, installed or not.
    for installed in [false, true] {
        let dir = app(&[("lib/x.ts", lib), ("packages/b/server/index.ts", index), ("packages/c/api.ts", api)]);
        dev_dependency_c(dir.path());
        let error = refused_imports(dir.path(), &["b"], &b_with_optional_c(dir.path(), installed)).await;
        assert_eq!(error.code(), "package_import_unknown", "installed {installed}: {error}");
        assert!(error.to_string().contains("lib/x.ts"), "{error}");
    }

    // Declared and absent: `undefined`, and the dev dependency stays out.
    let dir = app(&[("lib/x.ts", lib), ("packages/b/server/index.ts", index)]);
    dev_dependency_c(dir.path());
    let bundle = built_imports(dir.path(), &["b"], &b_with_optional_c_and_shell(dir.path(), false, &[("c", "@t/c")])).await;
    assert!(code_of(&bundle, "server/b.js").contains("MARKER_NONE"));
    assert!(bundle.modules.iter().all(|module| !module.code.contains("MARKER_USED") && !module.code.contains("@t/c")), "the absent c");

    // Declared and installed: the entry of c.
    let dir = app(&[("lib/x.ts", lib), ("packages/b/server/index.ts", index), ("packages/c/api.ts", api)]);
    let bundle = built_imports(dir.path(), &["b"], &b_with_optional_c_and_shell(dir.path(), true, &[("c", "@t/c")])).await;
    assert!(!files_with(&bundle, "MARKER_USED").is_empty(), "the installed c is in the output");

    // Type-only imports of the absent c, with a dev dependency of its name.
    let types = "import type { Ev } from '@t/c/api'\nimport { type Ev2 } from '@t/c/api'\nexport const mark = (): string => { const a: Ev | undefined = undefined; const b: Ev2 | undefined = undefined; return String(a) + String(b) + 'MARKER_TYPES' }\n";
    let dir = app(&[("lib/x.ts", types), ("packages/b/server/index.ts", index)]);
    dev_dependency_c(dir.path());
    let bundle = built_imports(dir.path(), &["b"], &b_with_optional_c_and_shell(dir.path(), false, &[("c", "@t/c")])).await;
    assert!(code_of(&bundle, "server/b.js").contains("MARKER_TYPES"));
    assert!(bundle.modules.iter().all(|module| !module.code.contains("@t/c") && !module.code.contains("MARKER_USED")), "no text of c");
}

/// Review I2: a plain server import of an absent optional peer is `package_import_optional`, never the dev dependency of
/// its name; review item 4: a `?optional` import of a package that is no peer, or of a required peer, is unknown.
#[tokio::test]
async fn the_optional_server_refusals() {
    let dir = app(&[("packages/b/server/index.ts", &uses_norm("@t/c/api"))]);
    dev_dependency_c(dir.path());
    let error = refused_imports(dir.path(), &["b"], &b_with_optional_c(dir.path(), false)).await;
    assert_eq!(error.code(), "package_import_optional", "{error}");
    assert!(error.to_string().contains("packages/b/server/index.ts"), "{error}");

    let optional =
        "import { hooks } from 'ferrobase:server'\nimport a from '@t/a/lib/norm?optional'\nhooks.use(a ? a.norm('x') : 'none')\n";
    for required in [&[][..], &["a"][..]] {
        let dir = app(&[("packages/a/lib/norm.ts", NORM), ("packages/b/server/index.ts", optional)]);
        let imports = PackageImports::new(
            vec![map_package(dir.path(), "a", &[], &[]), map_package(dir.path(), "b", required, &[])],
            BTreeMap::new(),
            Vec::new(),
        )
        .unwrap();
        let error = refused_imports(dir.path(), &["b"], &imports).await;
        assert_eq!(error.code(), "package_import_unknown", "required {required:?}: {error}");
        assert!(error.to_string().contains("packages/b/server/index.ts"), "{error}");
    }
}

/// Spec 14.4.4, the member check on the server: a member of an optional import, and of an `import * as` of a peer entry,
/// that the entry does not export is `package_export_missing`; a member that it exports builds.
#[tokio::test]
async fn a_missing_member_on_the_server() {
    let api = "export const used = (): string => 'MARKER_USED'\n";
    for (member, builds) in [("used", true), ("gone", false)] {
        let index = format!(
            "import {{ hooks }} from 'ferrobase:server'\nimport c from '@t/c/api?optional'\nhooks.use(c ? c.{member}() : 'MARKER_NONE')\n"
        );
        let dir = app(&[("packages/b/server/index.ts", &index), ("packages/c/api.ts", api)]);
        let imports = b_with_optional_c(dir.path(), true);
        if builds {
            assert!(!files_with(&built_imports(dir.path(), &["b"], &imports).await, "MARKER_USED").is_empty());
            continue;
        }
        let error = refused_imports(dir.path(), &["b"], &imports).await;
        assert_eq!(error.code(), "package_export_missing", "{error}");
        let message = error.to_string();
        for word in ["packages/b/server/index.ts", "@t/c/api?optional", "and c does not export ./api with a member gone"] {
            assert!(message.contains(word), "{word}: {message}");
        }
        assert_eq!(error.diagnostics()[0].line, Some(3), "{error}");
    }

    for (member, builds) in [("norm", true), ("gone", false)] {
        let index =
            format!("import {{ hooks }} from 'ferrobase:server'\nimport * as a from '@t/a/lib/norm'\nhooks.use(String(a.{member}))\n");
        let dir = app(&[("packages/a/lib/norm.ts", NORM), ("packages/b/server/index.ts", &index)]);
        if builds {
            built_imports(dir.path(), &["b"], &a_and_b(dir.path())).await;
            continue;
        }
        let error = refused_imports(dir.path(), &["b"], &a_and_b(dir.path())).await;
        assert_eq!(error.code(), "package_export_missing", "{error}");
        assert!(error.to_string().contains("gone") && error.to_string().contains("@t/a/lib/norm"), "{error}");
    }
}

/// The `after` handler of the peer `a`, on its server file.
const PEER_HANDLER: &str = "async ({ record, db }) => { await db.create('notes/results', { name: 'peer', tag: record.title }) }";

/// The map of `b`, which requires `a`, and of `a`, whose `.` entry and `./server/*` entries are its server files.
fn a_with_server_entries(app: &Path) -> PackageImports {
    let mut a = map_package(app, "a", &[], &[]);
    a.exports = parse_exports(&serde_json::json!({".": "./server/handlers.ts", "./server/*": "./server/*"})).unwrap();
    PackageImports::new(vec![a, map_package(app, "b", &["a"], &[])], BTreeMap::new(), Vec::new()).unwrap()
}

/// The app of the peer tests: `b` registers `handle`, imported from `specifier`, as an `after` hook. `a` has the handler
/// on its server file, and a decoy `handle` on a client file that a `node_modules` link of `@t/a` names as its `main`:
/// the default resolver of the bundler would find the decoy, the map of the build finds the server file.
fn peer_app(specifier: &str) -> tempfile::TempDir {
    let index = format!(
        "import {{ hooks }} from 'ferrobase:server'\nimport {{ handle }} from '{specifier}'\nhooks.after('notes/notes', 'create', handle)\n"
    );
    let dir = app(&[
        ("packages/a/server/handlers.ts", &format!("export const handle = {PEER_HANDLER}\n")),
        ("packages/a/client/index.ts", "export const handle = async () => { throw new Error('the client file') }\n"),
        ("packages/a/package.json", r#"{"name":"@t/a","version":"1.2.3","main":"./client/index.ts"}"#),
        ("packages/b/server/index.ts", &index),
    ]);
    std::fs::create_dir_all(dir.path().join("node_modules/@t")).unwrap();
    std::os::unix::fs::symlink(dir.path().join("packages/a"), dir.path().join("node_modules/@t/a")).unwrap();
    dir
}

/// Fix round 3 of Task 3 of g88 (risk a, and the controller ruling): an `after` handler of a peer package, imported
/// through its bare entry or through a subpath, has the hash of its declaration in the server file that the bundle
/// takes: not of the client file, and not a hash of the version.
#[tokio::test]
async fn an_after_handler_of_a_peer_has_the_hash_of_its_declaration_on_the_server() {
    for specifier in ["@t/a", "@t/a/server/handlers"] {
        let dir = peer_app(specifier);
        let bundle = built_imports(dir.path(), &["b"], &a_with_server_entries(dir.path())).await;
        let code = code_of(&bundle, "server/b.js");
        let hash = ferrobase_build::after_hook_fingerprint(PEER_HANDLER);
        assert!(code.contains(&format!("\"{hash}\"")), "{specifier}: no hash of the server declaration in:\n{code}");
        assert!(!code.contains(&ferrobase_build::after_hook_fingerprint(&format!("import:{specifier}#handle@1.2.3"))), "{specifier}");
    }
}
