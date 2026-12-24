//! The output of the web build as a product: `build.json`, a byte-for-byte deterministic directory, a
//! write that never damages the last good output, source maps, and `read_manifest`.
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

use ferrobase_build::{BuildError, BuildOptions, FileEntry, ManifestError, SourceMaps, WebOutput, read_manifest, scan_routes};
use sha2::{Digest, Sha256};

use crate::server_one;

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().unwrap()
}

fn write(root: &Path, name: &str, bytes: impl AsRef<[u8]>) {
    let file = root.join(name);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(file, bytes).unwrap();
}

/// Copies `from` to `to`, without any `node_modules` directory.
fn copy_tree(from: &Path, to: &Path) {
    for entry in walkdir::WalkDir::new(from).into_iter().filter_entry(|e| e.file_name() != "node_modules") {
        let entry = entry.unwrap();
        let target = to.join(entry.path().strip_prefix(from).unwrap());
        if entry.file_type().is_dir() {
            std::fs::create_dir_all(&target).unwrap();
        } else {
            std::fs::copy(entry.path(), &target).unwrap();
        }
    }
}

/// A copy of the fixture `name` at `to`, with the example's `node_modules`.
fn fixture_app(name: &str, to: &Path) {
    copy_tree(&Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join(name), to);
    default_server_package(to);
    std::os::unix::fs::symlink(repo().join("example/node_modules"), to.join("node_modules")).unwrap();
}

/// A copy of `tests/fixture-uniwind` that is a whole One app (see `tests/tailwind.rs`).
fn uniwind_app(to: &Path) {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixture-uniwind");
    copy_tree(&fixture, to);
    default_server_package(to);
    let modules = to.join("node_modules");
    std::fs::create_dir_all(&modules).unwrap();
    for entry in std::fs::read_dir(repo().join("example/node_modules")).unwrap() {
        let entry = entry.unwrap();
        std::os::unix::fs::symlink(entry.path(), modules.join(entry.file_name())).unwrap();
    }
    copy_tree(&fixture.join("node_modules/uniwind"), &modules.join("uniwind"));
    for name in ["tailwindcss", "culori"] {
        std::os::unix::fs::symlink(fixture.join("node_modules").join(name), modules.join(name)).unwrap();
    }
}

/// A small app with a stand-in `one` package, at `root`, with `files`.
fn tiny_app(root: &Path, files: &[(&str, &str)]) {
    write(root, "package.json", "{\"name\": \"tiny\"}");
    write(root, "node_modules/one/package.json", "{\"name\": \"one\", \"main\": \"index.js\"}");
    write(root, "node_modules/one/index.js", "export function createApp() {}\nexport function registerPreloadedRoute() {}\n");
    default_server_package(root);
    for (name, text) in files {
        write(root, name, text);
    }
}

/// The package `notes` with a server module, so that the output of an app has the server files `server/notes.js` and its
/// map (the build writes one entry for each package that has server code).
fn default_server_package(root: &Path) {
    write(root, "packages/notes/server/index.ts", "export const noted = 1\n");
}

const PAGE: &str = "export default function Page() { return 'MARKER_PAGE' }\n";

/// A small app with a page and the server code of `tests/fixture-server-pure` (two npm packages), at `root`.
fn server_app(root: &Path) {
    tiny_app(root, &[("app/index.tsx", PAGE)]);
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixture-server-pure");
    copy_tree(&fixture.join("packages/notes/server"), &root.join("packages/notes/server"));
    for package in ["pure-esm", "pure-cjs"] {
        copy_tree(&fixture.join("node_modules").join(package), &root.join("node_modules").join(package));
    }
}

fn options(minify: bool, source_maps: SourceMaps) -> BuildOptions {
    BuildOptions { minify, source_maps, ..Default::default() }
}

/// Every file under `dir` as bytes, by relative path; a symlink or a special file is a failure.
fn walk(dir: &Path) -> BTreeMap<String, Vec<u8>> {
    walkdir::WalkDir::new(dir)
        .into_iter()
        .map(Result::unwrap)
        .filter(|e| !e.file_type().is_dir())
        .map(|e| {
            assert!(e.file_type().is_file(), "{} is not a regular file", e.path().display());
            (e.path().strip_prefix(dir).unwrap().to_string_lossy().replace('\\', "/"), std::fs::read(e.path()).unwrap())
        })
        .collect()
}

/// As `walk`, without the server bundle (`server/`), which the source map options do not change.
fn web_files(dir: &Path) -> BTreeMap<String, Vec<u8>> {
    let mut files = walk(dir);
    let server: Vec<String> = files.keys().filter(|n| n.starts_with("server/")).cloned().collect();
    assert_eq!(server, ["server/notes.js", "server/notes.js.map"], "the server bundle of {}", dir.display());
    files.retain(|n, _| !n.starts_with("server/"));
    files
}

/// Every directory under `dir`, relative, sorted (so that an empty directory counts too).
fn dirs(dir: &Path) -> Vec<String> {
    walkdir::WalkDir::new(dir)
        .sort_by_file_name()
        .into_iter()
        .map(Result::unwrap)
        .filter(|e| e.file_type().is_dir())
        .map(|e| e.path().strip_prefix(dir).unwrap().to_string_lossy().into_owned())
        .collect()
}

fn names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    names.sort();
    names
}

/// The two trees are the same, byte for byte: on a difference, the first differing file and the offset.
fn assert_same_trees(what: &str, a: &BTreeMap<String, Vec<u8>>, b: &BTreeMap<String, Vec<u8>>) {
    let names_a: Vec<&String> = a.keys().collect();
    let names_b: Vec<&String> = b.keys().collect();
    assert_eq!(names_a, names_b, "{what}: the two builds have different file names");
    for (name, bytes) in a {
        let other = &b[name];
        if bytes != other {
            let offset = bytes.iter().zip(other).position(|(x, y)| x != y).unwrap_or(bytes.len().min(other.len()));
            let around =
                |data: &Vec<u8>| String::from_utf8_lossy(&data[offset.saturating_sub(40)..(offset + 40).min(data.len())]).into_owned();
            panic!(
                "{what}: {name} differs at byte {offset} (sizes {} and {}):\n  first:  {:?}\n  second: {:?}",
                bytes.len(),
                other.len(),
                around(bytes),
                around(other)
            );
        }
    }
}

fn sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

fn holds(files: &BTreeMap<String, Vec<u8>>, needle: &str) -> Vec<String> {
    files.iter().filter(|(_, b)| b.windows(needle.len()).any(|w| w == needle.as_bytes())).map(|(n, _)| n.clone()).collect()
}

/// No file holds one of the paths: in the form given, or canonical.
fn assert_no_path(files: &BTreeMap<String, Vec<u8>>, paths: &[&Path]) {
    for path in paths {
        for form in [path.to_path_buf(), path.canonicalize().unwrap_or_else(|_| path.to_path_buf())] {
            let text = form.to_string_lossy().into_owned();
            assert!(holds(files, &text).is_empty(), "{:?} hold the path {text}", holds(files, &text));
        }
    }
}

fn manifest_json(out: &Path) -> serde_json::Value {
    serde_json::from_slice(&std::fs::read(out.join("build.json")).unwrap()).unwrap()
}

// `build.json`.

#[tokio::test]
async fn build_json_lists_every_file_the_entry_the_styles_and_the_routes_of_one() {
    let root = ferrobase_testlog::private_tempdir();
    let app = root.path().join("app");
    fixture_app("fixture-css", &app);
    let out = root.path().join("out");
    let result = ferrobase_build::build_web(&app, &out, &options(true, SourceMaps::Served)).await.unwrap();
    let manifest = &result.manifest;
    assert_eq!(manifest.format_version, 5);
    assert_eq!(manifest.build_id.len(), 64);
    assert!(manifest.build_id.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()));
    assert!(manifest.entry.starts_with("assets/entry-") && manifest.entry.ends_with(".js"), "{}", manifest.entry);
    assert_eq!(manifest.styles.len(), 1);
    assert!(manifest.styles[0].starts_with("assets/app-") && manifest.styles[0].ends_with(".css"));
    assert_eq!(manifest.styles, result.stylesheets);

    // Every file of the output except build.json and the server bundle, with its size and hash; maps and public
    // files included. The server bundle is listed apart.
    let mut on_disk = walk(&out);
    assert!(on_disk.remove("build.json").is_some());
    let server: Vec<String> = on_disk.keys().filter(|n| n.starts_with("server/")).cloned().collect();
    assert_eq!(server, ["server/notes.js", "server/notes.js.map"]);
    assert_eq!(manifest.server.files.keys().cloned().collect::<Vec<_>>(), server);
    for name in &server {
        let bytes = on_disk.remove(name).unwrap();
        assert_eq!(manifest.server.files[name], FileEntry { bytes: bytes.len() as u64, sha256: sha256(&bytes) }, "{name}");
    }
    assert_eq!(manifest.files.keys().collect::<Vec<_>>(), on_disk.keys().collect::<Vec<_>>());
    for (name, entry) in &manifest.files {
        assert_eq!(*entry, FileEntry { bytes: on_disk[name].len() as u64, sha256: sha256(&on_disk[name]) }, "{name}");
    }
    for expected in ["index.html", "hello.txt", &manifest.entry, &manifest.styles[0], &format!("{}.map", manifest.entry)] {
        assert!(manifest.files.contains_key(expected), "{expected} is not listed");
    }
    // index.html loads the styles and then the entry.
    let html = String::from_utf8(on_disk["index.html"].clone()).unwrap();
    let link = html.find(&format!("href=\"/{}\"", manifest.styles[0])).expect("the stylesheet link");
    let script = html.find(&format!("src=\"/{}\"", manifest.entry)).expect("the entry script");
    assert!(link < script);
    // The result lists every file of the directory, build.json too, sorted.
    assert_eq!(result.files, walk(&out).keys().cloned().collect::<Vec<_>>());
    // read_manifest gives the same manifest after verifying every file.
    assert_eq!(&read_manifest(&out).unwrap(), manifest);
}

#[tokio::test]
async fn build_json_is_pretty_with_sorted_keys_unix_line_ends_and_a_final_newline() {
    let root = ferrobase_testlog::private_tempdir();
    let app = root.path().join("app");
    fixture_app("fixture-css", &app);
    let out = root.path().join("out");
    ferrobase_build::build_web(&app, &out, &options(true, SourceMaps::None)).await.unwrap();
    let text = String::from_utf8(std::fs::read(out.join("build.json")).unwrap()).unwrap();
    assert!(text.ends_with("}\n") && !text.ends_with("\n\n") && !text.contains('\r'), "{text}");
    assert!(text.lines().count() > 10, "pretty printed");
    let value: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(serde_json::to_string_pretty(&value).unwrap() + "\n", text);
    fn sorted(value: &serde_json::Value, path: &str) {
        if let Some(map) = value.as_object() {
            let keys: Vec<&String> = map.keys().collect();
            let mut expected = keys.clone();
            expected.sort();
            assert_eq!(keys, expected, "the keys of {path} are not sorted");
            for (key, child) in map {
                sorted(child, &format!("{path}/{key}"));
            }
        }
    }
    sorted(&value, "");
    let keys: Vec<&str> = value.as_object().unwrap().keys().map(String::as_str).collect();
    assert_eq!(keys, ["build", "buildId", "clientBuildId", "entry", "files", "formatVersion", "routes", "server", "styles"]);
    let server_keys: Vec<&str> = value["server"].as_object().unwrap().keys().map(String::as_str).collect();
    assert_eq!(server_keys, ["files", "modules", "packages", "stepModules"]);
    let package_keys: Vec<&str> = value["server"]["packages"][0].as_object().unwrap().keys().map(String::as_str).collect();
    assert_eq!(package_keys, ["entry", "map", "name", "version"]);
}

// The server bundle in the output (spec 5.4).

#[tokio::test]
async fn the_manifest_has_format_version_5_and_lists_the_server_files_apart() {
    let root = ferrobase_testlog::private_tempdir();
    let app = root.path().join("app");
    server_app(&app);
    let out = root.path().join("out");
    let result = ferrobase_build::build_web(&app, &out, &options(true, SourceMaps::Served)).await.unwrap();
    let manifest = &result.manifest;
    assert_eq!(manifest.format_version, 5);
    assert_eq!(ferrobase_build::FORMAT_VERSION, 5);
    assert_eq!(manifest.build, ferrobase_data::BuildIdentity::unknown());
    assert!(!manifest.files.is_empty());
    let served_server: Vec<&String> = manifest.files.keys().filter(|n| n.to_ascii_lowercase().starts_with("server/")).collect();
    assert!(served_server.is_empty(), "the list of served files holds {served_server:?}");
    let [package] = manifest.server.packages.as_slice() else { panic!("{:?}", manifest.server) };
    assert_eq!((package.name.as_str(), package.entry.as_str(), package.map.as_str()), ("notes", "server/notes.js", "server/notes.js.map"));
    assert!(manifest.server.modules.is_empty(), "{:?}", manifest.server.modules);
    assert_eq!(manifest.server.files.keys().map(String::as_str).collect::<Vec<_>>(), ["server/notes.js", "server/notes.js.map"]);
    // The files are the module of `ferrobase_build::build_server_bundle_with_files`, byte for byte.
    let module = server_one::build_one(&app).await.unwrap();
    assert!(module.code.contains("ferrobase:server/notes") && module.code.contains("toLowerCase"), "{}", module.code);
    assert_eq!(std::fs::read_to_string(out.join("server/notes.js")).unwrap(), module.code);
    assert_eq!(std::fs::read_to_string(out.join("server/notes.js.map")).unwrap(), module.map);
    // The result lists every file of the directory, the server files too.
    assert_eq!(result.files, walk(&out).keys().cloned().collect::<Vec<_>>());
    assert_eq!(&read_manifest(&out).unwrap(), manifest);
}

/// A server bundle that the caller built (`ferrobase build` builds it one time, for its load check) is written as it
/// is, and the build does not build it again: the `server/index.ts` of the package here does not even parse.
#[tokio::test]
async fn a_server_module_given_in_the_options_is_written_and_not_built_again() {
    let root = ferrobase_testlog::private_tempdir();
    let app = root.path().join("app");
    tiny_app(&app, &[("app/index.tsx", PAGE), ("packages/notes/server/index.ts", "this is not ( code\n")]);
    let out = root.path().join("out");
    let module = |file: &str, code: &str| ferrobase_build::OutputModule {
        file: file.to_string(),
        code: code.to_string(),
        map: r#"{"version":3,"sources":[],"names":[],"mappings":""}"#.to_string(),
    };
    let given = ferrobase_build::ServerBundle {
        modules: vec![module("server/notes.js", "export const given = 'MARKER_GIVEN'\n"), module("server/chunk-abc.js", "export {}\n")],
        packages: vec![ferrobase_build::ServerBundlePackage {
            name: "notes".to_string(),
            entry: "server/notes.js".to_string(),
            version: "1.0.0".to_string(),
        }],
        step_modules: Vec::new(),
        warnings: Vec::new(),
    };
    let options = BuildOptions { server_bundle: Some(given.clone()), ..options(true, SourceMaps::None) };
    let result = ferrobase_build::build_web(&app, &out, &options).await.unwrap();
    for written in &given.modules {
        assert_eq!(std::fs::read_to_string(out.join(&written.file)).unwrap(), written.code);
        assert_eq!(std::fs::read_to_string(out.join(format!("{}.map", written.file))).unwrap(), written.map);
    }
    let chunks: Vec<&str> = result.manifest.server.modules.iter().map(|chunk| chunk.file.as_str()).collect();
    assert_eq!(chunks, ["server/chunk-abc.js"]);
}

/// The stored module of a data step is written under `server/steps/`, listed in `build.json`, and part of the build id:
/// a build that differs only in the text of the module has another id, and a changed file fails the verification.
#[tokio::test]
async fn a_stored_step_module_is_listed_and_part_of_the_build_id() {
    let root = ferrobase_testlog::private_tempdir();
    let app = root.path().join("app");
    tiny_app(&app, &[("app/index.tsx", PAGE)]);
    let given = |step_code: &str| ferrobase_build::ServerBundle {
        modules: vec![ferrobase_build::OutputModule {
            file: "server/notes.js".to_string(),
            code: "export {}\n".to_string(),
            map: r#"{"version":3,"sources":[],"names":[],"mappings":""}"#.to_string(),
        }],
        packages: vec![ferrobase_build::ServerBundlePackage {
            name: "notes".to_string(),
            entry: "server/notes.js".to_string(),
            version: "1.0.0".to_string(),
        }],
        step_modules: vec![ferrobase_build::StepModule {
            key: "notes/0002_titles".to_string(),
            package: "notes".to_string(),
            code: step_code.to_string(),
        }],
        warnings: Vec::new(),
    };
    let build = |name: &str, step_code: &str| {
        let out = root.path().join(name);
        let options = BuildOptions { server_bundle: Some(given(step_code)), ..options(true, SourceMaps::None) };
        let app = app.clone();
        async move { (ferrobase_build::build_web(&app, &out, &options).await.unwrap(), out) }
    };
    let (first, out) = build("one", "export const first = 1\n").await;
    let (second, _) = build("two", "export const second = 2\n").await;
    let file = "server/steps/notes/0002_titles.js";
    assert_eq!(std::fs::read_to_string(out.join(file)).unwrap(), "export const first = 1\n");
    assert!(first.manifest.server.files.contains_key(file), "{:?}", first.manifest.server.files.keys().collect::<Vec<_>>());
    let listed: Vec<(&str, &str)> = first.manifest.server.step_modules.iter().map(|step| (step.key.as_str(), step.file.as_str())).collect();
    assert_eq!(listed, [("notes/0002_titles", file)]);
    assert_ne!(first.manifest.build_id, second.manifest.build_id, "the module is part of the build id");
    assert_eq!(first.manifest.files, second.manifest.files, "only the module differs");
    read_manifest(&out).unwrap();
    std::fs::write(out.join(file), "export const changed = 3\n").unwrap();
    assert!(read_manifest(&out).is_err(), "a changed step module must fail the verification");
}

/// The README tells the user that `server/` holds the server code, not minified, and that its map holds no source
/// text. A minified build, with maps served, keeps both facts.
#[tokio::test]
async fn the_server_map_holds_no_source_text_and_the_server_code_is_not_minified() {
    let root = ferrobase_testlog::private_tempdir();
    let app = root.path().join("app");
    server_app(&app);
    let out = root.path().join("out");
    ferrobase_build::build_web(&app, &out, &options(true, SourceMaps::Served)).await.unwrap();
    let map: serde_json::Value = serde_json::from_slice(&std::fs::read(out.join("server/notes.js.map")).unwrap()).unwrap();
    let sources = map["sources"].as_array().unwrap();
    assert!(sources.iter().any(|s| s.as_str() == Some("packages/notes/server/index.ts")), "{map}");
    assert!(map.get("sourcesContent").is_none_or(serde_json::Value::is_null), "the server map holds source text: {map}");
    // A minifier gives the parameter `record` a short name.
    let code = std::fs::read_to_string(out.join("server/notes.js")).unwrap();
    assert!(code.contains("record.title = "), "{code}");
}

/// A package with no server code still has its entry module: the entry has no code, and its map has no source.
#[tokio::test]
async fn a_package_with_no_server_code_gets_the_two_files_of_an_empty_module() {
    let root = ferrobase_testlog::private_tempdir();
    let app = good_app(root.path());
    std::fs::remove_dir_all(app.join("packages/notes/server")).unwrap();
    write(&app, "packages/notes/migrations/0001_init.sql", "-- ferrobase migration, format 1\n-- up\nSELECT 1;\n");
    write(&app, "packages/notes/migrations/0002_titles.data.ts", "export default { up() {} }\n");
    let out = root.path().join("out");
    let result = ferrobase_build::build_web(&app, &out, &options(true, SourceMaps::None)).await.unwrap();
    assert_eq!(result.manifest.server.files.keys().map(String::as_str).collect::<Vec<_>>(), ["server/notes.js", "server/notes.js.map"]);
    let map: serde_json::Value = serde_json::from_slice(&std::fs::read(out.join("server/notes.js.map")).unwrap()).unwrap();
    assert_eq!(map["version"], 3);
}

/// An app with no package that has server code has no server file.
#[tokio::test]
async fn an_app_with_no_server_code_has_no_server_file() {
    let root = ferrobase_testlog::private_tempdir();
    let app = good_app(root.path());
    std::fs::remove_dir_all(app.join("packages")).unwrap();
    let out = root.path().join("out");
    let result = ferrobase_build::build_web(&app, &out, &options(true, SourceMaps::None)).await.unwrap();
    assert!(result.manifest.server.files.is_empty() && result.manifest.server.packages.is_empty(), "{:?}", result.manifest.server);
    assert!(!out.join("server").exists());
}

#[tokio::test]
async fn the_build_id_changes_when_only_server_code_changes() {
    let root = ferrobase_testlog::private_tempdir();
    let app = root.path().join("app");
    server_app(&app);
    let first = ferrobase_build::build_web(&app, &root.path().join("o1"), &options(true, SourceMaps::Served)).await.unwrap();
    let index = app.join("packages/notes/server/index.ts");
    let text = std::fs::read_to_string(&index).unwrap();
    std::fs::write(&index, format!("{text}export const MARKER_CHANGED_SERVER_LINE = 1\n")).unwrap();
    let second = ferrobase_build::build_web(&app, &root.path().join("o2"), &options(true, SourceMaps::Served)).await.unwrap();
    assert_ne!(first.manifest.server.files, second.manifest.server.files, "the server code changed");
    assert_ne!(first.manifest.build_id, second.manifest.build_id, "one build id covers the client and the server code");
    // The web output is the same: the same chunk names and the same bytes.
    assert_eq!(first.manifest.files, second.manifest.files);
    assert_eq!(first.manifest.entry, second.manifest.entry);
    assert_eq!(first.manifest.routes, second.manifest.routes);
}

#[tokio::test]
async fn two_builds_of_an_app_with_server_code_at_two_paths_are_byte_identical() {
    assert_deterministic("server code", server_app, SourceMaps::Served, BTreeMap::new()).await;
    // The tree comparison above holds the server files: check that they are real code, not the empty module.
    let root = ferrobase_testlog::private_tempdir();
    let app = root.path().join("app");
    server_app(&app);
    let out = root.path().join("out");
    let result = ferrobase_build::build_web(&app, &out, &options(true, SourceMaps::Served)).await.unwrap();
    let package = &result.manifest.server.packages[0];
    let code = std::fs::read_to_string(out.join(&package.entry)).unwrap();
    assert!(code.contains("toLowerCase"), "{code}");
    let map: serde_json::Value = serde_json::from_slice(&std::fs::read(out.join(&package.map)).unwrap()).unwrap();
    assert_eq!(
        sources_of(&map),
        ["node_modules/pure-esm/lib/index.mjs", "node_modules/pure-cjs/index.js", "packages/notes/server/index.ts"]
    );
}

#[tokio::test]
async fn a_changed_server_file_fails_the_verification() {
    let (_root, dir, _) = built_copy().await;
    for name in ["server/notes.js", "server/notes.js.map"] {
        let original = std::fs::read(dir.join(name)).unwrap();
        let mut longer = original.clone();
        longer.push(b' ');
        std::fs::write(dir.join(name), &longer).unwrap();
        let error = read_manifest(&dir).unwrap_err();
        assert!(matches!(&error, ManifestError::Mismatch { file, .. } if file == name), "{name}: {error}");
        assert!(error.to_string().contains(name), "{error}");
        std::fs::write(dir.join(name), &original).unwrap();
        read_manifest(&dir).unwrap();
    }
    // A missing server file, and an extra file under server/.
    let code = std::fs::read(dir.join("server/notes.js")).unwrap();
    std::fs::remove_file(dir.join("server/notes.js")).unwrap();
    let error = read_manifest(&dir).unwrap_err();
    assert!(matches!(&error, ManifestError::Missing { file, .. } if file == "server/notes.js"), "{error}");
    std::fs::write(dir.join("server/notes.js"), code).unwrap();
    write(&dir, "server/extra.js", "x");
    let error = read_manifest(&dir).unwrap_err();
    assert!(matches!(&error, ManifestError::Unlisted { file, .. } if file == "server/extra.js"), "{error}");
}

/// The manifest of format 2 (one server `entry` and its `map`, no `packages` and no `modules`) is refused: the README
/// says that a build of format 1 or 2 is built again.
#[tokio::test]
async fn a_version_2_manifest_is_refused() {
    let (_root, dir, _) = built_copy().await;
    rewrite_manifest(&dir, |m| {
        m["formatVersion"] = serde_json::json!(2);
        let files = m["server"]["files"].clone();
        m["server"] = serde_json::json!({ "entry": "server/notes.js", "files": files, "map": "server/notes.js.map" });
    });
    let error = read_manifest(&dir).unwrap_err();
    assert!(matches!(&error, ManifestError::UnsupportedVersion { found, supported: 5, .. } if found == "2"), "{error}");
    assert!(error.to_string().contains("formatVersion 2"), "{error}");
}

/// The manifest of format 3 has no `stepModules`: it is refused as an unsupported version, not as a manifest with a
/// missing field.
#[tokio::test]
async fn a_version_3_manifest_is_refused_as_an_older_version() {
    let (_root, dir, _) = built_copy().await;
    rewrite_manifest(&dir, |m| {
        m["formatVersion"] = serde_json::json!(3);
        m["server"].as_object_mut().unwrap().remove("stepModules");
    });
    let error = read_manifest(&dir).unwrap_err();
    assert!(matches!(&error, ManifestError::UnsupportedVersion { found, supported: 5, .. } if found == "3"), "{error}");
}

/// The manifest of format 4 has no `build` (G85 ruling 9): it is refused as an older version.
#[tokio::test]
async fn a_version_4_manifest_is_refused_as_an_older_version() {
    let (_root, dir, _) = built_copy().await;
    rewrite_manifest(&dir, |m| {
        m["formatVersion"] = serde_json::json!(4);
        m.as_object_mut().unwrap().remove("build");
    });
    let error = read_manifest(&dir).unwrap_err();
    assert!(matches!(&error, ManifestError::UnsupportedVersion { found, supported: 5, .. } if found == "4"), "{error}");
}

/// A build into the output of format 3 is refused as an older format of this tool, not as a directory of another tool.
#[tokio::test]
async fn a_build_into_an_output_of_format_3_is_refused_as_an_older_format() {
    let (root, dir, _) = built_copy().await;
    rewrite_manifest(&dir, |m| {
        m["formatVersion"] = serde_json::json!(3);
        m["server"].as_object_mut().unwrap().remove("stepModules");
    });
    let app = root.path().join("app");
    let error = ferrobase_build::build_web(&app, &dir, &options(true, SourceMaps::Served)).await.unwrap_err();
    assert!(matches!(error, BuildError::OutputOlderFormat { found: 3, current: 5, .. }), "{error}");
}

/// The build id covers `PIPELINE_VERSION`, and the output has new files for the same input since the step modules: the
/// pipeline number is 4.
#[test]
fn the_pipeline_version_is_4() {
    assert_eq!(ferrobase_build::PIPELINE_VERSION, 4);
}

#[tokio::test]
async fn a_version_1_manifest_is_refused() {
    let (_root, dir, _) = built_copy().await;
    rewrite_manifest(&dir, |m| {
        m["formatVersion"] = serde_json::json!(1);
        m.as_object_mut().unwrap().remove("server");
    });
    let error = read_manifest(&dir).unwrap_err();
    assert!(matches!(&error, ManifestError::UnsupportedVersion { found, supported: 5, .. } if found == "1"), "{error}");
}

#[tokio::test]
async fn a_manifest_that_lists_a_server_file_as_served_or_names_a_server_file_that_it_does_not_list_is_refused() {
    // The server entry in `files`: the static handler would serve it.
    let (_root, dir, _) = built_copy().await;
    rewrite_manifest(&dir, |m| {
        let entry = m["server"]["files"]["server/notes.js"].clone();
        m["files"]["server/notes.js"] = entry;
        m["server"]["files"].as_object_mut().unwrap().remove("server/notes.js");
    });
    let error = read_manifest(&dir).unwrap_err();
    assert!(matches!(&error, ManifestError::BadPath { path, .. } if path == "server/notes.js"), "{error}");
    // In another letter case, it is the same file on a case-insensitive file system.
    let (_root, dir, _) = built_copy().await;
    rewrite_manifest(&dir, |m| {
        let entry = m["files"]["index.html"].clone();
        m["files"]["Server/x.js"] = entry;
    });
    let error = read_manifest(&dir).unwrap_err();
    assert!(matches!(&error, ManifestError::BadPath { path, .. } if path == "Server/x.js"), "{error}");
    // U+017F (long s) folds to `s` in Unicode case folding, as APFS and NTFS compare names: it is `server/` too.
    let (_root, dir, _) = built_copy().await;
    rewrite_manifest(&dir, |m| {
        let entry = m["files"]["index.html"].clone();
        m["files"]["\u{17f}erver/x.js"] = entry;
    });
    let error = read_manifest(&dir).unwrap_err();
    assert!(matches!(&error, ManifestError::BadPath { path, .. } if path == "\u{17f}erver/x.js"), "{error}");
    // A file of `server.files` outside server/.
    let (_root, dir, _) = built_copy().await;
    rewrite_manifest(&dir, |m| {
        let entry = m["files"]["index.html"].clone();
        m["server"]["files"]["other.js"] = entry;
    });
    let error = read_manifest(&dir).unwrap_err();
    assert!(matches!(&error, ManifestError::BadPath { path, .. } if path == "other.js"), "{error}");
    // The entry and the map of a package must be listed server files.
    for key in ["entry", "map"] {
        let (_root, dir, _) = built_copy().await;
        rewrite_manifest(&dir, |m| m["server"]["packages"][0][key] = serde_json::json!("server/nothing.js"));
        let error = read_manifest(&dir).unwrap_err();
        assert!(matches!(&error, ManifestError::NotListed { path, .. } if path == "server/nothing.js"), "{key}: {error}");
    }
}

#[tokio::test]
async fn a_public_file_under_server_is_refused() {
    let root = ferrobase_testlog::private_tempdir();
    let app = good_app(root.path());
    write(&app, "public/server/index.js", "export const leak = 1\n");
    let error = ferrobase_build::build_web(&app, &root.path().join("out"), &options(true, SourceMaps::None)).await.unwrap_err();
    assert!(matches!(&error, BuildError::Public { path, .. } if path == "server/index.js"), "{error}");
    std::fs::remove_dir_all(app.join("public/server")).unwrap();
    write(&app, "public/SERVER/x.txt", "x");
    let error = ferrobase_build::build_web(&app, &root.path().join("out"), &options(true, SourceMaps::None)).await.unwrap_err();
    assert!(matches!(&error, BuildError::Public { .. }), "{error}");
    // U+017F (long s) folds to `s`: `ſerver/` is `server/` on a case-insensitive file system.
    std::fs::remove_dir_all(app.join("public/SERVER")).unwrap();
    write(&app, "public/\u{17f}erver/x.txt", "x");
    let error = ferrobase_build::build_web(&app, &root.path().join("out"), &options(true, SourceMaps::None)).await.unwrap_err();
    assert!(
        matches!(&error, BuildError::Public { path, reason } if path == "\u{17f}erver/x.txt" && reason.contains("server bundle")),
        "{error}"
    );
}

/// Two names that are one name under Unicode case folding are one file on a case-insensitive file system (APFS,
/// NTFS), also when only a non-ASCII letter makes them differ: U+017F (long s) folds to `s`. Only the manifest is
/// tested: on such a file system the two files of `public/` cannot both exist.
#[tokio::test]
async fn names_that_differ_only_by_a_non_ascii_case_form_are_twins() {
    let (_root, dir, _) = built_copy().await;
    rewrite_manifest(&dir, |m| {
        let entry = m["files"]["index.html"].clone();
        m["files"]["as.txt"] = entry.clone();
        m["files"]["a\u{17f}.txt"] = entry;
    });
    let error = read_manifest(&dir).unwrap_err();
    assert!(matches!(&error, ManifestError::BadPath { reason, .. } if reason.contains("letter case")), "{error}");
}

#[tokio::test]
async fn the_routes_map_has_one_s_route_keys_layouts_included_each_with_its_chunk() {
    let root = ferrobase_testlog::private_tempdir();
    let app = root.path().join("app");
    fixture_app("fixture-routes", &app);
    let out = root.path().join("out");
    let result = ferrobase_build::build_web(&app, &out, &options(true, SourceMaps::None)).await.unwrap();
    let scan = scan_routes(&app).unwrap();
    let keys: Vec<&str> = result.manifest.routes.keys().map(String::as_str).collect();
    let mut expected: Vec<&str> = scan.routes.iter().map(|r| r.route.as_str()).collect();
    expected.sort_unstable();
    assert_eq!(keys, expected);
    for key in ["/notes/[id]", "/notes/_layout", "/_layout", "/index", "/(a)/twin", "/(b)/twin", "/files/[...rest]"] {
        let chunk = &result.manifest.routes[key];
        assert!(chunk.starts_with("assets/route-") && result.manifest.files.contains_key(chunk), "{key}: {chunk}");
    }
    // The chunk of a route is the file that holds its code.
    let note = std::fs::read_to_string(out.join(&result.manifest.routes["/notes/[id]"])).unwrap();
    assert!(note.contains("MARKER_NOTE_PAGE"));
    let layout = std::fs::read_to_string(out.join(&result.manifest.routes["/notes/_layout"])).unwrap();
    assert!(layout.contains("MARKER_NOTES_LAYOUT"));
    // Two routes with one URL have two chunks.
    assert_ne!(result.manifest.routes["/(a)/twin"], result.manifest.routes["/(b)/twin"]);
}

// Determinism.

/// Builds `make`'s app twice: at two paths that differ in depth and in name, into two directories, and
/// compares every byte, `build.json` included.
async fn assert_deterministic(what: &str, make: impl Fn(&Path), source_maps: SourceMaps, env: BTreeMap<String, String>) {
    let first_root = ferrobase_testlog::private_tempdir();
    let second_root = ferrobase_testlog::private_tempdir();
    let first_app = first_root.path().join("app");
    let second_app = second_root.path().join("some/deeper/place/with-another-name");
    std::fs::create_dir_all(&second_app).unwrap();
    make(&first_app);
    make(&second_app);
    let (first_out, second_out) = (first_root.path().join("build-one"), second_root.path().join("x/build-two"));
    let options = BuildOptions { minify: true, source_maps, env, ..Default::default() };
    let first = ferrobase_build::build_web(&first_app, &first_out, &options).await.unwrap();
    let second = ferrobase_build::build_web(&second_app, &second_out, &options).await.unwrap();
    let (a, b) = (walk(&first_out), walk(&second_out));
    assert_same_trees(what, &a, &b);
    assert_eq!(first.manifest, second.manifest, "{what}");
    assert_eq!(first.warnings, second.warnings, "{what}");
    assert_no_path(&a, &[first_root.path(), second_root.path(), &std::env::temp_dir()]);
    assert!(a.contains_key("build.json"));
}

/// An app with `count` components, each in its own file under `lib/cards/`, that React Compiler compiles (a
/// memo block, an outlined callback, a skipped function in each tenth file), and a page that uses them all.
fn many_components_app(app: &Path, count: usize) {
    fixture_app("fixture-routes", app);
    let mut imports = String::new();
    let mut uses = String::new();
    for n in 0..count {
        let skipped = if n % 10 == 0 { "    const renders = useRef(0)\n    renders.current += 1\n" } else { "" };
        write(
            app,
            &format!("lib/cards/card{n}.tsx"),
            format!(
                "import {{ useRef, useState }} from 'react'\nimport {{ Text }} from 'react-native'\n\nexport function Card{n}({{ title }}: {{ title: string }}) {{\n{skipped}    const [count, setCount] = useState({n})\n    const label = `MARKER_CARD_{n} ${{title}}`\n    return <Text onPress={{() => setCount((c) => c + {n})}}>{{label}} {{count}}</Text>\n}}\n"
            ),
        );
        imports.push_str(&format!("import {{ Card{n} }} from '../lib/cards/card{n}'\n"));
        uses.push_str(&format!("            <Card{n} title=\"{n}\" />\n"));
    }
    write(
        app,
        "app/cards.tsx",
        format!(
            "{imports}import {{ View }} from 'react-native'\n\nexport default function Cards() {{\n    return (\n        <View>\n{uses}        </View>\n    )\n}}\n"
        ),
    );
}

/// React Compiler on 41 files that Rolldown transforms in parallel: two builds give the same bytes (the code, the
/// maps and `build.json`) and the same report.
#[tokio::test]
async fn two_builds_with_react_compiler_on_many_files_are_byte_identical_with_one_report() {
    const COUNT: usize = 40;
    let first_root = ferrobase_testlog::private_tempdir();
    let second_root = ferrobase_testlog::private_tempdir();
    let (first_app, second_app) = (first_root.path().join("app"), second_root.path().join("deeper/other-app"));
    many_components_app(&first_app, COUNT);
    many_components_app(&second_app, COUNT);
    let options = options(true, SourceMaps::Served);
    let first = ferrobase_build::build_web(&first_app, &first_root.path().join("out"), &options).await.unwrap();
    let second = ferrobase_build::build_web(&second_app, &second_root.path().join("out"), &options).await.unwrap();
    let report = &first.react_compiler;
    assert!(report.compiled_files > u64::try_from(COUNT).unwrap(), "the cards are not compiled: {report:?}");
    assert_eq!(report.skipped_functions, 4, "{report:?}");
    let (a, b) = (walk(&first_root.path().join("out")), walk(&second_root.path().join("out")));
    assert!(a.keys().filter(|n| n.ends_with(".js.map")).count() > 3, "the build wrote no maps");
    assert_same_trees("react compiler", &a, &b);
    assert_eq!(first.manifest, second.manifest);
    assert_eq!(first.react_compiler, second.react_compiler);
    assert_eq!(first.warnings, second.warnings);
}

/// The recorded build id of the routes fixture, minified, with served source maps.
const RECORDED_BUILD_ID: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixture-routes-build-id.txt");

/// The build id of a fixed app is recorded: a change of the output that no test reads still changes the
/// value, and this test then fails. The value changes, as expected, when the build's output changes on
/// purpose (the bundler, the transforms, the minifier, the chunk names or `build.json`), when the
/// fixture changes, or when a package in `example/node_modules` that the fixture imports changes its
/// version. Then review the diff of the output and run the test with `FERROBASE_BLESS=1` to record the
/// new value. Any other change of the value is a defect: the same sources must give the same id.
#[tokio::test]
async fn the_build_id_of_the_routes_fixture_is_the_recorded_value() {
    let root = ferrobase_testlog::private_tempdir();
    let app = root.path().join("app");
    fixture_app("fixture-routes", &app);
    let options = BuildOptions { minify: true, source_maps: SourceMaps::Served, ..Default::default() };
    let output = ferrobase_build::build_web(&app, &root.path().join("out"), &options).await.unwrap();
    let now = output.manifest.build_id;
    if std::env::var_os("FERROBASE_BLESS").is_some() {
        std::fs::write(RECORDED_BUILD_ID, format!("{now}\n")).unwrap();
        return;
    }
    let recorded = std::fs::read_to_string(RECORDED_BUILD_ID).unwrap_or_default();
    assert_eq!(
        recorded.trim(),
        now,
        "the build id of tests/fixture-routes is not the recorded value in {RECORDED_BUILD_ID}; if the output changed on \
         purpose, review it and run the test with FERROBASE_BLESS=1"
    );
}

/// A build identity with the app commit `commit` and one package.
fn identity_of(commit: &str) -> ferrobase_data::BuildIdentity {
    ferrobase_data::BuildIdentity {
        app: ferrobase_data::AppBuild { built_at: Some(1_700_000_000_000), commit: Some(commit.into()) },
        packages: [("notes".to_string(), ferrobase_data::PackageBuild { commit: Some(commit.into()), version: "1.0.0".into() })]
            .into_iter()
            .collect(),
        server: ferrobase_data::ServerBuild { version: "9.9.9".into() },
    }
}

/// A route that reads the build identity, so the client bytes hold it.
const IDENTITY_ROUTE: &str = "import { build } from 'ferrobase:packages'\nexport default function Identity() { return build.app.commit }\n";

/// G85: the `buildId` names the build identity, also in an app whose code does not import `ferrobase:packages`. The
/// `clientBuildId` covers it only through the client bytes (the README rule: the client files and the public env), so a
/// change that leaves the client bytes as they are (an install of a server package, a new commit of an app that does not
/// import the module) keeps the client current. The same identity at two paths gives the same bytes.
#[tokio::test]
async fn the_ids_name_the_identity() {
    let (x, y) = (identity_of(&"a".repeat(40)), identity_of(&"b".repeat(40)));
    let build = async |identity: &ferrobase_data::BuildIdentity, place: &str, imports: bool| {
        let root = ferrobase_testlog::private_tempdir();
        let app = root.path().join(place);
        std::fs::create_dir_all(&app).unwrap();
        fixture_app("fixture-routes", &app);
        if imports {
            write(&app, "app/identity.tsx", IDENTITY_ROUTE);
        }
        let out = root.path().join("out");
        let watch = ferrobase_build::CompileWatch::default().with_build_identity(identity.clone());
        let options = BuildOptions { minify: true, watch, ..Default::default() };
        let manifest = ferrobase_build::build_web(&app, &out, &options).await.unwrap().manifest;
        (manifest, walk(&out), root)
    };
    let differ = |a: &BTreeMap<String, Vec<u8>>, b: &BTreeMap<String, Vec<u8>>| -> Vec<String> {
        assert_eq!(
            a.keys().filter(|n| !n.starts_with("assets/")).collect::<Vec<_>>(),
            b.keys().filter(|n| !n.starts_with("assets/")).collect::<Vec<_>>()
        );
        let mut names: Vec<String> = a.iter().filter(|(name, bytes)| b.get(*name) != Some(*bytes)).map(|(n, _)| n.clone()).collect();
        names.extend(b.keys().filter(|name| !a.contains_key(*name)).cloned());
        names
    };

    // No code imports the module: only `build.json` and the `buildId` change.
    let (first, first_tree, _first) = build(&x, "app", false).await;
    let (again, again_tree, _again) = build(&x, "some/deeper/other-app", false).await;
    let (other, other_tree, _other) = build(&y, "app", false).await;
    assert_eq!((&first.build_id, &first.client_build_id), (&again.build_id, &again.client_build_id));
    assert_same_trees("one identity", &first_tree, &again_tree);
    assert_ne!(first.build_id, other.build_id);
    assert_eq!(first.client_build_id, other.client_build_id, "the client bytes are the same: the client stays current");
    assert_eq!(differ(&first_tree, &other_tree), ["build.json"]);

    // A route imports the module: the client bytes hold the commit, so both ids change.
    let (first, first_tree, _first) = build(&x, "app", true).await;
    let (other, other_tree, _other) = build(&y, "app", true).await;
    assert_ne!(first.build_id, other.build_id);
    assert_ne!(first.client_build_id, other.client_build_id);
    let changed = differ(&first_tree, &other_tree);
    assert!(changed.iter().any(|name| name.starts_with("assets/")), "{changed:?}");
}

fn env_pairs(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs.iter().map(|(k, v)| ((*k).to_string(), (*v).to_string())).collect()
}

#[tokio::test]
async fn two_builds_of_the_routes_fixture_at_two_paths_are_byte_identical() {
    assert_deterministic("routes served", |app| fixture_app("fixture-routes", app), SourceMaps::Served, BTreeMap::new()).await;
    assert_deterministic("routes none", |app| fixture_app("fixture-routes", app), SourceMaps::None, BTreeMap::new()).await;
}

#[tokio::test]
async fn two_builds_of_the_env_fixture_at_two_paths_are_byte_identical() {
    let env = env_pairs(&[("FERROBASE_PUBLIC_EXTRA", "one"), ("SECRET", "never")]);
    assert_deterministic("env", |app| fixture_app("fixture-env", app), SourceMaps::Served, env).await;
}

#[tokio::test]
async fn two_builds_of_the_css_and_assets_fixture_at_two_paths_are_byte_identical() {
    assert_deterministic("css", |app| fixture_app("fixture-css", app), SourceMaps::Served, BTreeMap::new()).await;
}

#[tokio::test]
async fn two_builds_of_the_uniwind_fixture_at_two_paths_are_byte_identical() {
    assert_deterministic("uniwind", uniwind_app, SourceMaps::Served, BTreeMap::new()).await;
}

#[tokio::test]
async fn the_source_map_directory_is_not_part_of_the_output_or_the_build_id() {
    let root = ferrobase_testlog::private_tempdir();
    let app = root.path().join("app");
    tiny_app(&app, &[("app/index.tsx", PAGE)]);
    let (out_a, out_b) = (root.path().join("out-a"), root.path().join("out-b"));
    let a = ferrobase_build::build_web(&app, &out_a, &options(true, SourceMaps::Directory(root.path().join("maps-a")))).await.unwrap();
    let b =
        ferrobase_build::build_web(&app, &out_b, &options(true, SourceMaps::Directory(root.path().join("deeper/maps-b")))).await.unwrap();
    assert_eq!(a.manifest, b.manifest);
    assert_same_trees("directories", &walk(&out_a), &walk(&out_b));
    assert_same_trees("map directories", &walk(&root.path().join("maps-a")), &walk(&root.path().join("deeper/maps-b")));
}

// The build id.

async fn id_of(app: &Path, out: &Path, options: &BuildOptions) -> String {
    ferrobase_build::build_web(app, out, options).await.unwrap().manifest.build_id
}

#[tokio::test]
async fn the_build_id_follows_the_content_and_the_options_and_nothing_else() {
    let root = ferrobase_testlog::private_tempdir();
    let app = root.path().join("app");
    tiny_app(&app, &[("app/index.tsx", PAGE)]);
    let base = options(true, SourceMaps::None);
    let first = id_of(&app, &root.path().join("o1"), &base).await;
    assert_eq!(first, id_of(&app, &root.path().join("o2"), &base).await, "the same inputs");
    // A copy of the app at another path, built in a directory with another name.
    let copy = root.path().join("elsewhere/copy");
    tiny_app(&copy, &[("app/index.tsx", PAGE)]);
    assert_eq!(first, id_of(&copy, &root.path().join("o3"), &base).await, "the same inputs at another path");
    // A lock file that changes no output does not change the id: the id follows the output.
    write(&app, "pnpm-lock.yaml", "lockfileVersion: '9.0'\n");
    assert_eq!(first, id_of(&app, &root.path().join("o4"), &base).await);
    // The options that change the output.
    assert_ne!(first, id_of(&app, &root.path().join("o5"), &options(false, SourceMaps::None)).await, "minify");
    assert_ne!(first, id_of(&app, &root.path().join("o6"), &options(true, SourceMaps::Served)).await, "source maps served");
    let directory = id_of(&app, &root.path().join("o7"), &options(true, SourceMaps::Directory(root.path().join("m")))).await;
    assert_ne!(first, directory, "source maps in a directory");
    // A public env value, even one that the code does not use, changes the id.
    let mut with_env = base.clone();
    with_env.env = env_pairs(&[("FERROBASE_PUBLIC_UNUSED", "1")]);
    assert_ne!(first, id_of(&app, &root.path().join("o8"), &with_env).await, "a public env value");
    // A server-only value does not.
    with_env.env = env_pairs(&[("SECRET_VALUE", "1")]);
    assert_eq!(first, id_of(&app, &root.path().join("o9"), &with_env).await, "a value that is not public");
    // A source file.
    write(&app, "app/index.tsx", "export default function Page() { return 'MARKER_CHANGED' }\n");
    assert_ne!(first, id_of(&app, &root.path().join("o10"), &base).await, "a source file");
    // A public file.
    write(&app, "public/robots.txt", "ok");
    let with_public = id_of(&app, &root.path().join("o11"), &base).await;
    write(&app, "public/robots.txt", "changed");
    assert_ne!(with_public, id_of(&app, &root.path().join("o12"), &base).await, "a public file");
}

// Safe writing.

fn good_app(root: &Path) -> PathBuf {
    let app = root.join("app");
    tiny_app(&app, &[("app/index.tsx", PAGE), ("public/keep.txt", "keep")]);
    app
}

#[tokio::test]
async fn a_failed_build_leaves_the_previous_output_byte_identical_and_no_temporary_directory() {
    let root = ferrobase_testlog::private_tempdir();
    let app = good_app(root.path());
    let out = root.path().join("site");
    ferrobase_build::build_web(&app, &out, &options(true, SourceMaps::Served)).await.unwrap();
    let before = (walk(&out), dirs(&out));
    let siblings = names(root.path());
    // Failures at different steps: a CSS error (after the bundle), a public path that collides with a
    // file of the build (after the stylesheet, the last step before the manifest), a route error (before).
    let failures: [(&str, &str, &str); 3] = [
        ("app/_layout.tsx", "import './broken.css'\nexport default function L() { return null }\n", "broken.css"),
        ("public/assets/clash.txt", "x", "public/assets"),
        ("app/index.ts", PAGE, "index"),
    ];
    for (name, text, needle) in failures {
        write(&app, name, text);
        write(&app, "app/broken.css", ".a { color: red; } }}} @@");
        let error = ferrobase_build::build_web(&app, &out, &options(true, SourceMaps::Served)).await.unwrap_err();
        assert!(error.to_string().contains(needle), "{name}: {error}");
        assert_same_trees(name, &before.0, &walk(&out));
        assert_eq!(before.1, dirs(&out), "{name}");
        assert_eq!(siblings, names(root.path()), "{name}: a temporary directory is left");
        std::fs::remove_file(app.join(name)).unwrap();
        std::fs::remove_file(app.join("app/broken.css")).unwrap();
    }
    // The previous output still verifies and serves as before.
    read_manifest(&out).unwrap();
}

#[tokio::test]
async fn a_failed_first_build_leaves_nothing_behind() {
    let root = ferrobase_testlog::private_tempdir();
    let app = good_app(root.path());
    write(&app, "app/_layout.tsx", "import './broken.css'\nexport default function L() { return null }\n");
    write(&app, "app/broken.css", ".a { color: red; } }}} @@");
    let out = root.path().join("new/site");
    ferrobase_build::build_web(&app, &out, &options(true, SourceMaps::None)).await.unwrap_err();
    assert!(!out.exists());
    assert_eq!(names(&root.path().join("new")), Vec::<String>::new());
}

#[tokio::test]
async fn a_build_replaces_the_output_as_a_whole_and_a_removed_public_file_is_gone() {
    let root = ferrobase_testlog::private_tempdir();
    let app = good_app(root.path());
    write(&app, "public/gone.txt", "soon");
    write(&app, "public/dir/deep.txt", "deep");
    let out = root.path().join("site");
    let first = ferrobase_build::build_web(&app, &out, &options(true, SourceMaps::None)).await.unwrap();
    assert!(out.join("gone.txt").is_file() && out.join("dir/deep.txt").is_file());
    std::fs::remove_file(app.join("public/gone.txt")).unwrap();
    std::fs::remove_dir_all(app.join("public/dir")).unwrap();
    write(&app, "app/index.tsx", "export default function Page() { return 'MARKER_SECOND' }\n");
    let second = ferrobase_build::build_web(&app, &out, &options(true, SourceMaps::None)).await.unwrap();
    assert!(!out.join("gone.txt").exists() && !out.join("dir").exists());
    assert!(!second.manifest.files.contains_key("gone.txt"));
    // The old hashed chunk is gone too, and the directory holds exactly the new files.
    let old_route = first.manifest.files.keys().find(|n| n.contains("route-index")).unwrap();
    assert!(!out.join(old_route).exists());
    let mut on_disk: Vec<String> = walk(&out).into_keys().collect();
    on_disk.retain(|n| n != "build.json");
    let mut listed: Vec<String> = second.manifest.files.keys().chain(second.manifest.server.files.keys()).cloned().collect();
    listed.sort();
    assert_eq!(on_disk, listed);
    assert_eq!(names(root.path()), ["app", "site"]);
}

#[tokio::test]
async fn a_build_writes_to_a_hidden_sibling_and_a_killed_build_leaves_only_names_that_the_next_build_removes() {
    let root = ferrobase_testlog::private_tempdir();
    let app = good_app(root.path());
    let out = root.path().join("site");
    // What a killed build leaves: a half-written directory and a replaced one.
    write(root.path(), ".site.building-4242/assets/half.js", "half");
    write(root.path(), ".site.old-17/index.html", "old");
    // Names that are not this build's: they stay.
    write(root.path(), ".site.keep/x.txt", "mine");
    write(root.path(), ".site.building/x.txt", "mine");
    write(root.path(), ".sitex.building-1/x.txt", "mine");
    write(root.path(), ".other.building-1/x.txt", "mine");
    write(root.path(), "site.building-1/x.txt", "mine");
    ferrobase_build::build_web(&app, &out, &options(true, SourceMaps::None)).await.unwrap();
    assert_eq!(
        names(root.path()),
        [".other.building-1", ".site.building", ".site.keep", ".sitex.building-1", "app", "site", "site.building-1"]
    );
    assert!(out.join("build.json").is_file());
}

#[tokio::test]
async fn a_directory_that_is_not_a_build_is_never_replaced() {
    let root = ferrobase_testlog::private_tempdir();
    let app = good_app(root.path());
    let out = root.path().join("mine");
    write(&out, "notes.txt", "my notes");
    write(&out, "docs/a.md", "# a");
    let before = walk(&out);
    let error = ferrobase_build::build_web(&app, &out, &options(true, SourceMaps::None)).await.unwrap_err();
    assert!(matches!(error, BuildError::OutputNotABuild { .. }), "{error}");
    let text = error.to_string();
    assert!(text.contains("is not empty and is not a Ferrobase build"), "{text}");
    assert!(
        text.contains("docs is not one of its files") && text.contains("choose another directory"),
        "the first unexpected path: {text}"
    );
    assert!(text.contains(&*out.to_string_lossy()), "{text}");
    assert_same_trees("refused", &before, &walk(&out));
    assert_eq!(names(root.path()), ["app", "mine"]);
    // An index.html and an assets directory of another tool are no Ferrobase build either.
    write(&out, "index.html", "<html>mine</html>");
    write(&out, "assets/site.css", "a{}");
    let error = ferrobase_build::build_web(&app, &out, &options(true, SourceMaps::None)).await.unwrap_err();
    assert!(matches!(error, BuildError::OutputNotABuild { .. }), "{error}");
    assert!(out.join("notes.txt").is_file() && out.join("assets/site.css").is_file());
    // The working directory and the home directory are such directories.
    let error = ferrobase_build::build_web(&app, &root.path().join("app/.."), &options(true, SourceMaps::None)).await.unwrap_err();
    assert!(matches!(error, BuildError::OutputNotABuild { .. } | BuildError::OutputDir { .. }), "{error}");
}

#[tokio::test]
async fn an_output_that_is_a_file_a_symlink_or_around_the_app_is_refused() {
    let root = ferrobase_testlog::private_tempdir();
    let app = good_app(root.path());
    write(root.path(), "file", "x");
    let error = ferrobase_build::build_web(&app, &root.path().join("file"), &options(true, SourceMaps::None)).await.unwrap_err();
    assert!(matches!(error, BuildError::OutputDir { .. }), "{error}");
    std::fs::create_dir(root.path().join("real")).unwrap();
    std::os::unix::fs::symlink(root.path().join("real"), root.path().join("link")).unwrap();
    let error = ferrobase_build::build_web(&app, &root.path().join("link"), &options(true, SourceMaps::None)).await.unwrap_err();
    assert!(matches!(error, BuildError::OutputDir { .. }), "{error}");
    assert!(names(&root.path().join("real")).is_empty());
    // A directory with a build.json that holds the app, or is the app, would delete the app.
    let outer = ferrobase_testlog::private_tempdir();
    let inner_app = good_app(outer.path());
    write(outer.path(), "build.json", "{}");
    let error = ferrobase_build::build_web(&inner_app, outer.path(), &options(true, SourceMaps::None)).await.unwrap_err();
    assert!(matches!(&error, BuildError::OutputDir { reason, .. } if reason.contains("app")), "{error}");
    write(&inner_app, "build.json", "{}");
    let error = ferrobase_build::build_web(&inner_app, &inner_app, &options(true, SourceMaps::None)).await.unwrap_err();
    assert!(matches!(&error, BuildError::OutputDir { reason, .. } if reason.contains("app")), "{error}");
    assert!(inner_app.join("app/index.tsx").is_file());
}

#[tokio::test]
async fn an_earlier_output_of_the_thin_slice_without_a_manifest_is_replaced() {
    let root = ferrobase_testlog::private_tempdir();
    let app = good_app(root.path());
    let out = root.path().join("web");
    // What the build wrote before there was a manifest: `index.html` of One's SPA, and `assets/`.
    write(&out, "index.html", "<!DOCTYPE html><html><head><script>globalThis['__vxrnIsSPA'] = true</script></head></html>");
    write(&out, "assets/entry-old.js", "old");
    ferrobase_build::build_web(&app, &out, &options(true, SourceMaps::None)).await.unwrap();
    assert!(!out.join("assets/entry-old.js").exists());
    read_manifest(&out).unwrap();
    // The thin slice's shape is exactly those two entries: a third one at the top is not the build's own.
    let other = root.path().join("other");
    write(&other, "index.html", "<!DOCTYPE html><html><script>globalThis['__vxrnIsSPA'] = true</script></html>");
    write(&other, "assets/entry-old.js", "old");
    write(&other, "stale.txt", "mine");
    let before = walk(&other);
    let error = ferrobase_build::build_web(&app, &other, &options(true, SourceMaps::None)).await.unwrap_err();
    assert!(matches!(&error, BuildError::OutputNotABuild { .. }) && error.to_string().contains("stale.txt"), "{error}");
    assert_same_trees("refused", &before, &walk(&other));
    // An empty directory is fine, and so is a build of this version, also a damaged one.
    let empty = root.path().join("empty");
    std::fs::create_dir(&empty).unwrap();
    ferrobase_build::build_web(&app, &empty, &options(true, SourceMaps::None)).await.unwrap();
    let route = manifest_json(&empty)["files"].as_object().unwrap().keys().find(|n| n.contains("route-index")).unwrap().clone();
    std::fs::write(empty.join(&route), "damaged").unwrap();
    std::fs::remove_file(empty.join("index.html")).unwrap();
    ferrobase_build::build_web(&app, &empty, &options(true, SourceMaps::None)).await.unwrap();
    read_manifest(&empty).unwrap();
}

/// A directory with files that are not the build's own is never replaced, and each such file is byte-identical afterwards.
fn refused_and_untouched(error: &BuildError, dir: &Path, before: &BTreeMap<String, Vec<u8>>, own_dirs: &[String], needle: &str) {
    assert!(matches!(error, BuildError::OutputNotABuild { .. }), "{error}");
    assert!(error.to_string().contains(needle), "{needle}: {error}");
    assert_same_trees("refused", before, &walk(dir));
    assert_eq!(own_dirs, dirs(dir).as_slice());
}

#[tokio::test]
async fn a_project_with_its_own_build_json_is_never_replaced() {
    let root = ferrobase_testlog::private_tempdir();
    let app = good_app(root.path());
    let project = root.path().join("cordova");
    write(&project, "build.json", "{\"android\": {\"release\": {}}}");
    write(&project, "src/main.js", "console.log(1)");
    write(&project, ".git/HEAD", "ref: refs/heads/main");
    let (before, before_dirs) = (walk(&project), dirs(&project));
    let error = ferrobase_build::build_web(&app, &project, &options(true, SourceMaps::None)).await.unwrap_err();
    refused_and_untouched(&error, &project, &before, &before_dirs, "");
    // A manifest of a format that this version does not know is no build of it either.
    write(&project, "build.json", "{\"formatVersion\": 99, \"files\": {}}");
    let (before, before_dirs) = (walk(&project), dirs(&project));
    let error = ferrobase_build::build_web(&app, &project, &options(true, SourceMaps::None)).await.unwrap_err();
    refused_and_untouched(&error, &project, &before, &before_dirs, ".git is not one of its files");
}

#[tokio::test]
async fn a_build_output_with_an_added_file_or_directory_is_refused_and_the_first_one_is_named() {
    let root = ferrobase_testlog::private_tempdir();
    let app = good_app(root.path());
    let out = root.path().join("site");
    ferrobase_build::build_web(&app, &out, &options(true, SourceMaps::None)).await.unwrap();
    for (name, file) in [("CNAME", true), (".git/HEAD", true), ("extra-dir", false), ("assets/mine.txt", true)] {
        if file {
            write(&out, name, "mine");
        } else {
            std::fs::create_dir(out.join(name)).unwrap();
        }
        let (before, before_dirs) = (walk(&out), dirs(&out));
        let error = ferrobase_build::build_web(&app, &out, &options(true, SourceMaps::None)).await.unwrap_err();
        refused_and_untouched(&error, &out, &before, &before_dirs, name.split('/').next().unwrap());
        if file {
            std::fs::remove_file(out.join(name)).unwrap();
        } else {
            std::fs::remove_dir(out.join(name)).unwrap();
        }
        let _ = std::fs::remove_dir(out.join(".git"));
    }
    ferrobase_build::build_web(&app, &out, &options(true, SourceMaps::None)).await.unwrap();
}

#[tokio::test]
async fn an_output_inside_the_source_directories_of_the_app_is_refused() {
    let root = ferrobase_testlog::private_tempdir();
    let app = good_app(root.path());
    for dir in ["app", "lib", "packages", "public", "node_modules"] {
        std::fs::create_dir_all(app.join(dir)).unwrap();
        let before = walk(&app);
        for out in [app.join(dir), app.join(dir).join("site")] {
            let error = ferrobase_build::build_web(&app, &out, &options(true, SourceMaps::None)).await.unwrap_err();
            assert!(matches!(&error, BuildError::OutputDir { .. } | BuildError::OutputNotABuild { .. }), "{}: {error}", out.display());
            assert_same_trees(dir, &before, &walk(&app));
            assert!(!app.join(dir).join("site").exists(), "{dir}");
        }
    }
}

#[tokio::test]
async fn the_output_of_a_killed_swap_is_put_back_before_the_next_build_cleans_up() {
    let root = ferrobase_testlog::private_tempdir();
    let app = good_app(root.path());
    let out = root.path().join("site");
    ferrobase_build::build_web(&app, &out, &options(true, SourceMaps::None)).await.unwrap();
    let good = walk(&out);
    // The state after a crash between the two renames: the output is gone, the old one is beside it.
    std::fs::rename(&out, root.path().join(".site.old-4242-0")).unwrap();
    // A build that fails: the last good output is back.
    write(&app, "app/_layout.tsx", "import './broken.css'\nexport default function L() { return null }\n");
    write(&app, "app/broken.css", ".a { color: red; } }}} @@");
    ferrobase_build::build_web(&app, &out, &options(true, SourceMaps::None)).await.unwrap_err();
    assert_same_trees("the restored output", &good, &walk(&out));
    assert_eq!(names(root.path()), ["app", "site"]);
    // Two old directories: the newest by modification time (then by the greater name) comes back, the other is removed.
    std::fs::rename(&out, root.path().join(".site.old-1-0")).unwrap();
    write(root.path(), ".site.old-1-1/index.html", "older");
    let old = std::fs::File::open(root.path().join(".site.old-1-1")).unwrap();
    old.set_modified(std::time::SystemTime::UNIX_EPOCH).unwrap();
    ferrobase_build::build_web(&app, &out, &options(true, SourceMaps::None)).await.unwrap_err();
    assert_same_trees("the newest old output", &good, &walk(&out));
    assert_eq!(names(root.path()), ["app", "site"]);
}

// Source maps.

fn map_of(out: &Path, name: &str) -> serde_json::Value {
    serde_json::from_slice(&std::fs::read(out.join(format!("{name}.map"))).unwrap()).unwrap()
}

fn sources_of(map: &serde_json::Value) -> Vec<String> {
    map["sources"].as_array().unwrap().iter().map(|s| s.as_str().unwrap().to_string()).collect()
}

/// A map is a version 3 map whose `sources` are app-relative with forward slashes and no machine path, and
/// whose `sourcesContent` is there for each source.
fn assert_clean_map(name: &str, map: &serde_json::Value, machine: &[&Path]) {
    assert_eq!(map["version"], 3, "{name}");
    let sources = sources_of(map);
    assert!(!sources.is_empty(), "{name}");
    for source in &sources {
        assert!(!source.starts_with('/') && !source.contains('\\') && !source.contains('\0') && !source.contains(':'), "{name}: {source}");
        for path in machine {
            for form in [path.to_path_buf(), path.canonicalize().unwrap()] {
                assert!(!source.contains(&*form.to_string_lossy()), "{name}: {source}");
            }
        }
    }
    let contents = map["sourcesContent"].as_array().unwrap_or_else(|| panic!("{name}: no sourcesContent"));
    assert_eq!(contents.len(), sources.len(), "{name}");
    assert!(contents.iter().all(|c| c.as_str().is_some_and(|text| !text.is_empty())), "{name}: a source has no content");
}

/// The line and the column (bytes), from 0, of the byte `offset` of `text`.
fn position(text: &str, offset: usize) -> (u32, u32) {
    let line = text[..offset].matches('\n').count();
    let column = offset - text[..offset].rfind('\n').map_or(0, |n| n + 1);
    (u32::try_from(line).unwrap(), u32::try_from(column).unwrap())
}

fn scripts_and_styles(files: &BTreeMap<String, Vec<u8>>) -> Vec<String> {
    files.keys().filter(|n| n.starts_with("assets/") && (n.ends_with(".js") || n.ends_with(".css"))).cloned().collect()
}

#[tokio::test]
async fn served_maps_are_beside_their_files_with_the_comment_and_listed_in_the_manifest() {
    let root = ferrobase_testlog::private_tempdir();
    let app = root.path().join("app");
    fixture_app("fixture-routes", &app);
    let css_app = root.path().join("css-app");
    fixture_app("fixture-css", &css_app);
    for (app, out) in [(&app, root.path().join("out-routes")), (&css_app, root.path().join("out-css"))] {
        for minify in [true, false] {
            let result = ferrobase_build::build_web(app, &out, &options(minify, SourceMaps::Served)).await.unwrap();
            let files = walk(&out);
            let code = scripts_and_styles(&files);
            assert!(code.len() > 3, "{code:?}");
            for name in &code {
                let map_name = format!("{name}.map");
                assert!(result.manifest.files.contains_key(&map_name), "{map_name} is not listed");
                let text = String::from_utf8(files[name].clone()).unwrap();
                let base = map_name.rsplit('/').next().unwrap();
                let comment =
                    if name.ends_with(".css") { format!("/*# sourceMappingURL={base} */") } else { format!("//# sourceMappingURL={base}") };
                assert!(text.trim_end().ends_with(&comment), "{name} does not end with {comment}");
                assert_clean_map(&map_name, &map_of(&out, name), &[root.path()]);
            }
            // Only maps of files that exist.
            for name in files.keys().filter(|n| n.ends_with(".map")) {
                assert!(files.contains_key(name.strip_suffix(".map").unwrap()), "{name}");
            }
            assert_no_path(&files, &[root.path()]);
        }
    }
}

#[tokio::test]
async fn the_sources_of_a_map_are_the_apps_files_and_its_packages_with_their_content() {
    let root = ferrobase_testlog::private_tempdir();
    let app = root.path().join("app");
    fixture_app("fixture-routes", &app);
    let out = root.path().join("out");
    let result = ferrobase_build::build_web(&app, &out, &options(true, SourceMaps::Served)).await.unwrap();
    let chunk = &result.manifest.routes["/notes/[id]"];
    let map = map_of(&out, chunk);
    let sources = sources_of(&map);
    let index = sources.iter().position(|s| s == "app/notes/[id].tsx").unwrap_or_else(|| panic!("{sources:?}"));
    assert!(map["sourcesContent"][index].as_str().unwrap().contains("MARKER_NOTE_PAGE"));
    assert!(sources.iter().any(|s| s == "packages/notes/schema.ts"), "{sources:?}");
    // A library's file is named from its node_modules directory.
    let all: Vec<String> = result
        .manifest
        .files
        .keys()
        .filter(|n| n.ends_with(".js.map"))
        .flat_map(|n| sources_of(&map_of(&out, &n[..n.len() - 4])))
        .collect();
    assert!(all.iter().any(|s| s.starts_with("node_modules/react")), "{:?}", &all[..all.len().min(20)]);
    // The minified chunks still map their code to the right file: find a marker in the generated code. Code that
    // React Compiler does not change keeps its exact place. `packages/notes/schema.ts` has no component, so the
    // compiler leaves it as it is.
    let schema = std::fs::read_to_string(app.join("packages/notes/schema.ts")).unwrap();
    let literal = schema.find("'MARKER_RULE_LITERAL'").unwrap();
    let (source, line, column) = source_of_marker(&out, &result.manifest, "MARKER_RULE_LITERAL");
    assert_eq!(source, "packages/notes/schema.ts");
    assert_eq!((line, column), position(&schema, literal), "the literal does not map to its own place");
    // Code inside a function that React Compiler compiled keeps its exact place too (the compiler gives source
    // places inside a compiled function since Oxc 0.158.0). The marker is JSX text: its place is the text's.
    let page = std::fs::read_to_string(app.join("app/notes/[id].tsx")).unwrap();
    let (source, line, column) = source_of_marker(&out, &result.manifest, "MARKER_NOTE_PAGE");
    assert_eq!(source, "app/notes/[id].tsx");
    assert_eq!((line, column), position(&page, page.find("MARKER_NOTE_PAGE").unwrap()), "the marker in NotePage");
}

/// A page with each kind of code that React Compiler writes: memo blocks, JSX, a hook call, an outlined
/// `_temp` function, and code after the compiled function.
const MAPS_PAGE: &str = "import { useState } from 'react'
import { Text, View } from 'react-native'

export default function MapsPage({ title }: { title: string }) {
    const [count, setCount] = useState(0)
    const label = `MARKER_LABEL ${count}`
    return (
        <View>
            <Text onPress={() => setCount((c) => c + 1)}>{label}</Text>
            <Text>MARKER_IN_SCOPE {title}</Text>
        </View>
    )
}

export const after = 'MARKER_AFTER_COMPILED'
";

/// The line and column (from 0) in `code` of the first of `texts` that `code` holds.
fn find_in(code: &str, texts: &[&str]) -> (u32, u32) {
    let offset = texts.iter().find_map(|text| code.find(text)).unwrap_or_else(|| panic!("none of {texts:?} in:\n{code}"));
    position(code, offset)
}

#[tokio::test]
async fn code_inside_a_compiled_function_maps_to_its_exact_place() {
    let root = ferrobase_testlog::private_tempdir();
    let app = root.path().join("app");
    fixture_app("fixture-routes", &app);
    write(&app, "app/maps.tsx", MAPS_PAGE);
    let out = root.path().join("out");
    let result = ferrobase_build::build_web(&app, &out, &options(false, SourceMaps::Served)).await.unwrap();
    assert_eq!(result.react_compiler.state, "on");
    let chunk = &result.manifest.routes["/maps"];
    let code = std::fs::read_to_string(out.join(chunk)).unwrap();
    assert!(code.contains("import_compiler_runtime.c)(8)"), "MapsPage is not compiled:\n{code}");
    let map_text = std::fs::read_to_string(out.join(format!("{chunk}.map"))).unwrap();
    let sourcemap = oxc_sourcemap::SourceMap::from_json_string(&map_text).unwrap();
    let table = sourcemap.generate_lookup_table();
    // The place (from 0) in the page to which the chunk's code at `at` maps, or `None` for no source.
    let source_at = |(line, column): (u32, u32)| {
        let token = sourcemap.lookup_token(&table, line, column)?;
        // The lookup gives the last token at or before the place: one on an earlier line is not this code's.
        if token.get_dst_line() != line {
            return None;
        }
        let source = sourcemap.get_source(token.get_source_id()?)?;
        Some((source.to_string(), token.get_src_line(), token.get_src_col()))
    };
    let page = |text: &str| {
        let (line, column) = position(MAPS_PAGE, MAPS_PAGE.find(text).unwrap_or_else(|| panic!("{text}")));
        Some(("app/maps.tsx".to_string(), line, column))
    };
    let cases: [(&str, &[&str], _); 7] = [
        // JSX text in a memo block (`if ($[3] !== title) { t3 = <Text>MARKER_IN_SCOPE {title}</Text> }`).
        ("a marker in a memo block", &["\"MARKER_IN_SCOPE"], page("MARKER_IN_SCOPE")),
        // The JSX element `<Text onPress=…>`, which Rolldown made a `jsx(Text, …)` call.
        ("a JSX element", &["(0, import_jsx_runtime.jsx)(Text, {\n\t\t\tonPress"], page("<Text onPress")),
        // Rolldown writes the import `useState` as `(0, import_react.useState)`: the name maps to the hook's name.
        ("a hook call", &["import_react.useState)(0)"], page("useState(0)")),
        ("a statement", &["const label = `MARKER_LABEL"], page("const label")),
        // Rolldown moves the `export` to the end: the declaration maps to the start of the export statement.
        ("code after the compiled function", &["const after = \"MARKER_AFTER_COMPILED\""], page("export const after")),
        // The outlined `(c) => c + 1` maps into the function where the app wrote it.
        ("an outlined _temp function", &["function _temp(c)"], page("(c) => c + 1")),
        // The arrow's body `c + 1`: the `return` before it is the compiler's (the arrow had no `return`).
        ("the body of _temp", &["c + 1;\n}"], page("c + 1")),
    ];
    for (what, texts, expected) in cases {
        assert_eq!(source_at(find_in(&code, texts)), expected, "{what} ({texts:?})");
    }
    // Code in a file that the compiler leaves as it is keeps its exact place (see the test above).
    let schema = std::fs::read_to_string(app.join("packages/notes/schema.ts")).unwrap();
    let literal = position(&schema, schema.find("'MARKER_RULE_LITERAL'").unwrap());
    let (source, line, column) = source_of_marker(&out, &result.manifest, "MARKER_RULE_LITERAL");
    assert_eq!((source.as_str(), (line, column)), ("packages/notes/schema.ts", literal));
    // The code that the compiler writes itself has no source: the memo cache call, the test of a memo slot, the
    // store into a slot, and the `else` that reads a slot.
    let scaffolding = [
        "const $ = (0, import_compiler_runtime.c)(8)",
        "if ($[3] !== title)",
        "$[4] = t3;",
        "else t3 = $[4];",
        "if ($[0] === Symbol.for(\"react.memo_cache_sentinel\"))",
        "return c + 1",
    ];
    for text in scaffolding {
        assert_eq!(source_at(find_in(&code, &[text])), None, "{text}");
    }
    // A name that a test of a slot reads has the place of the code that uses it: `title` of `{title}`.
    let (line, column) = find_in(&code, &["if ($[3] !== title)"]);
    assert_eq!(source_at((line, column + 13)), page("title}</Text>"), "the dependency `title`");
}

/// Two components that are no function declarations, each with a callback that the web build outlines, a memo
/// block with two dependencies, and code after it.
const ARROWS_PAGE: &str = "import { memo, useState } from 'react'
import { Text, View } from 'react-native'

export const ArrowCard = ({ title }: { title: string }) => {
    const [count, setCount] = useState(0)
    return <Text onPress={() => setCount((c) => c + 1)}>MARKER_ARROW {title} {count}</Text>
}

export const afterArrow = 'MARKER_AFTER_ARROW'

export const MemoCard = memo(({ title }: { title: string }) => {
    const [count, setCount] = useState(0)
    return <Text onPress={() => setCount((c) => c * 2)}>MARKER_MEMO {title} {count}</Text>
})

export const afterMemo = 'MARKER_AFTER_MEMO'

export default function ArrowsPage() {
    return (
        <View>
            <ArrowCard title=\"a\" />
            <MemoCard title=\"b\" />
        </View>
    )
}
";

/// In a `const` arrow component and an arrow in `memo`: code after the compiled function maps exactly again, an
/// outlined `_temp` maps into the function where the app wrote the callback (line and column), and the compiler's
/// test of a second memo slot has no source (it does not get the place of the first dependency).
#[tokio::test]
async fn an_arrow_component_and_a_memo_component_map_exactly_with_their_outlined_callbacks() {
    let root = ferrobase_testlog::private_tempdir();
    let app = root.path().join("app");
    fixture_app("fixture-routes", &app);
    write(&app, "app/arrows.tsx", ARROWS_PAGE);
    let out = root.path().join("out");
    let result = ferrobase_build::build_web(&app, &out, &options(false, SourceMaps::Served)).await.unwrap();
    let chunk = &result.manifest.routes["/arrows"];
    let code = std::fs::read_to_string(out.join(chunk)).unwrap();
    assert_eq!(code.matches("import_compiler_runtime.c)(").count(), 3, "the three components are not compiled:\n{code}");
    let map_text = std::fs::read_to_string(out.join(format!("{chunk}.map"))).unwrap();
    let sourcemap = oxc_sourcemap::SourceMap::from_json_string(&map_text).unwrap();
    let table = sourcemap.generate_lookup_table();
    // A consumer's lookup in the bundle's map: the last token at or before the place on its line.
    let source_at = |(line, column): (u32, u32)| {
        let token = sourcemap.lookup_token(&table, line, column)?;
        let source = sourcemap.get_source(token.get_source_id()?)?;
        Some((source.to_string(), token.get_src_line(), token.get_src_col()))
    };
    let page = |text: &str| {
        let (line, column) = position(ARROWS_PAGE, ARROWS_PAGE.find(text).unwrap_or_else(|| panic!("{text}")));
        Some(("app/arrows.tsx".to_string(), line, column))
    };
    let cases: [(&str, &[&str], _); 8] = [
        ("the arrow's marker", &["\"MARKER_ARROW"], page("MARKER_ARROW")),
        ("code after the arrow", &["const afterArrow = \"MARKER_AFTER_ARROW\""], page("export const afterArrow")),
        ("the memo's marker", &["\"MARKER_MEMO"], page("MARKER_MEMO")),
        ("code after the memo", &["const afterMemo = \"MARKER_AFTER_MEMO\""], page("export const afterMemo")),
        ("the arrow's outlined callback", &["function _temp(c)"], page("(c) => c + 1")),
        ("the body of the arrow's callback", &["c + 1;\n}"], page("c + 1")),
        ("the memo's outlined callback", &["function _temp2(c)"], page("(c) => c * 2")),
        ("the body of the memo's callback", &["c * 2;\n}"], page("c * 2")),
    ];
    for (what, texts, expected) in cases {
        assert_eq!(source_at(find_in(&code, texts)), expected, "{what} ({texts:?})");
    }
    // The test of the second slot, `$[k] !== title` after `$[j] !== count ||`: no source, in each component.
    let mut tests = 0;
    for (offset, _) in code.match_indices(" || $[") {
        let (line, column) = position(&code, offset + 4);
        assert_eq!(source_at((line, column)), None, "the second slot test at {line}:{column}");
        tests += 1;
    }
    assert!(tests >= 2, "no test of two memo slots:\n{code}");
}

/// The source, line and column (from 0) to which the map of the chunk that holds `marker` maps the marker.
fn source_of_marker(out: &Path, manifest: &ferrobase_build::BuildManifest, marker: &str) -> (String, u32, u32) {
    let chunk = manifest
        .files
        .keys()
        .filter(|n| n.ends_with(".js"))
        .find(|n| std::fs::read_to_string(out.join(n)).unwrap().contains(marker))
        .unwrap_or_else(|| panic!("no chunk holds {marker}"));
    let code = std::fs::read_to_string(out.join(chunk)).unwrap();
    let (line, column) = position(&code, code.find(marker).unwrap());
    let map_text = std::fs::read_to_string(out.join(format!("{chunk}.map"))).unwrap();
    let sourcemap = oxc_sourcemap::SourceMap::from_json_string(&map_text).unwrap();
    let table = sourcemap.generate_lookup_table();
    let token = sourcemap.lookup_token(&table, line, column).unwrap_or_else(|| panic!("no token at {marker}"));
    let source = sourcemap.get_source(token.get_source_id().unwrap_or_else(|| panic!("the token at {marker} has no source"))).unwrap();
    (source.to_string(), token.get_src_line(), token.get_src_col())
}

#[tokio::test]
async fn the_stylesheet_map_names_each_css_file_and_stays_right_after_a_rewritten_url() {
    let root = ferrobase_testlog::private_tempdir();
    let app = root.path().join("app");
    fixture_app("fixture-css", &app);
    let out = root.path().join("out");
    let result = ferrobase_build::build_web(&app, &out, &options(true, SourceMaps::Served)).await.unwrap();
    let sheet = &result.manifest.styles[0];
    let map = map_of(&out, sheet);
    let sources = sources_of(&map);
    for expected in ["app/layout.css", "app/fonts.css"] {
        assert!(sources.iter().any(|s| s == expected), "{expected} is not in {sources:?}");
    }
    assert!(sources.iter().all(|s| !s.starts_with('/')), "{sources:?}");
    // `.imported-rule` comes after two `url()`s that the build rewrote (a font and an image), on one line.
    let css = std::fs::read_to_string(out.join(sheet)).unwrap();
    assert!(css.contains("/assets/"), "{css}");
    let offset = css.find(".imported-rule").unwrap();
    let (line, column) = position(&css, offset);
    let map_text = std::fs::read_to_string(out.join(format!("{sheet}.map"))).unwrap();
    let sourcemap = oxc_sourcemap::SourceMap::from_json_string(&map_text).unwrap();
    let table = sourcemap.generate_lookup_table();
    let token = sourcemap.lookup_token(&table, line, column).expect("a token at the rule");
    assert_eq!(sourcemap.get_source(token.get_source_id().unwrap()).unwrap(), "app/fonts.css");
    let css_source = sourcemap.get_source_content(token.get_source_id().unwrap()).unwrap();
    assert!(css_source.contains(".imported-rule"));
}

#[tokio::test]
async fn a_map_directory_gets_the_maps_under_the_same_paths_and_the_output_has_no_comment() {
    let root = ferrobase_testlog::private_tempdir();
    let app = root.path().join("app");
    fixture_app("fixture-css", &app);
    let (out, maps) = (root.path().join("out"), root.path().join("maps"));
    let result = ferrobase_build::build_web(&app, &out, &options(true, SourceMaps::Directory(maps.clone()))).await.unwrap();
    let files = web_files(&out);
    assert!(holds(&files, "sourceMappingURL").is_empty(), "{:?}", holds(&files, "sourceMappingURL"));
    assert!(files.keys().all(|n| !n.ends_with(".map")), "{:?}", files.keys().collect::<Vec<_>>());
    assert!(result.manifest.files.keys().all(|n| !n.ends_with(".map")));
    let in_maps = walk(&maps);
    let expected: Vec<String> = scripts_and_styles(&files).iter().map(|n| format!("{n}.map")).collect();
    // The marker says that the build wrote the directory.
    assert!(in_maps.contains_key(".ferrobase-maps"));
    assert_eq!(in_maps.keys().filter(|n| *n != ".ferrobase-maps").cloned().collect::<Vec<_>>(), expected);
    for name in &expected {
        assert_clean_map(name, &map_of(&maps, name.strip_suffix(".map").unwrap()), &[root.path()]);
    }
    assert_no_path(&in_maps, &[root.path()]);
    // A second build replaces the maps of the first: no map of an old file stays.
    write(&app, "app/layout.css", ".changed { color: red }\n");
    ferrobase_build::build_web(&app, &out, &options(true, SourceMaps::Directory(maps.clone()))).await.unwrap();
    let again = walk(&maps);
    assert_eq!(
        again.keys().filter(|n| *n != ".ferrobase-maps").cloned().collect::<Vec<_>>(),
        scripts_and_styles(&walk(&out)).iter().map(|n| format!("{n}.map")).collect::<Vec<_>>()
    );
    assert_eq!(names(root.path()), ["app", "maps", "out"]);
}

#[tokio::test]
async fn no_source_maps_means_no_map_and_no_comment() {
    let root = ferrobase_testlog::private_tempdir();
    let app = root.path().join("app");
    fixture_app("fixture-css", &app);
    let out = root.path().join("out");
    ferrobase_build::build_web(&app, &out, &options(true, SourceMaps::None)).await.unwrap();
    let files = web_files(&out);
    assert!(files.keys().all(|n| !n.ends_with(".map")));
    assert!(holds(&files, "sourceMappingURL").is_empty());
    assert_eq!(names(root.path()), ["app", "out"]);
    // The server bundle always has its map (spec 5.4), and the module has no comment that names it.
    assert!(out.join("server/notes.js.map").is_file());
    assert!(holds(&walk(&out), "sourceMappingURL").is_empty());
}

#[tokio::test]
async fn a_map_directory_that_is_not_a_map_directory_or_is_around_the_output_is_refused() {
    let root = ferrobase_testlog::private_tempdir();
    let app = good_app(root.path());
    let out = root.path().join("out");
    ferrobase_build::build_web(&app, &out, &options(true, SourceMaps::None)).await.unwrap();
    let before = walk(&out);
    // Inside the output, equal to it, and holding it.
    for maps in [out.join("maps"), out.clone(), root.path().to_path_buf()] {
        let error = ferrobase_build::build_web(&app, &out, &options(true, SourceMaps::Directory(maps.clone()))).await.unwrap_err();
        assert!(matches!(error, BuildError::SourceMapsDir { .. }), "{}: {error}", maps.display());
        assert_same_trees("the output after a refused map directory", &before, &walk(&out));
    }
    // A directory with files that are no maps.
    let maps = root.path().join("mine");
    write(&maps, "notes.txt", "my notes");
    let error = ferrobase_build::build_web(&app, &out, &options(true, SourceMaps::Directory(maps.clone()))).await.unwrap_err();
    assert!(matches!(error, BuildError::SourceMapsDir { .. }), "{error}");
    assert!(maps.join("notes.txt").is_file());
    assert_same_trees("the output after a refused map directory", &before, &walk(&out));
    assert_eq!(names(root.path()), ["app", "mine", "out"]);
}

#[tokio::test]
async fn a_map_directory_is_replaced_only_when_it_holds_maps_beside_the_marker_of_the_build() {
    let root = ferrobase_testlog::private_tempdir();
    let app = good_app(root.path());
    let out = root.path().join("out");
    // Maps with no marker are somebody's files.
    let maps = root.path().join("maps");
    write(&maps, "assets/theirs.js.map", "{}");
    let before = walk(&maps);
    let error = ferrobase_build::build_web(&app, &out, &options(true, SourceMaps::Directory(maps.clone()))).await.unwrap_err();
    assert!(matches!(error, BuildError::SourceMapsDir { .. }), "{error}");
    assert_same_trees("refused", &before, &walk(&maps));
    assert!(!out.exists());
    // A build writes the marker; the next build replaces the directory.
    std::fs::remove_dir_all(&maps).unwrap();
    ferrobase_build::build_web(&app, &out, &options(true, SourceMaps::Directory(maps.clone()))).await.unwrap();
    assert!(maps.join(".ferrobase-maps").is_file());
    ferrobase_build::build_web(&app, &out, &options(true, SourceMaps::Directory(maps.clone()))).await.unwrap();
    // Another file beside the marker makes it refused again.
    write(&maps, "notes.txt", "mine");
    let before = walk(&maps);
    let error = ferrobase_build::build_web(&app, &out, &options(true, SourceMaps::Directory(maps.clone()))).await.unwrap_err();
    assert!(matches!(error, BuildError::SourceMapsDir { .. }), "{error}");
    assert_same_trees("refused", &before, &walk(&maps));
}

#[tokio::test]
async fn a_secret_of_an_env_file_is_in_no_map() {
    const SECRET: &str = "abc123xyzSECRET";
    let root = ferrobase_testlog::private_tempdir();
    let app = root.path().join("app");
    tiny_app(
        &app,
        &[
            ("app/index.tsx", "export default function Page() { return process.env.SECRET_TOKEN + process.env.FERROBASE_PUBLIC_X }\n"),
            (".env", &format!("SECRET_TOKEN={SECRET}\nFERROBASE_PUBLIC_X=shown\n")),
            (".env.production", &format!("OTHER={SECRET}\n")),
        ],
    );
    for (name, source_maps) in [("served", SourceMaps::Served), ("directory", SourceMaps::Directory(root.path().join("maps")))] {
        let out = root.path().join(format!("out-{name}"));
        ferrobase_build::build_web(&app, &out, &options(false, source_maps)).await.unwrap();
        let mut all = walk(&out);
        all.extend(
            if root.path().join("maps").exists() { walk(&root.path().join("maps")) } else { BTreeMap::new() }
                .into_iter()
                .map(|(n, b)| (format!("maps/{n}"), b)),
        );
        assert!(holds(&all, SECRET).is_empty(), "{name}: {:?}", holds(&all, SECRET));
        assert!(all.keys().any(|n| n.ends_with(".map")));
        // The maps do not name an env file as a source.
        for (map_name, bytes) in all.iter().filter(|(n, _)| n.ends_with(".map")) {
            let map: serde_json::Value = serde_json::from_slice(bytes).unwrap();
            assert!(sources_of(&map).iter().all(|s| !s.rsplit('/').next().unwrap().starts_with(".env")), "{map_name}");
        }
    }
}

// read_manifest.

/// A built output and a directory to damage: a copy of it.
async fn built_copy() -> (tempfile::TempDir, PathBuf, WebOutput) {
    let root = ferrobase_testlog::private_tempdir();
    let app = good_app(root.path());
    write(&app, "app/other.tsx", PAGE);
    let out = root.path().join("out");
    let result = ferrobase_build::build_web(&app, &out, &options(true, SourceMaps::Served)).await.unwrap();
    let copy = root.path().join("copy");
    copy_tree(&out, &copy);
    read_manifest(&copy).unwrap();
    (root, copy, result)
}

fn rewrite_manifest(dir: &Path, change: impl FnOnce(&mut serde_json::Value)) {
    let mut value = manifest_json(dir);
    change(&mut value);
    std::fs::write(dir.join("build.json"), serde_json::to_string_pretty(&value).unwrap() + "\n").unwrap();
}

#[tokio::test]
async fn read_manifest_refuses_a_file_that_changed_after_the_build() {
    let (_root, dir, result) = built_copy().await;
    let victim = result.manifest.routes.values().next().unwrap().clone();
    let original = std::fs::read(dir.join(&victim)).unwrap();
    // The same size, another byte.
    let mut changed = original.clone();
    changed[0] ^= 1;
    std::fs::write(dir.join(&victim), &changed).unwrap();
    let error = read_manifest(&dir).unwrap_err();
    assert!(matches!(&error, ManifestError::Mismatch { file, .. } if *file == victim), "{error}");
    assert!(error.to_string().contains(&victim) && error.to_string().contains("sha256"), "{error}");
    // Another size.
    std::fs::write(dir.join(&victim), &original[1..]).unwrap();
    let error = read_manifest(&dir).unwrap_err();
    assert!(matches!(&error, ManifestError::Mismatch { file, .. } if *file == victim), "{error}");
    assert!(error.to_string().contains("size"), "{error}");
    std::fs::write(dir.join(&victim), &original).unwrap();
    read_manifest(&dir).unwrap();
    // The index and a public file are checked as well.
    for name in ["index.html", "keep.txt"] {
        let text = std::fs::read(dir.join(name)).unwrap();
        let mut changed = text.clone();
        *changed.last_mut().unwrap() ^= 1;
        std::fs::write(dir.join(name), changed).unwrap();
        assert!(matches!(read_manifest(&dir).unwrap_err(), ManifestError::Mismatch { file, .. } if file == name));
        std::fs::write(dir.join(name), text).unwrap();
    }
}

#[tokio::test]
async fn read_manifest_refuses_a_missing_file_an_extra_file_and_a_file_that_is_no_regular_file() {
    let (_root, dir, result) = built_copy().await;
    let entry = result.manifest.entry.clone();
    let bytes = std::fs::read(dir.join(&entry)).unwrap();
    std::fs::remove_file(dir.join(&entry)).unwrap();
    let error = read_manifest(&dir).unwrap_err();
    assert!(matches!(&error, ManifestError::Missing { file, manifest: "build.json" } if *file == entry), "{error}");
    std::fs::write(dir.join(&entry), &bytes).unwrap();
    // A file under assets/ that the manifest does not list; and one beside index.html.
    for extra in ["assets/extra.js", "assets/deep/er/extra.js", "extra.html"] {
        write(&dir, extra, "x");
        let error = read_manifest(&dir).unwrap_err();
        assert!(matches!(&error, ManifestError::Unlisted { file, manifest: "build.json" } if file == extra), "{extra}: {error}");
        std::fs::remove_file(dir.join(extra)).unwrap();
        if extra == "assets/deep/er/extra.js" {
            // The empty directories that are left are no part of the output either.
            let error = read_manifest(&dir).unwrap_err();
            assert!(matches!(&error, ManifestError::Unlisted { file, .. } if file == "assets/deep/er/"), "{error}");
            std::fs::remove_dir_all(dir.join("assets/deep")).unwrap();
        }
    }
    // A symlink in place of a listed file.
    std::fs::remove_file(dir.join(&entry)).unwrap();
    std::os::unix::fs::symlink(dir.join("index.html"), dir.join(&entry)).unwrap();
    assert!(matches!(read_manifest(&dir).unwrap_err(), ManifestError::NotAFile { .. }));
    std::fs::remove_file(dir.join(&entry)).unwrap();
    std::fs::write(dir.join(&entry), &bytes).unwrap();
    read_manifest(&dir).unwrap();
    // No build.json, and one that is no JSON.
    let manifest_text = std::fs::read(dir.join("build.json")).unwrap();
    std::fs::remove_file(dir.join("build.json")).unwrap();
    let error = read_manifest(&dir).unwrap_err();
    assert!(matches!(&error, ManifestError::Read { file, .. } if file == "build.json"), "{error}");
    std::fs::write(dir.join("build.json"), "{ not json").unwrap();
    assert!(matches!(read_manifest(&dir).unwrap_err(), ManifestError::Invalid { .. }));
    std::fs::write(dir.join("build.json"), manifest_text).unwrap();
    read_manifest(&dir).unwrap();
}

#[tokio::test]
async fn read_manifest_refuses_an_unknown_key_and_an_unknown_format_version() {
    let (_root, dir, _) = built_copy().await;
    rewrite_manifest(&dir, |m| m["extra"] = serde_json::json!(1));
    let error = read_manifest(&dir).unwrap_err();
    assert!(matches!(&error, ManifestError::Invalid { reason, .. } if reason.contains("extra")), "{error}");
    for version in [serde_json::json!(6), serde_json::json!(1), serde_json::json!(0), serde_json::json!("2"), serde_json::json!(null)] {
        let (_root, dir, _) = built_copy().await;
        rewrite_manifest(&dir, |m| m["formatVersion"] = version.clone());
        let error = read_manifest(&dir).unwrap_err();
        assert!(matches!(error, ManifestError::UnsupportedVersion { .. } | ManifestError::Invalid { .. }), "{version}: {error}");
        assert!(error.to_string().contains("formatVersion"), "{error}");
        if version == serde_json::json!(6) {
            assert!(error.to_string().contains("supports formatVersion 5"), "{error}");
        }
    }
    // A missing key, and a hash that is no hash.
    let (_root, dir, _) = built_copy().await;
    rewrite_manifest(&dir, |m| {
        m.as_object_mut().unwrap().remove("entry");
    });
    assert!(matches!(read_manifest(&dir).unwrap_err(), ManifestError::Invalid { .. }));
    let (_root, dir, _) = built_copy().await;
    rewrite_manifest(&dir, |m| m["files"]["index.html"]["sha256"] = serde_json::json!("ABC"));
    assert!(matches!(read_manifest(&dir).unwrap_err(), ManifestError::Invalid { .. } | ManifestError::Mismatch { .. }));
}

#[tokio::test]
async fn read_manifest_refuses_a_path_that_could_leave_the_directory() {
    let hostile = [
        "../outside.txt",
        "assets/../../outside.txt",
        "/etc/passwd",
        "assets//x.js",
        "assets/./x.js",
        "assets\\x.js",
        "C:/x.js",
        "",
        "assets/",
        "assets/x.js\0",
        "build.json",
    ];
    for path in hostile {
        let (root, dir, result) = built_copy().await;
        write(root.path(), "outside.txt", "outside");
        let entry = result.manifest.files["index.html"].clone();
        rewrite_manifest(&dir, |m| {
            m["files"][path] = serde_json::to_value(&entry).unwrap();
        });
        let error = read_manifest(&dir).unwrap_err();
        assert!(matches!(&error, ManifestError::BadPath { .. }), "{path:?}: {error}");
    }
    // The entry, a style and a route are paths too, and must be listed files.
    for key in ["entry", "styles", "routes"] {
        let (_root, dir, _) = built_copy().await;
        rewrite_manifest(&dir, |m| match key {
            "entry" => m["entry"] = serde_json::json!("../outside.js"),
            "styles" => m["styles"] = serde_json::json!(["/abs.css"]),
            _ => m["routes"] = serde_json::json!({"/": "assets/nothing.js"}),
        });
        let error = read_manifest(&dir).unwrap_err();
        assert!(
            matches!(error, ManifestError::BadPath { .. } | ManifestError::Missing { .. } | ManifestError::NotListed { .. }),
            "{key}: {error}"
        );
    }
    // index.html must be listed.
    let (_root, dir, _) = built_copy().await;
    rewrite_manifest(&dir, |m| {
        m["files"].as_object_mut().unwrap().remove("index.html");
    });
    let error = read_manifest(&dir).unwrap_err();
    assert!(error.to_string().contains("index.html"), "{error}");
}

#[tokio::test]
async fn read_manifest_refuses_a_manifest_over_the_size_limit_a_duplicate_key_and_keys_equal_ignoring_case() {
    // Over 16 MiB.
    let (_root, dir, _) = built_copy().await;
    let mut text = std::fs::read_to_string(dir.join("build.json")).unwrap();
    text.push_str(&" ".repeat(16 * 1024 * 1024 + 1));
    std::fs::write(dir.join("build.json"), text).unwrap();
    let error = read_manifest(&dir).unwrap_err();
    assert!(matches!(&error, ManifestError::Invalid { reason, .. } if reason.contains("16 MiB")), "{error}");
    // A key twice: serde_json keeps the last, which would hide the first from a reader that keeps the first.
    let (_root, dir, _) = built_copy().await;
    let text = std::fs::read_to_string(dir.join("build.json")).unwrap();
    let doubled = text.replacen("\"entry\":", "\"entry\": \"assets/other.js\",\n  \"entry\":", 1);
    std::fs::write(dir.join("build.json"), doubled).unwrap();
    let error = read_manifest(&dir).unwrap_err();
    assert!(matches!(&error, ManifestError::Invalid { reason, .. } if reason.contains("duplicate") && reason.contains("entry")), "{error}");
    let (_root, dir, _) = built_copy().await;
    let text = std::fs::read_to_string(dir.join("build.json")).unwrap();
    let doubled = text.replacen("\"files\": {", "\"files\": {\n    \"assets/x.js\": {\"bytes\": 1, \"sha256\": \"0000000000000000000000000000000000000000000000000000000000000000\"},\n    \"assets/x.js\": {\"bytes\": 1, \"sha256\": \"0000000000000000000000000000000000000000000000000000000000000000\"},", 1);
    std::fs::write(dir.join("build.json"), doubled).unwrap();
    assert!(matches!(read_manifest(&dir).unwrap_err(), ManifestError::Invalid { reason, .. } if reason.contains("duplicate")));
    // Two paths that differ only by ASCII case.
    let (_root, dir, _) = built_copy().await;
    rewrite_manifest(&dir, |m| {
        let entry = m["files"]["index.html"].clone();
        m["files"]["INDEX.html"] = entry;
    });
    let error = read_manifest(&dir).unwrap_err();
    assert!(matches!(&error, ManifestError::BadPath { reason, .. } if reason.contains("case")), "{error}");
}

#[tokio::test]
async fn a_served_map_holds_the_client_sources_and_never_a_server_only_file() {
    let root = ferrobase_testlog::private_tempdir();
    let app = root.path().join("app");
    tiny_app(
        &app,
        &[
            ("app/index.tsx", "export default function Page() { return 'MARKER_CLIENT_SOURCE' }\n"),
            ("packages/notes/server/index.ts", "export const hooks = { name: 'MARKER_SERVER_ONLY' }\n"),
            ("packages/notes/schema.ts", "export default 'MARKER_SCHEMA_ONLY'\n"),
        ],
    );
    let out = root.path().join("out");
    let result = ferrobase_build::build_web(&app, &out, &options(false, SourceMaps::Served)).await.unwrap();
    // The files that a client can get: those of `files`, which the static handler serves.
    let mut files = walk(&out);
    files.retain(|name, _| result.manifest.files.contains_key(name));
    assert!(files.keys().any(|n| n.ends_with(".map")));
    for marker in ["MARKER_SERVER_ONLY", "MARKER_SCHEMA_ONLY"] {
        assert!(holds(&files, marker).is_empty(), "{marker}: {:?}", holds(&files, marker));
    }
    // The server code is in the output, in the server bundle only, which is never served.
    assert_eq!(holds(&walk(&out), "MARKER_SERVER_ONLY"), ["server/notes.js"]);
    // What a served map does hold: the source text of each bundled client module.
    let maps: Vec<&String> = holds(&files, "MARKER_CLIENT_SOURCE").iter().map(|n| files.get_key_value(n).unwrap().0).collect();
    assert!(maps.iter().any(|n| n.ends_with(".map")), "the client source text is in a map: {maps:?}");
}
