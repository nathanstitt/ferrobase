//! The builds walk the module tree (plan 4g, Task 9; facts B2 and B8): a Ferrobase package of the tree builds with its
//! npm dependencies, an alias import finds its target, and the refusals of the build hold in the tree.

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
}

impl Case {
    fn new() -> Case {
        let parent = tempfile::tempdir().expect("tempdir");
        fs::set_permissions(parent.path(), fs::Permissions::from_mode(0o700)).expect("mode");
        let case = Case { parent };
        for dir in [case.data(), case.app()] {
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
        self.parent.path().join("data")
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
        }
    }

    fn materialize(&self, rows: &[LockRow]) {
        let store = Store::open(&self.data()).expect("open the store");
        if let Err(error) = self.modules().materialize(&store, rows, &self.app()) {
            panic!("materialize: {error}");
        }
    }

    fn package_dir(&self, name: &str, version: &str) -> PathBuf {
        self.modules().package_dir(&NpmName::parse(name).expect("name"), &NpmVersion::parse(version).expect("version"))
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

/// Q8 (fact B8): the resolver of the web build walks the tree: `dep` to the canonical entry of `dep`, the peer `react`
/// to the app's copy.
#[test]
fn the_web_resolver_walks_the_tree() {
    let case = Case::new();
    dep_tree(&case);
    let from = case.package_dir("@acme/crm", "1.0.0").join("server");
    let dep = ferrobase_build::web_resolve_for_tests(&from, "dep").expect("resolve dep");
    let expected = case.package_dir("dep", "1.0.0").join("index.js").canonicalize().expect("canonical dep");
    assert_eq!(dep, expected);
    assert!(dep.starts_with(case.data().canonicalize().expect("data").join("packages/modules/dep@1.0.0/node_modules/dep")));
    let react = ferrobase_build::web_resolve_for_tests(&from, "react").expect("resolve react");
    assert_eq!(react, case.app().join("node_modules/react/index.js").canonicalize().expect("canonical react"));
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

/// NB2: a native addon file in a dependency of the tree is refused.
#[tokio::test]
async fn a_native_addon_in_the_tree_is_refused() {
    let case = Case::new();
    case.materialize(&debug_rows(&case, &[("build/x.node", "not a real addon")]));
    let error = refused(case.build(&[("crm", "@acme/crm", "1.0.0")]).await);
    assert!(matches!(&error, BuildError::ServerNativeAddon { check: "file", .. }), "{error:?}");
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
