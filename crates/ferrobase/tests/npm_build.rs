//! The builds walk the module tree (plan 4g, Task 9; facts B2 and B8): a Ferrobase package of the tree builds with its
//! npm dependencies, an alias import finds its target, and the refusals of the build hold in the tree.

use crate::native_app;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use ferrobase_build::{BuildError, ServerBundle, ServerPackageInput, build_server_bundle_with_files};
use ferrobase_data::package_lock::LockRow;
use ferrobase_packages::npm::rawtar::tgz;
use ferrobase_packages::npm::store::make_writable_for_tests;
use ferrobase_packages::npm::{Integrity, Modules, NpmName, NpmVersion, Store, UnpackLimits};

const LIMITS: UnpackLimits = UnpackLimits { max_bytes: 256 * 1024 * 1024, max_entries: 100_000 };

/// A data directory and an app directory below one private parent. The app has `node_modules/@ferrobase/client`
/// linked to the client of the repository and a `node_modules/react` at 19.1.0.
struct Case {
    parent: tempfile::TempDir,
    /// The data directory is `<app>/data`, not a sibling of the app.
    data_below_app: bool,
}

impl Case {
    fn new() -> Case {
        Case::made(false)
    }

    /// A case whose data directory is below the app, so Node's walk from the tree reaches the app's `node_modules`.
    fn with_data_below_app() -> Case {
        Case::made(true)
    }

    fn made(data_below_app: bool) -> Case {
        let parent = ferrobase_testlog::private_tempdir();
        fs::set_permissions(parent.path(), fs::Permissions::from_mode(0o700)).expect("mode");
        let case = Case { parent, data_below_app };
        for dir in [case.app(), case.data()] {
            fs::create_dir(&dir).expect("dir");
            fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).expect("dir mode");
        }
        let client = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../client").canonicalize().expect("client");
        fs::create_dir_all(case.app().join("node_modules/@ferrobase")).expect("scope dir");
        std::os::unix::fs::symlink(client, case.app().join("node_modules/@ferrobase/client")).expect("client link");
        let react = case.app().join("node_modules/react");
        fs::create_dir_all(&react).expect("react dir");
        fs::write(react.join("package.json"), r#"{"name":"react","version":"19.1.0","main":"index.js"}"#).expect("react package.json");
        fs::write(react.join("index.js"), "export const version = 'react-of-the-app'\n").expect("react index.js");
        case
    }

    fn data(&self) -> PathBuf {
        if self.data_below_app { self.app().join("data") } else { self.parent.path().join("data") }
    }

    fn app(&self) -> PathBuf {
        self.parent.path().join("app")
    }

    fn modules(&self) -> Modules {
        Modules::open(&self.data()).expect("open the module tree")
    }

    /// A lock row of `name@version` whose files (`package.json` and `files`) are put in the store.
    fn stored(&self, name: &str, version: &str, files: &[(&str, &str)], dependencies: &str, peers: &str) -> LockRow {
        let mut all =
            vec![("package.json".to_owned(), format!(r#"{{"name":"{name}","version":"{version}","main":"index.js"}}"#).into_bytes())];
        all.extend(files.iter().map(|(path, text)| ((*path).to_owned(), text.as_bytes().to_vec())));
        let bytes = tgz(&all);
        let integrity = Integrity::of_bytes(&bytes);
        Store::open(&self.data()).expect("open the store").put(&integrity, &bytes, &LIMITS).expect("put");
        LockRow {
            name: name.to_owned(),
            version: version.to_owned(),
            integrity: integrity.to_sri(),
            resolved: format!("http://127.0.0.1:1/{name}/-/{version}.tgz"),
            package: None,
            dependencies: dependencies.to_owned(),
            peers: peers.to_owned(),
            optional: false,
            os: Vec::new(),
            cpu: Vec::new(),
            libc: Vec::new(),
            git: None,
        }
    }

    fn materialize(&self, rows: &[LockRow]) {
        let store = Store::open(&self.data()).expect("open the store");
        if let Err(error) = self.modules().materialize(&store, rows, &self.app()) {
            panic!("materialize: {error}");
        }
    }

    fn package_dir(&self, name: &str, version: &str) -> PathBuf {
        self.modules().package_dir(&NpmName::parse(name).expect("name"), &NpmVersion::parse(version).expect("version"), None)
    }

    fn entry(&self, name: &str, version: &str) -> PathBuf {
        self.data().join("packages/modules").join(format!("{}@{version}", NpmName::parse(name).expect("name").dir_part()))
    }

    /// The server build of the tree packages `packages` (package name, npm name, version), each with
    /// `server/index.ts` when it has one.
    async fn build(&self, packages: &[(&str, &str, &str)]) -> Result<ServerBundle, BuildError> {
        let dirs: Vec<PathBuf> = packages.iter().map(|(_, npm, version)| self.package_dir(npm, version)).collect();
        let inputs: Vec<ServerPackageInput<'_>> = packages
            .iter()
            .zip(&dirs)
            .map(|((name, _, version), dir)| ServerPackageInput {
                name,
                dir,
                entry: dir.join("server/index.ts").is_file().then_some("server/index.ts"),
                version,
                fields_module: None,
                seed: None,
            })
            .collect();
        build_server_bundle_with_files(&self.app(), &inputs, "app").await.0
    }
}

impl Drop for Case {
    fn drop(&mut self) {
        // A failure here leaves a tempdir that cannot drop; the test has its own result.
        let _ = make_writable_for_tests(&self.data());
    }
}

fn all_code(bundle: &ServerBundle) -> String {
    bundle.modules.iter().map(|module| module.code.as_str()).collect::<Vec<_>>().join("\n")
}

fn built(result: Result<ServerBundle, BuildError>) -> ServerBundle {
    match result {
        Ok(bundle) => bundle,
        Err(error) => panic!("the build failed: {error}: {:#?}", error.diagnostics()),
    }
}

fn refused(result: Result<ServerBundle, BuildError>) -> BuildError {
    match result {
        Ok(bundle) => panic!("the build must fail; its code:\n{}", all_code(&bundle)),
        Err(error) => error,
    }
}

const CRM_DEP: &str =
    "import { routes } from 'ferrobase:server'\nimport { tag } from 'dep'\nroutes.get('/tag', async () => Response.json({ tag }))\n";

/// The tree of Q2 and Q8: `@acme/crm 1.0.0` with the edge `dep` → 1.0.0 and the peer `react` → app.
fn dep_tree(case: &Case) {
    let rows = [
        case.stored(
            "@acme/crm",
            "1.0.0",
            &[("server/index.ts", CRM_DEP)],
            r#"{"dep":{"range":"^1","to":"1.0.0"}}"#,
            r#"{"react":{"range":"^19","to":"app"}}"#,
        ),
        case.stored("dep", "1.0.0", &[("index.js", "export const tag = 'from-dep-1.0.0'\n")], "{}", "{}"),
    ];
    case.materialize(&rows);
}

/// Q2 (fact B2): a package directory of the module tree builds; its bare import resolves to the linked entry.
#[tokio::test]
async fn a_module_tree_package_builds() {
    let case = Case::new();
    dep_tree(&case);
    let bundle = built(case.build(&[("crm", "@acme/crm", "1.0.0")]).await);
    assert!(all_code(&bundle).contains("from-dep-1.0.0"), "the code of dep is in the bundle:\n{}", all_code(&bundle));
}

/// Q8 (fact B8): the resolver of the web build, with the web build's own options, walks the tree: `dep` to the
/// canonical entry of `dep`, the peer `react` to the app's copy, and `react-native` by the web alias to the app's
/// `react-native-web` (a peer of `crm`).
#[test]
fn the_web_resolver_walks_the_tree() {
    let case = Case::new();
    let web = case.app().join("node_modules/react-native-web");
    fs::create_dir_all(&web).expect("react-native-web dir");
    fs::write(web.join("package.json"), r#"{"name":"react-native-web","version":"0.21.0","main":"index.js"}"#).expect("package.json");
    fs::write(web.join("index.js"), "export const web = true\n").expect("index.js");
    let rows = [
        case.stored(
            "@acme/crm",
            "1.0.0",
            &[("server/index.ts", CRM_DEP)],
            r#"{"dep":{"range":"^1","to":"1.0.0"}}"#,
            r#"{"react":{"range":"^19","to":"app"},"react-native-web":{"range":"*","to":"app"}}"#,
        ),
        case.stored("dep", "1.0.0", &[("index.js", "export const tag = 'from-dep-1.0.0'\n")], "{}", "{}"),
    ];
    case.materialize(&rows);
    let from = case.package_dir("@acme/crm", "1.0.0").join("server/index.ts");
    let resolve = |specifier: &str| match ferrobase_build::web_resolve_for_tests(&case.app(), &from, specifier) {
        Ok(path) => path,
        Err(error) => panic!("resolve {specifier}: {error}"),
    };
    let dep = resolve("dep");
    let expected = case.package_dir("dep", "1.0.0").join("index.js").canonicalize().expect("canonical dep");
    assert_eq!(dep, expected);
    assert!(dep.starts_with(case.data().canonicalize().expect("data").join("packages/modules/dep@1.0.0/node_modules/dep")));
    assert_eq!(resolve("react"), case.app().join("node_modules/react/index.js").canonicalize().expect("canonical react"));
    assert_eq!(resolve("react-native"), web.join("index.js").canonicalize().expect("canonical react-native-web"));
    // The builds and the npm layer name one marker file.
    assert_eq!(ferrobase_build::MODULE_TREE_MARKER, ferrobase_packages::npm::MODULE_TREE_MARKER);
    assert!(case.data().join("packages/modules").join(ferrobase_build::MODULE_TREE_MARKER).is_file());
}

/// A bare import from the tree finds only what the importing entry declares: with the data directory below the app, a
/// name that the app has and the entry does not is refused, not taken from the app's `node_modules`.
#[tokio::test]
async fn an_undeclared_import_does_not_leave_the_tree() {
    let case = Case::with_data_below_app();
    let phantom = case.app().join("node_modules/phantom");
    fs::create_dir_all(&phantom).expect("phantom dir");
    fs::write(phantom.join("package.json"), r#"{"name":"phantom","version":"1.0.0","main":"index.js"}"#).expect("package.json");
    fs::write(phantom.join("index.js"), "export const tag = 'the-app-copy-of-phantom'\n").expect("index.js");
    let index = "import { routes } from 'ferrobase:server'\nimport { tag } from 'phantom'\nroutes.get('/tag', async () => Response.json({ tag }))\n";
    let rows = [
        case.stored("@acme/crm", "1.0.0", &[("server/index.ts", index)], "{}", "{}"),
        case.stored("@acme/crm", "2.0.0", &[("server/index.ts", CRM_DEP)], r#"{"dep":{"range":"^1","to":"1.0.0"}}"#, "{}"),
        case.stored("dep", "1.0.0", &[("index.js", "export const tag = 'from-dep-1.0.0'\n")], "{}", "{}"),
    ];
    case.materialize(&rows);
    let error = refused(case.build(&[("crm", "@acme/crm", "1.0.0")]).await);
    assert_eq!(error.code(), "file_refused", "{error}");
    assert!(error.to_string().contains("node_modules/phantom"), "{error}");
    // The twin: a declared dependency builds.
    let bundle = built(case.build(&[("crm", "@acme/crm", "2.0.0")]).await);
    assert!(all_code(&bundle).contains("from-dep-1.0.0"));
}

const CRM_DEBUG: &str = "import { routes } from 'ferrobase:server'\nimport * as debug from 'debug'\nroutes.get('/name', async () => Response.json({ name: debug.name }))\n";

/// The rows of NB1 and NB2: `@acme/crm` → `debug 4.0.0` → `ms 2.0.0`; `debug` has the extra files `debug_extra`.
fn debug_rows(case: &Case, debug_extra: &[(&str, &str)]) -> Vec<LockRow> {
    let mut debug_files = vec![("index.js", "import ms from 'ms'\nexport const name = 'debug+' + ms.name\n")];
    debug_files.extend_from_slice(debug_extra);
    vec![
        case.stored("@acme/crm", "1.0.0", &[("server/index.ts", CRM_DEBUG)], r#"{"debug":{"range":"^4","to":"4.0.0"}}"#, "{}"),
        case.stored("debug", "4.0.0", &debug_files, r#"{"ms":{"range":"^2","to":"2.0.0"}}"#, "{}"),
        case.stored("ms", "2.0.0", &[("index.js", "export default { name: 'the-code-of-ms-2.0.0' }\n")], "{}", "{}"),
    ]
}

/// NB1 (fact B2 as a test): a Ferrobase package of the tree builds with its dependencies and theirs; with the link of
/// `debug` removed, the import does not resolve.
#[tokio::test]
async fn a_package_of_the_tree_builds_with_its_dependencies() {
    let case = Case::new();
    case.materialize(&debug_rows(&case, &[]));
    let bundle = built(case.build(&[("crm", "@acme/crm", "1.0.0")]).await);
    assert!(all_code(&bundle).contains("the-code-of-ms-2.0.0"), "the code of ms is in the bundle:\n{}", all_code(&bundle));

    fs::remove_file(case.entry("@acme/crm", "1.0.0").join("node_modules/debug")).expect("remove the debug link");
    let error = refused(case.build(&[("crm", "@acme/crm", "1.0.0")]).await);
    let found = error.diagnostics();
    assert!(found.iter().any(|diagnostic| diagnostic.code == "unresolved_import"), "{found:#?}");
}

/// NB2: a native addon in a dependency of the tree is refused: a `.node` file, a `binding.gyp`, a `prebuilds/`
/// directory.
#[tokio::test]
async fn a_native_addon_in_the_tree_is_refused() {
    for (file, check) in [("build/x.node", "file"), ("binding.gyp", "binding.gyp"), ("prebuilds/linux-x64/README.md", "prebuilds")] {
        let case = Case::new();
        case.materialize(&debug_rows(&case, &[(file, "not a real addon")]));
        let error = refused(case.build(&[("crm", "@acme/crm", "1.0.0")]).await);
        assert!(matches!(&error, BuildError::ServerNativeAddon { check: found, .. } if *found == check), "{file}: {error:?}");
    }
}

/// NB3: a file of one tree package that imports a file of another tree package by path is refused.
#[tokio::test]
async fn a_file_of_another_package_is_refused() {
    let case = Case::new();
    let across = "import { routes } from 'ferrobase:server'\nimport { x } from '../../../../../@acme+cal@1.0.0/node_modules/@acme/cal/x.ts'\nroutes.get('/x', async () => Response.json({ x }))\n";
    let own = "import { routes } from 'ferrobase:server'\nimport { x } from './x.ts'\nroutes.get('/x', async () => Response.json({ x }))\n";
    let x = "export const x = 'the-x-of-a-package'\n";
    let rows = [
        case.stored("@acme/crm", "1.0.0", &[("server/index.ts", across), ("server/x.ts", x)], "{}", "{}"),
        case.stored("@acme/crm", "2.0.0", &[("server/index.ts", own), ("server/x.ts", x)], "{}", "{}"),
        case.stored("@acme/cal", "1.0.0", &[("x.ts", x)], "{}", "{}"),
    ];
    case.materialize(&rows);
    let error = refused(case.build(&[("crm", "@acme/crm", "1.0.0"), ("cal", "@acme/cal", "1.0.0")]).await);
    assert!(matches!(&error, BuildError::ServerCrossPackageImport(found) if found.package == "crm" && found.other == "cal"), "{error:?}");
    // The twin: its own file builds.
    let bundle = built(case.build(&[("crm", "@acme/crm", "2.0.0"), ("cal", "@acme/cal", "1.0.0")]).await);
    assert!(all_code(&bundle).contains("the-x-of-a-package"));
}

/// NB4: an alias import finds the files of its target under the alias name, beside a plain edge to another version.
#[tokio::test]
async fn an_alias_import_builds() {
    let case = Case::new();
    let crm = "import { routes } from 'ferrobase:server'\nimport { v as four } from 'sw'\nimport { v as five } from 'string-width'\nroutes.get('/v', async () => Response.json({ four, five }))\n";
    let rows = [
        case.stored(
            "@acme/crm",
            "1.0.0",
            &[("server/index.ts", crm)],
            r#"{"string-width":{"range":"^5","to":"5.1.2"},"sw":{"range":"npm:string-width@^4","name":"string-width","to":"4.2.3"}}"#,
            "{}",
        ),
        case.stored("string-width", "4.2.3", &[("index.js", "export const v = 'string-width-v4'\n")], "{}", "{}"),
        case.stored("string-width", "5.1.2", &[("index.js", "export const v = 'string-width-v5'\n")], "{}", "{}"),
    ];
    case.materialize(&rows);
    let bundle = built(case.build(&[("crm", "@acme/crm", "1.0.0")]).await);
    let code = all_code(&bundle);
    assert!(code.contains("string-width-v4") && code.contains("string-width-v5"), "both versions are in the bundle:\n{code}");
}

/// The client part of an operator package from npm (plans 4e and 4g): its directory in the module tree is outside the
/// app, so the web build mounts its routes by their `ferrobase:packages/file/…` names (no path of the data directory in
/// the output), its bare import resolves in the tree, and `react` resolves from the app (the one-copy rule), not from
/// the copy that the tree holds for it.
#[tokio::test]
async fn the_client_routes_of_a_tree_package_build_with_one_react() {
    let case = Case::new();
    let app = client_app(&case, false);
    let rows = [
        case.stored("@acme/crm", "1.0.0", &[("routes/index.tsx", CRM_ROUTE)], CRM_EDGES_WITH_REACT, "{}"),
        case.stored("dep", "1.0.0", &[("index.js", DEP)], "{}", "{}"),
        tree_react(&case),
    ];
    case.materialize(&rows);
    let built = web_client_build(&case, &app).await;
    assert!(built.route.contains("from-dep-1.0.0"), "{}", built.route);
    assert_one_react(&built.route);
}

/// The route of `crm` in the client tests: it imports `dep` and `react`.
const CRM_ROUTE: &str = "import { tag } from 'dep'\nimport { version } from 'react'\nexport default function Index() { return 'MARKER_CRM_INDEX' + tag + version }\n";
/// The edges of `crm` to `dep` and to the tree's own copy of `react`.
const CRM_EDGES_WITH_REACT: &str = r#"{"dep":{"range":"^1","to":"1.0.0"},"react":{"range":"^19","to":"19.0.0"}}"#;
/// The edge of `crm` to `dep` only.
const CRM_EDGES: &str = r#"{"dep":{"range":"^1","to":"1.0.0"}}"#;
const DEP: &str = "export const tag = 'from-dep-1.0.0'\n";
/// A `dep` that imports `react` itself.
const DEP_WITH_REACT: &str = "import { version } from 'react'\nexport const tag = 'from-dep-1.0.0' + version\n";

/// The tree's own copy of `react` (19.0.0), which the one-copy rule must never take.
fn tree_react(case: &Case) -> LockRow {
    case.stored(
        "react",
        "19.0.0",
        &[
            ("index.js", "export const version = 'react-of-the-tree'\n"),
            ("theme.css", ".theme-of-the-tree { color: red }\n"),
            ("compiler-runtime.js", "export function c(size) { return new Array(size).fill('compiler-runtime-of-the-tree') }\n"),
            ("jsx-runtime.js", "export const jsx = (type, props) => [type, props, 'jsx-of-the-tree']\nexport const jsxs = jsx\nexport const Fragment = 'f'\n"),
        ],
        "{}",
        "{}",
    )
}

/// The app of the case as a client app (canonical): a stand-in `one`, a home page, a `theme.css` and a compiler runtime in
/// the case's React, and React Compiler on or off.
fn client_app(case: &Case, compiler: bool) -> PathBuf {
    let app = case.app().canonicalize().expect("canonical app");
    let one = app.join("node_modules/one");
    fs::create_dir_all(&one).expect("one dir");
    fs::write(one.join("package.json"), r#"{"name":"one","main":"index.js"}"#).expect("one package.json");
    fs::write(one.join("index.js"), "export function createApp() {}\nexport function registerPreloadedRoute() {}\n").expect("one");
    let react = app.join("node_modules/react");
    fs::write(react.join("theme.css"), ".theme-of-the-app { color: blue }\n").expect("theme.css");
    fs::write(
        react.join("compiler-runtime.js"),
        "export function c(size) { return new Array(size).fill('compiler-runtime-of-the-app') }\n",
    )
    .expect("compiler-runtime.js");
    fs::write(
        react.join("jsx-runtime.js"),
        "export const jsx = (type, props) => [type, props, 'jsx-of-the-app']\nexport const jsxs = jsx\nexport const Fragment = 'f'\n",
    )
    .expect("jsx-runtime.js");
    let package = serde_json::json!({ "name": "tiny", "ferrobase": { "reactCompiler": compiler } });
    fs::write(app.join("package.json"), package.to_string()).expect("package.json");
    fs::create_dir_all(app.join("app")).expect("app dir");
    fs::write(app.join("app/index.tsx"), "export default function Home() { return 'MARKER_SHELL_HOME' }\n").expect("home");
    app
}

/// The client part of `@acme/crm 1.0.0` of the tree of `case`, with its `routes`.
fn crm_client(case: &Case) -> ferrobase_build::ClientPackage {
    ferrobase_build::ClientPackage {
        name: "crm".into(),
        version: "1.0.0".into(),
        dir: case.package_dir("@acme/crm", "1.0.0").canonicalize().expect("canonical crm"),
        companion: None,
        companion_missing: None,
        routes: Some("routes".into()),
        public_routes: None,
        nav: None,
        settings: Vec::new(),
        help: None,
        native_modules: Vec::new(),
        schema: None,
        required_peers: Vec::new(),
        optional_peers: Vec::new(),
        absent_optional_peers: Vec::new(),
        slot_types: std::collections::BTreeMap::new(),
        slots: Vec::new(),
        help_tokens: std::collections::BTreeMap::new(),
        config_bools: Vec::new(),
    }
}

/// A web build of `app` with the client part of `crm`.
struct WebClientBuild {
    _out: tempfile::TempDir,
    /// The text of the chunk of `/crm/index`.
    route: String,
    /// The text of each file of the output.
    files: Vec<String>,
}

/// The web build of `app` with the client part of `crm`: its entry has the key of the route, and no file names the data
/// directory.
async fn web_client_build(case: &Case, app: &Path) -> WebClientBuild {
    let out = ferrobase_testlog::private_tempdir();
    let watch = ferrobase_build::CompileWatch::default().with_client_packages(vec![crm_client(case)]);
    let options = ferrobase_build::BuildOptions { minify: false, watch, ..Default::default() };
    if let Err(error) = ferrobase_build::build_web(app, out.path(), &options).await {
        panic!("the web build failed: {error:#}");
    }
    let manifest: serde_json::Value = serde_json::from_slice(&fs::read(out.path().join("build.json")).expect("build.json")).expect("json");
    let entry = fs::read_to_string(out.path().join(manifest["entry"].as_str().expect("entry"))).expect("entry chunk");
    assert!(entry.contains("\"/app/crm/index.tsx\""), "the entry has no key of the route");
    let chunk = manifest["routes"]["/crm/index"].as_str().unwrap_or_else(|| panic!("no route /crm/index: {manifest}"));
    let route = fs::read_to_string(out.path().join(chunk)).expect("route chunk");
    assert!(route.contains("MARKER_CRM_INDEX"), "{route}");
    let data = case.data().canonicalize().expect("canonical data");
    let mut files = Vec::new();
    for entry in walkdir::WalkDir::new(out.path()).into_iter().map(|entry| entry.expect("walk")) {
        if entry.file_type().is_file() {
            let text = String::from_utf8_lossy(&fs::read(entry.path()).expect("read")).into_owned();
            assert!(!text.contains(data.to_str().expect("utf-8")), "{} names the data directory", entry.path().display());
            files.push(text);
        }
    }
    WebClientBuild { _out: out, route, files }
}

/// `text` has the app's React and not the tree's.
fn assert_one_react(text: &str) {
    assert!(text.contains("react-of-the-app") && !text.contains("react-of-the-tree"), "{text}");
}

/// The rows of a tree whose `dep` imports `react`, with or without an edge of `dep` to the tree's copy.
fn dep_with_react_rows(case: &Case, dep_edge: bool) -> Vec<LockRow> {
    let dep_edges = if dep_edge { r#"{"react":{"range":"^19","to":"19.0.0"}}"# } else { "{}" };
    vec![
        case.stored("@acme/crm", "1.0.0", &[("routes/index.tsx", CRM_ROUTE)], CRM_EDGES, "{}"),
        case.stored("dep", "1.0.0", &[("index.js", DEP_WITH_REACT)], dep_edges, "{}"),
        tree_react(case),
    ]
}

/// I1: with the data directory inside the app, a dependency of a tree package is inside the app and no package file;
/// its import of `react` still resolves from the app, with and without an edge to the tree's copy.
#[tokio::test]
async fn a_tree_dependency_below_the_app_gets_the_react_of_the_app() {
    for dep_edge in [false, true] {
        let case = Case::with_data_below_app();
        let app = client_app(&case, false);
        case.materialize(&dep_with_react_rows(&case, dep_edge));
        assert_one_react(&web_client_build(&case, &app).await.route);
    }
}

/// M1: a CSS file of a one-copy package that a tree package imports comes from the app's copy.
#[tokio::test]
async fn a_css_file_of_a_one_copy_package_comes_from_the_app() {
    let case = Case::new();
    let app = client_app(&case, false);
    let route = format!("import 'react/theme.css'\n{CRM_ROUTE}");
    let rows = [
        case.stored("@acme/crm", "1.0.0", &[("routes/index.tsx", &route)], CRM_EDGES_WITH_REACT, "{}"),
        case.stored("dep", "1.0.0", &[("index.js", DEP)], "{}", "{}"),
        tree_react(&case),
    ];
    case.materialize(&rows);
    let built = web_client_build(&case, &app).await;
    let all = built.files.join("\n");
    assert!(all.contains("theme-of-the-app") && !all.contains("theme-of-the-tree"), "{all}");
}

/// The route of `crm` in the dev tests: two versions of `dep` (the second by an alias), so two module ids outside the app
/// have one production name, and `react`.
const CRM_DEV_ROUTE: &str = "import { tag } from 'dep'\nimport { tag as two } from 'dep2'\nimport { version } from 'react'\nexport default function Index() { return 'MARKER_CRM_INDEX' + tag + two + version }\n";

/// The tree of the dev tests: `crm` with `dep` 1.0.0, `dep2` as an alias of `dep` 2.0.0, and the tree's own `react`.
fn dev_tree(case: &Case) {
    let rows = [
        case.stored(
            "@acme/crm",
            "1.0.0",
            &[("routes/index.tsx", CRM_DEV_ROUTE)],
            r#"{"dep":{"range":"^1","to":"1.0.0"},"dep2":{"range":"npm:dep@^2","name":"dep","to":"2.0.0"},"react":{"range":"^19","to":"19.0.0"}}"#,
            "{}",
        ),
        case.stored("dep", "1.0.0", &[("index.js", DEP)], "{}", "{}"),
        case.stored("dep", "2.0.0", &[("index.js", "export const tag = 'from-dep-2.0.0'\n")], "{}", "{}"),
        tree_react(case),
    ];
    case.materialize(&rows);
}

/// `text` has the route of `crm` with both versions of `dep`, no React of the tree, and no path of the data directory.
fn assert_dev_text(case: &Case, text: &str) {
    for marker in ["MARKER_CRM_INDEX", "from-dep-1.0.0", "from-dep-2.0.0"] {
        assert!(text.contains(marker), "no {marker} in the dev output");
    }
    assert!(!text.contains("react-of-the-tree"), "the dev output has the tree's React");
    let data = case.data().canonicalize().expect("canonical data");
    assert!(!text.contains(data.to_str().expect("utf-8")), "the dev output names the data directory");
    assert!(!text.contains(case.data().to_str().expect("utf-8")), "the dev output names the data directory");
    if let Some(at) = text.find("packages/modules/") {
        let start = text[..at].char_indices().rev().nth(120).map_or(0, |(index, _)| index);
        let end = text[at..].char_indices().nth(120).map_or(text.len(), |(index, _)| at + index);
        panic!("the dev output names a module of the tree by its path: …{}…", &text[start..end]);
    }
    // The two versions of `dep` have one production name: the first takes it, the second gets a made-up name.
    assert!(text.contains("\"node_modules/dep/index.js") && text.contains("\"@m/"), "no page names of the two copies of dep");
}

/// I3, dev web: each route of a tree package has an `@ext/` lazy id; its lazy compile has the route, both versions of its
/// dependency and the app's React, and no path of the data directory.
#[tokio::test]
async fn a_tree_package_route_compiles_in_dev() {
    let case = Case::new();
    let app = client_app(&case, false);
    dev_tree(&case);
    let watch = ferrobase_build::CompileWatch::default().with_client_packages(vec![crm_client(&case)]);
    let (dev, first) = ferrobase_build::dev::DevWeb::start(&app, ferrobase_build::dev::DevOptions { watch, ..Default::default() })
        .await
        .expect("dev start");
    let output = first.build.unwrap_or_else(|errors| panic!("{errors:#?}"));
    let mut text: String = output.files.values().map(|bytes| String::from_utf8_lossy(bytes).into_owned()).collect::<Vec<_>>().join("\n");
    let tokens: Vec<String> = dev.lazy_ids().into_iter().filter(|id| id.starts_with("@ext/")).collect();
    assert_eq!(tokens.len(), 1, "{:?}", dev.lazy_ids());
    dev.register_client("c1").await;
    for id in &tokens {
        let lazy = dev.lazy(id, "c1").await.unwrap_or_else(|error| panic!("the lazy compile of {id} failed: {error:#?}"));
        text.push_str(&lazy.code);
    }
    assert_dev_text(&case, &text);
    assert!(text.contains("react-of-the-app"), "the dev output has no React of the app");
    dev.close().await.expect("close");
}

/// I3, dev native: the bundle of the native dev engine has the route of a tree package with both versions of its
/// dependency, no React of the tree and no path of the data directory.
#[tokio::test]
async fn a_tree_package_route_loads_in_dev_native() {
    let case = Case::new();
    dev_tree(&case);
    let app = native_app::App::new();
    let watch = ferrobase_build::CompileWatch::default().with_client_packages(vec![crm_client(&case)]);
    let options = ferrobase_build::NativeDevOptions { watch, ..native_app::options(ferrobase_build::Platform::Ios) };
    let (dev, first) = ferrobase_build::DevNative::start(&app.root, options).await.expect("dev native start");
    let chunk = &first.build.as_ref().unwrap_or_else(|errors| panic!("{errors:#?}")).chunk;
    assert!(chunk.contains("\"/app/crm/index.tsx\""), "the first build has no mount");
    let text = dev.bundle().await.expect("bundle").build_text.clone();
    assert_dev_text(&case, &text);
    dev.close().await.expect("close");
}

/// `react` with no edge of `crm` (a peer that the tree does not link) resolves from the app.
#[tokio::test]
async fn a_tree_package_with_no_react_edge_gets_the_react_of_the_app() {
    let case = Case::new();
    let app = client_app(&case, false);
    let rows = [
        case.stored("@acme/crm", "1.0.0", &[("routes/index.tsx", CRM_ROUTE)], CRM_EDGES, "{}"),
        case.stored("dep", "1.0.0", &[("index.js", DEP)], "{}", "{}"),
    ];
    case.materialize(&rows);
    assert_one_react(&web_client_build(&case, &app).await.route);
}

/// A dependency of a tree package (data outside the app) that imports `react` gets the app's copy, with and without an
/// edge to the tree's copy.
#[tokio::test]
async fn a_tree_dependency_gets_the_react_of_the_app() {
    for dep_edge in [false, true] {
        let case = Case::new();
        let app = client_app(&case, false);
        case.materialize(&dep_with_react_rows(&case, dep_edge));
        assert_one_react(&web_client_build(&case, &app).await.route);
    }
}

/// React Compiler compiles a component of a tree package with the app's compiler runtime and JSX runtime, not the
/// tree's.
#[tokio::test]
async fn the_compiler_runtime_of_a_tree_package_is_the_app_one() {
    let case = Case::new();
    let app = client_app(&case, true);
    let route = "import { tag } from 'dep'\nexport default function Index({ name }: { name: string }) {\n    return <div title={name}>{tag} MARKER_CRM_INDEX</div>\n}\n";
    let rows = [
        case.stored("@acme/crm", "1.0.0", &[("routes/index.tsx", route)], CRM_EDGES_WITH_REACT, "{}"),
        case.stored("dep", "1.0.0", &[("index.js", DEP)], "{}", "{}"),
        tree_react(&case),
    ];
    case.materialize(&rows);
    let built = web_client_build(&case, &app).await;
    let all = built.files.join("\n");
    assert!(all.contains("compiler-runtime-of-the-app") && !all.contains("compiler-runtime-of-the-tree"), "{}", built.route);
    assert!(all.contains("jsx-of-the-app") && !all.contains("jsx-of-the-tree"), "{}", built.route);
}
