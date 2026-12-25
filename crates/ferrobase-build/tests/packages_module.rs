//! The module `ferrobase:packages`, its help modules and help images (plan 4e, Task 7, rulings 9, 10, 12, 22-24 and 29):
//! the text of the module, and the web, native and dev builds that serve it. The tests make links, so the file is for a
//! Unix system.
#![cfg(unix)]

use crate::native_app;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use ferrobase_build::dev::{DevOptions, DevWeb, LazyError};
use ferrobase_build::{
    BuildOptions, Bytecode, Cancel, ClientNav, ClientPackage, ClientSettings, ClientSlotEntry, CompileWatch, DevNative, Diagnostic,
    HelpTopic, NativeOptions, NativeOutput, PackageMounts, Platform, build_native, build_web, help_module_for_tests,
    packages_module_for_tests, read_help_topics,
};
use native_app::{App, options};

fn write(root: &Path, relative: &str, text: &str) {
    let file = root.join(relative);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(file, text).unwrap();
}

/// A PNG of the native fixture at `relative` below `root` (native builds read the size of an image).
fn png(root: &Path, relative: &str) {
    let file = root.join(relative);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::copy(native_app::repo().join("e2e-native/fixture/assets/pixel.png"), file).unwrap();
}

/// The route of a test app: it imports `ferrobase:packages` and calls each `load`, so each lazy part is in the build.
const PROBE: &str = "import { packages } from 'ferrobase:packages'\nexport default function Probe() {\n  return packages.map((p) => [p.name, p.settings.map((s) => s.load()), p.help.map((h) => h.load())])\n}\n";

/// The route of a test app that reads the build identity (G85).
const PROBE_BUILD: &str = "import { build } from 'ferrobase:packages'\nexport default function Probe() { return build.app.commit }\n";

/// Two commits of the identity tests.
const COMMIT_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const COMMIT_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

/// A build identity with the app commit `commit`: built at 1,700,000,000,000 ms, server 9.9.9, the package `notes` with
/// no commit and `zeta` with `commit`.
fn identity_of(commit: &str) -> ferrobase_data::BuildIdentity {
    ferrobase_data::BuildIdentity {
        app: ferrobase_data::AppBuild { built_at: Some(1_700_000_000_000), commit: Some(commit.into()) },
        packages: [
            ("zeta".to_string(), ferrobase_data::PackageBuild { commit: Some(commit.into()), version: "2.0.0".into() }),
            ("notes".to_string(), ferrobase_data::PackageBuild { commit: None, version: "1.0.0".into() }),
        ]
        .into_iter()
        .collect(),
        server: ferrobase_data::ServerBuild { version: "9.9.9".into() },
    }
}

/// The topic of P1 and P2.
const GETTING_STARTED: &str = "---\ntitle: Getting started\nsummary: How to write a note\ntags: [notes]\norder: 1\n---\nMARKER_HELP_BODY\n";

/// The app of a test: its canonical root, and what keeps its directory.
struct Fixture {
    root: PathBuf,
    _keep: Box<dyn std::any::Any>,
}

/// A web app with a stand-in `one` package and the probe as its home page.
fn web_app() -> Fixture {
    let dir = ferrobase_testlog::private_tempdir();
    let root = dir.path().canonicalize().unwrap();
    write(&root, "package.json", "{\"name\": \"tiny\"}");
    write(&root, "node_modules/one/package.json", "{\"name\": \"one\", \"main\": \"index.js\"}");
    write(&root, "node_modules/one/index.js", "export function createApp() {}\nexport function registerPreloadedRoute() {}\n");
    write(&root, "app/index.tsx", PROBE);
    Fixture { root, _keep: Box::new(dir) }
}

/// A copy of the native fixture with no package `notes` of its own, and the probe as a route.
fn native_app() -> Fixture {
    let app = App::new();
    std::fs::remove_dir_all(app.root.join("packages/notes")).unwrap();
    app.write("app/probe.tsx", PROBE);
    let root = app.root.clone();
    Fixture { root, _keep: Box::new(app) }
}

/// The package `notes` of P1 (no files): routes, nav, the settings screen `general` and help.
fn notes(dir: &Path) -> ClientPackage {
    ClientPackage {
        name: "notes".into(),
        version: "1.0.0".into(),
        dir: dir.to_path_buf(),
        companion: None,
        companion_missing: None,
        routes: Some("routes".into()),
        public_routes: None,
        nav: Some(ClientNav { label: "Notes".into(), icon: "notebook".into(), order: 10 }),
        settings: vec![ClientSettings { id: "general".into(), label: "General".into(), component: "settings/general".into() }],
        help: Some("help".into()),
        native_modules: Vec::new(),
        schema: None,
        required_peers: Vec::new(),
        optional_peers: Vec::new(),
        absent_optional_peers: Vec::new(),
        slot_types: BTreeMap::new(),
        slots: Vec::new(),
        help_tokens: BTreeMap::new(),
        config_bools: Vec::new(),
    }
}

/// A package with no client part.
fn extra(dir: &Path) -> ClientPackage {
    ClientPackage { routes: None, nav: None, settings: Vec::new(), help: None, name: "extra".into(), ..notes(dir) }
}

/// The files of `notes` in `dir`: a route, the settings screen and the topic of P1.
fn write_notes(dir: &Path) {
    write(dir, "routes/index.tsx", "export default function Index() { return 'MARKER_NOTES_INDEX' }\n");
    write(dir, "settings/general.tsx", "export default function General() { return 'MARKER_SETTINGS_GENERAL' }\n");
    write(dir, "help/getting-started.md", GETTING_STARTED);
}

/// The text of each file below `dir`, by path relative to `dir`.
fn texts(dir: &Path) -> BTreeMap<String, String> {
    walkdir::WalkDir::new(dir)
        .into_iter()
        .map(Result::unwrap)
        .filter(|e| e.file_type().is_file())
        .map(|e| {
            let name = e.path().strip_prefix(dir).unwrap().to_string_lossy().into_owned();
            (name, String::from_utf8_lossy(&std::fs::read(e.path()).unwrap()).into_owned())
        })
        .collect()
}

fn native_options(platform: Platform, watch: CompileWatch) -> NativeOptions {
    NativeOptions {
        platform,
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

/// A web build of `root` with `packages`: the output directory and its manifest, or the diagnostics of the error (the
/// output directory is then empty: no build wrote it).
async fn web(root: &Path, packages: Vec<ClientPackage>) -> Result<(tempfile::TempDir, serde_json::Value), Vec<Diagnostic>> {
    let out = ferrobase_testlog::private_tempdir();
    let options = BuildOptions { minify: false, watch: CompileWatch::default().with_client_packages(packages), ..Default::default() };
    match build_web(root, out.path(), &options).await {
        Ok(_) => {
            let manifest = serde_json::from_slice(&std::fs::read(out.path().join("build.json")).unwrap()).unwrap();
            Ok((out, manifest))
        }
        Err(error) => Err(error.diagnostics()),
    }
}

/// A native build (plain JavaScript) of `root` for `platform` with `packages`: its output and the bundle text.
async fn native(
    root: &Path,
    platform: Platform,
    packages: Vec<ClientPackage>,
) -> Result<(tempfile::TempDir, NativeOutput, String), Vec<Diagnostic>> {
    let out = ferrobase_testlog::private_tempdir();
    let dir = out.path().join("native");
    match build_native(root, &dir, &native_options(platform, CompileWatch::default().with_client_packages(packages))).await {
        Ok(output) => {
            let code = std::fs::read_to_string(dir.join("bundle.js")).unwrap();
            Ok((out, output, code))
        }
        Err(error) => {
            assert!(!dir.join("bundle.js").exists(), "a failed native build wrote its bundle");
            Err(error.diagnostics())
        }
    }
}

/// The first diagnostic, which must have `code` and say each of `says`.
fn assert_first(errors: &[Diagnostic], code: &str, says: &[&str]) {
    let first = errors.first().unwrap_or_else(|| panic!("no diagnostic"));
    assert_eq!(first.code, code, "{errors:#?}");
    for text in says {
        assert!(first.message.contains(text), "{text} is not in {}", first.message);
    }
}

/// P2's assertions on a web build of the probe with `notes`: the settings screen and the help body are each in a chunk
/// that is not the entry, and the chunk of the home route (with the list) names the topic.
fn assert_web_serves_notes(out: &Path, manifest: &serde_json::Value) {
    let entry = manifest["entry"].as_str().unwrap().to_string();
    let files = texts(out);
    let chunks: Vec<(&String, &String)> = files.iter().filter(|(name, _)| name.starts_with("assets/") && name.ends_with(".js")).collect();
    assert!(!chunks.is_empty());
    let holding =
        |marker: &str| -> Vec<&String> { chunks.iter().filter(|(_, text)| text.contains(marker)).map(|(name, _)| *name).collect() };
    for marker in ["MARKER_SETTINGS_GENERAL", "MARKER_HELP_BODY"] {
        let found = holding(marker);
        assert!(!found.is_empty(), "no chunk has {marker}");
        assert!(found.iter().all(|name| **name != entry), "the entry chunk has {marker}");
    }
    // Ruling 44: the route file imports the module, so the list is in the chunk of the home route or in a chunk that it
    // shares, never in the entry.
    let home = manifest["routes"]["/index"].as_str().unwrap_or_else(|| panic!("no route /index in {manifest}"));
    assert!(files.contains_key(home), "{home}");
    let list = holding("\"notes:getting-started\"");
    assert!(!list.is_empty() && list.iter().all(|name| **name != entry), "the list is in {list:?}, the entry is {entry}");
}

/// Writes a client package's companion `@acme/notes-client` in `node_modules` of `root` and a plain package `plainfields`,
/// each with a class field with no value, and a route `app/fields.tsx` that imports both. Gives the client package.
fn write_fields_packages(root: &Path) -> ClientPackage {
    let companion = root.join("node_modules/@acme/notes-client");
    write(&companion, "package.json", "{\"name\": \"@acme/notes-client\", \"version\": \"1.0.0\", \"main\": \"lib.js\"}");
    write(&companion, "lib.js", "export class P { pkgSourceField; marker = 'MARKER_PKG_SOURCE' }\n");
    write(root, "node_modules/plainfields/package.json", "{\"name\": \"plainfields\", \"version\": \"1.0.0\", \"main\": \"index.js\"}");
    write(root, "node_modules/plainfields/index.js", "export class Q { plainOnlyField; marker = 'MARKER_PLAIN' }\n");
    write(
        root,
        "app/fields.tsx",
        "import { P } from '@acme/notes-client'\nimport { Q } from 'plainfields'\nexport default function Fields() { return String([new P().marker, new Q().marker]) }\n",
    );
    let dir = companion.canonicalize().unwrap();
    ClientPackage { companion: Some("@acme/notes-client".into()), ..extra(&dir) }
}

/// The class-field rule of Metro's Babel is for third-party scripts of `node_modules`: package source installed there
/// (a client package's companion) keeps its standard fields, as the app's own source does.
fn assert_fields(code: &str) {
    assert!(code.contains("MARKER_PKG_SOURCE") && code.contains("MARKER_PLAIN"), "the packages are not in the output");
    assert!(code.contains("pkgSourceField"), "the field of package source was removed");
    assert!(!code.contains("plainOnlyField"), "the field of the plain package is in the output");
}

#[tokio::test]
async fn a_companion_in_node_modules_keeps_its_fields_on_the_web() {
    let fixture = web_app();
    let package = write_fields_packages(&fixture.root);
    let (out, _) = web(&fixture.root, vec![package]).await.unwrap_or_else(|errors| panic!("{errors:#?}"));
    let code: String = texts(out.path()).into_iter().filter(|(name, _)| name.ends_with(".js")).map(|(_, text)| text).collect();
    assert_fields(&code);
}

#[tokio::test]
async fn a_companion_in_node_modules_keeps_its_fields_on_native() {
    let fixture = native_app();
    let package = write_fields_packages(&fixture.root);
    let (_out, _, code) = native(&fixture.root, Platform::Ios, vec![package]).await.unwrap_or_else(|errors| panic!("{errors:#?}"));
    assert_fields(&code);
}

/// B3, Q3: a settings component resolves with the platform files of each build: `.web` on the web, `.ios` before
/// `.native` on iOS, `.native` on Android.
#[tokio::test]
async fn a_settings_component_resolves_with_the_platform_files() {
    let fixture = web_app();
    let dir = fixture.root.join("packages/notes");
    write_notes(&dir);
    write(&dir, "settings/general.web.tsx", "export default function General() { return 'MARKER_GENERAL_WEB' }\n");
    let (out, _) = web(&fixture.root, vec![notes(&dir)]).await.unwrap();
    let all: String = texts(out.path()).into_values().collect();
    assert!(all.contains("MARKER_GENERAL_WEB") && !all.contains("MARKER_SETTINGS_GENERAL"));

    let fixture = native_app();
    let dir = fixture.root.join("packages/notes");
    write_notes(&dir);
    write(&dir, "settings/general.native.tsx", "export default function General() { return 'MARKER_GENERAL_NATIVE' }\n");
    write(&dir, "settings/general.ios.tsx", "export default function General() { return 'MARKER_GENERAL_IOS' }\n");
    let (_out, _, ios) = native(&fixture.root, Platform::Ios, vec![notes(&dir)]).await.unwrap();
    assert!(ios.contains("MARKER_GENERAL_IOS") && !ios.contains("MARKER_GENERAL_NATIVE") && !ios.contains("MARKER_SETTINGS_GENERAL"));
    let (_out, _, android) = native(&fixture.root, Platform::Android, vec![notes(&dir)]).await.unwrap();
    assert!(android.contains("MARKER_GENERAL_NATIVE") && !android.contains("MARKER_GENERAL_IOS"));
}

/// P1: the whole text for `notes` and `extra` (no client part, so not listed); a label with `"` and `</script>` enters as
/// a JSON string; two calls give the same text.
#[test]
fn the_module_text() {
    let dir = ferrobase_testlog::private_tempdir();
    let root = dir.path().canonicalize().unwrap();
    write(&root, "packages/notes/help/getting-started.md", GETTING_STARTED.replace("MARKER_HELP_BODY", "Body").as_str());
    let read = read_help_topics(&root, "notes", &root.join("packages/notes"), "help").unwrap();
    let topics: BTreeMap<String, Vec<HelpTopic>> = [("notes".to_string(), read.topics)].into_iter().collect();
    // Ruling 9 (final pass of Task 7): a package whose only part is a help directory with no topic is not listed.
    let empty_help = ClientPackage { help: Some("help".into()), name: "quiet".into(), ..extra(&root.join("packages/quiet")) };
    let packages = vec![extra(&root.join("packages/extra")), notes(&root.join("packages/notes")), empty_help];
    let identity = identity_of(COMMIT_A);
    let expected = r#"// The client parts of the packages (spec 14.2). Generated by ferrobase.
export const packages = [
  {
    name: "notes",
    version: "1.0.0",
    mount: "/notes",
    publicMount: null,
    nav: { label: "Notes", icon: "notebook", order: 10 },
    settings: [
      { id: "general", label: "General", load: () => import("ferrobase:packages/file/notes/settings/general") },
    ],
    help: [
      { id: "notes:getting-started", topic: "getting-started", title: "Getting started", summary: "How to write a note", tags: ["notes"], order: 1, hiddenWhen: null, load: () => import("ferrobase:packages/help/notes/getting-started") },
    ],
  },
]
export const slots = Object.freeze(Object.assign(Object.create(null), {
}))
export function slot(name) {
  return Object.hasOwn(slots, name) ? slots[name] : []
}
export const build = Object.freeze({
  app: Object.freeze({ commit: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", builtAt: 1700000000000 }),
  server: Object.freeze({ version: "9.9.9" }),
  packages: Object.freeze(Object.assign(Object.create(null), {
    "notes": Object.freeze({ version: "1.0.0", commit: null }),
    "zeta": Object.freeze({ version: "2.0.0", commit: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa" }),
  })),
})
export default packages
"#;
    let none = PackageMounts::default();
    assert_eq!(packages_module_for_tests(&packages, &topics, &none, &identity), expected);
    assert_eq!(
        packages_module_for_tests(&packages, &topics, &none, &identity),
        packages_module_for_tests(&packages, &topics, &none, &identity)
    );
    assert!(!expected.contains(root.to_str().unwrap()));

    let label = "Say \"hi\" </script>";
    let mut quoted = notes(&root.join("packages/notes"));
    quoted.nav = Some(ClientNav { label: label.into(), icon: "notebook".into(), order: 10 });
    let text = packages_module_for_tests(&[quoted], &topics, &none, &identity);
    assert!(text.contains(&format!("label: {}", serde_json::to_string(label).unwrap())), "{text}");
    assert!(!text.contains(label), "{text}");
}

/// Ruling 6 of plan package-mounts: `mount` and `publicMount` are the real paths (groups left out); a package with only
/// `publicRoutes` is listed, with `mount: null` (Review Focus 3); with no `ferrobase.packageRoutes` the mount is
/// `/<package>` and there is no public mount.
#[test]
fn the_mounts_of_the_module() {
    let dir = ferrobase_testlog::private_tempdir();
    let root = dir.path().canonicalize().unwrap();
    let both = ClientPackage { public_routes: Some("public-routes".into()), ..notes(&root.join("packages/notes")) };
    let public_only = ClientPackage { name: "drive".into(), public_routes: Some("public".into()), ..extra(&root.join("packages/drive")) };
    let mounts = PackageMounts { dir: Some("a/(app)".into()), public_dir: Some("p".into()) };
    let unknown = ferrobase_data::BuildIdentity::unknown();
    let text = packages_module_for_tests(&[both, public_only.clone()], &BTreeMap::new(), &mounts, &unknown);
    let entry = |name: &str, mount: &str, public: &str| {
        format!("    name: \"{name}\",\n    version: \"1.0.0\",\n    mount: {mount},\n    publicMount: {public},\n")
    };
    assert!(text.contains(&entry("notes", "\"/a/notes\"", "\"/p/notes\"")), "{text}");
    assert!(text.contains(&entry("drive", "null", "\"/p/drive\"")), "{text}");
    // The twin: with no client part at all, the package is not listed.
    let quiet = ClientPackage { public_routes: None, ..public_only };
    let text = packages_module_for_tests(&[quiet], &BTreeMap::new(), &mounts, &unknown);
    assert!(!text.contains("\"drive\""), "{text}");

    let text = packages_module_for_tests(&[notes(&root.join("packages/notes"))], &BTreeMap::new(), &PackageMounts::default(), &unknown);
    assert!(text.contains(&entry("notes", "\"/notes\"", "null")), "{text}");
}

/// P2.
#[tokio::test]
async fn a_web_build_serves_the_module() {
    let fixture = web_app();
    let dir = fixture.root.join("packages/notes");
    write_notes(&dir);
    let (out, manifest) = web(&fixture.root, vec![notes(&dir), extra(&fixture.root.join("packages/extra"))]).await.unwrap();
    assert_web_serves_notes(out.path(), &manifest);
}

/// P3.
#[tokio::test]
async fn a_native_build_serves_the_module() {
    let fixture = native_app();
    let dir = fixture.root.join("packages/notes");
    write_notes(&dir);
    write(&dir, "settings/general.native.tsx", "export default function General() { return 'MARKER_GENERAL_NATIVE' }\n");
    let (_out, _, code) = native(&fixture.root, Platform::Ios, vec![notes(&dir)]).await.unwrap();
    assert!(code.contains("MARKER_HELP_BODY"));
    assert!(code.contains("MARKER_GENERAL_NATIVE") && !code.contains("MARKER_SETTINGS_GENERAL"));
    assert!(code.contains("notes:getting-started"));
}

/// G85 ruling 8 and 9: a web build exports the identity of the watch and writes it to `build.json`; a native build holds
/// it in its bundle; a dev full build reads it again from the watch.
#[tokio::test]
async fn each_build_exports_the_identity() {
    let identity = identity_of(COMMIT_A);

    let fixture = web_app();
    write(&fixture.root, "app/index.tsx", PROBE_BUILD);
    let out = ferrobase_testlog::private_tempdir();
    let watch = CompileWatch::default().with_client_packages(Vec::new()).with_build_identity(identity.clone());
    let options = BuildOptions { minify: false, watch, ..Default::default() };
    build_web(&fixture.root, out.path(), &options).await.unwrap();
    let manifest: serde_json::Value = serde_json::from_slice(&std::fs::read(out.path().join("build.json")).unwrap()).unwrap();
    assert_eq!(manifest["build"], serde_json::to_value(&identity).unwrap());
    let files = texts(out.path());
    assert!(files.iter().any(|(name, text)| name.starts_with("assets/") && name.ends_with(".js") && text.contains(COMMIT_A)));

    let native = native_app();
    write(&native.root, "app/probe.tsx", PROBE_BUILD);
    let out = ferrobase_testlog::private_tempdir();
    let dir = out.path().join("native");
    let watch = CompileWatch::default().with_build_identity(identity.clone());
    build_native(&native.root, &dir, &native_options(Platform::Ios, watch)).await.unwrap();
    let code = std::fs::read_to_string(dir.join("bundle.js")).unwrap();
    assert!(code.contains(COMMIT_A));

    let watch = CompileWatch::default().with_build_identity(identity);
    let (dev, first) = DevWeb::start(&fixture.root, DevOptions { watch: watch.clone(), ..DevOptions::default() }).await.unwrap();
    first.build.unwrap();
    let home = async |client: &str| -> String {
        dev.register_client(client).await;
        match dev.lazy("app/index.tsx?rolldown-lazy=1", client).await {
            Ok(chunk) => chunk.code.clone(),
            Err(LazyError::Failed(errors)) => panic!("{errors:#?}"),
            Err(LazyError::Unknown) => panic!("the home route is unknown"),
        }
    };
    assert!(home("c1").await.contains(COMMIT_A));
    watch.set_build_identity(identity_of(COMMIT_B));
    dev.full_build().await.unwrap().build.unwrap();
    let after = home("c2").await;
    assert!(after.contains(COMMIT_B) && !after.contains(COMMIT_A), "{after}");
    dev.close().await.unwrap();
}

/// P4: a settings component that resolves to no file stops the web and the native build; twin: with the file, they build.
#[tokio::test]
async fn a_missing_component_is_an_error() {
    let fixtures = [web_app(), native_app()];
    for (index, fixture) in fixtures.iter().enumerate() {
        let dir = fixture.root.join("packages/notes");
        write_notes(&dir);
        let mut package = notes(&dir);
        package.settings[0].component = "settings/none".into();
        let errors = match index {
            0 => web(&fixture.root, vec![package.clone()]).await.map(|_| ()).unwrap_err(),
            _ => native(&fixture.root, Platform::Ios, vec![package.clone()]).await.map(|_| ()).unwrap_err(),
        };
        assert_first(&errors, "settings_component_missing", &["notes", "general", "settings/none"]);
        write(&dir, "settings/none.tsx", "export default function None() { return 'MARKER_NONE' }\n");
        let text = match index {
            0 => texts(web(&fixture.root, vec![package]).await.unwrap().0.path()).into_values().collect::<String>(),
            _ => native(&fixture.root, Platform::Ios, vec![package]).await.unwrap().2,
        };
        assert!(text.contains("MARKER_NONE"));
    }
}

/// P5: a settings component that is server code is refused by the guard of server code; its text is in no output.
#[tokio::test]
async fn a_component_cannot_be_server_code() {
    let fixtures = [web_app(), native_app()];
    for (index, fixture) in fixtures.iter().enumerate() {
        let dir = fixture.root.join("packages/notes");
        write_notes(&dir);
        write(&dir, "server/index.ts", "export const secret = 'MARKER_SERVER_CODE'\n");
        let mut package = notes(&dir);
        package.settings[0].component = "server/index".into();
        let errors = match index {
            0 => web(&fixture.root, vec![package]).await.map(|_| ()).unwrap_err(),
            _ => native(&fixture.root, Platform::Ios, vec![package]).await.map(|_| ()).unwrap_err(),
        };
        assert_first(&errors, "server_code_imported", &["ferrobase:packages"]);
        assert!(!format!("{errors:?}").contains("MARKER_SERVER_CODE"));
        // Twin: the component of the package builds, and no client file has the server code.
        let built: BTreeMap<String, String> = match index {
            0 => {
                let (out, _) = web(&fixture.root, vec![notes(&dir)]).await.unwrap();
                texts(out.path()).into_iter().filter(|(name, _)| !name.starts_with("server/")).collect()
            }
            _ => {
                let (out, _, _) = native(&fixture.root, Platform::Ios, vec![notes(&dir)]).await.unwrap();
                texts(out.path())
            }
        };
        assert!(built.values().any(|text| text.contains("MARKER_SETTINGS_GENERAL")));
        assert!(built.values().all(|text| !text.contains("MARKER_SERVER_CODE")));
    }
}

/// A settings component is judged as a file of its package: a link to a file of another package is
/// `client_cross_package_import`, a link to a file of no package or to a hidden file is `file_refused`, and the text of
/// the target is in no output. Twin: a link to a file of the package itself builds.
#[tokio::test]
async fn a_component_link_out_of_its_package_is_refused() {
    let fixtures = [web_app(), native_app()];
    for (index, fixture) in fixtures.iter().enumerate() {
        let root = &fixture.root;
        let dir = root.join("packages/notes");
        write_notes(&dir);
        write(root, "packages/extra/x.tsx", "export default function X() { return 'MARKER_EXTRA' }\n");
        write(root, "lib/secret.tsx", "export default function S() { return 'MARKER_APP_LIB' }\n");
        write(&dir, "settings/.hidden.tsx", "export default function H() { return 'MARKER_HIDDEN' }\n");
        write(&dir, "settings/own.tsx", "export default function O() { return 'MARKER_OWN' }\n");
        let link = dir.join("settings/general.tsx");
        let packages = || vec![notes(&dir), extra(&root.join("packages/extra"))];
        let build = async |packages: Vec<ClientPackage>| match index {
            0 => web(root, packages).await.map(|(out, _)| texts(out.path()).into_values().collect::<String>()),
            _ => native(root, Platform::Ios, packages).await.map(|(_, _, code)| code),
        };
        for (target, code, marker) in [
            (root.join("packages/extra/x.tsx"), "client_cross_package_import", "MARKER_EXTRA"),
            (root.join("lib/secret.tsx"), "file_refused", "MARKER_APP_LIB"),
            (dir.join("settings/.hidden.tsx"), "file_refused", "MARKER_HIDDEN"),
        ] {
            std::fs::remove_file(&link).unwrap();
            std::os::unix::fs::symlink(&target, &link).unwrap();
            let errors = build(packages()).await.map(|_| ()).unwrap_err();
            assert_first(&errors, code, &["ferrobase:packages"]);
            assert!(!format!("{errors:?}").contains(marker), "{errors:#?}");
            assert!(!format!("{errors:?}").contains(root.to_str().unwrap()), "{errors:#?}");
        }
        std::fs::remove_file(&link).unwrap();
        std::os::unix::fs::symlink(dir.join("settings/own.tsx"), &link).unwrap();
        let text = build(packages()).await.unwrap();
        assert!(text.contains("MARKER_OWN") && !text.contains("MARKER_EXTRA") && !text.contains("MARKER_APP_LIB"));
    }
}

/// Final pass (Task 7): a help image that is a link to an image of another package is refused on the web and on native,
/// and the target is in no output. Twin: a link to another image of the package's own help directory builds.
#[tokio::test]
async fn a_help_image_link_out_of_its_package_is_refused() {
    let fixtures = [web_app(), native_app()];
    for (index, fixture) in fixtures.iter().enumerate() {
        let root = &fixture.root;
        let dir = root.join("packages/notes");
        write_notes(&dir);
        write(&dir, "help/getting-started.md", "---\ntitle: Start\nsummary: S\n---\n![n](images/note.png)\n");
        png(root, "packages/extra/help/other.png");
        png(&dir, "help/images/own.png");
        let link = dir.join("help/images/note.png");
        let packages = || vec![notes(&dir), extra(&root.join("packages/extra"))];
        let build = async |packages: Vec<ClientPackage>| match index {
            0 => web(root, packages).await.map(|_| ()),
            _ => native(root, Platform::Ios, packages).await.map(|_| ()),
        };
        std::os::unix::fs::symlink(root.join("packages/extra/help/other.png"), &link).unwrap();
        let errors = build(packages()).await.unwrap_err();
        assert_first(&errors, "help_image_invalid", &["packages/notes/help/images/note.png"]);
        assert!(!format!("{errors:?}").contains(root.to_str().unwrap()), "{errors:#?}");
        std::fs::remove_file(&link).unwrap();
        std::os::unix::fs::symlink(dir.join("help/images/own.png"), &link).unwrap();
        build(packages()).await.unwrap_or_else(|errors| panic!("{index}: {errors:#?}"));
    }
}

/// Final pass (Task 7): the refusal of a settings component of a package that the app links from outside it names the
/// file through the link (`packages/notes/…`), never by a `../` path or the outside directory, on the web and on native.
#[tokio::test]
async fn a_refused_component_of_a_linked_package_is_named_through_the_link() {
    let fixtures = [web_app(), native_app()];
    for (index, fixture) in fixtures.iter().enumerate() {
        let root = &fixture.root;
        let outside = ferrobase_testlog::private_tempdir();
        let target = outside.path().canonicalize().unwrap().join("notes");
        write_notes(&target);
        write(&target, "settings/.hidden.tsx", "export default function H() { return 'MARKER_HIDDEN' }\n");
        std::fs::remove_file(target.join("settings/general.tsx")).unwrap();
        std::os::unix::fs::symlink(target.join("settings/.hidden.tsx"), target.join("settings/general.tsx")).unwrap();
        std::fs::create_dir_all(root.join("packages")).unwrap();
        std::os::unix::fs::symlink(&target, root.join("packages/notes")).unwrap();
        let packages = vec![notes(&root.join("packages/notes"))];
        let errors = match index {
            0 => web(root, packages).await.map(|_| ()).unwrap_err(),
            _ => native(root, Platform::Ios, packages).await.map(|_| ()).unwrap_err(),
        };
        assert_first(&errors, "file_refused", &["packages/notes/settings/.hidden.tsx"]);
        let text = format!("{errors:?}");
        assert!(!text.contains("../") && !text.contains(target.to_str().unwrap()) && !text.contains("MARKER_HIDDEN"), "{text}");
    }
}

/// Final pass (Task 7): an import of the help module of a topic that the set does not have stops the web and the
/// native build. Twin: the id of a known topic builds.
#[tokio::test]
async fn an_unknown_help_id_stops_the_build() {
    let fixtures = [web_app(), native_app()];
    for (index, fixture) in fixtures.iter().enumerate() {
        let root = &fixture.root;
        let dir = root.join("packages/notes");
        write_notes(&dir);
        let build = async |topic: &str| {
            let route =
                format!("import body from 'ferrobase:packages/help/notes/{topic}'\nexport default function H() {{ return body }}\n");
            write(root, "app/topic.tsx", &route);
            match index {
                0 => web(root, vec![notes(&dir)]).await.map(|_| ()),
                _ => native(root, Platform::Ios, vec![notes(&dir)]).await.map(|_| ()),
            }
        };
        let errors = build("none").await.unwrap_err();
        assert!(format!("{errors:?}").contains("ferrobase:packages/help/notes/none"), "{index}: {errors:#?}");
        build("getting-started").await.unwrap_or_else(|errors| panic!("{index}: {errors:#?}"));
    }
}

/// P7: a dev web full build reads the module again when the watch gets a second settings screen.
#[tokio::test]
async fn a_dev_full_build_reads_the_module_again() {
    let fixture = web_app();
    let dir = fixture.root.join("packages/notes");
    write_notes(&dir);
    write(&dir, "settings/advanced.tsx", "export default function Advanced() { return 'MARKER_ADVANCED' }\n");
    let watch = CompileWatch::default().with_client_packages(vec![notes(&dir)]);
    let (dev, first) = DevWeb::start(&fixture.root, DevOptions { watch: watch.clone(), ..DevOptions::default() }).await.unwrap();
    first.build.unwrap();
    let home = async |client: &str| -> String {
        dev.register_client(client).await;
        match dev.lazy("app/index.tsx?rolldown-lazy=1", client).await {
            Ok(chunk) => chunk.code.clone(),
            Err(LazyError::Failed(errors)) => panic!("{errors:#?}"),
            Err(LazyError::Unknown) => panic!("the home route is unknown"),
        }
    };
    let before = home("c1").await;
    assert!(before.contains("\"general\"") && !before.contains("MARKER_ADVANCED_LABEL"), "{before}");
    let mut package = notes(&dir);
    package.settings.push(ClientSettings {
        id: "advanced".into(),
        label: "MARKER_ADVANCED_LABEL".into(),
        component: "settings/advanced".into(),
    });
    watch.set_client_packages(vec![package]);
    dev.full_build().await.unwrap().build.unwrap();
    let after = home("c2").await;
    assert!(after.contains("\"general\"") && after.contains("MARKER_ADVANCED_LABEL") && after.contains("settings/advanced"), "{after}");
    // A page asks for each lazy part by the id that the chunk names: each settings screen and the help topic compile.
    let mut parts = String::new();
    for id in lazy_ids_of(&after) {
        match dev.lazy(&id, "c2").await {
            Ok(chunk) => parts.push_str(&chunk.code),
            Err(LazyError::Failed(errors)) => panic!("{id}: {errors:#?}"),
            Err(LazyError::Unknown) => panic!("{id} is unknown; the chunk is {after}"),
        }
    }
    for marker in ["MARKER_SETTINGS_GENERAL", "MARKER_ADVANCED", "MARKER_HELP_BODY"] {
        assert!(parts.contains(marker), "no lazy part has {marker}");
    }
    dev.close().await.unwrap();
}

/// A dev page can import the module itself lazily (`import('ferrobase:packages')`): its proxy has a virtual id, which the
/// page gets as a token.
#[tokio::test]
async fn a_dev_page_imports_the_module_lazily() {
    let fixture = web_app();
    let dir = fixture.root.join("packages/notes");
    write_notes(&dir);
    write(&fixture.root, "app/index.tsx", "export default function Home() { return import('ferrobase:packages') }\n");
    let watch = CompileWatch::default().with_client_packages(vec![notes(&dir)]);
    let (dev, first) = DevWeb::start(&fixture.root, DevOptions { watch, ..DevOptions::default() }).await.unwrap();
    first.build.unwrap();
    dev.register_client("c1").await;
    let Ok(home) = dev.lazy("app/index.tsx?rolldown-lazy=1", "c1").await else { panic!("the home route does not compile") };
    let ids = lazy_ids_of(&home.code);
    assert!(ids.iter().all(|id| !id.contains("ferrobase:packages")), "{ids:?}");
    let mut text = String::new();
    for id in ids {
        match dev.lazy(&id, "c1").await {
            Ok(chunk) => text.push_str(&chunk.code),
            Err(LazyError::Failed(errors)) => panic!("{id}: {errors:#?}"),
            Err(LazyError::Unknown) => panic!("{id} is unknown"),
        }
    }
    assert!(text.contains("notes:getting-started"), "{text}");
    dev.close().await.unwrap();
}

/// The lazy ids that a dev chunk names, as a page sees them: each string literal that ends with `?rolldown-lazy=1`, and
/// each token `@ext/<n>` (an id that a page may not see as it is).
fn lazy_ids_of(code: &str) -> Vec<String> {
    let mut ids = Vec::new();
    for (at, _) in code.match_indices("?rolldown-lazy=1\"") {
        let start = code[..at].rfind('"').map_or(0, |quote| quote + 1);
        ids.push(code[start..at + "?rolldown-lazy=1".len()].to_string());
    }
    for (at, _) in code.match_indices("\"@ext/") {
        let token: String = code[at + 1..].chars().take_while(|c| *c != '"').collect();
        ids.push(token);
    }
    ids.sort();
    ids.dedup();
    assert!(!ids.is_empty(), "the chunk names no lazy id: {code}");
    ids
}

/// P12 (ruling 48): the same on the native dev engine; the bundle after the full build has both screens' imports.
#[tokio::test]
async fn a_dev_native_full_build_reads_the_module_again() {
    let fixture = native_app();
    let dir = fixture.root.join("packages/notes");
    write_notes(&dir);
    write(&dir, "settings/advanced.tsx", "export default function Advanced() { return 'MARKER_ADVANCED' }\n");
    let watch = CompileWatch::default().with_client_packages(vec![notes(&dir)]);
    let (dev, first) =
        DevNative::start(&fixture.root, ferrobase_build::NativeDevOptions { watch: watch.clone(), ..options(Platform::Ios) })
            .await
            .unwrap();
    first.build.unwrap();
    let before = dev.bundle().await.unwrap().build_text.to_string();
    assert!(before.contains("MARKER_SETTINGS_GENERAL") && !before.contains("MARKER_ADVANCED"));
    let mut package = notes(&dir);
    package.settings.push(ClientSettings {
        id: "advanced".into(),
        label: "MARKER_ADVANCED_LABEL".into(),
        component: "settings/advanced".into(),
    });
    watch.set_client_packages(vec![package]);
    dev.full_build().await.unwrap().build.unwrap();
    let after = dev.bundle().await.unwrap().build_text.to_string();
    assert!(after.contains("MARKER_SETTINGS_GENERAL") && after.contains("MARKER_ADVANCED") && after.contains("MARKER_ADVANCED_LABEL"));
    dev.close().await.unwrap();
}

/// The settings component files of `notes` in `dir` that a failed resolve of `settings/none` records, of `missing`.
fn none_paths(dir: &Path, missing: &ferrobase_build::MissingSet, names: &[&str]) -> Vec<String> {
    names.iter().filter(|name| !missing.paths.contains_key(&dir.join(name))).map(|name| (*name).to_string()).collect()
}

/// Plan nb-g40, fix round of Task 3 (R2): a settings component that a manifest names and that resolves to no file is a
/// failed import that records the paths that would resolve it, on the native dev engine.
#[tokio::test]
async fn a_dev_native_missing_component_records_its_paths() {
    let fixture = native_app();
    let dir = fixture.root.join("packages/notes");
    write_notes(&dir);
    let mut package = notes(&dir);
    package.settings[0].component = "settings/none".into();
    let watch = CompileWatch::default().with_client_packages(vec![package]);
    let (dev, first) =
        DevNative::start(&fixture.root, ferrobase_build::NativeDevOptions { watch, ..options(Platform::Ios) }).await.unwrap();
    let Err(errors) = &first.build else { panic!("the start built") };
    assert_first(errors, "settings_component_missing", &["notes", "general", "settings/none"]);
    let absent = none_paths(&dir, &dev.missing(), &["settings/none.tsx", "settings/none.ios.tsx", "settings/none.native.tsx"]);
    assert!(absent.is_empty(), "{absent:?}: {:#?}", dev.missing());
    dev.close().await.unwrap();
}

/// Plan nb-g40, fix round of Task 3 (R2): the same on the web dev engine, where the page asks for the component lazily.
#[tokio::test]
async fn a_dev_web_missing_component_records_its_paths() {
    let fixture = web_app();
    let dir = fixture.root.join("packages/notes");
    write_notes(&dir);
    let mut package = notes(&dir);
    package.settings[0].component = "settings/none".into();
    let watch = CompileWatch::default().with_client_packages(vec![package]);
    let (dev, _) = DevWeb::start(&fixture.root, DevOptions { watch, ..DevOptions::default() }).await.unwrap();
    dev.register_client("c1").await;
    let mut failed = Vec::new();
    match dev.lazy("app/index.tsx?rolldown-lazy=1", "c1").await {
        Ok(home) => {
            for id in lazy_ids_of(&home.code) {
                if let Err(LazyError::Failed(errors)) = dev.lazy(&id, "c1").await {
                    failed.extend(errors);
                }
            }
        }
        Err(LazyError::Failed(errors)) => failed.extend(errors),
        Err(LazyError::Unknown) => panic!("the home route is unknown"),
    }
    assert_first(&failed, "settings_component_missing", &["notes", "general", "settings/none"]);
    let absent = none_paths(&dir, &dev.missing(), &["settings/none.tsx", "settings/none.web.tsx"]);
    assert!(absent.is_empty(), "{absent:?}: {:#?}", dev.missing());
    dev.close().await.unwrap();
}

/// Plan nb-g40, fix round 2 of Task 3 (R2, R3, R5): in a package linked from a directory outside the app, a failed
/// import of a route file and of a module that it imports records the canonical paths below the package (the form that
/// the watcher reports), and a `Delete` of the link drops the pairs of each importer below its target.
#[tokio::test]
async fn a_dev_native_linked_package_records_canonical_paths_and_its_link_delete_drops_them() {
    let fixture = native_app();
    let outside = ferrobase_testlog::private_tempdir();
    let target = outside.path().canonicalize().unwrap().join("notes");
    write_notes(&target);
    write(&target, "package.json", "{ \"name\": \"notes\", \"version\": \"1.0.0\" }\n");
    write(
        &target,
        "routes/index.tsx",
        "import { freshValue } from './fresh-value'\nexport default function Index() { return freshValue }\n",
    );
    write(&target, "lib/helper.ts", "import { fresh } from './fresh'\nexport const helper = () => fresh\n");
    std::fs::create_dir_all(fixture.root.join("packages")).unwrap();
    let link = fixture.root.join("packages/notes");
    std::os::unix::fs::symlink(&target, &link).unwrap();
    let watch = CompileWatch::default().with_client_packages(vec![notes(&link)]);
    let (dev, first) =
        DevNative::start(&fixture.root, ferrobase_build::NativeDevOptions { watch, ..options(Platform::Ios) }).await.unwrap();
    let Err(errors) = &first.build else { panic!("the start built") };
    assert!(errors.iter().any(|d| d.code == "unresolved_import"), "{errors:#?}");
    let missing = dev.missing();
    let absent = none_paths(&target, &missing, &["routes/fresh-value.ts", "routes/fresh-value.ios.ts"]);
    assert!(absent.is_empty(), "{absent:?}: {missing:#?}");

    // The route imports a module of the package whose own import fails.
    write(&target, "routes/index.tsx", "import { helper } from '../lib/helper'\nexport default function Index() { return helper }\n");
    let route = ferrobase_build::dev::FileChange { path: link.join("routes/index.tsx"), kind: ferrobase_build::dev::ChangeKind::Update };
    assert!(dev.change(&[route]).await.build.is_err());
    let missing = dev.missing();
    assert!(none_paths(&target, &missing, &["lib/fresh.ts", "lib/fresh.ios.ts"]).is_empty(), "{missing:#?}");

    std::fs::remove_file(&link).unwrap();
    dev.change(&[ferrobase_build::dev::FileChange { path: link, kind: ferrobase_build::dev::ChangeKind::Delete }]).await;
    let missing = dev.missing();
    let below: Vec<&PathBuf> = missing.paths.keys().filter(|path| path.starts_with(&target)).collect();
    assert!(below.is_empty(), "{missing:#?}");
    dev.close().await.unwrap();
}

/// Plan nb-g40, final fix wave (R2, R5): the same on the web dev engine, where the page asks for the route lazily (the
/// lazy id is in the link form): a failed import of the route file records the canonical paths below the package, a
/// new file at one of them is a repair (its importer is recorded), and the route then compiles with the new file.
#[tokio::test]
async fn a_dev_web_linked_package_route_records_canonical_paths_and_a_new_file_repairs_it() {
    let fixture = web_app();
    let outside = ferrobase_testlog::private_tempdir();
    let target = outside.path().canonicalize().unwrap().join("notes");
    write_notes(&target);
    write(&target, "package.json", "{ \"name\": \"notes\", \"version\": \"1.0.0\" }\n");
    write(
        &target,
        "routes/index.tsx",
        "import { freshValue } from './fresh-value'\nexport default function Index() { return freshValue }\n",
    );
    std::fs::create_dir_all(fixture.root.join("packages")).unwrap();
    let link = fixture.root.join("packages/notes");
    std::os::unix::fs::symlink(&target, &link).unwrap();
    let watch = CompileWatch::default().with_client_packages(vec![notes(&link)]);
    let (dev, _) = DevWeb::start(&fixture.root, DevOptions { watch, ..DevOptions::default() }).await.unwrap();
    dev.register_client("c1").await;
    let id = "packages/notes/routes/index.tsx?rolldown-lazy=1";
    let Err(LazyError::Failed(errors)) = dev.lazy(id, "c1").await else { panic!("the route compiled with no fresh-value") };
    assert!(errors.iter().any(|d| d.code == "unresolved_import"), "{errors:#?}");
    let missing = dev.missing();
    let absent = none_paths(&target, &missing, &["routes/fresh-value.ts", "routes/fresh-value.web.ts"]);
    assert!(absent.is_empty(), "{absent:?}: {missing:#?}");
    let created = target.join("routes/fresh-value.ts");
    assert!(!missing.importers_of(&created).is_empty(), "{missing:#?}");

    write(&target, "routes/fresh-value.ts", "export const freshValue = 'MARKER_FRESH_VALUE'\n");
    dev.change(&[ferrobase_build::dev::FileChange { path: created, kind: ferrobase_build::dev::ChangeKind::Create }]).await;
    let lazy = dev.lazy(id, "c1").await.unwrap_or_else(|error| panic!("the repaired route does not compile: {error:#?}"));
    assert!(lazy.code.contains("MARKER_FRESH_VALUE"), "{}", lazy.code);
    let missing = dev.missing();
    let below: Vec<&PathBuf> = missing.paths.keys().filter(|path| path.starts_with(&target)).collect();
    assert!(below.is_empty(), "{missing:#?}");
    dev.close().await.unwrap();
}

/// P8: a package that is a link to a directory outside the app serves its parts as P2 says.
#[tokio::test]
async fn a_linked_package_serves_its_parts() {
    let fixture = web_app();
    let outside = ferrobase_testlog::private_tempdir();
    let target = outside.path().canonicalize().unwrap().join("notes");
    write_notes(&target);
    std::fs::create_dir_all(fixture.root.join("packages")).unwrap();
    std::os::unix::fs::symlink(&target, fixture.root.join("packages/notes")).unwrap();
    let (out, manifest) = web(&fixture.root, vec![notes(&fixture.root.join("packages/notes"))]).await.unwrap();
    assert_web_serves_notes(out.path(), &manifest);
    let all: String = texts(out.path()).into_values().collect();
    assert!(!all.contains(target.to_str().unwrap()), "the output has the path of the linked package");
}

/// B8, Q8, P9: the help module of a topic with an image imports the image and its dark twin; the web output has both as
/// hashed assets and the help chunk has their URLs; the native output has both as platform assets. Twin: no dark file
/// gives one import.
#[tokio::test]
async fn a_help_image_is_a_hashed_asset() {
    let body = "Body text with ![a note](images/note.png).\n";
    let topic = format!("---\ntitle: Getting started\nsummary: How to write a note\n---\n{body}");
    let fixture = web_app();
    let dir = fixture.root.join("packages/notes");
    write_notes(&dir);
    write(&dir, "help/getting-started.md", &topic);
    png(&dir, "help/images/note.png");
    png(&dir, "help/images/note.dark.png");
    let read = read_help_topics(&fixture.root, "notes", &dir, "help").unwrap();
    let expected = "import image0 from \"ferrobase:packages/file/notes/help/images/note.png\"\nimport image1 from \"ferrobase:packages/file/notes/help/images/note.dark.png\"\nexport const images = { \"images/note.png\": image0, \"images/note.dark.png\": image1 }\nexport default \"Body text with ![a note](images/note.png).\\n\"\n";
    assert_eq!(help_module_for_tests("notes", "help", &read.topics[0], &read.image_files), expected);

    let (out, _) = web(&fixture.root, vec![notes(&dir)]).await.unwrap();
    let files = texts(out.path());
    let named = |stem: &str| -> Vec<String> {
        let prefix = format!("assets/{stem}-");
        files
            .keys()
            .filter(|name| name.strip_prefix(&prefix).and_then(|rest| rest.strip_suffix(".png")).is_some_and(|hash| !hash.contains('.')))
            .cloned()
            .collect()
    };
    let (light, dark) = (named("note"), named("note.dark"));
    assert_eq!((light.len(), dark.len()), (1, 1), "{:?}", files.keys().collect::<Vec<_>>());
    let help = files.iter().find(|(name, text)| name.ends_with(".js") && text.contains("Body text with")).map(|(_, text)| text).unwrap();
    assert!(help.contains(&format!("/{}", light[0])) && help.contains(&format!("/{}", dark[0])), "{help}");

    let fixture = native_app();
    let dir = fixture.root.join("packages/notes");
    write_notes(&dir);
    write(&dir, "help/getting-started.md", &topic);
    png(&dir, "help/images/note.png");
    png(&dir, "help/images/note.dark.png");
    for platform in [Platform::Ios, Platform::Android] {
        let (_out, output, code) = native(&fixture.root, platform, vec![notes(&dir)]).await.unwrap();
        assert!(code.contains("Body text with"), "{platform}");
        let flat: String = code.chars().filter(|c| !c.is_whitespace()).collect();
        assert!(flat.contains("name:\"note\",") && flat.contains("name:\"note.dark\","), "{platform}: the images are not registered");
        let assets: Vec<&String> = output.manifest.files.keys().filter(|name| name.contains("help") && name.contains("note")).collect();
        assert_eq!(assets.len(), 2, "{platform}: {:?}", output.manifest.files.keys().collect::<Vec<_>>());
    }

    // Twin: no dark file, one import.
    std::fs::remove_file(dir.join("help/images/note.dark.png")).unwrap();
    let read = read_help_topics(&fixture.root, "notes", &dir, "help").unwrap();
    let single = "import image0 from \"ferrobase:packages/file/notes/help/images/note.png\"\nexport const images = { \"images/note.png\": image0 }\nexport default \"Body text with ![a note](images/note.png).\\n\"\n";
    assert_eq!(help_module_for_tests("notes", "help", &read.topics[0], &read.image_files), single);
}

/// The web and the native build of `fixture` with `package`: the first diagnostic of each must have `code`.
async fn both_refuse(web_fixture: &Fixture, native_fixture: &Fixture, package: impl Fn(&Path) -> ClientPackage, code: &str, says: &str) {
    let dir = web_fixture.root.join("packages/notes");
    assert_first(&web(&web_fixture.root, vec![package(&dir)]).await.map(|_| ()).unwrap_err(), code, &[says]);
    let dir = native_fixture.root.join("packages/notes");
    assert_first(&native(&native_fixture.root, Platform::Ios, vec![package(&dir)]).await.map(|_| ()).unwrap_err(), code, &[says]);
}

/// P10: a link to a topic that does not exist stops the web and the native build.
#[tokio::test]
async fn an_unknown_help_link_stops_the_build() {
    let (web_fixture, native_fixture) = (web_app(), native_app());
    for fixture in [&web_fixture, &native_fixture] {
        let dir = fixture.root.join("packages/notes");
        write_notes(&dir);
        write(&dir, "help/links.md", "---\ntitle: Links\nsummary: S\n---\n[x](help://notes:none)\n");
    }
    both_refuse(&web_fixture, &native_fixture, notes, "help_link_unknown", "notes:none").await;
    // Twin: a link to a topic of the set.
    for fixture in [&web_fixture, &native_fixture] {
        write(
            &fixture.root.join("packages/notes"),
            "help/links.md",
            "---\ntitle: Links\nsummary: S\n---\n[x](help://notes:getting-started)\n",
        );
    }
    web(&web_fixture.root, vec![notes(&web_fixture.root.join("packages/notes"))]).await.unwrap();
    native(&native_fixture.root, Platform::Ios, vec![notes(&native_fixture.root.join("packages/notes"))]).await.unwrap();
}

/// P11: an undeclared token and a condition that names no bool setting stop the web and the native build; twin: with
/// `notes` declaring the token and the setting, the build passes and the list has the condition.
#[tokio::test]
async fn tokens_and_conditions_stop_the_build() {
    let (web_fixture, native_fixture) = (web_app(), native_app());
    let declared = |dir: &Path| ClientPackage {
        help_tokens: [("nope".to_string(), "pkg.notes.host".to_string())].into_iter().collect(),
        config_bools: vec!["pkg.notes.hideTips".to_string()],
        ..notes(dir)
    };
    for fixture in [&web_fixture, &native_fixture] {
        let dir = fixture.root.join("packages/notes");
        write_notes(&dir);
        write(&dir, "help/tips.md", "---\ntitle: Tips\nsummary: S\n---\nUse {{nope}}.\n");
    }
    both_refuse(&web_fixture, &native_fixture, notes, "help_token_unknown", "nope").await;
    for fixture in [&web_fixture, &native_fixture] {
        write(
            &fixture.root.join("packages/notes"),
            "help/tips.md",
            "---\ntitle: Tips\nsummary: S\nhiddenWhen: pkg.notes.none\n---\nTips\n",
        );
    }
    both_refuse(&web_fixture, &native_fixture, declared, "help_condition_unknown", "pkg.notes.none").await;
    for fixture in [&web_fixture, &native_fixture] {
        write(
            &fixture.root.join("packages/notes"),
            "help/tips.md",
            "---\ntitle: Tips\nsummary: S\nhiddenWhen: pkg.notes.hideTips\n---\nUse {{nope}}.\n",
        );
    }
    let (out, _) = web(&web_fixture.root, vec![declared(&web_fixture.root.join("packages/notes"))]).await.unwrap();
    let all: String = texts(out.path()).into_values().collect();
    assert!(all.contains("hiddenWhen: \"pkg.notes.hideTips\""));
    let (_out, _, code) =
        native(&native_fixture.root, Platform::Ios, vec![declared(&native_fixture.root.join("packages/notes"))]).await.unwrap();
    assert!(code.contains("hiddenWhen: \"pkg.notes.hideTips\""));
}

/// A route that loads each entry of the slot `notes.cards`.
const SLOT_PROBE: &str = "import { slot } from 'ferrobase:packages'\nexport default function Cards() {\n  return slot('notes.cards').map((entry) => entry.load())\n}\n";

/// `notes` with the slot `cards`; `drive` (optional peer `notes`, no other part) gives it the entry `module`; `extra`.
fn slot_packages(root: &Path, module: &str) -> Vec<ClientPackage> {
    let notes = ClientPackage {
        slot_types: [("cards".to_string(), "lib/slots#Card".to_string())].into_iter().collect(),
        ..notes(&root.join("packages/notes"))
    };
    let drive = ClientPackage {
        name: "drive".into(),
        optional_peers: vec!["notes".into()],
        slots: vec![ClientSlotEntry { slot: "notes.cards".into(), module: module.into(), order: 0 }],
        ..extra(&root.join("packages/drive"))
    };
    vec![notes, drive, extra(&root.join("packages/extra"))]
}

/// The files of the slot fixture: `notes`, the entry `slots/card` of `drive` and the probe route.
fn write_slots(root: &Path) {
    write_notes(&root.join("packages/notes"));
    write(root, "packages/drive/slots/card.tsx", "export default function Card() { return 'MARKER_SLOT_CARD' }\n");
    write(root, "app/cards.tsx", SLOT_PROBE);
}

/// Spec 14.5, lazy: on the web a slot entry is in a chunk of its own, neither the entry chunk nor the chunk of the
/// list; a native build has it in its bundle.
#[tokio::test]
async fn a_slot_entry_is_a_lazy_chunk() {
    let fixture = web_app();
    write_slots(&fixture.root);
    let (out, manifest) = web(&fixture.root, slot_packages(&fixture.root, "slots/card")).await.unwrap();
    let entry = manifest["entry"].as_str().unwrap().to_string();
    let files = texts(out.path());
    let holding = |marker: &str| -> Vec<&String> {
        files.iter().filter(|(name, text)| name.ends_with(".js") && text.contains(marker)).map(|(name, _)| name).collect()
    };
    let card = holding("MARKER_SLOT_CARD");
    let list = holding("Object.hasOwn(slots, name)");
    assert_eq!(card.len(), 1, "{card:?}");
    assert!(!list.is_empty() && *card[0] != entry && !list.contains(&card[0]), "card {card:?}, list {list:?}, entry {entry}");

    let fixture = native_app();
    write_slots(&fixture.root);
    let (_out, _, code) = native(&fixture.root, Platform::Ios, slot_packages(&fixture.root, "slots/card")).await.unwrap();
    assert!(code.contains("MARKER_SLOT_CARD") && code.contains("\"notes.cards\""));
}

/// An entry whose module resolves to no file stops the web and the native build with `slot_entry_missing`, which names
/// the slot, the module and the manifest that gives it. Twin: the file of the entry builds.
#[tokio::test]
async fn a_missing_slot_entry_is_an_error() {
    let fixtures = [web_app(), native_app()];
    for (index, fixture) in fixtures.iter().enumerate() {
        write_slots(&fixture.root);
        let build = async |module: &str| match index {
            0 => web(&fixture.root, slot_packages(&fixture.root, module)).await.map(|_| ()),
            _ => native(&fixture.root, Platform::Ios, slot_packages(&fixture.root, module)).await.map(|_| ()),
        };
        let errors = build("slots/none").await.unwrap_err();
        assert_first(&errors, "slot_entry_missing", &["notes.cards", "slots/none", "packages/drive/manifest.ts"]);
        assert_eq!(errors[0].file.as_deref(), Some("packages/drive/manifest.ts"), "{errors:#?}");
        build("slots/card").await.unwrap_or_else(|errors| panic!("{index}: {errors:#?}"));
    }
}

/// A slot entry is judged as a file of its package, as a settings component is: a link to a file of another package is
/// `client_cross_package_import`, a hidden file `file_refused`, and the target text is in no error. Twin: the own file
/// builds.
#[tokio::test]
async fn a_slot_entry_link_out_of_its_package_is_refused() {
    let fixtures = [web_app(), native_app()];
    for (index, fixture) in fixtures.iter().enumerate() {
        let root = &fixture.root;
        write_slots(root);
        let dir = root.join("packages/drive");
        write(root, "packages/extra/x.tsx", "export default function X() { return 'MARKER_EXTRA' }\n");
        write(&dir, "slots/.hidden.tsx", "export default function H() { return 'MARKER_HIDDEN' }\n");
        let link = dir.join("slots/link.tsx");
        let build = async || match index {
            0 => web(root, slot_packages(root, "slots/link")).await.map(|_| ()),
            _ => native(root, Platform::Ios, slot_packages(root, "slots/link")).await.map(|_| ()),
        };
        for (target, code, marker) in [
            (root.join("packages/extra/x.tsx"), "client_cross_package_import", "MARKER_EXTRA"),
            (dir.join("slots/.hidden.tsx"), "file_refused", "MARKER_HIDDEN"),
        ] {
            let _ = std::fs::remove_file(&link);
            std::os::unix::fs::symlink(&target, &link).unwrap();
            let errors = build().await.unwrap_err();
            assert_first(&errors, code, &["ferrobase:packages"]);
            assert!(!format!("{errors:?}").contains(marker), "{errors:#?}");
            assert!(!format!("{errors:?}").contains(root.to_str().unwrap()), "{errors:#?}");
        }
        std::fs::remove_file(&link).unwrap();
        std::os::unix::fs::symlink(dir.join("slots/card.tsx"), &link).unwrap();
        build().await.unwrap_or_else(|errors| panic!("{index}: {errors:#?}"));
    }
}

/// A route that reads a collection of `ferrobase:packages/schemas`.
const SCHEMAS_PROBE: &str =
    "import { schemas } from 'ferrobase:packages/schemas'\nexport default function Names() {\n  return schemas.notes.notes.name\n}\n";

/// `notes` with the schema `schema.ts`, and `secret`: a schema and no client part (owner rule S2).
fn schema_packages(root: &Path) -> Vec<ClientPackage> {
    let notes = ClientPackage { schema: Some("schema.ts".into()), ..notes(&root.join("packages/notes")) };
    let secret = ClientPackage { name: "secret".into(), schema: Some("schema.ts".into()), ..extra(&root.join("packages/secret")) };
    vec![notes, secret]
}

/// The files of the schemas fixture: `notes`, the two schemas (plain objects of the shape of a `Schema`) and the probe.
fn write_schemas(root: &Path) {
    write_notes(&root.join("packages/notes"));
    let handle = "{ name: 'MARKER_NOTES_COLLECTION' }";
    write(
        root,
        "packages/notes/schema.ts",
        &format!("const notes = {handle}\nexport default {{ compiled: {{}}, collections: {{ notes }}, notes }}\n"),
    );
    write(root, "packages/secret/schema.ts", "export default { compiled: { rule: 'MARKER_SECRET_SCHEMA' }, collections: {} }\n");
    write(root, "app/schemas.tsx", SCHEMAS_PROBE);
}

/// Spec 14.5 and owner rule S2: a web build of a route that imports `ferrobase:packages/schemas` has the schema of
/// `notes`; the schema of `secret`, a package with no client part, is in no file of the output. The native bundle the
/// same.
#[tokio::test]
async fn the_schemas_module_holds_only_the_client_packages() {
    let fixture = web_app();
    write_schemas(&fixture.root);
    let (out, _) = web(&fixture.root, schema_packages(&fixture.root)).await.unwrap_or_else(|errors| panic!("{errors:#?}"));
    let files = texts(out.path());
    assert!(files.values().any(|text| text.contains("MARKER_NOTES_COLLECTION")), "no file has the schema of notes");
    let leaked: Vec<&String> = files.iter().filter(|(_, text)| text.contains("MARKER_SECRET_SCHEMA")).map(|(name, _)| name).collect();
    assert!(leaked.is_empty(), "{leaked:?}");

    let fixture = native_app();
    write_schemas(&fixture.root);
    let (_out, _, code) = native(&fixture.root, Platform::Ios, schema_packages(&fixture.root)).await.unwrap();
    assert!(code.contains("MARKER_NOTES_COLLECTION") && !code.contains("MARKER_SECRET_SCHEMA"));
}

/// A schema must be a script: a manifest `schema` that names another file is `file_refused`. Twin: `schema.ts` builds.
#[tokio::test]
async fn a_schema_that_is_no_script_is_refused() {
    let fixture = web_app();
    write_schemas(&fixture.root);
    write(&fixture.root, "packages/notes/schema.css", ".a { color: red }\n");
    let mut packages = schema_packages(&fixture.root);
    packages[0].schema = Some("schema.css".into());
    let errors = web(&fixture.root, packages).await.map(|_| ()).unwrap_err();
    assert_first(&errors, "file_refused", &["ferrobase:packages/schemas", "is no script"]);
    web(&fixture.root, schema_packages(&fixture.root)).await.unwrap_or_else(|errors| panic!("{errors:#?}"));
}

/// A dev page can import `ferrobase:packages/schemas` lazily: its proxy has a virtual id, which the page gets as a token.
#[tokio::test]
async fn a_dev_page_imports_the_schemas_lazily() {
    let fixture = web_app();
    write_schemas(&fixture.root);
    write(&fixture.root, "app/index.tsx", "export default function Home() { return import('ferrobase:packages/schemas') }\n");
    let watch = CompileWatch::default().with_client_packages(schema_packages(&fixture.root));
    let (dev, first) = DevWeb::start(&fixture.root, DevOptions { watch, ..DevOptions::default() }).await.unwrap();
    first.build.unwrap();
    dev.register_client("c1").await;
    let Ok(home) = dev.lazy("app/index.tsx?rolldown-lazy=1", "c1").await else { panic!("the home route does not compile") };
    let ids = lazy_ids_of(&home.code);
    assert!(ids.iter().all(|id| !id.contains("ferrobase:packages")), "{ids:?}");
    let mut text = String::new();
    for id in ids {
        match dev.lazy(&id, "c1").await {
            Ok(chunk) => text.push_str(&chunk.code),
            Err(LazyError::Failed(errors)) => panic!("{id}: {errors:#?}"),
            Err(LazyError::Unknown) => panic!("{id} is unknown"),
        }
    }
    assert!(text.contains("MARKER_NOTES_COLLECTION") && !text.contains("MARKER_SECRET_SCHEMA"), "{text}");
    dev.close().await.unwrap();
}
