//! The read rule of the client code of packages (plan 4e, Task 5, rulings 7, 8 and 33): a client file of a package may
//! import its own files, npm modules and the schema graph of a required peer. Each test runs on web and on native
//! (iOS, plain JavaScript) and in dev. The tests make links, so the file is for a Unix system.
#![cfg(unix)]

use crate::native_app;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use ferrobase_build::dev::{ChangeKind, DevOptions, DevWeb, FileChange, LazyError};
use ferrobase_build::{
    BuildOptions, Bytecode, Cancel, ClientPackage, CompileWatch, DevNative, Diagnostic, NativeOptions, Platform, build_native, build_web,
};
use native_app::{App, options};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Web,
    Native,
    DevWeb,
    DevNative,
}

const WITH_DEV: [Mode; 4] = [Mode::Web, Mode::Native, Mode::DevWeb, Mode::DevNative];

/// The app of a test: its canonical root, and what keeps its directory.
struct Fixture {
    root: PathBuf,
    _keep: Box<dyn std::any::Any>,
}

/// Writes `text` to `root/relative` (also for [`fake_package`]). Refuses a target whose real path leaves both the
/// test's own private temporary directory (see [`write_allowed`]) and Cargo's `CARGO_TARGET_TMPDIR`: a write through a
/// link into a shared fixture, or into the package store that its files are hard links of, fails here and changes
/// nothing.
fn write(root: &Path, relative: &str, text: &str) {
    let file = root.join(relative);
    assert!(write_allowed(&file), "a test write leaves its private temporary directory: {}", file.display());
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(file, text).unwrap();
}

/// Whether [`write`] may write `file`: its real path is inside the private temporary directory of the test that its
/// path names (the nearest directory on the path that `ferrobase_testlog::private_tempdir` made: a name that starts
/// with `.tmp`, mode 0700), or inside `CARGO_TARGET_TMPDIR`. A path that names no such directory is refused.
fn write_allowed(file: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    let own = file.ancestors().find(|dir| {
        dir.file_name().is_some_and(|name| name.to_string_lossy().starts_with(".tmp"))
            && std::fs::symlink_metadata(dir).is_ok_and(|meta| meta.is_dir() && meta.permissions().mode() & 0o777 == 0o700)
    });
    let Some(own) = own.and_then(|dir| dir.canonicalize().ok()) else { return false };
    let target_tmp = Path::new(env!("CARGO_TARGET_TMPDIR")).canonicalize().unwrap();
    stays_in(&own, file) || stays_in(&target_tmp, file)
}

/// Whether the real path of `file` is inside `base` (a real path): the real path of `file` when it exists, else of its
/// nearest existing ancestor, so that no directory is made before the check.
fn stays_in(base: &Path, file: &Path) -> bool {
    let existing = file.ancestors().find(|path| std::fs::symlink_metadata(path).is_ok()).unwrap();
    existing.canonicalize().is_ok_and(|real| real.starts_with(base))
}

/// The guard of [`write`]: a path through a link to another test directory leaves the test's own, also when the file
/// and its directories do not exist yet; a path with no link stays; a path that names no private temporary directory
/// (the crate's own files) is refused.
#[test]
fn a_test_write_through_a_link_out_of_its_directory_is_refused() {
    let dir = ferrobase_testlog::private_tempdir();
    let own = dir.path().canonicalize().unwrap();
    let shared_dir = ferrobase_testlog::private_tempdir();
    let shared = shared_dir.path().canonicalize().unwrap().join("react-db");
    std::fs::create_dir_all(own.join("app/node_modules")).unwrap();
    std::fs::create_dir_all(&shared).unwrap();
    std::fs::write(shared.join("package.json"), "{}").unwrap();
    std::os::unix::fs::symlink(&shared, own.join("app/node_modules/react-db")).unwrap();
    assert!(!write_allowed(&own.join("app/node_modules/react-db/package.json")));
    assert!(!write_allowed(&own.join("app/node_modules/react-db/new/index.js")));
    assert!(write_allowed(&own.join("app/node_modules/widget/index.js")));
    assert!(write_allowed(&own.join("app/index.tsx")));
    assert!(!write_allowed(&Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixture/x.js")));
}

/// An app for `mode`, where `@ferrobase/client/schema` resolves from the app.
fn app(mode: Mode) -> Fixture {
    if matches!(mode, Mode::Native | Mode::DevNative) {
        let app = App::new();
        // The native fixture has a package `notes` of its own.
        std::fs::remove_dir_all(app.root.join("packages/notes")).unwrap();
        let root = app.root.clone();
        return Fixture { root, _keep: Box::new(app) };
    }
    let dir = ferrobase_testlog::private_tempdir();
    let root = dir.path().canonicalize().unwrap();
    write(&root, "package.json", "{\"name\": \"tiny\"}");
    write(&root, "tsconfig.json", "{\"compilerOptions\": {\"baseUrl\": \".\", \"paths\": {\"~/*\": [\"./*\"]}}}");
    write(&root, "node_modules/one/package.json", "{\"name\": \"one\", \"main\": \"index.js\"}");
    write(&root, "node_modules/one/index.js", "export function createApp() {}\nexport function registerPreloadedRoute() {}\n");
    write(
        &root,
        "node_modules/@ferrobase/client/package.json",
        "{\"name\": \"@ferrobase/client\", \"exports\": {\"./schema\": \"./schema.js\"}}",
    );
    write(&root, "node_modules/@ferrobase/client/schema.js", "export const defineSchema = (x) => x\n");
    write(&root, "app/index.tsx", "export default function Page() { return 'MARKER_SHELL_HOME' }\n");
    Fixture { root, _keep: Box::new(dir) }
}

fn package(root: &Path, name: &str, schema: bool, peers: &[&str]) -> ClientPackage {
    ClientPackage {
        name: name.into(),
        version: "1.0.0".into(),
        dir: root.join("packages").join(name),
        companion: None,
        companion_missing: None,
        routes: Some("routes".into()),
        nav: None,
        settings: Vec::new(),
        help: None,
        native_modules: Vec::new(),
        schema: schema.then(|| "schema.ts".into()),
        required_peers: peers.iter().map(|p| (*p).to_string()).collect(),
        optional_peers: Vec::new(),
        absent_optional_peers: Vec::new(),
        slot_types: BTreeMap::new(),
        slots: Vec::new(),
        help_tokens: BTreeMap::new(),
        config_bools: Vec::new(),
    }
}

/// `notes` (a schema that imports `./fields.ts`, and one route) and `extra` (a peer `notes` when `peer`), with `body` as
/// the route of `extra`.
fn notes_and_extra(root: &Path, body: &str, peer: bool) -> Vec<ClientPackage> {
    let dir = root.join("packages/notes");
    write(&dir, "schema.ts", "import { fields } from './fields'\nexport default { name: 'MARKER_NOTES_SCHEMA', fields }\n");
    write(&dir, "fields.ts", "export const fields = ['MARKER_NOTES_FIELDS']\n");
    write(&dir, "routes/index.tsx", "export default function Index() { return 'MARKER_NOTES_INDEX' }\n");
    write(root, "packages/extra/routes/index.tsx", body);
    vec![package(root, "extra", false, if peer { &["notes"] } else { &[] }), package(root, "notes", true, &[])]
}

fn texts(dir: &Path) -> String {
    walkdir::WalkDir::new(dir)
        .into_iter()
        .map(Result::unwrap)
        .filter(|e| e.file_type().is_file())
        .map(|e| String::from_utf8_lossy(&std::fs::read(e.path()).unwrap()).into_owned())
        .collect()
}

fn native_options(watch: CompileWatch) -> NativeOptions {
    NativeOptions {
        platform: Platform::Ios,
        minify: false,
        bytecode: Bytecode::PlainJs,
        fingerprint: None,
        env: ferrobase_build::BuildEnv::new(),
        cancel: Cancel::new(),
        react_compiler: ferrobase_build::ReactCompiler::FromApp,
        cache: None,
        watch,
        known_bytecode: Vec::new(),
        schema_version: None,
    }
}

/// A build of `root` for `mode` with `packages`: its text (all the output of a web build, the bundle of a native build,
/// the bundle of a dev native build, empty for a dev web build), or the diagnostics of its error. A web or native build
/// is made over a good build of the same app with no package, so a `marker` in the output of a failed build would come
/// from that build. An empty `marker` makes no good build first (the app's own files need the packages).
async fn run(mode: Mode, root: &Path, packages: Vec<ClientPackage>, marker: &str) -> Result<String, Vec<Diagnostic>> {
    let watch = CompileWatch::default().with_client_packages(packages);
    match mode {
        Mode::Web => {
            let out = ferrobase_testlog::private_tempdir();
            if !marker.is_empty() {
                build_web(root, out.path(), &BuildOptions { minify: false, ..Default::default() }).await.unwrap();
                assert!(!texts(out.path()).is_empty());
            }
            let result = build_web(root, out.path(), &BuildOptions { minify: false, watch, ..Default::default() }).await;
            match result {
                Ok(_) => Ok(texts(out.path())),
                Err(error) => {
                    let errors = error.diagnostics();
                    assert!(
                        marker.is_empty() || !texts(out.path()).contains(marker),
                        "web: a failed build left {marker} in its output: {errors:#?}"
                    );
                    Err(errors)
                }
            }
        }
        Mode::Native => {
            let out = ferrobase_testlog::private_tempdir();
            let dir = out.path().join("native");
            if !marker.is_empty() {
                build_native(root, &dir, &native_options(CompileWatch::default())).await.unwrap();
                assert!(!texts(&dir).is_empty());
            }
            match build_native(root, &dir, &native_options(watch)).await {
                Ok(_) => Ok(std::fs::read_to_string(dir.join("bundle.js")).unwrap()),
                Err(error) => {
                    let errors = error.diagnostics();
                    assert!(
                        marker.is_empty() || !texts(&dir).contains(marker),
                        "native: a failed build left {marker} in its output: {errors:#?}"
                    );
                    Err(errors)
                }
            }
        }
        Mode::DevWeb => {
            let (dev, first) = DevWeb::start(root, DevOptions { watch, ..DevOptions::default() }).await.unwrap();
            // A dev route compiles when a page asks for it: its imports meet the read rule then.
            let mut result = first.build.map(|_| String::new());
            if result.is_ok() {
                dev.register_client("c1").await;
                for id in dev.lazy_ids() {
                    match dev.lazy(&id, "c1").await {
                        Ok(chunk) => result = result.map(|text| text + &chunk.code),
                        Err(LazyError::Failed(errors)) => {
                            result = Err(errors);
                            break;
                        }
                        Err(LazyError::Unknown) => panic!("{id}: the id of a route is unknown"),
                    }
                }
            }
            dev.close().await.unwrap();
            result
        }
        Mode::DevNative => {
            let (dev, first) = DevNative::start(root, ferrobase_build::NativeDevOptions { watch, ..options(Platform::Ios) }).await.unwrap();
            let result = match first.build {
                Ok(_) => Ok(dev.bundle().await.unwrap().build_text.to_string()),
                Err(errors) => Err(errors),
            };
            dev.close().await.unwrap();
            result
        }
    }
}

/// The diagnostics of a build that must fail, with `marker` in none of them.
async fn refused(mode: Mode, root: &Path, packages: Vec<ClientPackage>, marker: &str) -> Vec<Diagnostic> {
    match run(mode, root, packages, marker).await {
        Ok(_) => panic!("{mode:?}: the build took a refused import"),
        Err(errors) => {
            assert!(!format!("{errors:?}").contains(marker), "{mode:?}: {errors:#?}");
            errors
        }
    }
}

/// A build that must pass, with its text.
async fn built(mode: Mode, root: &Path, packages: Vec<ClientPackage>) -> String {
    run(mode, root, packages, "").await.unwrap_or_else(|errors| panic!("{mode:?}: {errors:#?}"))
}

/// The first diagnostic, which must have `code` and say each of `says`.
fn assert_first(mode: Mode, errors: &[Diagnostic], code: &str, says: &[&str]) {
    let first = errors.first().unwrap_or_else(|| panic!("{mode:?}: no diagnostic"));
    assert_eq!(first.code, code, "{mode:?}: {errors:#?}");
    for text in says {
        assert!(first.message.contains(text), "{mode:?}: {text} is not in {}", first.message);
    }
}

/// A package `name` that is a link to a directory outside the app: returns the directory (it lives as long as `keep`).
fn link(root: &Path, name: &str, keep: &Path) -> PathBuf {
    let target = keep.join(name);
    std::fs::create_dir_all(root.join("packages")).unwrap();
    std::os::unix::fs::symlink(&target, root.join("packages").join(name)).unwrap();
    target
}

/// B2, Q2: a package that is a link to a directory outside the app has no `node_modules` of its own. A route file that the
/// entry imports has the id of its path through the link, and its bare imports resolve; a file that it imports by a
/// relative path has the real path, and its bare imports do not resolve with no help (ruling 8).
#[tokio::test]
async fn a_linked_package_resolves_its_imports() {
    for mode in WITH_DEV {
        let fixture = app(mode);
        let outside = ferrobase_testlog::private_tempdir();
        let notes = link(&fixture.root, "notes", &outside.path().canonicalize().unwrap());
        write(
            &notes,
            "routes/index.tsx",
            "import { defineSchema } from '@ferrobase/client/schema'\nimport { helper } from '../lib/helper'\nexport default function Index() { return defineSchema(helper) + 'MARKER_NOTES_INDEX' }\n",
        );
        write(
            &notes,
            "lib/helper.ts",
            "import { defineSchema } from '@ferrobase/client/schema'\nexport const helper = defineSchema('MARKER_HELPER')\n",
        );
        let text = built(mode, &fixture.root, vec![package(&fixture.root, "notes", false, &[])]).await;
        assert!(text.contains("MARKER_HELPER") && text.contains("MARKER_NOTES_INDEX"), "{mode:?}");
    }
}

/// Final review of 4e, I3: a package linked from a directory whose path from the app climbs to `/` (the app is in the
/// temporary directory of the system, the package below the target tmp directory of the build). A path relative to the app then spells
/// each directory of that path, so no output names a module by it: each build, and each dev output, names a file of
/// the package by a stable name (`node_modules/<name>/<path>`, as the production map does).
#[tokio::test]
async fn a_package_linked_from_far_away_is_named_with_no_path_of_this_machine() {
    // The directory of the package is the target tmp directory of the build, wherever the checkout is: the test does not
    // read the home directory of the user.
    let home = Path::new(env!("CARGO_TARGET_TMPDIR")).canonicalize().unwrap();
    let home_text = home.to_string_lossy().trim_start_matches('/').to_string();
    let mut leaks = Vec::new();
    for mode in WITH_DEV {
        let fixture = app(mode);
        let outside = ferrobase_testlog::private_tempdir_in(Path::new(env!("CARGO_TARGET_TMPDIR")));
        let outside_path = outside.path().canonicalize().unwrap();
        assert!(outside_path.starts_with(&home), "the test needs a package below the target tmp directory: {}", outside_path.display());
        assert!(!fixture.root.starts_with(&home), "the test needs an app outside the target tmp directory: {}", fixture.root.display());
        let notes = link(&fixture.root, "notes", &outside_path);
        write(&notes, "package.json", "{\"name\": \"@acme/notes\"}");
        write(
            &notes,
            "routes/index.tsx",
            "import { helper } from '../lib/helper'\nexport default function Index() { return helper + 'MARKER_NOTES_INDEX' }\n",
        );
        write(&notes, "lib/helper.ts", "export const helper = 'MARKER_HELPER'\n");
        let text = built(mode, &fixture.root, vec![package(&fixture.root, "notes", false, &[])]).await;
        assert!(text.contains("MARKER_HELPER") && text.contains("MARKER_NOTES_INDEX"), "{mode:?}");
        // A `../` alone is no leak: the text of a module has relative imports (`require('../runtimes')`).
        let places: Vec<String> = text
            .match_indices(home_text.as_str())
            .map(|(at, _)| {
                text[text.floor_char_boundary(at.saturating_sub(80))..text.ceil_char_boundary(at + home_text.len() + 80)].to_string()
            })
            .collect();
        if !places.is_empty() {
            leaks.push((mode, places.len(), places.into_iter().take(3).collect::<Vec<_>>()));
        }
    }
    assert!(leaks.is_empty(), "the outputs name the directory {home_text} (mode, count, first places): {leaks:#?}");
}

/// X1: a package cannot import a file of another package, by a relative path, and (ruling 33) by its name.
#[tokio::test]
async fn a_package_file_cannot_import_another_package() {
    for mode in WITH_DEV {
        let fixture = app(mode);
        let root = &fixture.root;
        let body = "import notes from '../../notes/routes/index'\nexport default function E() { return notes }\n";
        let packages = notes_and_extra(root, body, true);
        let errors = refused(mode, root, packages.clone(), "MARKER_NOTES_INDEX").await;
        assert_first(
            mode,
            &errors,
            "client_cross_package_import",
            &["packages/extra/routes/index.tsx", "(package extra)", "imports ../../notes/routes/index", "a file of notes"],
        );
    }
}

/// X1, twin: the schema graph of a required peer is readable (`schema.ts` and the `fields.ts` that it imports).
#[tokio::test]
async fn a_package_can_import_the_schema_graph_of_a_required_peer() {
    for mode in WITH_DEV {
        let fixture = app(mode);
        let root = &fixture.root;
        let body = "import schema from '../../notes/schema'\nexport default function E() { return schema.name }\n";
        let text = built(mode, root, notes_and_extra(root, body, true)).await;
        assert!(text.contains("MARKER_NOTES_FIELDS"), "{mode:?}: the schema graph is not in the output");
    }
}

/// X1, bare-name twin (ruling 33): the name of a package that the app links in `node_modules` reaches its files all the
/// same.
#[tokio::test]
async fn a_package_cannot_reach_another_package_by_its_name() {
    for mode in WITH_DEV {
        let fixture = app(mode);
        let root = &fixture.root;
        let body = "import notes from '@acme/notes/routes/index'\nexport default function E() { return notes }\n";
        let packages = notes_and_extra(root, body, true);
        write(root, "packages/notes/package.json", "{\"name\": \"@acme/notes\"}");
        std::fs::create_dir_all(root.join("node_modules/@acme")).unwrap();
        std::os::unix::fs::symlink(root.join("packages/notes"), root.join("node_modules/@acme/notes")).unwrap();
        let errors = refused(mode, root, packages, "MARKER_NOTES_INDEX").await;
        assert_first(
            mode,
            &errors,
            "client_cross_package_import",
            &["packages/extra/routes/index.tsx", "(package extra)", "imports @acme/notes/routes/index", "a file of notes"],
        );
    }
}

/// The guard of server code speaks first: the server code of another package is `server_code_imported`, not a cross
/// package import (ruling 7: after the server-code guard).
#[tokio::test]
async fn the_server_code_of_another_package_is_refused_as_server_code() {
    for mode in WITH_DEV {
        let fixture = app(mode);
        let root = &fixture.root;
        write(root, "packages/notes/server/util.ts", "export const secret = 'MARKER_REFUSED'\n");
        let body = "import { secret } from '../../notes/server/util'\nexport default function E() { return secret }\n";
        let errors = refused(mode, root, notes_and_extra(root, body, true), "MARKER_REFUSED").await;
        assert_first(mode, &errors, "server_code_imported", &["packages/extra/routes/index.tsx"]);
    }
}

/// X2: a package cannot import a file of the app outside `packages/`.
#[tokio::test]
async fn a_package_file_cannot_import_the_app() {
    for mode in WITH_DEV {
        let fixture = app(mode);
        let root = &fixture.root;
        write(root, "lib/db.ts", "export const db = 'MARKER_REFUSED_DB'\n");
        write(
            root,
            "packages/notes/routes/index.tsx",
            "import { db } from '../../../lib/db'\nexport default function Index() { return db }\n",
        );
        let errors = refused(mode, root, vec![package(root, "notes", false, &[])], "MARKER_REFUSED_DB").await;
        assert_first(
            mode,
            &errors,
            "client_cross_package_import",
            &["packages/notes/routes/index.tsx", "(package notes)", "imports ../../../lib/db", "a file of the app;"],
        );
    }
}

/// X2, twin: the shell may import a file of a package.
#[tokio::test]
async fn the_shell_can_import_a_package_file() {
    for mode in WITH_DEV {
        let fixture = app(mode);
        let root = &fixture.root;
        write(root, "packages/notes/schema.ts", "export default { name: 'MARKER_NOTES_SCHEMA' }\n");
        write(root, "packages/notes/routes/index.tsx", "export default function Index() { return 'MARKER_NOTES_INDEX' }\n");
        write(
            root,
            "app/index.tsx",
            "import schema from '../packages/notes/schema'\nexport default function Page() { return schema.name }\n",
        );
        let text = built(mode, root, vec![package(root, "notes", true, &[])]).await;
        assert!(text.contains("MARKER_NOTES_SCHEMA"), "{mode:?}");
    }
}

/// X3: the schema of an optional peer is refused: only a required peer's graph may be read.
#[tokio::test]
async fn the_schema_of_an_optional_peer_is_refused() {
    for mode in WITH_DEV {
        let fixture = app(mode);
        let root = &fixture.root;
        let body = "import schema from '../../notes/schema'\nexport default function E() { return schema.name }\n";
        let errors = refused(mode, root, notes_and_extra(root, body, false), "MARKER_NOTES_SCHEMA").await;
        assert_first(mode, &errors, "client_cross_package_import", &["(package extra)", "imports ../../notes/schema", "a file of notes"]);
    }
}

/// X4: the guards of server code and of hidden files hold for the files of a package.
#[tokio::test]
async fn the_guards_hold_for_package_files() {
    let cases =
        [("../server/util", "server_code_imported"), ("../.secret.json", "file_refused"), ("ferrobase:server", "server_code_imported")];
    for mode in WITH_DEV {
        for (import, code) in cases {
            let fixture = app(mode);
            let root = &fixture.root;
            // Not `server/index.ts`: the web build bundles that entry, so its text would be in the output.
            write(root, "packages/notes/server/util.ts", "export const secret = 'MARKER_REFUSED'\n");
            write(root, "packages/notes/.secret.json", "{\"key\": \"MARKER_REFUSED\"}\n");
            write(
                root,
                "packages/notes/routes/index.tsx",
                &format!("import secret from '{import}'\nexport default function Index() {{ return String(secret) }}\n"),
            );
            let errors = refused(mode, root, vec![package(root, "notes", false, &[])], "MARKER_REFUSED").await;
            assert_first(mode, &errors, code, &["packages/notes/routes/index.tsx", import]);
        }
    }
}

/// X4, twin: an own file and the schema builder of `@ferrobase/client` build.
#[tokio::test]
async fn a_package_file_can_import_its_own_files_and_the_schema_builder() {
    for mode in WITH_DEV {
        let fixture = app(mode);
        let root = &fixture.root;
        write(root, "packages/notes/lib/helper.ts", "export const helper = 'MARKER_HELPER'\n");
        write(
            root,
            "packages/notes/routes/index.tsx",
            "import { defineSchema } from '@ferrobase/client/schema'\nimport { helper } from '../lib/helper'\nexport default function Index() { return defineSchema(helper) }\n",
        );
        let text = built(mode, root, vec![package(root, "notes", false, &[])]).await;
        assert!(text.contains("MARKER_HELPER"), "{mode:?}");
    }
}

/// The error that the plugin makes for an import of app code that does not resolve: Rolldown's own report of a library's
/// import has the same code, and the text "Could not resolve".
fn is_app_code_error(diagnostic: &Diagnostic) -> bool {
    diagnostic.code == "unresolved_import" && diagnostic.message.contains("cannot resolve \"./missing\"")
}

/// X5: a package that is a link to a directory outside the app is app code: an import that does not resolve is the error
/// `unresolved_import`, not a library warning, in a route file and in a file that it imports.
#[tokio::test]
async fn a_linked_package_is_app_code() {
    for mode in WITH_DEV {
        let fixture = app(mode);
        let outside = ferrobase_testlog::private_tempdir();
        let notes = link(&fixture.root, "notes", &outside.path().canonicalize().unwrap());
        write(&notes, "routes/index.tsx", "import './missing'\nexport default function Index() { return 'MARKER_NOTES_INDEX' }\n");
        let errors = refused(mode, &fixture.root, vec![package(&fixture.root, "notes", false, &[])], "MARKER_NONE").await;
        assert!(
            errors.iter().any(|d| is_app_code_error(d) && d.file.as_deref() == Some("packages/notes/routes/index.tsx")),
            "{mode:?}: {errors:#?}"
        );

        // The file that the route imports has the real path, outside the app.
        write(&notes, "routes/index.tsx", "import '../lib/helper'\nexport default function Index() { return 'MARKER_NOTES_INDEX' }\n");
        write(&notes, "lib/helper.ts", "import './missing'\nexport const helper = 1\n");
        let errors = refused(mode, &fixture.root, vec![package(&fixture.root, "notes", false, &[])], "MARKER_NONE").await;
        assert!(
            errors.iter().any(|d| is_app_code_error(d) && d.file.as_deref() == Some("packages/notes/lib/helper.ts")),
            "{mode:?}: {errors:#?}"
        );
        // The name has no path of this machine.
        let machine = outside.path().canonicalize().unwrap().display().to_string();
        assert!(!format!("{errors:?}").contains(&machine), "{mode:?}: {errors:#?}");
    }
}

/// X2, twin for a linked package: the shell imports a file of a package that is a link to a directory outside the app,
/// by a relative path and by a tsconfig alias, as it does for a package that is a real directory.
#[tokio::test]
async fn the_shell_can_import_a_linked_package_file() {
    for mode in WITH_DEV {
        for import in ["../packages/notes/schema", "~/packages/notes/schema"] {
            let fixture = app(mode);
            let root = &fixture.root;
            let outside = ferrobase_testlog::private_tempdir();
            let notes = link(root, "notes", &outside.path().canonicalize().unwrap());
            write(&notes, "schema.ts", "export default { name: 'MARKER_NOTES_SCHEMA' }\n");
            write(&notes, "routes/index.tsx", "export default function Index() { return 'MARKER_NOTES_INDEX' }\n");
            write(
                root,
                "app/index.tsx",
                &format!("import schema from '{import}'\nexport default function Page() {{ return schema.name }}\n"),
            );
            let text = built(mode, root, vec![package(root, "notes", true, &[])]).await;
            assert!(text.contains("MARKER_NOTES_SCHEMA"), "{mode:?} {import}");
        }
    }
}

/// A linked package with no `package.json` of its own, in a directory whose root has one, reads only its own files, npm
/// files and a required peer's schema: not the files around it, hidden directories included.
#[tokio::test]
async fn a_linked_package_cannot_read_the_workspace_around_it() {
    for mode in WITH_DEV {
        for (file, import) in [(".config/keys.json", "../../.config/keys.json"), ("shared/data.ts", "../../shared/data")] {
            let fixture = app(mode);
            let root = &fixture.root;
            let workspace = ferrobase_testlog::private_tempdir();
            let workspace = workspace.path().canonicalize().unwrap();
            write(&workspace, "package.json", "{\"name\": \"workspace\"}");
            write(&workspace, file, "{\"key\": \"MARKER_REFUSED\"}\n");
            let notes = link(root, "notes", &workspace);
            // The route file has the path through the link; the helper has the real path, where `../..` is the workspace.
            write(
                &notes,
                "routes/index.tsx",
                "import { data } from '../lib/helper'\nexport default function Index() { return String(data) }\n",
            );
            write(&notes, "lib/helper.ts", &format!("import data from '{import}'\nexport {{ data }}\n"));
            let errors = refused(mode, root, vec![package(root, "notes", false, &[])], "MARKER_REFUSED").await;
            assert_first(mode, &errors, "file_refused", &["packages/notes/lib/helper.ts", import, "is outside the package"]);
            assert!(!format!("{errors:?}").contains(&workspace.display().to_string()), "{mode:?}: {errors:#?}");
        }
    }
}

/// A missing export of a file of a linked package is an error, as for a package that is a real directory: the file is app
/// code, not a library whose missing exports are shimmed.
#[tokio::test]
async fn a_missing_export_of_a_linked_package_is_an_error() {
    for mode in WITH_DEV {
        let fixture = app(mode);
        let root = &fixture.root;
        let outside = ferrobase_testlog::private_tempdir();
        let notes = link(root, "notes", &outside.path().canonicalize().unwrap());
        // The importer of the missing name must have the real path, outside the app (the route file has the link path).
        write(&notes, "lib/helper.ts", "export const other = 'MARKER_NONE'\n");
        write(&notes, "lib/entry.ts", "import { nope } from './helper'\nexport const x = nope\n");
        write(&notes, "routes/index.tsx", "import { x } from '../lib/entry'\nexport default function Index() { return String(x) }\n");
        let errors = refused(mode, root, vec![package(root, "notes", false, &[])], "MARKER_NONE_X").await;
        assert!(errors.iter().any(|d| d.code == "missing_export"), "{mode:?}: {errors:#?}");
    }
}

/// A stand-in `react` (and `react-dom`) in `dir/node_modules` whose exports are the markers `MARKER_<who>_…`.
fn fake_react(dir: &Path, who: &str) {
    let modules = dir.join("node_modules");
    write(
        &modules,
        "react/package.json",
        "{\"name\": \"react\", \"version\": \"19.3.0\", \"exports\": {\".\": \"./index.js\", \"./jsx-runtime\": \"./jsx-runtime.js\", \"./compiler-runtime\": \"./compiler-runtime.js\"}}",
    );
    // React Compiler is on by default, and it needs this module of the app's React.
    write(&modules, "react/compiler-runtime.js", "export function c(size) { return new Array(size) }\n");
    write(&modules, "react/index.js", &format!("export const version = 'MARKER_{who}_REACT'\n"));
    write(&modules, "react/jsx-runtime.js", &format!("export const jsx = 'MARKER_{who}_JSX'\n"));
    write(&modules, "react-dom/package.json", "{\"name\": \"react-dom\", \"version\": \"19.3.0\", \"main\": \"index.js\"}");
    write(&modules, "react-dom/index.js", &format!("export const version = 'MARKER_{who}_DOM'\n"));
}

/// One copy of React: an npm package that the app links from a directory outside the app (a client linked from its
/// source, with its dev dependencies installed) has a `react` of its own; its imports of `react`, `react/jsx-runtime`
/// and `react-dom` get the app's packages, as a file of the app does. A second copy would break each hook of the
/// package (its `useContext` has no renderer). The web fixture has stand-ins; the native fixture has the real React.
#[tokio::test]
async fn a_linked_package_gets_the_react_of_the_app() {
    // Each mode runs, so a failure names every engine that has two copies.
    let mut two_copies = Vec::new();
    for mode in WITH_DEV {
        let fixture = app(mode);
        let root = &fixture.root;
        let web = matches!(mode, Mode::Web | Mode::DevWeb);
        if web {
            fake_react(root, "APP");
        }
        let outside = ferrobase_testlog::private_tempdir();
        let widget = outside.path().canonicalize().unwrap().join("widget");
        fake_react(&widget, "OWN_COPY");
        write(&widget, "package.json", "{\"name\": \"widget\", \"main\": \"index.js\"}");
        // The native fixture's `react-dom` is the real one, which a native bundle does not take.
        let dom = if web { "import { version as dom } from 'react-dom'\n" } else { "const dom = ''\n" };
        write(
            &widget,
            "index.js",
            &format!(
                "import {{ version }} from 'react'\nimport {{ jsx }} from 'react/jsx-runtime'\n{dom}export const widget = [version, jsx, dom, 'MARKER_WIDGET']\n"
            ),
        );
        std::os::unix::fs::symlink(&widget, root.join("node_modules/widget")).unwrap();
        write(
            root,
            "packages/notes/routes/index.tsx",
            "import { widget } from 'widget'\nexport default function Index() { return String(widget) }\n",
        );
        let text = built(mode, root, vec![package(root, "notes", false, &[])]).await;
        assert!(text.contains("MARKER_WIDGET"), "{mode:?}: the package is not in the output");
        if text.contains("MARKER_OWN_COPY") {
            two_copies.push(mode);
            continue;
        }
        if web {
            for marker in ["MARKER_APP_REACT", "MARKER_APP_JSX", "MARKER_APP_DOM"] {
                assert!(text.contains(marker), "{mode:?}: {marker} is not in the output");
            }
        }
    }
    assert!(two_copies.is_empty(), "the output has the package's own copy of React: {two_copies:?}");
}

/// A stand-in npm package `name` in `dir/node_modules` whose module exports the marker `marker`.
fn fake_package(dir: &Path, name: &str, marker: &str) {
    let root = dir.join("node_modules").join(name);
    write(&root, "package.json", &format!("{{\"name\": \"{name}\", \"exports\": {{\".\": \"./index.js\"}}}}"));
    write(&root, "index.js", &format!("export const marker = '{marker}'\n"));
}

/// The one-copy packages of the app other than React and React DOM: `react-native` (on the web, its alias
/// `react-native-web`), the sync client `@ferrobase/client` (one `FerrobaseContext`) and TanStack DB
/// (`@tanstack/db`, `@tanstack/react-db`). A package that the app links from outside gets the app's copy of each. Its
/// imports of packages with near names (`react-native-foo`, `react-is`) still resolve from the package. The web
/// fixture has stand-ins for all; the native fixture has the real `react-native`, client and `@tanstack/db`, and a
/// stand-in `@tanstack/react-db`.
#[tokio::test]
async fn a_linked_package_gets_the_one_copy_packages_of_the_app() {
    const ONE_COPY: [(&str, &str); 4] =
        [("react-native", "RN"), ("@ferrobase/client", "CLIENT"), ("@tanstack/db", "DB"), ("@tanstack/react-db", "REACT_DB")];
    let mut two_copies = Vec::new();
    for mode in WITH_DEV {
        let fixture = app(mode);
        let root = &fixture.root;
        let web = matches!(mode, Mode::Web | Mode::DevWeb);
        if web {
            fake_react(root, "APP");
            fake_package(root, "react-native-web", "MARKER_APP_RN");
            // The fixture's client has `./schema` only.
            write(
                root,
                "node_modules/@ferrobase/client/package.json",
                "{\"name\": \"@ferrobase/client\", \"exports\": {\".\": \"./index.js\", \"./schema\": \"./schema.js\"}}",
            );
            write(root, "node_modules/@ferrobase/client/index.js", "export const marker = 'MARKER_APP_CLIENT'\n");
            fake_package(root, "@tanstack/db", "MARKER_APP_DB");
        } else {
            tanstack_links(root, "react-db");
        }
        fake_package(root, "@tanstack/react-db", "MARKER_APP_REACT_DB");
        let outside = ferrobase_testlog::private_tempdir();
        let widget = outside.path().canonicalize().unwrap().join("widget");
        for (name, _) in ONE_COPY {
            fake_package(&widget, name, "MARKER_OWN_COPY");
        }
        fake_package(&widget, "react-native-web", "MARKER_OWN_COPY");
        fake_package(&widget, "react-native-foo", "MARKER_WIDGET_FOO");
        fake_package(&widget, "react-is", "MARKER_WIDGET_IS");
        write(&widget, "package.json", "{\"name\": \"widget\", \"main\": \"index.js\"}");
        write(
            &widget,
            "index.js",
            "import * as rn from 'react-native'\nimport * as client from '@ferrobase/client'\nimport * as db from '@tanstack/db'\n\
             import * as reactDb from '@tanstack/react-db'\nimport * as foo from 'react-native-foo'\nimport * as is from 'react-is'\n\
             export const widget = [rn, client, db, reactDb, foo, is, 'MARKER_WIDGET']\n",
        );
        std::os::unix::fs::symlink(&widget, root.join("node_modules/widget")).unwrap();
        write(
            root,
            "packages/notes/routes/index.tsx",
            "import { widget } from 'widget'\nexport default function Index() { return String(widget.length) }\n",
        );
        let text = built(mode, root, vec![package(root, "notes", false, &[])]).await;
        assert!(text.contains("MARKER_WIDGET"), "{mode:?}: the package is not in the output");
        for marker in ["MARKER_WIDGET_FOO", "MARKER_WIDGET_IS"] {
            assert!(text.contains(marker), "{mode:?}: {marker}: a near name did not resolve from the package");
        }
        if text.contains("MARKER_OWN_COPY") {
            two_copies.push(mode);
            continue;
        }
        let app_markers: &[&str] =
            if web { &["MARKER_APP_RN", "MARKER_APP_CLIENT", "MARKER_APP_DB", "MARKER_APP_REACT_DB"] } else { &["MARKER_APP_REACT_DB"] };
        for marker in app_markers {
            assert!(text.contains(marker), "{mode:?}: {marker} is not in the output");
        }
    }
    assert!(two_copies.is_empty(), "the output has the package's own copy of a one-copy package: {two_copies:?}");
}

/// A package of the app (a directory of `packages/`, and a companion that is a real directory in the app's
/// `node_modules`) with its own copies of `@ferrobase/client` and `@tanstack/db` below it, as dev dependencies: its route
/// imports get the app's copies, as a file outside the app does (final review of 4e, I1). The web fixture has stand-ins
/// for the app's copies; the native fixture has the real ones.
#[tokio::test]
async fn a_package_in_the_app_gets_the_one_copy_packages_of_the_app() {
    let route = "import * as client from '@ferrobase/client'\nimport * as db from '@tanstack/db'\n\
                 export default function Index() { return 'MARKER_PACKAGE' + String(client.marker) + String(db.marker) }\n";
    let mut two_copies = Vec::new();
    for companion in [false, true] {
        for mode in WITH_DEV {
            let fixture = app(mode);
            let root = &fixture.root;
            if matches!(mode, Mode::Web | Mode::DevWeb) {
                fake_react(root, "APP");
                write(
                    root,
                    "node_modules/@ferrobase/client/package.json",
                    "{\"name\": \"@ferrobase/client\", \"exports\": {\".\": \"./index.js\", \"./schema\": \"./schema.js\"}}",
                );
                write(root, "node_modules/@ferrobase/client/index.js", "export const marker = 'MARKER_APP_CLIENT'\n");
                fake_package(root, "@tanstack/db", "MARKER_APP_DB");
            }
            let mut package = package(root, "notes", false, &[]);
            if companion {
                package.dir = root.join("node_modules/@acme/notes-client");
                package.companion = Some("@acme/notes-client".into());
                write(&package.dir, "package.json", "{\"name\": \"@acme/notes-client\"}");
            }
            write(&package.dir, "routes/index.tsx", route);
            fake_package(&package.dir, "@ferrobase/client", "MARKER_OWN_COPY");
            fake_package(&package.dir, "@tanstack/db", "MARKER_OWN_COPY");
            let text = built(mode, root, vec![package]).await;
            assert!(text.contains("MARKER_PACKAGE"), "{mode:?}: the package is not in the output");
            if text.contains("MARKER_OWN_COPY") {
                two_copies.push((companion, mode));
            }
        }
    }
    assert!(two_copies.is_empty(), "the output has the package's own copy (companion, mode): {two_copies:?}");
}

/// The backstop of the one-copy rule (final review of 4e, I1): an npm package of the app with its own copy of
/// `@tanstack/db` below it, which the app also imports. The build has two copies, so it stops with
/// `client_package_two_copies`, which names both copies by their link paths. Twin: with no own copy, it builds.
#[tokio::test]
async fn two_copies_of_a_one_copy_package_stop_the_build() {
    for mode in WITH_DEV {
        for own_copy in [true, false] {
            let fixture = app(mode);
            let root = &fixture.root;
            if matches!(mode, Mode::Web | Mode::DevWeb) {
                fake_react(root, "APP");
                fake_package(root, "@tanstack/db", "MARKER_APP_DB");
            }
            fake_package(root, "widget", "MARKER_WIDGET");
            let widget = root.join("node_modules/widget");
            write(&widget, "index.js", "import * as db from '@tanstack/db'\nexport const marker = ['MARKER_WIDGET', db]\n");
            if own_copy {
                fake_package(&widget, "@tanstack/db", "MARKER_OWN_COPY");
            }
            write(
                root,
                "app/index.tsx",
                "import * as db from '@tanstack/db'\nimport { marker } from 'widget'\nexport default function Page() { return String([db, marker].length) }\n",
            );
            let result = run(mode, root, Vec::new(), "").await;
            if !own_copy {
                result.unwrap_or_else(|errors| panic!("{mode:?}: {errors:#?}"));
                continue;
            }
            let errors = result.err().unwrap_or_else(|| panic!("{mode:?}: the build took two copies"));
            assert_first(mode, &errors, "client_package_two_copies", &["@tanstack/db", "node_modules/widget/node_modules/@tanstack/db"]);
            let message = &errors[0].message;
            assert!(!message.contains(root.to_str().unwrap()), "{mode:?}: {message}");
        }
    }
}

/// A dual package `name` at `dir`: `main` is CommonJS, `module` and the `import` condition are ESM, for `.` and
/// `./sub` (which also has an `index.js`). Each file exports its own marker: `MARKER_<tag>_ESM`, `MARKER_<tag>_CJS`,
/// `MARKER_SUB_ESM`, `MARKER_SUB_CJS` and `MARKER_SUB_INDEX`.
fn dual_package(dir: &Path, name: &str, tag: &str) {
    write(
        dir,
        "package.json",
        &format!(
            "{{\"name\": \"{name}\", \"main\": \"cjs.cjs\", \"module\": \"esm.js\", \"exports\": {{\".\": {{\"import\": \"./esm.js\", \"require\": \"./cjs.cjs\"}}, \
             \"./sub\": {{\"import\": \"./sub/esm.js\", \"require\": \"./sub/cjs.cjs\"}}}}}}"
        ),
    );
    write(dir, "esm.js", &format!("export const marker = 'MARKER_{tag}_ESM'\n"));
    write(dir, "cjs.cjs", &format!("module.exports = {{ marker: 'MARKER_{tag}_CJS' }}\n"));
    write(dir, "sub/esm.js", "export const marker = 'MARKER_SUB_ESM'\n");
    write(dir, "sub/cjs.cjs", "module.exports = { marker: 'MARKER_SUB_CJS' }\n");
    write(dir, "sub/index.js", "export const marker = 'MARKER_SUB_INDEX'\n");
}

/// A stand-in npm package `name` of the app whose module imports `import` bare and exports `marker` with it.
fn bare_user(root: &Path, name: &str, import: &str, marker: &str) {
    fake_package(root, name, marker);
    write(
        &root.join("node_modules").join(name),
        "index.js",
        &format!("import * as dep from '{import}'\nexport const marker = ['{marker}', dep]\n"),
    );
}

/// The native fixture's `node_modules/@tanstack` is a link to the fixture's own directory, and the files of its packages
/// are hard links into the package manager's store: a write through the link changes the store for each app on the
/// machine. This makes it a directory of links to each package but `stand_in` (which the test writes as a new
/// directory). The fixture's route `live` needs the real TanStack packages, which a stand-in replaces: it goes too.
fn tanstack_links(root: &Path, stand_in: &str) {
    std::fs::remove_file(root.join("app/live.tsx")).unwrap();
    let tanstack = root.join("node_modules/@tanstack");
    let real = std::fs::canonicalize(&tanstack).unwrap();
    std::fs::remove_file(&tanstack).unwrap();
    std::fs::create_dir(&tanstack).unwrap();
    for entry in std::fs::read_dir(&real).unwrap() {
        let entry = entry.unwrap();
        if entry.file_name() != stand_in {
            std::os::unix::fs::symlink(entry.path(), tanstack.join(entry.file_name())).unwrap();
        }
    }
}

/// An app for `mode` whose tsconfig has the alias `~/*` and the `paths` entry `alias` (none when empty), and whose
/// `app/index.tsx` imports `import` and the stand-in package `user`. On native the fixture's `@tanstack` becomes a
/// directory of links, so that no stand-in goes into the fixture.
fn alias_app(mode: Mode, alias: &str, import: &str, user: &str) -> Fixture {
    let fixture = app(mode);
    let root = &fixture.root;
    if matches!(mode, Mode::Web | Mode::DevWeb) {
        fake_react(root, "APP");
    } else {
        tanstack_links(root, "react-db");
    }
    let alias = if alias.is_empty() { String::new() } else { format!(", {alias}") };
    write(root, "tsconfig.json", &format!("{{\"compilerOptions\": {{\"paths\": {{\"~/*\": [\"./*\"]{alias}}}}}}}"));
    write(
        root,
        "app/index.tsx",
        &format!(
            "import * as dep from '{import}'\nimport {{ marker }} from '{user}'\nexport default function Page() {{ return JSON.stringify([dep, marker]) }}\n"
        ),
    );
    fixture
}

/// The text of a build of `root` for `mode`, or why it failed.
async fn alias_build(mode: Mode, root: &Path) -> Result<String, String> {
    run(mode, root, Vec::new(), "").await.map_err(|errors| format!("the build failed: {errors:#?}"))
}

/// Exactly one of `markers` is in `text`.
fn one_of(text: &str, markers: &[&str]) -> Result<(), String> {
    let found: Vec<&&str> = markers.iter().filter(|marker| text.contains(**marker)).collect();
    if found.len() == 1 { Ok(()) } else { Err(format!("want one of {markers:?}, found {found:?}")) }
}

/// Case (a) of the G47 test: `@tanstack/db` by the example's alias and from `@tanstack/react-db`.
async fn tanstack_case(mode: Mode) -> Result<(), String> {
    let alias = "\"@tanstack/db\": [\"./node_modules/@tanstack/db\"]";
    let mut texts = Vec::new();
    for with_alias in [true, false] {
        let fixture = alias_app(mode, if with_alias { alias } else { "" }, "@tanstack/db", "@tanstack/react-db");
        let root = &fixture.root;
        if matches!(mode, Mode::Web | Mode::DevWeb) {
            dual_package(&root.join("node_modules/@tanstack/db"), "@tanstack/db", "DB");
        }
        bare_user(root, "@tanstack/react-db", "@tanstack/db", "MARKER_APP_REACT_DB");
        texts.push(alias_build(mode, root).await?);
    }
    if matches!(mode, Mode::Web | Mode::DevWeb) {
        return if texts[0].contains("MARKER_DB_ESM") && !texts[0].contains("MARKER_DB_CJS") {
            Ok(())
        } else {
            Err("want MARKER_DB_ESM and no MARKER_DB_CJS".to_string())
        };
    }
    // The call of `InvalidSourceError` ("Invalid source for live query") to its coded message, once in each build of
    // TanStack DB: a production build drops the message's text.
    let [with_alias, without] = [&texts[0], &texts[1]].map(|text| text.matches("codedMessage(44,").count());
    if with_alias == without && without > 0 {
        Ok(())
    } else {
        Err(format!("TanStack DB's InvalidSourceError is {with_alias} times with the alias, {without} times without"))
    }
}

/// Case (b): a subpath alias, `fx-dual/sub`, and a bare import of it from a package.
async fn subpath_case(mode: Mode) -> Result<(), String> {
    let fixture = alias_app(mode, "\"fx-dual/sub\": [\"./node_modules/fx-dual/sub\"]", "fx-dual/sub", "fx-user");
    let root = &fixture.root;
    dual_package(&root.join("node_modules/fx-dual"), "fx-dual", "FX");
    bare_user(root, "fx-user", "fx-dual/sub", "MARKER_FX_USER");
    let text = alias_build(mode, root).await?;
    one_of(&text, &["MARKER_SUB_ESM", "MARKER_SUB_INDEX", "MARKER_SUB_CJS"])?;
    if text.contains("MARKER_SUB_ESM") { Ok(()) } else { Err("want MARKER_SUB_ESM".to_string()) }
}

/// Case (c), a guard: a package with no `exports`; the alias and the bare import read the same main fields.
async fn plain_case(mode: Mode) -> Result<(), String> {
    let fixture = alias_app(mode, "\"fx-plain\": [\"./node_modules/fx-plain\"]", "fx-plain", "fx-plain-user");
    let root = &fixture.root;
    let plain = root.join("node_modules/fx-plain");
    write(&plain, "package.json", "{\"name\": \"fx-plain\", \"main\": \"main.js\", \"module\": \"module.js\"}");
    write(&plain, "main.js", "export const marker = 'MARKER_PLAIN_MAIN'\n");
    write(&plain, "module.js", "export const marker = 'MARKER_PLAIN_MODULE'\n");
    bare_user(root, "fx-plain-user", "fx-plain", "MARKER_PLAIN_USER");
    one_of(&alias_build(mode, root).await?, &["MARKER_PLAIN_MAIN", "MARKER_PLAIN_MODULE"])
}

/// Case (d): a workspace member outside the app, linked as `node_modules/@acme/ui`.
async fn member_case(mode: Mode) -> Result<(), String> {
    let fixture = alias_app(mode, "\"@acme/ui\": [\"./node_modules/@acme/ui\"]", "@acme/ui", "ui-user");
    let root = &fixture.root;
    let outside = ferrobase_testlog::private_tempdir();
    let member = outside.path().canonicalize().unwrap().join("ui");
    dual_package(&member, "@acme/ui", "UI");
    std::fs::create_dir_all(root.join("node_modules/@acme")).unwrap();
    std::os::unix::fs::symlink(&member, root.join("node_modules/@acme/ui")).unwrap();
    bare_user(root, "ui-user", "@acme/ui", "MARKER_UI_USER");
    one_of(&alias_build(mode, root).await?, &["MARKER_UI_ESM", "MARKER_UI_CJS"])
}

/// G47: a tsconfig alias to a package DIRECTORY (`"@tanstack/db": ["./node_modules/@tanstack/db"]`, as the example had)
/// gives the file that a bare import of the package gives: the `exports` entry, not the main fields, so a dual package
/// has one copy in the bundle. Cases: (a) TanStack DB (web: a dual stand-in; native: the fixture's real package, whose
/// `InvalidSourceError` must be in the bundle as many times as in the same app with no alias), (b) a subpath alias, (c) a package
/// with no `exports` (a guard), (d) a linked workspace member.
#[tokio::test]
async fn a_tsconfig_alias_to_a_package_directory_gives_the_file_of_a_bare_import() {
    let mut failing = Vec::new();
    for mode in WITH_DEV {
        for case in ['a', 'b', 'c', 'd'] {
            let result = match case {
                'a' => tanstack_case(mode).await,
                'b' => subpath_case(mode).await,
                'c' => plain_case(mode).await,
                _ => member_case(mode).await,
            };
            if let Err(why) = result {
                failing.push((mode, case, why));
            }
        }
    }
    let pairs: Vec<(Mode, char)> = failing.iter().map(|(mode, case, _)| (*mode, *case)).collect();
    assert!(failing.is_empty(), "the alias gave another file than the bare import (mode, case): {pairs:?}\n{failing:#?}");
}

/// A stand-in `@tanstack/db` with the layout of the real one: `main` is `dist/cjs/index.cjs`, `module` and the `import`
/// condition are `dist/esm/index.js`. The `exports` map has `import` before `require`, as the real one has. On the web
/// the resolver adds `import` for an import and `require` for a `require()`, so a `require()` gets the CommonJS file.
fn dual_tanstack_db(root: &Path) {
    let db = root.join("node_modules/@tanstack/db");
    write(
        &db,
        "package.json",
        "{\"name\": \"@tanstack/db\", \"main\": \"dist/cjs/index.cjs\", \"module\": \"dist/esm/index.js\", \
         \"exports\": {\".\": {\"import\": \"./dist/esm/index.js\", \"require\": \"./dist/cjs/index.cjs\"}}}",
    );
    write(&db, "dist/esm/index.js", "export const marker = 'MARKER_DB_ESM'\n");
    write(&db, "dist/cjs/index.cjs", "module.exports = { marker: 'MARKER_DB_CJS' }\n");
}

/// G47, R3: the backstop compares the files of each entry of a one-copy package. Two files of `@tanstack/db` stop the
/// build with `client_package_two_copies`, which names both files and both importers: (a) a tsconfig alias to the
/// package's CommonJS file next to a bare import (the `import` file), (b) a `require()` and an `import` of the dual
/// package (on the web, where a `require()` takes the `require` condition). Twin: the
/// same apps with neither the alias nor the `require()` build.
#[tokio::test]
async fn two_files_of_one_copy_package_stop_the_build() {
    let mut took_two = Vec::new();
    for mode in WITH_DEV {
        for shape in ['a', 'b'] {
            for twin in [false, true] {
                let alias =
                    if shape == 'a' && !twin { "\"@tanstack/db\": [\"./node_modules/@tanstack/db/dist/cjs/index.cjs\"]" } else { "" };
                let user = if shape == 'b' && !twin { "fx-cjs-user" } else { "@tanstack/react-db" };
                let fixture = alias_app(mode, alias, "@tanstack/db", "@tanstack/react-db");
                let root = &fixture.root;
                if matches!(mode, Mode::Web | Mode::DevWeb) {
                    dual_tanstack_db(root);
                }
                bare_user(root, "@tanstack/react-db", "@tanstack/db", "MARKER_APP_REACT_DB");
                if user == "fx-cjs-user" {
                    let cjs_user = root.join("node_modules/fx-cjs-user");
                    write(&cjs_user, "package.json", "{\"name\": \"fx-cjs-user\", \"main\": \"index.cjs\"}");
                    write(&cjs_user, "index.cjs", "module.exports = require('@tanstack/db')\n");
                    write(
                        root,
                        "app/index.tsx",
                        "import { marker } from '@tanstack/react-db'\nimport * as cjs from 'fx-cjs-user'\n\
                         export default function Page() { return JSON.stringify([marker, cjs]) }\n",
                    );
                }
                let result = run(mode, root, Vec::new(), "").await;
                if twin {
                    result.unwrap_or_else(|errors| panic!("{mode:?} {shape}: the twin failed: {errors:#?}"));
                    continue;
                }
                let errors = match result {
                    Ok(text) => {
                        let markers: Vec<&str> = ["MARKER_DB_ESM", "MARKER_DB_CJS"].into_iter().filter(|m| text.contains(m)).collect();
                        took_two.push((mode, shape, markers));
                        continue;
                    }
                    Err(errors) => errors,
                };
                let importer = if shape == 'a' { "app/index.tsx" } else { "node_modules/fx-cjs-user/index.cjs" };
                assert_first(
                    mode,
                    &errors,
                    "client_package_two_copies",
                    &["@tanstack/db", "dist/cjs/index.cjs", "dist/esm/index.js", importer, "node_modules/@tanstack/react-db/index.js"],
                );
                let message = &errors[0].message;
                assert!(!message.contains(root.to_str().unwrap()), "{mode:?} {shape}: {message}");
            }
        }
    }
    assert!(took_two.is_empty(), "the build took two files of one entry (mode, shape): {took_two:?}");
}

/// The packages of the dev test of plan nb-nb5: `fx-fb-root`, whose `exports` match no native condition (its main
/// fields give `rn.js`), and `fx-fb-req`, whose `exports` have only `import` (its `main` is CommonJS); and the route
/// `app/index.tsx` ([`fallback_app_route`]).
fn fallback_app(root: &Path, turn: u32) {
    let fb_root = root.join("node_modules/fx-fb-root");
    write(
        &fb_root,
        "package.json",
        "{\"name\": \"fx-fb-root\", \"main\": \"./main.js\", \"react-native\": \"./rn.js\", \"exports\": {\".\": {\"node\": \"./exp.js\"}}}",
    );
    for (file, suffix) in [("main.js", "MAIN"), ("rn.js", "RN"), ("exp.js", "EXP")] {
        write(&fb_root, file, &format!("export const m = 'MARKER_FXFBROOT_{suffix}'\n"));
    }
    let req = root.join("node_modules/fx-fb-req");
    write(&req, "package.json", "{\"name\": \"fx-fb-req\", \"main\": \"./main.cjs\", \"exports\": {\".\": {\"import\": \"./exp.js\"}}}");
    write(&req, "main.cjs", "exports.m = 'MARKER_FXFBREQ_MAIN'\n");
    write(&req, "exp.js", "export const m = 'MARKER_FXFBREQ_EXP'\n");
    fallback_app_route(root, turn);
}

/// The specifiers of the `exports_fallback` warnings of `app/index.tsx` in `warnings` that name one of `specifiers`,
/// each with the number of its warnings.
fn fallback_counts<'a>(warnings: &[Diagnostic], specifiers: &[&'a str]) -> BTreeMap<&'a str, usize> {
    let mut counts = BTreeMap::new();
    for warning in warnings.iter().filter(|w| w.code == "exports_fallback" && w.file.as_deref() == Some("app/index.tsx")) {
        for specifier in specifiers.iter().filter(|specifier| warning.message.contains(&format!("`{specifier}`"))) {
            *counts.entry(*specifier).or_default() += 1;
        }
    }
    counts
}

/// Plan nb-nb5: an `exports` miss falls back to the main fields in a build and in a dev session, with one
/// `exports_fallback` warning each. In the dev session, `fx-fb-root` then gets a `react-native` condition: the next
/// task takes its `exports` file and warns only for `fx-fb-req`. Before that, a change of its `react-native` field (still a
/// miss) is taken: the cache of the fallback resolver is cleared on each change.
#[tokio::test]
async fn an_exports_miss_falls_back_in_dev_and_follows_a_change() {
    for mode in [Mode::Native, Mode::DevNative] {
        let fixture = app(mode);
        let root = &fixture.root;
        fallback_app(root, 1);
        if mode == Mode::Native {
            let text = built(mode, root, Vec::new()).await;
            assert!(text.contains("MARKER_FXFBROOT_RN") && text.contains("MARKER_FXFBREQ_MAIN"), "{mode:?}: no main field's file");
            continue;
        }
        let (dev, first) = DevNative::start(root, options(Platform::Ios)).await.unwrap();
        if let Err(errors) = first.build {
            dev.close().await.unwrap();
            panic!("{mode:?}: the first build failed: {errors:#?}");
        }
        let text = dev.bundle().await.unwrap().build_text.to_string();
        let first_counts = fallback_counts(&first.warnings, &["fx-fb-root", "fx-fb-req"]);
        // A miss to a miss: the `react-native` field names another file. Only the fallback resolver reads it, so the
        // task takes the new file only when its cache was cleared (`build_start` of the change task; `watch_change`
        // clears it too, so this does not pin that call alone).
        let fb_root = root.join("node_modules/fx-fb-root");
        write(&fb_root, "rn2.js", "export const m = 'MARKER_FXFBROOT_RN2'\n");
        write(
            &fb_root,
            "package.json",
            "{\"name\": \"fx-fb-root\", \"main\": \"./main.js\", \"react-native\": \"./rn2.js\", \"exports\": {\".\": {\"node\": \"./exp.js\"}}}",
        );
        fallback_app_route(root, 2);
        let changes = [
            FileChange { path: fb_root.join("rn2.js"), kind: ChangeKind::Create },
            FileChange { path: fb_root.join("package.json"), kind: ChangeKind::Update },
            FileChange { path: root.join("app/index.tsx"), kind: ChangeKind::Update },
        ];
        let moved = dev.change(&changes).await;
        let moved_result = moved.build.map(|_| ());
        let moved_text = dev.bundle().await.unwrap().build_text.to_string();
        // A miss to a hit.
        write(
            &fb_root,
            "package.json",
            "{\"name\": \"fx-fb-root\", \"main\": \"./main.js\", \"react-native\": \"./rn2.js\", \"exports\": {\".\": {\"react-native\": \"./exp.js\"}}}",
        );
        fallback_app_route(root, 3);
        let changes = [
            FileChange { path: fb_root.join("package.json"), kind: ChangeKind::Update },
            FileChange { path: root.join("app/index.tsx"), kind: ChangeKind::Update },
        ];
        let task = dev.change(&changes).await;
        let result = task.build.map(|_| ());
        let next = dev.bundle().await.unwrap().build_text.to_string();
        dev.close().await.unwrap();
        assert!(text.contains("MARKER_FXFBROOT_RN") && text.contains("MARKER_FXFBREQ_MAIN"), "{mode:?}: no main field's file");
        assert_eq!(first_counts, BTreeMap::from([("fx-fb-req", 1), ("fx-fb-root", 1)]), "{mode:?}: {:#?}", first.warnings);
        moved_result.unwrap_or_else(|errors| panic!("{mode:?}: the build after the main field change failed: {errors:#?}"));
        assert!(moved_text.contains("MARKER_FXFBROOT_RN2"), "{mode:?}: the build after the main field change did not take the new file");
        let moved_counts = fallback_counts(&moved.warnings, &["fx-fb-root", "fx-fb-req"]);
        assert_eq!(moved_counts, BTreeMap::from([("fx-fb-req", 1), ("fx-fb-root", 1)]), "{mode:?}: {:#?}", moved.warnings);
        result.unwrap_or_else(|errors| panic!("{mode:?}: the build after the change failed: {errors:#?}"));
        assert!(next.contains("MARKER_FXFBROOT_EXP"), "{mode:?}: the build after the change did not take the exports file");
        let next_counts = fallback_counts(&task.warnings, &["fx-fb-root", "fx-fb-req"]);
        assert_eq!(next_counts, BTreeMap::from([("fx-fb-req", 1)]), "{mode:?}: {:#?}", task.warnings);
    }
}

/// The route `app/index.tsx` of [`fallback_app`], which imports `fx-fb-root` and requires `fx-fb-req` (`turn` makes
/// another text of it).
fn fallback_app_route(root: &Path, turn: u32) {
    write(
        root,
        "app/index.tsx",
        &format!(
            "import {{ m }} from 'fx-fb-root'\nconst req = require('fx-fb-req')\nexport default function Page() {{ return JSON.stringify([m, req.m, {turn}]) }}\n"
        ),
    );
}

/// Plan nb-nb5, R7: a one-copy package that the `import` kind resolves by its `exports` and the `require` kind by the
/// fallback to its `main` has two files, and the backstop stops the native build with `client_package_two_copies`
/// (Metro would bundle two copies). Twin: with no `require()` the build takes the `exports` file only.
#[tokio::test]
async fn a_one_copy_package_that_falls_back_for_one_kind_stops_the_native_build() {
    for mode in [Mode::Native, Mode::DevNative] {
        for twin in [false, true] {
            let fixture = alias_app(mode, "", "@tanstack/db", "@tanstack/react-db");
            let root = &fixture.root;
            // `alias_app` made `node_modules/@tanstack` a directory of links: the stand-in replaces the link, not the fixture.
            std::fs::remove_file(root.join("node_modules/@tanstack/db")).unwrap();
            let db = root.join("node_modules/@tanstack/db");
            write(
                &db,
                "package.json",
                "{\"name\": \"@tanstack/db\", \"main\": \"./dist/cjs/index.cjs\", \"exports\": {\".\": {\"import\": \"./dist/esm/index.js\"}}}",
            );
            write(&db, "dist/esm/index.js", "export const marker = 'MARKER_DB_ESM'\n");
            write(&db, "dist/cjs/index.cjs", "module.exports = { marker: 'MARKER_DB_CJS' }\n");
            bare_user(root, "@tanstack/react-db", "@tanstack/db", "MARKER_APP_REACT_DB");
            if !twin {
                let cjs_user = root.join("node_modules/fx-cjs-user");
                write(&cjs_user, "package.json", "{\"name\": \"fx-cjs-user\", \"main\": \"index.cjs\"}");
                write(&cjs_user, "index.cjs", "module.exports = require('@tanstack/db')\n");
                write(
                    root,
                    "app/index.tsx",
                    "import { marker } from '@tanstack/react-db'\nimport * as cjs from 'fx-cjs-user'\n\
                     export default function Page() { return JSON.stringify([marker, cjs]) }\n",
                );
            }
            let result = run(mode, root, Vec::new(), "").await;
            if twin {
                let text = result.unwrap_or_else(|errors| panic!("{mode:?}: the twin failed: {errors:#?}"));
                assert!(text.contains("MARKER_DB_ESM") && !text.contains("MARKER_DB_CJS"), "{mode:?}: the twin took the wrong file");
                continue;
            }
            let errors = match result {
                Ok(text) => panic!(
                    "{mode:?}: the build took both files: ESM {}, CJS {}",
                    text.contains("MARKER_DB_ESM"),
                    text.contains("MARKER_DB_CJS")
                ),
                Err(errors) => errors,
            };
            assert_first(
                mode,
                &errors,
                "client_package_two_copies",
                &[
                    "@tanstack/db",
                    "dist/cjs/index.cjs",
                    "dist/esm/index.js",
                    "node_modules/fx-cjs-user/index.cjs",
                    "node_modules/@tanstack/react-db/index.js",
                ],
            );
            let message = &errors[0].message;
            assert!(!message.contains(root.to_str().unwrap()), "{mode:?}: {message}");
        }
    }
}

/// Plan nb-nb5 (Review Focus 3): a fallback file that is server code is refused as server code. `node_modules/fx-fb-srv`
/// is a link to the package `notes`, whose main field names its server file; the app imports it by that name. With an
/// `exports` miss the fallback takes the main field's file and the guard of server code speaks
/// (`server_code_imported`), as for the twin with no `exports`.
#[tokio::test]
async fn an_exports_fallback_to_server_code_is_refused_as_server_code() {
    for mode in [Mode::Native, Mode::DevNative] {
        for exports in [true, false] {
            let fixture = app(mode);
            let root = &fixture.root;
            let packages = notes_and_extra(root, "export default function E() { return 'MARKER_EXTRA' }\n", false);
            write(root, "packages/notes/server/util.ts", "export const m = 'MARKER_REFUSED'\n");
            let fields = if exports { ", \"exports\": {\".\": {\"node\": \"./schema.ts\"}}" } else { "" };
            write(root, "packages/notes/package.json", &format!("{{\"name\": \"fx-fb-srv\", \"main\": \"./server/util.ts\"{fields}}}"));
            std::os::unix::fs::symlink(root.join("packages/notes"), root.join("node_modules/fx-fb-srv")).unwrap();
            write(root, "app/index.tsx", "import { m } from 'fx-fb-srv'\nexport default function Page() { return m }\n");
            let Err(errors) = run(mode, root, packages, "").await else { panic!("{mode:?} exports {exports}: the build took server code") };
            assert!(!format!("{errors:?}").contains("MARKER_REFUSED"), "{mode:?} exports {exports}: {errors:#?}");
            assert_first(mode, &errors, "server_code_imported", &["app/index.tsx"]);
            assert!(!format!("{errors:?}").contains(root.to_str().unwrap()), "{mode:?} exports {exports}: {errors:#?}");
        }
    }
}

/// G47, R3: three files of one entry, and the message names all of them, each with its importer, in the order of their
/// names. `app/index.tsx` takes a file alias (`dist/umd/index.js`), the stand-in `@tanstack/react-db` imports the
/// package (`dist/esm/index.js`), and `fx-cjs-user` requires it (`dist/cjs/index.cjs`). A dev web session compiles the
/// route lazily (no `build_end`), and its message is the same as the build's.
#[tokio::test]
async fn three_files_of_one_copy_package_give_one_message() {
    let mut messages = BTreeMap::new();
    for mode in [Mode::Web, Mode::DevWeb] {
        let fixture =
            alias_app(mode, "\"@tanstack/db\": [\"./node_modules/@tanstack/db/dist/umd/index.js\"]", "@tanstack/db", "@tanstack/react-db");
        let root = &fixture.root;
        dual_tanstack_db(root);
        write(&root.join("node_modules/@tanstack/db"), "dist/umd/index.js", "export const marker = 'MARKER_DB_UMD'\n");
        bare_user(root, "@tanstack/react-db", "@tanstack/db", "MARKER_APP_REACT_DB");
        let cjs_user = root.join("node_modules/fx-cjs-user");
        write(&cjs_user, "package.json", "{\"name\": \"fx-cjs-user\", \"main\": \"index.cjs\"}");
        write(&cjs_user, "index.cjs", "module.exports = require('@tanstack/db')\n");
        write(
            root,
            "app/index.tsx",
            "import * as db from '@tanstack/db'\nimport { marker } from '@tanstack/react-db'\nimport * as cjs from 'fx-cjs-user'\n\
             export default function Page() { return JSON.stringify([db, marker, cjs]) }\n",
        );
        let Err(errors) = run(mode, root, Vec::new(), "").await else { panic!("{mode:?}: the build took three files of one entry") };
        let want = "node_modules/@tanstack/db/dist/cjs/index.cjs (imported by node_modules/fx-cjs-user/index.cjs) and \
                    node_modules/@tanstack/db/dist/esm/index.js (imported by node_modules/@tanstack/react-db/index.js) and \
                    node_modules/@tanstack/db/dist/umd/index.js (imported by app/index.tsx)";
        assert_first(mode, &errors, "client_package_two_copies", &["@tanstack/db", want]);
        messages.insert(format!("{mode:?}"), errors[0].message.clone());
    }
    let texts: std::collections::BTreeSet<&String> = messages.values().collect();
    assert_eq!(texts.len(), 1, "the build and the dev compile gave other messages: {messages:#?}");
}

/// G47, in a dev session: the package entry of an alias follows a change of the package. A package of the app
/// (`lib/ui`, not in `node_modules`) renames its `exports` file between two builds; the next build takes the new file,
/// with no error (a resolver cache kept from the first build would give the old file, which no longer exists).
#[tokio::test]
async fn a_dev_build_takes_the_new_exports_file_of_an_aliased_package() {
    let fixture = alias_app(Mode::DevNative, "\"@acme/ui\": [\"./lib/ui\"]", "@acme/ui", "ui-user");
    let root = &fixture.root;
    let ui = root.join("lib/ui");
    write(&ui, "package.json", "{\"name\": \"@acme/ui\", \"main\": \"main.js\", \"exports\": {\".\": \"./a.js\"}}");
    write(&ui, "main.js", "export const marker = 'MARKER_UI_MAIN'\n");
    write(&ui, "a.js", "export const marker = 'MARKER_UI_A'\n");
    // The stand-in `ui-user` of `alias_app` imports `@acme/ui` bare, which only the alias resolves: the route alone.
    write(root, "app/index.tsx", "import * as dep from '@acme/ui'\nexport default function Page() { return JSON.stringify([dep]) }\n");
    let (dev, first) = DevNative::start(root, options(Platform::Ios)).await.unwrap();
    first.build.unwrap_or_else(|errors| panic!("the first build failed: {errors:#?}"));
    let text = dev.bundle().await.unwrap().build_text.to_string();
    assert!(text.contains("MARKER_UI_A") && !text.contains("MARKER_UI_MAIN"), "the first build did not take the exports file");
    write(&ui, "b.js", "export const marker = 'MARKER_UI_B'\n");
    write(&ui, "package.json", "{\"name\": \"@acme/ui\", \"main\": \"main.js\", \"exports\": {\".\": \"./b.js\"}}");
    std::fs::remove_file(ui.join("a.js")).unwrap();
    write(root, "app/index.tsx", "import * as dep from '@acme/ui'\nexport default function Page() { return JSON.stringify([dep, 2]) }\n");
    let changes = [
        FileChange { path: ui.join("b.js"), kind: ChangeKind::Create },
        FileChange { path: ui.join("package.json"), kind: ChangeKind::Update },
        FileChange { path: ui.join("a.js"), kind: ChangeKind::Delete },
        FileChange { path: root.join("app/index.tsx"), kind: ChangeKind::Update },
    ];
    let task = dev.change(&changes).await;
    let result = task.build.map(|_| ());
    let text = dev.bundle().await.unwrap().build_text.to_string();
    dev.close().await.unwrap();
    result.unwrap_or_else(|errors| panic!("the build after the rename failed: {errors:#?}"));
    assert!(text.contains("MARKER_UI_B"), "the build after the rename did not take the new exports file");
}

/// G47, in a dev session: the one-copy backstop follows a change of a one-copy package. The dual stand-in `@tanstack/db`
/// renames its `import` file between two builds; the next build takes the new file with no `client_package_two_copies`
/// (a file map kept from the first build would hold the old file as a second file of the entry).
#[tokio::test]
async fn a_dev_build_takes_the_new_entry_file_of_a_one_copy_package() {
    let fixture = alias_app(Mode::DevNative, "", "@tanstack/db", "@tanstack/react-db");
    let root = &fixture.root;
    // `alias_app` made `node_modules/@tanstack` a directory of links: the stand-in replaces the link, not the fixture.
    std::fs::remove_file(root.join("node_modules/@tanstack/db")).unwrap();
    dual_tanstack_db(root);
    bare_user(root, "@tanstack/react-db", "@tanstack/db", "MARKER_APP_REACT_DB");
    let (dev, first) = DevNative::start(root, options(Platform::Ios)).await.unwrap();
    first.build.unwrap_or_else(|errors| panic!("the first build failed: {errors:#?}"));
    let text = dev.bundle().await.unwrap().build_text.to_string();
    assert!(text.contains("MARKER_DB_ESM"), "the first build did not take the import file");
    let db = root.join("node_modules/@tanstack/db");
    write(&db, "dist/esm/next.js", "export const marker = 'MARKER_DB_NEXT'\n");
    write(
        &db,
        "package.json",
        "{\"name\": \"@tanstack/db\", \"main\": \"dist/cjs/index.cjs\", \
         \"exports\": {\".\": {\"import\": \"./dist/esm/next.js\", \"require\": \"./dist/cjs/index.cjs\"}}}",
    );
    std::fs::remove_file(db.join("dist/esm/index.js")).unwrap();
    write(
        root,
        "app/index.tsx",
        "import * as dep from '@tanstack/db'\nimport { marker } from '@tanstack/react-db'\n\
         export default function Page() { return JSON.stringify([dep, marker, 2]) }\n",
    );
    let changes = [
        FileChange { path: db.join("dist/esm/next.js"), kind: ChangeKind::Create },
        FileChange { path: db.join("package.json"), kind: ChangeKind::Update },
        FileChange { path: db.join("dist/esm/index.js"), kind: ChangeKind::Delete },
        FileChange { path: root.join("app/index.tsx"), kind: ChangeKind::Update },
    ];
    let task = dev.change(&changes).await;
    let result = task.build.map(|_| ());
    let text = dev.bundle().await.unwrap().build_text.to_string();
    dev.close().await.unwrap();
    result.unwrap_or_else(|errors| panic!("the build after the rename failed: {errors:#?}"));
    assert!(text.contains("MARKER_DB_NEXT"), "the build after the rename did not take the new import file");
}

/// G47, in a dev session: an edit that brings in an npm package with its own copy of `@tanstack/db` stops the task.
/// The scan after the edit resolves only the changed and new modules: the app's copy was resolved by an unchanged
/// route (`app/db-user.tsx`), so the backstop must keep the roots of the session over a partial scan.
#[tokio::test]
async fn a_dev_edit_that_brings_in_a_nested_copy_stops_the_task() {
    let fixture = app(Mode::DevNative);
    let root = &fixture.root;
    write(
        root,
        "app/db-user.tsx",
        "import * as db from '@tanstack/db'\nexport default function DbUser() { return String(Object.keys(db).length) }\n",
    );
    write(root, "app/index.tsx", "export default function Page() { return 'MARKER_HOME' }\n");
    fake_package(root, "widget", "MARKER_WIDGET");
    let widget = root.join("node_modules/widget");
    write(&widget, "index.js", "import * as db from '@tanstack/db'\nexport const marker = ['MARKER_WIDGET', db]\n");
    fake_package(&widget, "@tanstack/db", "MARKER_OWN_COPY");
    let (dev, first) = DevNative::start(root, options(Platform::Ios)).await.unwrap();
    first.build.unwrap_or_else(|errors| panic!("the first build failed: {errors:#?}"));
    write(root, "app/index.tsx", "import { marker } from 'widget'\nexport default function Page() { return String(marker) }\n");
    let task = dev.change(&[FileChange { path: root.join("app/index.tsx"), kind: ChangeKind::Update }]).await;
    dev.close().await.unwrap();
    let errors = task.build.err().unwrap_or_else(|| panic!("the task took two copies"));
    assert_first(Mode::DevNative, &errors, "client_package_two_copies", &["@tanstack/db", "node_modules/widget/node_modules/@tanstack/db"]);
}

/// G47, dev web: the roots of the one-copy backstop live as long as the session's engine. A route compiled lazily
/// resolves the app's `@tanstack/db`; a change task and the compile itself queue partial scans; a later route brings in
/// an npm package with its own copy, and its compile stops with `client_package_two_copies`. A partial scan resolves
/// only the changed and new modules, so roots that it emptied would miss the first copy.
#[tokio::test]
async fn a_dev_route_that_brings_in_a_nested_copy_after_other_scans_stops() {
    let fixture = app(Mode::DevWeb);
    let root = &fixture.root;
    fake_react(root, "APP");
    fake_package(root, "@tanstack/db", "MARKER_APP_DB");
    fake_package(root, "widget", "MARKER_WIDGET");
    let widget = root.join("node_modules/widget");
    write(&widget, "index.js", "import * as db from '@tanstack/db'\nexport const marker = ['MARKER_WIDGET', db]\n");
    fake_package(&widget, "@tanstack/db", "MARKER_OWN_COPY");
    write(root, "app/a.tsx", "import * as db from '@tanstack/db'\nexport default function A() { return String(Object.keys(db).length) }\n");
    write(root, "app/b.tsx", "import { marker } from 'widget'\nexport default function B() { return String(marker) }\n");
    let (dev, first) = DevWeb::start(root, DevOptions::default()).await.unwrap();
    first.build.unwrap_or_else(|errors| panic!("the first build failed: {errors:#?}"));
    dev.register_client("c1").await;
    let a = dev.lazy("app/a.tsx?rolldown-lazy=1", "c1").await;
    write(root, "app/index.tsx", "export default function Page() { return 'MARKER_SHELL_HOME_2' }\n");
    let task = dev.change(&[FileChange { path: root.join("app/index.tsx"), kind: ChangeKind::Update }]).await;
    let b = dev.lazy("app/b.tsx?rolldown-lazy=1", "c1").await;
    dev.close().await.unwrap();
    assert!(a.is_ok(), "the route a failed");
    task.build.unwrap_or_else(|errors| panic!("the change failed: {errors:#?}"));
    let Err(LazyError::Failed(errors)) = b else { panic!("the route b took a second copy") };
    assert_first(Mode::DevWeb, &errors, "client_package_two_copies", &["@tanstack/db", "node_modules/widget/node_modules/@tanstack/db"]);
}

/// NB-2: a value import and a `const` of its name.
const DUP_IMPORT: &str = "import { a } from './x'\nconst a = 1\nexport const marker = ['MARKER_DUP', a]\n";
/// NB-2: two functions of one name in a module.
const DUP_FUNCTION: &str =
    "export const marker = 'MARKER_TWICE'\nfunction g() { return 1 }\nfunction g() { return 2 }\nexport const v = g()\n";

/// NB-2: an app for `mode` whose route shows `marker` of `lib/dup`, with a `lib/x.ts` that exports `a`, and then `files`.
fn dup_app(mode: Mode, files: &[(&str, &str)]) -> Fixture {
    let fixture = app(mode);
    write(
        &fixture.root,
        "app/index.tsx",
        "import { marker } from '../lib/dup'\nexport default function Page() { return String(marker) }\n",
    );
    write(&fixture.root, "lib/x.ts", "export const a = 2\n");
    for (path, text) in files {
        write(&fixture.root, path, text);
    }
    fixture
}

/// NB-2: why `result` does not stop with `duplicate_declaration` at `file:line:column` as its first diagnostic, with
/// each of `says` in its message; `None` when it does.
fn not_duplicate(result: &Result<String, Vec<Diagnostic>>, file: &str, line: usize, column: usize, says: &[&str]) -> Option<String> {
    let Err(errors) = result else { return Some("build passed".to_string()) };
    let Some(first) = errors.first() else { return Some("no diagnostic".to_string()) };
    let place = (first.code.as_str(), first.file.as_deref(), first.line, first.column);
    if place != ("duplicate_declaration", Some(file), Some(line), Some(column)) || !says.iter().all(|text| first.message.contains(text)) {
        return Some(format!("{errors:#?}"));
    }
    None
}

/// NB-2: why `result` is not a build whose text holds `marker`; `None` when it is.
fn not_built_with(result: &Result<String, Vec<Diagnostic>>, marker: &str) -> Option<String> {
    match result {
        Ok(text) if text.contains(marker) => None,
        Ok(_) => Some(format!("the build has no {marker}")),
        Err(errors) => Some(format!("{errors:#?}")),
    }
}

/// NB-2, Metro's rule: a TypeScript module that declares a name twice where Babel refuses it stops the build, web and
/// native, production and dev, with the file, line and column of the second declaration and the place of the first.
#[tokio::test]
async fn a_module_that_declares_an_import_name_again_stops_the_build() {
    let cases = [("import", DUP_IMPORT, 2, 7, "line 1, column 10"), ("function", DUP_FUNCTION, 3, 10, "line 2, column 10")];
    let mut failing = Vec::new();
    for mode in WITH_DEV {
        for (case, text, line, column, first) in cases {
            let fixture = dup_app(mode, &[("lib/dup.ts", text)]);
            let result = run(mode, &fixture.root, Vec::new(), "").await;
            if let Some(why) = not_duplicate(&result, "lib/dup.ts", line, column, &[first]) {
                failing.push(format!("{mode:?} {case}: {why}"));
            }
        }
    }
    assert!(failing.is_empty(), "{failing:#?}");
}

/// NB-2, R1: React Compiler prints a compiled module again, so the check reads the module as written: the place is the
/// line and column of the file. The twin builds prove that the compiler compiles this page.
#[tokio::test]
async fn a_compiled_component_with_a_duplicate_names_its_place_in_the_source() {
    let page = "\nexport default function Page({ n }: { n: number }) {\n    const [v] = [n * 2]\n    return <>{v}</>\n}\n\n";
    let no_memo = page.replace("{\n    const [v]", "{\n    'use no memo'\n    const [v]");
    let mut compiled = Vec::new();
    for text in [page.to_string(), no_memo] {
        let fixture = app(Mode::Native);
        write(&fixture.root, "app/index.tsx", &text);
        let out = ferrobase_testlog::private_tempdir();
        let output = build_native(&fixture.root, &out.path().join("native"), &native_options(CompileWatch::default())).await.unwrap();
        compiled.push(output.react_compiler.compiled_files);
    }
    assert_eq!(compiled[0], compiled[1] + 1, "React Compiler does not compile the page: {compiled:?}");

    let source = format!("import {{ a }} from '../lib/x'\n{page}const a = 1\nexport const b = a\n");
    let mut failing = Vec::new();
    for mode in [Mode::Native, Mode::DevNative] {
        let fixture = dup_app(mode, &[("app/index.tsx", &source)]);
        let result = run(mode, &fixture.root, Vec::new(), "").await;
        if let Some(why) = not_duplicate(&result, "app/index.tsx", 8, 7, &["line 1, column 10"]) {
            failing.push(format!("{mode:?}: {why}"));
        }
    }
    assert!(failing.is_empty(), "{failing:#?}");
}

/// NB-2, R1: the worklets step strips TypeScript (and elides an import) before Rolldown parses the module, so the check
/// reads the module as written: the duplicate that the strip hides stops the build, and the enum that the strip makes a
/// `var` still builds, as in Babel.
#[tokio::test]
async fn a_worklets_module_is_judged_as_written() {
    let refused = "import { a } from './x'\nconst a = 1\nexport function f() { 'worklet'; return a }\nexport const marker = 'MARKER_WK'\n";
    let accepted =
        "import { a } from './x'\nenum a { A }\nexport function f() { 'worklet'; return 1 }\nexport const marker = ['MARKER_WK_OK', a]\n";
    let mut failing = Vec::new();
    for mode in [Mode::Native, Mode::DevNative] {
        let fixture = dup_app(mode, &[("lib/dup.ts", refused)]);
        let result = run(mode, &fixture.root, Vec::new(), "").await;
        if let Some(why) = not_duplicate(&result, "lib/dup.ts", 2, 7, &["line 1, column 10"]) {
            failing.push(format!("{mode:?} refused: {why}"));
        }
        let fixture = dup_app(mode, &[("lib/dup.ts", accepted)]);
        if let Some(why) = not_built_with(&run(mode, &fixture.root, Vec::new(), "").await, "MARKER_WK_OK") {
            failing.push(format!("{mode:?} accepted: {why}"));
        }
    }
    assert!(failing.is_empty(), "{failing:#?}");
}

/// NB-2, R2: a JavaScript module is left to Oxc, which refuses the same duplicate as a syntax error.
#[tokio::test]
async fn a_javascript_module_with_the_same_duplicate_is_still_a_syntax_error() {
    let index = "import { marker } from '../lib/dup.js'\nexport default function Page() { return String(marker) }\n";
    for mode in WITH_DEV {
        let fixture = dup_app(mode, &[("app/index.tsx", index), ("lib/dup.js", DUP_IMPORT)]);
        let Err(errors) = run(mode, &fixture.root, Vec::new(), "").await else { panic!("{mode:?}: the build passed") };
        let first = &errors[0];
        // Oxc's place is the first declaration (the import), where this check names the second.
        assert_eq!(
            (first.code.as_str(), first.file.as_deref(), first.line),
            ("syntax_error", Some("lib/dup.js"), Some(1)),
            "{mode:?}: {errors:#?}"
        );
        assert!(errors.iter().all(|e| e.code != "duplicate_declaration"), "{mode:?}: {errors:#?}");
    }
}

/// NB-2: what Babel accepts still builds: an import and a type of one name, a type-only import and a `const`, an overload.
#[tokio::test]
async fn what_babel_accepts_still_builds() {
    let dup = "import { a, type t } from './x'\ntype a = number\nconst t = 1\nfunction f(): void\nfunction f() {}\n\
               export const marker = ['MARKER_OK', t, f]\n";
    let mut failing = Vec::new();
    for mode in WITH_DEV {
        let fixture = dup_app(mode, &[("lib/dup.ts", dup), ("lib/x.ts", "export const a = 2\nexport type t = string\n")]);
        if let Some(why) = not_built_with(&run(mode, &fixture.root, Vec::new(), "").await, "MARKER_OK") {
            failing.push(format!("{mode:?}: {why}"));
        }
    }
    assert!(failing.is_empty(), "{failing:#?}");
}

/// The text of each lazy route of a dev web session, as [`run`] reads them, or the diagnostics of the first that fails.
async fn lazy_text(dev: &DevWeb) -> Result<String, Vec<Diagnostic>> {
    let mut text = String::new();
    for id in dev.lazy_ids() {
        match dev.lazy(&id, "c1").await {
            Ok(chunk) => text.push_str(&chunk.code),
            Err(LazyError::Failed(errors)) => return Err(errors),
            Err(LazyError::Unknown) => panic!("{id}: the id of a route is unknown"),
        }
    }
    Ok(text)
}

/// NB-2, in a dev session: the module that stopped the build with `duplicate_declaration` builds after the edit that
/// fixes it (the check judges each transform of the module again).
#[tokio::test]
async fn a_dev_edit_that_fixes_a_duplicate_builds() {
    let fixed = "import { a } from './x'\nexport const marker = ['MARKER_DUP', a]\n";

    let fixture = dup_app(Mode::DevNative, &[("lib/dup.ts", DUP_IMPORT)]);
    let root = &fixture.root;
    let (dev, first) = DevNative::start(root, options(Platform::Ios)).await.unwrap();
    let before = first.build.map(|_| String::new());
    write(root, "lib/dup.ts", fixed);
    let task = dev.change(&[FileChange { path: root.join("lib/dup.ts"), kind: ChangeKind::Update }]).await;
    let after = match task.build {
        Ok(_) => Ok(dev.bundle().await.unwrap().build_text.to_string()),
        Err(errors) => Err(errors),
    };
    dev.close().await.unwrap();
    let native = (before, after);

    let fixture = dup_app(Mode::DevWeb, &[("lib/dup.ts", DUP_IMPORT)]);
    let root = &fixture.root;
    let (dev, first) = DevWeb::start(root, DevOptions::default()).await.unwrap();
    first.build.unwrap_or_else(|errors| panic!("DevWeb: the first build failed: {errors:#?}"));
    dev.register_client("c1").await;
    let before = lazy_text(&dev).await;
    write(root, "lib/dup.ts", fixed);
    let task = dev.change(&[FileChange { path: root.join("lib/dup.ts"), kind: ChangeKind::Update }]).await;
    let after = match task.build {
        Ok(_) => lazy_text(&dev).await,
        Err(errors) => Err(errors),
    };
    dev.close().await.unwrap();

    for (mode, (before, after)) in [(Mode::DevNative, native), (Mode::DevWeb, (before, after))] {
        if let Some(why) = not_duplicate(&before, "lib/dup.ts", 2, 7, &["line 1, column 10"]) {
            panic!("{mode:?}, before the edit: {why}");
        }
        if let Some(why) = not_built_with(&after, "MARKER_DUP") {
            panic!("{mode:?}, after the edit: {why}");
        }
    }
}

/// NB-2, R1 in a dev session with Fast Refresh: the dev footer (`import.meta.hot…`) makes no file a module. A file with
/// no module syntax and two functions of one name (a script for Metro, which allows the pair) still builds, because the
/// check reads the loaded text, not Rolldown's AST of the text with the footer. The native fixture has a refresh runtime,
/// so the footer runs on web and on native.
#[tokio::test]
async fn the_dev_footer_makes_no_script_a_module() {
    let script = "function g() { return 1 }\nfunction g() { return 2 }\n(globalThis as any).MARKER_SCRIPT = g()\n";
    let index = "import '../lib/script'\nexport default function Page() { return 'MARKER_PAGE' }\n";

    let fixture = app(Mode::DevNative);
    let root = &fixture.root;
    write(root, "app/index.tsx", index);
    write(root, "lib/script.ts", script);
    let options = ferrobase_build::NativeDevOptions { fast_refresh: true, ..options(Platform::Ios) };
    let (dev, first) = DevNative::start(root, options).await.unwrap();
    let native = match first.build {
        Ok(_) => Ok(dev.bundle().await.unwrap().build_text.to_string()),
        Err(errors) => Err(errors),
    };
    dev.close().await.unwrap();

    let fixture = app(Mode::DevNative);
    let root = &fixture.root;
    write(root, "app/index.tsx", index);
    write(root, "lib/script.ts", script);
    let (dev, first) = DevWeb::start(root, DevOptions { fast_refresh: true, ..DevOptions::default() }).await.unwrap();
    // The index route only: other routes of the native fixture import files that the web build refuses.
    let web = match first.build {
        Ok(_) => {
            dev.register_client("c1").await;
            match dev.lazy("app/index.tsx?rolldown-lazy=1", "c1").await {
                Ok(chunk) => Ok(chunk.code),
                Err(LazyError::Failed(errors)) => Err(errors),
                Err(LazyError::Unknown) => panic!("the id of the index route is unknown"),
            }
        }
        Err(errors) => Err(errors),
    };
    dev.close().await.unwrap();

    let failing: Vec<String> = [(Mode::DevNative, native), (Mode::DevWeb, web)]
        .into_iter()
        .filter_map(|(mode, result)| not_built_with(&result, "MARKER_SCRIPT").map(|why| format!("{mode:?}: {why}")))
        .collect();
    assert!(failing.is_empty(), "{failing:#?}");
}
