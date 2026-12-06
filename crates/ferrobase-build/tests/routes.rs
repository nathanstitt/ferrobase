//! One's file routes in the web build: the scanner's rules, the route table module, a chunk for
//! each route with its name, and no server code in any web file.
use std::path::{Path, PathBuf};

use ferrobase_build::{BuildError, Route, RouteKind, route_table_module, scan_routes};

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().unwrap()
}

/// An app directory with `files` (paths relative to the app), each a route with a default export.
fn tree(files: &[&str]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    for name in files {
        let file = dir.path().join(name);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, "export default function Page() { return null }\n").unwrap();
    }
    dir
}

/// `(pattern, file, kind, layouts)` of each route, paths as text.
type Row = (String, String, RouteKind, Vec<String>);

fn text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn rows(routes: &[Route]) -> Vec<Row> {
    routes.iter().map(|r| (r.pattern.clone(), text(&r.file), r.kind, r.layouts.iter().map(|l| text(l)).collect())).collect()
}

fn row(pattern: &str, file: &str, kind: RouteKind, layouts: &[&str]) -> Row {
    (pattern.to_string(), file.to_string(), kind, layouts.iter().map(ToString::to_string).collect())
}

fn scan(files: &[&str]) -> Vec<Row> {
    let dir = tree(files);
    rows(&scan_routes(dir.path()).unwrap().routes)
}

fn scan_error(files: &[&str]) -> BuildError {
    let dir = tree(files);
    scan_routes(dir.path()).expect_err("the scan must fail")
}

use RouteKind::{Layout, NotFound, Page};

#[test]
fn the_route_kinds_of_one_give_their_patterns() {
    let cases: &[(&[&str], Vec<Row>)] = &[
        (&["app/index.tsx"], vec![row("/", "app/index.tsx", Page, &[])]),
        (&["app/notes/index.tsx"], vec![row("/notes", "app/notes/index.tsx", Page, &[])]),
        (&["app/notes/[id].tsx"], vec![row("/notes/[id]", "app/notes/[id].tsx", Page, &[])]),
        (&["app/files/[...rest].tsx"], vec![row("/files/[...rest]", "app/files/[...rest].tsx", Page, &[])]),
        // A route group is not in the URL; its layout keeps the group in its pattern.
        (
            &["app/(tabs)/home.tsx", "app/(tabs)/_layout.tsx"],
            vec![
                row("/(tabs)", "app/(tabs)/_layout.tsx", Layout, &[]),
                row("/home", "app/(tabs)/home.tsx", Page, &["app/(tabs)/_layout.tsx"]),
            ],
        ),
        (&["app/+not-found.tsx"], vec![row("/+not-found", "app/+not-found.tsx", NotFound, &[])]),
        (&["app/notes/+not-found.tsx"], vec![row("/notes/+not-found", "app/notes/+not-found.tsx", NotFound, &[])]),
        // One's rule: every .ts and .tsx file under app/ is a route, also `_helpers.ts` and a test file.
        (&["app/_helpers.ts"], vec![row("/_helpers", "app/_helpers.ts", Page, &[])]),
        (&["app/Component.test.tsx"], vec![row("/Component.test", "app/Component.test.tsx", Page, &[])]),
        // Render-mode suffixes of files and directories are not in the pattern.
        (&["app/about+ssg.tsx"], vec![row("/about", "app/about+ssg.tsx", Page, &[])]),
        (&["app/dashboard+ssr/stats.tsx"], vec![row("/dashboard/stats", "app/dashboard+ssr/stats.tsx", Page, &[])]),
        // Not routes of the web build.
        (
            &["app/index.native.tsx", "app/index.ios.tsx", "app/index.android.tsx", "app/index.tsx"],
            vec![row("/", "app/index.tsx", Page, &[])],
        ),
        (&["app/types.d.ts", "app/readme.md", "app/data.json", "app/index.tsx"], vec![row("/", "app/index.tsx", Page, &[])]),
    ];
    for (files, expected) in cases {
        assert_eq!(&scan(files), expected, "{files:?}");
    }
}

#[test]
fn each_page_lists_its_layouts_outermost_first() {
    let routes = scan(&["app/_layout.tsx", "app/notes/_layout.tsx", "app/notes/[id].tsx", "app/notes/index.tsx", "app/index.tsx"]);
    assert_eq!(
        routes,
        [
            row("/", "app/_layout.tsx", Layout, &[]),
            row("/", "app/index.tsx", Page, &["app/_layout.tsx"]),
            row("/notes", "app/notes/_layout.tsx", Layout, &["app/_layout.tsx"]),
            row("/notes", "app/notes/index.tsx", Page, &["app/_layout.tsx", "app/notes/_layout.tsx"]),
            row("/notes/[id]", "app/notes/[id].tsx", Page, &["app/_layout.tsx", "app/notes/_layout.tsx"]),
        ]
    );
}

#[test]
fn a_web_file_wins_and_keeps_its_platform_free_sibling() {
    let dir = tree(&["app/index.tsx", "app/index.web.tsx", "app/index.native.tsx"]);
    let routes = scan_routes(dir.path()).unwrap().routes;
    assert_eq!(rows(&routes), [row("/", "app/index.web.tsx", Page, &[])]);
    assert_eq!(routes[0].fallback.as_deref(), Some(Path::new("app/index.tsx")));
    assert_eq!(routes[0].route, "/index");
    // One's router needs both keys (it picks the .web one, and it throws without the plain one).
    let module = route_table_module(&routes);
    assert!(module.contains("\"/app/index.web.tsx\": () => import(\"./app/index.web.tsx\")"), "{module}");
    assert!(module.contains("\"/app/index.tsx\": () => import(\"./app/index.tsx\")"), "{module}");
    assert!(!module.contains("native"), "{module}");

    let error = scan_error(&["app/about.web.tsx"]);
    assert!(
        matches!(&error, BuildError::MissingPlatformFallback { file, fallback } if file == "app/about.web.tsx" && fallback == "app/about.tsx"),
        "{error}"
    );
}

#[test]
fn api_middleware_and_html_files_are_ignored_with_a_warning() {
    let dir = tree(&["app/index.tsx", "app/hello+api.ts", "app/api+api/users.ts", "app/_middleware.ts", "app/+html.tsx"]);
    let scanned = scan_routes(dir.path()).unwrap();
    assert_eq!(rows(&scanned.routes), [row("/", "app/index.tsx", Page, &[])]);
    assert_eq!(
        scanned.warnings,
        [
            "app/+html.tsx: a custom HTML file is not supported; the file is ignored",
            "app/_middleware.ts: middleware is not supported; the file is ignored",
            "app/api+api/users.ts: api routes are not supported; the file is ignored",
            "app/hello+api.ts: api routes are not supported; the file is ignored",
        ]
    );
    assert!(!route_table_module(&scanned.routes).contains("api"));
}

#[test]
fn files_that_ones_router_refuses_are_errors() {
    for (file, reason) in [("app/+thing.tsx", "'+'"), ("app/(group).tsx", "(group)")] {
        let error = scan_error(&[file]);
        assert!(matches!(&error, BuildError::InvalidRouteFile { file: f, reason: r } if f == file && r.contains(reason)), "{error}");
    }
}

#[test]
fn routes_that_one_accepts_for_one_url_are_accepted_with_a_warning_and_their_own_route_keys() {
    // One renders these; e2e/routes.spec.ts shows that a URL opens only the first of each pair.
    for (files, pattern, keys) in [
        (["app/(a)/x.tsx", "app/(b)/x.tsx"], "/x", ["/(a)/x", "/(b)/x"]),
        (["app/(site)/+not-found.tsx", "app/+not-found.tsx"], "/+not-found", ["/(site)/+not-found", "/+not-found"]),
        (["app/notes/[id].tsx", "app/notes/[slug].tsx"], "/notes/[id]", ["/notes/[id]", "/notes/[slug]"]),
        (["app/f/[...a].tsx", "app/f/[...b].tsx"], "/f/[...a]", ["/f/[...a]", "/f/[...b]"]),
    ] {
        let dir = tree(&files);
        let scanned = scan_routes(dir.path()).unwrap();
        assert_eq!(
            scanned.warnings,
            [format!("{} and {}: both match the URLs of {pattern}; a URL opens only one of them", files[0], files[1])],
            "{files:?}"
        );
        let mut route_keys: Vec<&str> = scanned.routes.iter().map(|r| r.route.as_str()).collect();
        route_keys.sort_unstable();
        assert_eq!(route_keys, keys, "{files:?}");
        // Both files are in the table, in the order of One's glob, so One's own sort decides.
        let module = route_table_module(&scanned.routes);
        let at: Vec<usize> = files.iter().map(|f| module.find(&format!("\"/{f}\": () => import(")).expect(f)).collect();
        assert!(at[0] < at[1], "{module}");
    }
    // A page beside a directory with other pages and no layout: two URLs, no warning.
    let dir = tree(&["app/notes.tsx", "app/notes/other.tsx"]);
    let scanned = scan_routes(dir.path()).unwrap();
    assert!(scanned.warnings.is_empty(), "{:?}", scanned.warnings);
    assert_eq!(scanned.routes.len(), 2);
}

#[test]
fn two_files_for_one_screen_of_one_are_an_error_that_names_both() {
    for (files, pattern) in [
        // One route of One's directory tree (`getDirectoryTree`): its dev mode refuses them.
        (vec!["app/x.ts", "app/x.tsx"], "/x"),
        (vec!["app/about.tsx", "app/about+ssg.tsx"], "/about"),
        (vec!["app/(a)/about.tsx", "app/(a)/about+spa.tsx"], "/about"),
        (vec!["app/_layout.tsx", "app/_layout+ssg.tsx"], "/"),
        // One screen name or pattern twice in a navigator: One's router throws at run time, on every page.
        (vec!["app/notes.tsx", "app/notes/index.tsx"], "/notes"),
        (vec!["app/notes.tsx", "app/notes/_layout.tsx", "app/notes/other.tsx"], "/notes"),
    ] {
        let error = scan_error(&files);
        let BuildError::RouteConflict { pattern: p, first, second } = &error else { panic!("{files:?}: {error}") };
        assert_eq!(p, pattern, "{files:?}");
        assert!(files.contains(&first.as_str()) && files.contains(&second.as_str()) && first != second, "{files:?}: {error}");
    }
}

#[test]
fn the_order_is_by_pattern_bytes_and_the_same_on_every_scan() {
    let files = ["app/b.tsx", "app/a/[id].tsx", "app/A.tsx", "app/_layout.tsx", "app/a/index.tsx", "app/index.tsx"];
    let first = scan(&files);
    let patterns: Vec<&str> = first.iter().map(|r| r.0.as_str()).collect();
    assert_eq!(patterns, ["/", "/", "/A", "/a", "/a/[id]", "/b"]);
    let mut reversed = files;
    reversed.reverse();
    assert_eq!(scan(&reversed), first);
}

#[test]
fn the_table_module_has_a_lazy_import_for_each_route_file_with_relative_paths() {
    let dir = tree(&["app/_layout.tsx", "app/index.tsx", "app/notes/[id].tsx", "app/it's \"here\"/page.tsx"]);
    let routes = scan_routes(dir.path()).unwrap().routes;
    let module = route_table_module(&routes);
    assert_eq!(module.matches("() => import(").count(), 4, "{module}");
    assert!(module.contains("\"/app/_layout.tsx\": () => import(\"./app/_layout.tsx\")"), "{module}");
    assert!(module.contains("\"/app/notes/[id].tsx\": () => import(\"./app/notes/[id].tsx\")"), "{module}");
    assert!(module.contains("\"/app/it's \\\"here\\\"/page.tsx\""), "{module}");
    assert!(module.contains("routerRoot: \"app\""), "{module}");
    assert!(module.starts_with("import { createApp"), "{module}");
    let root = dir.path().canonicalize().unwrap();
    assert!(!module.contains(&*root.to_string_lossy()) && !module.contains(&*dir.path().to_string_lossy()), "no absolute path: {module}");
    assert_eq!(route_table_module(&scan_routes(dir.path()).unwrap().routes), module);
}

#[test]
fn the_example_app_keeps_the_route_keys_of_the_thin_slice() {
    let routes = scan_routes(&repo().join("example")).unwrap().routes;
    let module = route_table_module(&routes);
    let keys: Vec<&str> = module.lines().filter_map(|l| l.trim().strip_prefix('"')?.split('"').next()).collect();
    // What `entry_code` wrote before the route scanner.
    assert_eq!(keys, ["/app/_layout.tsx", "/app/index.tsx"]);
}

// The web build of `tests/fixture-routes`.

/// Copies `fixture` (no `node_modules`) to `to`, and links `to/node_modules` to the example app's.
fn copy_app(fixture: &Path, to: &Path) {
    for entry in walkdir::WalkDir::new(fixture).into_iter().filter_map(Result::ok) {
        let target = to.join(entry.path().strip_prefix(fixture).unwrap());
        if entry.file_type().is_dir() {
            std::fs::create_dir_all(&target).unwrap();
        } else {
            std::fs::copy(entry.path(), &target).unwrap();
        }
    }
    std::os::unix::fs::symlink(repo().join("example/node_modules"), to.join("node_modules")).unwrap();
}

/// An app with the example's `node_modules` and `files` (path, source).
fn app_with(files: &[(&str, &str)]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("package.json"), "{\"name\": \"t\", \"type\": \"module\"}").unwrap();
    std::os::unix::fs::symlink(repo().join("example/node_modules"), dir.path().join("node_modules")).unwrap();
    for (name, source) in files {
        let file = dir.path().join(name);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, source).unwrap();
    }
    dir
}

struct Built {
    files: Vec<(String, String)>,
    warnings: Vec<String>,
}

impl Built {
    fn holders(&self, marker: &str) -> Vec<&str> {
        self.files.iter().filter(|(_, code)| code.contains(marker)).map(|(name, _)| name.as_str()).collect()
    }
}

/// Every file under `out` (not only the files that the build result lists; a source map or a stray file counts), as text.
fn read_all(out: &Path) -> Vec<(String, String)> {
    let mut files: Vec<(String, String)> = walkdir::WalkDir::new(out)
        .into_iter()
        .map(Result::unwrap)
        .filter(|e| e.file_type().is_file())
        .map(|e| {
            let text = String::from_utf8_lossy(&std::fs::read(e.path()).unwrap()).into_owned();
            (e.path().strip_prefix(out).unwrap().to_string_lossy().replace('\\', "/"), text)
        })
        .collect();
    files.sort();
    files
}

/// As `read_all`, without the server bundle (`server/`), which holds the server code on purpose and is never served:
/// the files that a client can get. The output must be a build whose `files` lists no file of the server bundle.
fn read_served(out: &Path) -> Vec<(String, String)> {
    let manifest = ferrobase_build::read_manifest(out).unwrap();
    assert!(manifest.files.keys().all(|name| !name.starts_with("server/")), "{:?}", manifest.files.keys());
    assert_eq!(manifest.server.files.keys().map(String::as_str).collect::<Vec<_>>(), ["server/index.js", "server/index.js.map"]);
    read_all(out).into_iter().filter(|(name, _)| !name.starts_with("server/")).collect()
}

/// No file of the output holds the path of the app directory or of the output directory, in the
/// form that the test gave or in its canonical form.
fn assert_no_machine_path(files: &[(String, String)], roots: &[&Path]) {
    for root in roots {
        for root in [root.to_path_buf(), root.canonicalize().unwrap()] {
            let root = root.to_string_lossy().into_owned();
            for (name, code) in files {
                assert!(!code.contains(&root) && !name.contains(&root), "{name} holds the path {root}");
            }
        }
    }
}

async fn build_fixture() -> Built {
    let app = tempfile::tempdir().unwrap();
    copy_app(&Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixture-routes"), app.path());
    let out = tempfile::tempdir().unwrap();
    let output = ferrobase_build::build_web(app.path(), out.path(), &ferrobase_build::BuildOptions { minify: true, ..Default::default() })
        .await
        .unwrap();
    let files = read_all(out.path());
    // Every file of the result is on disk, and the walk finds nothing that the result does not list.
    let mut listed = output.files.clone();
    listed.sort();
    assert_eq!(files.iter().map(|(n, _)| n.clone()).collect::<Vec<_>>(), listed);
    assert_no_machine_path(&files, &[app.path(), out.path(), &std::env::temp_dir()]);
    Built { files, warnings: output.warnings.iter().map(ToString::to_string).collect() }
}

#[tokio::test]
async fn each_route_has_a_named_chunk_and_shared_code_is_in_a_shared_chunk() {
    let built = build_fixture().await;
    let entries = built.holders("createApp");
    let entry = built.files.iter().find(|(name, _)| name.starts_with("assets/entry-")).expect("an entry chunk");
    for (marker, prefix) in [
        ("MARKER_ROOT_LAYOUT", "assets/route-layout-"),
        ("MARKER_HOME_PAGE", "assets/route-index-"),
        ("MARKER_NOTES_LAYOUT", "assets/route-notes-layout-"),
        ("MARKER_NOTES_INDEX", "assets/route-notes-"),
        ("MARKER_NOTE_PAGE", "assets/route-notes-id-"),
        ("MARKER_ABOUT_PAGE", "assets/route-about-"),
        ("MARKER_FILES_PAGE", "assets/route-files-rest-"),
        ("MARKER_NOT_FOUND", "assets/route-not-found-"),
        ("MARKER_PLATFORM_WEB", "assets/route-platform-"),
        ("MARKER_PLATFORM_DEFAULT", "assets/route-platform-"),
        // Routes that share a URL: each file has its own chunk; the names share the prefix.
        ("MARKER_TWIN_A", "assets/route-twin-"),
        ("MARKER_TWIN_B", "assets/route-twin-"),
        ("MARKER_ITEM_ID", "assets/route-items-id-"),
        ("MARKER_ITEM_SLUG", "assets/route-items-slug-"),
    ] {
        assert!(!entry.1.contains(marker), "the entry chunk {} has the code of {marker} ({entries:?})", entry.0);
        let holders = built.holders(marker);
        assert_eq!(holders.len(), 1, "{marker} must be in exactly one chunk: {holders:?}");
        let rest = holders[0].strip_prefix(prefix).unwrap_or_else(|| panic!("{marker} is in {}, not in {prefix}*", holders[0]));
        // `[hash]` is 8 characters: `route-notes-` must not match `route-notes-id-…`.
        assert_eq!(rest.len(), "12345678.js".len(), "{marker}: {}", holders[0]);
    }
    let shared = built.holders("MARKER_SHARED_COMPONENT");
    assert_eq!(shared.len(), 1, "the shared component must not be duplicated: {shared:?}");
    assert!(shared[0].starts_with("assets/chunk-"), "the shared component must be in a shared chunk: {shared:?}");
    for (name, _) in &built.files {
        let name = name.strip_prefix("assets/").unwrap_or(name);
        assert!(
            ["index.html", "build.json", "server/index.js", "server/index.js.map"].contains(&name)
                || ["entry-", "route-", "chunk-"].iter().any(|p| name.starts_with(p)),
            "an output file without its kind in the name: {name}"
        );
    }
    assert!(
        built.warnings.iter().any(|w| w == "app/hello+api.ts: api routes are not supported; the file is ignored"),
        "{:?}",
        built.warnings
    );
}

#[tokio::test]
async fn the_chunk_names_are_the_same_on_every_build() {
    let first: Vec<String> = build_fixture().await.files.into_iter().map(|(name, _)| name).collect();
    let second: Vec<String> = build_fixture().await.files.into_iter().map(|(name, _)| name).collect();
    assert_eq!(first, second);
}

/// Review focus 1: what of a package reaches the browser when a route imports its `schema.ts`.
#[tokio::test]
async fn no_server_code_reaches_the_web_and_the_schema_rules_do_by_design() {
    // The fixture's route imports `packages/notes/schema.ts`, which is in the directory of `server.ts`,
    // and the marker is in the source of `server.ts`: the check below is not about a file that is never reached.
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixture-routes");
    assert!(std::fs::read_to_string(fixture.join("packages/notes/server.ts")).unwrap().contains("MARKER_SERVER_ONLY"));
    assert!(std::fs::read_to_string(fixture.join("app/notes/[id].tsx")).unwrap().contains("../../packages/notes/schema"));
    let built = build_fixture().await;
    // `packages/notes/server.ts` (hooks: server logic, maybe secrets) is in no file of the output
    // directory, a source map included.
    assert_eq!(built.holders("MARKER_SERVER_ONLY"), Vec::<&str>::new());
    assert_eq!(built.holders("ferrobase:server"), Vec::<&str>::new());
    // Not web routes: an api route and a native file.
    assert_eq!(built.holders("MARKER_API_ROUTE"), Vec::<&str>::new());
    assert_eq!(built.holders("MARKER_PLATFORM_NATIVE"), Vec::<&str>::new());
    // By design: `schema.ts` runs in the browser to make the collection handles, so the schema
    // builder and the rule functions, with their literals, ship in the chunk of the route that
    // imports it. Rules are not secret: the server checks them (design, section 5).
    let rules = built.holders("MARKER_RULE_LITERAL");
    assert_eq!(rules.len(), 1, "{rules:?}");
    assert_eq!(rules, built.holders("MARKER_NOTE_PAGE"), "the schema ships with the route that imports it");
}

#[tokio::test]
async fn importing_server_code_from_the_app_is_a_build_error_that_names_the_importer() {
    let page = |import: &str| format!("import hooks from '{import}'\nexport default function Page() {{ return String(hooks) }}\n");
    let server = "export default { notes: {} }\n";
    for (importer, import, files) in [
        ("app/index.tsx", "../server/index", vec![("app/index.tsx", page("../server/index")), ("server/index.ts", server.into())]),
        ("app/index.tsx", "ferrobase:server", vec![("app/index.tsx", page("ferrobase:server"))]),
        (
            "lib/helper.ts",
            "../server/index.ts",
            vec![
                ("app/index.tsx", page("../lib/helper")),
                ("lib/helper.ts", "export { default } from '../server/index.ts'\n".into()),
                ("server/index.ts", server.into()),
            ],
        ),
    ] {
        let files: Vec<(&str, &str)> = files.iter().map(|(n, s)| (*n, s.as_str())).collect();
        let app = app_with(&files);
        let out = tempfile::tempdir().unwrap();
        let error =
            ferrobase_build::build_web(app.path(), out.path(), &ferrobase_build::BuildOptions { minify: false, ..Default::default() })
                .await
                .unwrap_err();
        assert!(
            matches!(&error, BuildError::ServerCodeImported { importer: i, import: s } if i == importer && s == import),
            "{import}: {error}"
        );
        assert!(error.to_string().contains("server code cannot be imported by the app"), "{error}");
    }
}

/// When the web build fails and the server module fails too, the error has the errors of both, the web errors
/// first: the user sees all the errors of one build in one run.
#[tokio::test]
async fn a_web_error_and_a_server_module_error_are_reported_together_web_first() {
    let app = app_with(&[
        ("app/index.tsx", "import hooks from '../server/index'\nexport default function Page() { return String(hooks) }\n"),
        ("server/index.ts", "import { readFileSync } from 'node:fs'\nexport default { notes: {}, read: readFileSync }\n"),
    ]);
    let out = tempfile::tempdir().unwrap();
    let error = ferrobase_build::build_web(app.path(), out.path(), &ferrobase_build::BuildOptions { minify: false, ..Default::default() })
        .await
        .unwrap_err();
    let codes: Vec<String> = error.diagnostics().into_iter().map(|d| d.code).collect();
    assert_eq!(codes, ["server_code_imported", "server_node_builtin"], "{error}");
    assert!(error.to_string().contains("server code cannot be imported by the app"), "{error}");
    assert!(error.to_string().contains("node:fs"), "{error}");
}

/// An app whose `node_modules` is a real directory with a link to each entry of the example's, so that a test can add a package.
fn app_with_modules(files: &[(&str, &str)]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("package.json"), "{\"name\": \"t\", \"type\": \"module\"}").unwrap();
    let modules = dir.path().join("node_modules");
    std::fs::create_dir(&modules).unwrap();
    for entry in std::fs::read_dir(repo().join("example/node_modules")).unwrap() {
        let entry = entry.unwrap();
        std::os::unix::fs::symlink(entry.path(), modules.join(entry.file_name())).unwrap();
    }
    for (name, source) in files {
        let file = dir.path().join(name);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, source).unwrap();
    }
    dir
}

const SERVER_WITH_SECRET: &str = "export default { notes: {} }\nexport const DB = 'MARKER_DB_postgres://u:pw@host/db'\n";
const PAGE_OF_SHARED: &str = "import { DB } from 'shared'\nexport default function Page() { return String(DB) }\n";

/// The guard judges the imported file: a library (installed, or linked from outside the app) that
/// imports a file of the app's `server/` is refused as app code is, with no `ferrobase:server` import in it.
#[tokio::test]
async fn a_library_that_imports_server_code_is_refused_whether_installed_or_linked() {
    for linked in [false, true] {
        let app = app_with_modules(&[
            ("app/index.tsx", PAGE_OF_SHARED),
            ("server/index.ts", SERVER_WITH_SECRET),
            ("package.json", "{\"name\": \"t\", \"type\": \"module\"}"),
        ]);
        let canonical = app.path().canonicalize().unwrap();
        let library_source = format!("export * from '{}/server/index'\n", canonical.display());
        let package = r#"{"name": "shared", "version": "1.0.0", "type": "module", "main": "index.ts"}"#;
        let outside = tempfile::tempdir().unwrap();
        let library = if linked {
            let dir = outside.path().join("shared");
            std::fs::create_dir(&dir).unwrap();
            dir
        } else {
            let dir = app.path().join("node_modules/shared");
            std::fs::create_dir(&dir).unwrap();
            dir
        };
        std::fs::write(library.join("package.json"), package).unwrap();
        std::fs::write(library.join("index.ts"), &library_source).unwrap();
        if linked {
            std::os::unix::fs::symlink(&library, app.path().join("node_modules/shared")).unwrap();
        }
        let out = tempfile::tempdir().unwrap();
        let error =
            ferrobase_build::build_web(app.path(), out.path(), &ferrobase_build::BuildOptions { minify: false, ..Default::default() })
                .await
                .unwrap_err();
        let expected = if linked { "shared/index.ts" } else { "node_modules/shared/index.ts" };
        assert!(
            matches!(&error, BuildError::ServerCodeImported { importer, import } if importer.ends_with(expected) && import.ends_with("server/index")),
            "linked {linked}: {error}"
        );
        assert!(!out.path().join("assets").exists() || read_all(out.path()).iter().all(|(_, code)| !code.contains("MARKER_DB")));

        // The same library without the import builds, and the marker is in no served file (the server bundle has it).
        std::fs::write(library.join("index.ts"), "export const DB = 'public value'\n").unwrap();
        let out = tempfile::tempdir().unwrap();
        ferrobase_build::build_web(app.path(), out.path(), &ferrobase_build::BuildOptions { minify: false, ..Default::default() })
            .await
            .unwrap();
        assert!(std::fs::read_to_string(out.path().join("server/index.js")).unwrap().contains("MARKER_DB"), "linked {linked}");
        let files = read_served(out.path());
        assert!(files.iter().all(|(_, code)| !code.contains("MARKER_DB")), "linked {linked}");
    }
}

/// A directory that is a link (`server` and `node_modules/@acme/notes` both lead to one directory outside the
/// app) has its files judged by the real directory: an import by the package name is server code and is refused.
#[tokio::test]
async fn server_code_reached_through_a_link_is_refused() {
    let app = app_with_modules(&[
        ("app/index.tsx", "import { DB } from '@acme/notes'\nexport default function Page() { return String(DB) }\n"),
        ("package.json", "{\"name\": \"t\", \"type\": \"module\"}"),
    ]);
    let outside = tempfile::tempdir().unwrap();
    let shared = outside.path().join("notes");
    std::fs::create_dir(&shared).unwrap();
    std::fs::write(shared.join("package.json"), r#"{"name": "@acme/notes", "version": "1.0.0", "type": "module", "main": "index.ts"}"#)
        .unwrap();
    std::fs::write(shared.join("index.ts"), SERVER_WITH_SECRET).unwrap();
    std::os::unix::fs::symlink(&shared, app.path().join("server")).unwrap();
    std::fs::create_dir_all(app.path().join("node_modules/@acme")).unwrap();
    std::os::unix::fs::symlink(&shared, app.path().join("node_modules/@acme/notes")).unwrap();
    let out = tempfile::tempdir().unwrap();
    let error = ferrobase_build::build_web(app.path(), out.path(), &ferrobase_build::BuildOptions::default()).await.unwrap_err();
    // The server module refuses `server/`, a link out of the app, so the error has the two parts, the web part first.
    let BuildError::WebAndServer { web, server } = &error else { panic!("{error}") };
    assert!(
        matches!(&**web, BuildError::ServerCodeImported { importer, import } if importer == "app/index.tsx" && import == "@acme/notes"),
        "{error}"
    );
    assert_eq!(server.code(), "file_refused", "{error}");
    assert!(read_all(out.path()).iter().all(|(_, code)| !code.contains("MARKER_DB")));
}

/// The guard judges the resolved path, so a tsconfig alias, a dynamic import and a `.ts` extension do not get round it.
#[tokio::test]
async fn server_code_behind_an_alias_or_a_dynamic_import_is_the_same_error_and_a_type_import_is_not() {
    let server =
        "export default { notes: {} }\nexport type Hooks = { MARKER_SERVER_TYPE: string }\nexport const MARKER_SERVER_ONLY = 'x'\n";
    let tsconfig = r#"{"compilerOptions": {"baseUrl": ".", "paths": {"~/*": ["./*"], "@server": ["./server/index.ts"]}}}"#;
    for (import, source) in [
        ("~/server/index", "import hooks from '~/server/index'\nexport default function Page() { return String(hooks) }\n"),
        ("@server", "import hooks from '@server'\nexport default function Page() { return String(hooks) }\n"),
        ("../server/index", "export default function Page() { return import('../server/index') }\n"),
    ] {
        let app = app_with(&[("app/index.tsx", source), ("server/index.ts", server), ("tsconfig.json", tsconfig)]);
        let out = tempfile::tempdir().unwrap();
        let error =
            ferrobase_build::build_web(app.path(), out.path(), &ferrobase_build::BuildOptions { minify: false, ..Default::default() })
                .await
                .unwrap_err();
        assert!(
            matches!(&error, BuildError::ServerCodeImported { importer, import: i } if importer == "app/index.tsx" && i == import),
            "{import}: {error}"
        );
    }
    // A type import is erased: allowed, and the server file is in no served file (only in the server bundle).
    let source = "import type { Hooks } from '../server/index'\nexport default function Page(): string { const h: Hooks | null = null; return String(h) }\n";
    let app = app_with(&[("app/index.tsx", source), ("server/index.ts", server), ("tsconfig.json", tsconfig)]);
    let out = tempfile::tempdir().unwrap();
    ferrobase_build::build_web(app.path(), out.path(), &ferrobase_build::BuildOptions { minify: false, ..Default::default() })
        .await
        .unwrap();
    assert!(std::fs::read_to_string(out.path().join("server/index.js")).unwrap().contains("MARKER_SERVER_ONLY"));
    let files = read_served(out.path());
    for marker in ["MARKER_SERVER_ONLY", "MARKER_SERVER_TYPE", "notes: {}"] {
        assert!(
            files.iter().all(|(_, code)| !code.contains(marker)),
            "{marker} is in {:?}",
            files.iter().map(|(n, _)| n).collect::<Vec<_>>()
        );
    }
    assert_no_machine_path(&files, &[app.path(), out.path()]);
}

#[tokio::test]
async fn a_route_file_without_a_component_is_a_warning() {
    let app = app_with(&[
        ("app/index.tsx", "export default function Page() { return null }\n"),
        ("app/helpers.ts", "export const twice = (n: number) => n * 2\n"),
    ]);
    let out = tempfile::tempdir().unwrap();
    let output = ferrobase_build::build_web(app.path(), out.path(), &ferrobase_build::BuildOptions { minify: false, ..Default::default() })
        .await
        .unwrap();
    assert_eq!(
        output.warnings.iter().map(|w| (w.code.as_str(), w.file.as_deref(), w.to_string())).collect::<Vec<_>>(),
        [(
            "route_without_component",
            Some("app/helpers.ts"),
            "app/helpers.ts: the route file exports no component; One renders nothing for it. Move helpers out of app/".to_string()
        )]
    );

    // The same app with the minifier on: it may rename exports, and the warning must stay.
    let output = ferrobase_build::build_web(app.path(), out.path(), &ferrobase_build::BuildOptions { minify: true, ..Default::default() })
        .await
        .unwrap();
    assert_eq!(
        output.warnings.iter().map(|w| (w.code.as_str(), w.file.as_deref(), w.to_string())).collect::<Vec<_>>(),
        [(
            "route_without_component",
            Some("app/helpers.ts"),
            "app/helpers.ts: the route file exports no component; One renders nothing for it. Move helpers out of app/".to_string()
        )]
    );
    // The fixture, whose route files all have components, gives no such warning with the minifier on.
    let built = build_fixture().await;
    assert!(!built.warnings.iter().any(|w| w.contains("exports no component")), "{:?}", built.warnings);

    // One also takes the first export whose name starts with a capital letter.
    let app = app_with(&[("app/index.tsx", "export function Page() { return null }\n")]);
    let output = ferrobase_build::build_web(app.path(), out.path(), &ferrobase_build::BuildOptions { minify: false, ..Default::default() })
        .await
        .unwrap();
    assert!(output.warnings.is_empty(), "{:?}", output.warnings);
}

#[tokio::test]
async fn a_route_conflict_stops_the_web_build() {
    let app = app_with(&[
        ("app/notes.tsx", "export default function A() { return null }\n"),
        ("app/notes/index.tsx", "export default function B() { return null }\n"),
    ]);
    let out = tempfile::tempdir().unwrap();
    let error = ferrobase_build::build_web(app.path(), out.path(), &ferrobase_build::BuildOptions { minify: false, ..Default::default() })
        .await
        .unwrap_err();
    assert!(matches!(error, BuildError::RouteConflict { .. }), "{error}");
}

#[test]
fn ones_preload_requests_get_ones_stub_modules() {
    use ferrobase_build::one_artifact_stub;
    assert_eq!(one_artifact_stub("/assets/notes_7_12345_preload.js"), Some(""));
    assert_eq!(one_artifact_stub("/assets/notes_7_12345_preload_css.js"), Some("export default Promise.resolve()"));
    assert_eq!(one_artifact_stub("/assets/notes_7_12345_vxrn_loader.js"), Some("export function loader() { return undefined }"));
    assert_eq!(one_artifact_stub("/assets/_12345_preload.js"), Some(""));
    // One's patterns: digits before `_preload`; the loader only by its end.
    assert_eq!(one_artifact_stub("/assets/notes_abc_preload.js"), None);
    assert_eq!(one_artifact_stub("/assets/route-index-abc.js"), None);
    assert_eq!(one_artifact_stub("/assets/x_preload.js"), None);
    assert_eq!(one_artifact_stub("/other/notes_7_123_preload.js"), None);
}

/// On a file system that ignores case (macOS, Windows), `../Server/index` opens `server/index.ts`:
/// the guard judges the file on disk, not the case of the import. On a file system that keeps case
/// apart, the import does not resolve. Either way the build fails and the server marker is in no file.
#[tokio::test]
async fn server_code_imported_with_other_letter_case_is_refused() {
    let server = "export default { notes: {} }\nexport const MARKER_SERVER_ONLY = 'x'\n";
    for import in ["../Server/index", "../server/INDEX.ts", "../SERVER/Index"] {
        let source = format!("import hooks from '{import}'\nexport default function Page() {{ return String(hooks) }}\n");
        let app = app_with(&[("app/index.tsx", source.as_str()), ("server/index.ts", server)]);
        let out = tempfile::tempdir().unwrap();
        let result =
            ferrobase_build::build_web(app.path(), out.path(), &ferrobase_build::BuildOptions { minify: false, ..Default::default() })
                .await;
        // A file system that ignores case: the guard's error. One that keeps case apart: an unresolved import.
        assert!(
            matches!(&result, Err(BuildError::ServerCodeImported { .. } | BuildError::Web(_))),
            "{import}: the build must fail: {:?}",
            result.map(|o| o.files)
        );
        let files = read_all(out.path());
        assert!(files.iter().all(|(_, code)| !code.contains("MARKER_SERVER_ONLY")), "{import}: the marker is in an output file");
    }
}

// A route file or directory that is a link is refused: the route tree is the app's own files.

fn link_error(setup: impl FnOnce(&Path, &Path)) -> BuildError {
    let outside = tempfile::tempdir().unwrap();
    std::fs::write(outside.path().join("secret.tsx"), "export default function S() { return 'MARKER_OUTSIDE_ROUTE' }\n").unwrap();
    let dir = tree(&["app/index.tsx"]);
    setup(dir.path(), outside.path());
    scan_routes(dir.path()).expect_err("a link in the route tree must be refused")
}

fn assert_link_refused(error: &BuildError, path: &str) {
    match error {
        BuildError::InvalidRouteFile { file, reason } => {
            assert_eq!(file, path);
            assert!(reason.contains("link") && reason.contains("route directory"), "{reason}");
            assert!(!reason.contains("/tmp") && !reason.contains("/var/"), "{reason}");
        }
        other => panic!("expected InvalidRouteFile, got {other}"),
    }
}

#[test]
fn a_linked_directory_in_the_route_tree_is_refused() {
    let error = link_error(|app, outside| std::os::unix::fs::symlink(outside, app.join("app/shared")).unwrap());
    assert_link_refused(&error, "app/shared");
}

#[test]
fn a_linked_file_in_the_route_tree_is_refused() {
    let error = link_error(|app, outside| std::os::unix::fs::symlink(outside.join("secret.tsx"), app.join("app/x.tsx")).unwrap());
    assert_link_refused(&error, "app/x.tsx");
}

#[test]
fn a_link_to_an_ancestor_is_refused_not_walked() {
    let error = link_error(|app, _| std::os::unix::fs::symlink(app, app.join("app/loop")).unwrap());
    assert_link_refused(&error, "app/loop");
}

#[test]
fn a_link_inside_the_route_tree_is_refused_too() {
    let error = link_error(|app, _| std::os::unix::fs::symlink(app.join("app/index.tsx"), app.join("app/again.tsx")).unwrap());
    assert_link_refused(&error, "app/again.tsx");
}

#[test]
fn an_app_directory_that_is_a_link_is_refused() {
    let outside = tempfile::tempdir().unwrap();
    std::fs::write(outside.path().join("index.tsx"), "export default function S() { return null }\n").unwrap();
    let dir = tempfile::tempdir().unwrap();
    std::os::unix::fs::symlink(outside.path(), dir.path().join("app")).unwrap();
    assert_link_refused(&scan_routes(dir.path()).unwrap_err(), "app");
}

#[tokio::test]
async fn a_build_with_a_linked_route_fails_and_writes_nothing() {
    let outside = tempfile::tempdir().unwrap();
    std::fs::write(outside.path().join("secret.tsx"), "export default function S() { return 'MARKER_OUTSIDE_ROUTE' }\n").unwrap();
    let dir = tree(&["app/index.tsx"]);
    std::os::unix::fs::symlink(outside.path(), dir.path().join("app/shared")).unwrap();
    let out = tempfile::tempdir().unwrap();
    let target = out.path().join("web");
    let error = ferrobase_build::build_web(dir.path(), &target, &ferrobase_build::BuildOptions::default()).await.unwrap_err();
    assert!(matches!(error, BuildError::InvalidRouteFile { ref file, .. } if file == "app/shared"), "{error}");
    assert!(!target.exists(), "a failed build writes no output");
}

/// An app that itself lies below a directory named `node_modules` builds: the check of the route table looks at the
/// part of the path below `<app>/app` only.
#[tokio::test]
async fn an_app_below_a_node_modules_directory_builds() {
    let app = app_with_modules(&[
        ("app/index.tsx", "export default function Page() { return 'MARKER_HOME' }\n"),
        ("package.json", "{\"name\": \"t\", \"type\": \"module\"}"),
    ]);
    let holder = tempfile::tempdir().unwrap();
    let moved = holder.path().join("node_modules/inner-app");
    std::fs::create_dir_all(moved.parent().unwrap()).unwrap();
    std::fs::rename(app.path(), &moved).unwrap();
    let out = tempfile::tempdir().unwrap();
    let built = ferrobase_build::build_web(&moved, out.path(), &ferrobase_build::BuildOptions::default()).await;
    let output = built.unwrap_or_else(|e| panic!("{e}"));
    assert!(output.manifest.routes.contains_key("/index"));
    // Put the directory back for the temp guard.
    std::fs::rename(&moved, app.path()).unwrap();
}

// The guard of the thin slice's layout, beside the guard of `server/`: a package's `server.ts` is server code until
// the old hook path is removed (plan decision D3).

#[tokio::test]
async fn importing_a_package_server_file_from_the_app_is_a_build_error_that_names_the_importer() {
    let page = |import: &str| format!("import hooks from '{import}'\nexport default function Page() {{ return String(hooks) }}\n");
    let server = "export default { notes: {} }\n";
    for (importer, import, files) in [
        (
            "app/index.tsx",
            "../packages/notes/server",
            vec![("app/index.tsx", page("../packages/notes/server")), ("packages/notes/server.ts", server.into())],
        ),
        (
            "lib/helper.ts",
            "../packages/notes/server.ts",
            vec![
                ("app/index.tsx", page("../lib/helper")),
                ("lib/helper.ts", "export { default } from '../packages/notes/server.ts'\n".into()),
                ("packages/notes/server.ts", server.into()),
            ],
        ),
    ] {
        let files: Vec<(&str, &str)> = files.iter().map(|(n, s)| (*n, s.as_str())).collect();
        let app = app_with(&files);
        let out = tempfile::tempdir().unwrap();
        let error =
            ferrobase_build::build_web(app.path(), out.path(), &ferrobase_build::BuildOptions { minify: false, ..Default::default() })
                .await
                .unwrap_err();
        assert!(
            matches!(&error, BuildError::ServerCodeImported { importer: i, import: s } if i == importer && s == import),
            "{import}: {error}"
        );
        assert!(error.to_string().contains("server code cannot be imported by the app"), "{error}");
    }
}

/// The guard judges the imported file: a library (installed, or linked from outside the app) that
/// imports a package's server file is refused as app code is, with no `ferrobase:server` import in it.
#[tokio::test]
async fn a_library_that_imports_a_package_server_file_is_refused_whether_installed_or_linked() {
    for linked in [false, true] {
        let app = app_with_modules(&[
            ("app/index.tsx", PAGE_OF_SHARED),
            ("packages/notes/server.ts", SERVER_WITH_SECRET),
            ("package.json", "{\"name\": \"t\", \"type\": \"module\"}"),
        ]);
        let canonical = app.path().canonicalize().unwrap();
        let library_source = format!("export * from '{}/packages/notes/server'\n", canonical.display());
        let package = r#"{"name": "shared", "version": "1.0.0", "type": "module", "main": "index.ts"}"#;
        let outside = tempfile::tempdir().unwrap();
        let library = if linked {
            let dir = outside.path().join("shared");
            std::fs::create_dir(&dir).unwrap();
            dir
        } else {
            let dir = app.path().join("node_modules/shared");
            std::fs::create_dir(&dir).unwrap();
            dir
        };
        std::fs::write(library.join("package.json"), package).unwrap();
        std::fs::write(library.join("index.ts"), &library_source).unwrap();
        if linked {
            std::os::unix::fs::symlink(&library, app.path().join("node_modules/shared")).unwrap();
        }
        let out = tempfile::tempdir().unwrap();
        let error =
            ferrobase_build::build_web(app.path(), out.path(), &ferrobase_build::BuildOptions { minify: false, ..Default::default() })
                .await
                .unwrap_err();
        let expected = if linked { "shared/index.ts" } else { "node_modules/shared/index.ts" };
        assert!(
            matches!(&error, BuildError::ServerCodeImported { importer, import } if importer.ends_with(expected) && import.ends_with("packages/notes/server")),
            "linked {linked}: {error}"
        );
        assert!(!out.path().join("assets").exists() || read_all(out.path()).iter().all(|(_, code)| !code.contains("MARKER_DB")));

        // The same library without the import builds, and the marker is in no output file.
        std::fs::write(library.join("index.ts"), "export const DB = 'public value'\n").unwrap();
        let out = tempfile::tempdir().unwrap();
        ferrobase_build::build_web(app.path(), out.path(), &ferrobase_build::BuildOptions { minify: false, ..Default::default() })
            .await
            .unwrap();
        let files = read_all(out.path());
        assert!(files.iter().all(|(_, code)| !code.contains("MARKER_DB")), "linked {linked}");
    }
}

/// A package that is a link (`packages/notes` and `node_modules/@acme/notes` both lead to one directory
/// outside the app) has its `server.ts` judged by the real directory: it is server code and is refused.
#[tokio::test]
async fn server_code_of_a_package_reached_through_a_link_is_refused() {
    let app = app_with_modules(&[
        ("app/index.tsx", "import { DB } from '@acme/notes'\nexport default function Page() { return String(DB) }\n"),
        ("package.json", "{\"name\": \"t\", \"type\": \"module\"}"),
    ]);
    let outside = tempfile::tempdir().unwrap();
    let shared = outside.path().join("notes");
    std::fs::create_dir(&shared).unwrap();
    std::fs::write(shared.join("package.json"), r#"{"name": "@acme/notes", "version": "1.0.0", "type": "module", "main": "index.ts"}"#)
        .unwrap();
    std::fs::write(shared.join("index.ts"), "export const DB = 'public'\nexport * from './server'\n").unwrap();
    std::fs::write(shared.join("server.ts"), SERVER_WITH_SECRET).unwrap();
    std::fs::create_dir_all(app.path().join("packages")).unwrap();
    std::os::unix::fs::symlink(&shared, app.path().join("packages/notes")).unwrap();
    std::fs::create_dir_all(app.path().join("node_modules/@acme")).unwrap();
    std::os::unix::fs::symlink(&shared, app.path().join("node_modules/@acme/notes")).unwrap();
    let out = tempfile::tempdir().unwrap();
    let error = ferrobase_build::build_web(app.path(), out.path(), &ferrobase_build::BuildOptions::default()).await.unwrap_err();
    assert!(matches!(&error, BuildError::ServerCodeImported { import, .. } if import.contains("server")), "{error}");
    assert!(read_all(out.path()).iter().all(|(_, code)| !code.contains("MARKER_DB")));
    // The server bundle finds the same package.
    let bundle = ferrobase_build::build_server_bundle(app.path()).await.unwrap();
    assert!(bundle.contains("\"notes\""), "the server bundle holds the package");
}

/// The guard judges the resolved path, so a tsconfig alias, a dynamic import and a `.ts` extension do not get round
/// it; a type import is erased, so it is allowed.
#[tokio::test]
async fn a_package_server_file_behind_an_alias_or_a_dynamic_import_is_the_same_error_and_a_type_import_is_not() {
    let server =
        "export default { notes: {} }\nexport type Hooks = { MARKER_SERVER_TYPE: string }\nexport const MARKER_SERVER_ONLY = 'x'\n";
    let tsconfig = r#"{"compilerOptions": {"baseUrl": ".", "paths": {"~/*": ["./*"], "@server": ["./packages/notes/server.ts"]}}}"#;
    for (import, source) in [
        (
            "~/packages/notes/server",
            "import hooks from '~/packages/notes/server'\nexport default function Page() { return String(hooks) }\n",
        ),
        ("@server", "import hooks from '@server'\nexport default function Page() { return String(hooks) }\n"),
        ("../packages/notes/server", "export default function Page() { return import('../packages/notes/server') }\n"),
    ] {
        let app = app_with(&[("app/index.tsx", source), ("packages/notes/server.ts", server), ("tsconfig.json", tsconfig)]);
        let out = tempfile::tempdir().unwrap();
        let error =
            ferrobase_build::build_web(app.path(), out.path(), &ferrobase_build::BuildOptions { minify: false, ..Default::default() })
                .await
                .unwrap_err();
        assert!(
            matches!(&error, BuildError::ServerCodeImported { importer, import: i } if importer == "app/index.tsx" && i == import),
            "{import}: {error}"
        );
    }
    // A type import is erased: allowed, and the server file is in no output file.
    let source = "import type { Hooks } from '../packages/notes/server'\nexport default function Page(): string { const h: Hooks | null = null; return String(h) }\n";
    let app = app_with(&[("app/index.tsx", source), ("packages/notes/server.ts", server), ("tsconfig.json", tsconfig)]);
    let out = tempfile::tempdir().unwrap();
    ferrobase_build::build_web(app.path(), out.path(), &ferrobase_build::BuildOptions { minify: false, ..Default::default() })
        .await
        .unwrap();
    let files = read_all(out.path());
    for marker in ["MARKER_SERVER_ONLY", "MARKER_SERVER_TYPE", "notes: {}"] {
        assert!(
            files.iter().all(|(_, code)| !code.contains(marker)),
            "{marker} is in {:?}",
            files.iter().map(|(n, _)| n).collect::<Vec<_>>()
        );
    }
    assert_no_machine_path(&files, &[app.path(), out.path()]);
}

/// A `data:` import in client code: Rolldown bundles its text, and an import inside it has a virtual importer. Such
/// an import is refused, so it cannot reach a file that the read rule refuses (here a hidden file of the app, by a
/// tsconfig alias). A `data:` module that imports nothing reaches no file and builds.
#[tokio::test]
async fn an_import_inside_a_data_url_module_is_refused_in_the_web_build() {
    // A hidden file of the app, which the read rule refuses, by a tsconfig alias (an alias does not depend on the
    // directory of the importer, which a `data:` module does not have).
    let source = "import * as x from 'data:text/javascript,export * from \"~/.private/key.js\"'\nexport default function Page() { return String(x.secret) }\n";
    let app = app_with(&[
        ("app/index.tsx", source),
        (".private/key.js", "export const secret = 'MARKER_HIDDEN_FILE'\n"),
        ("tsconfig.json", r#"{"compilerOptions": {"baseUrl": ".", "paths": {"~/*": ["./*"]}}}"#),
    ]);
    let out = tempfile::tempdir().unwrap();
    let result =
        ferrobase_build::build_web(app.path(), out.path(), &ferrobase_build::BuildOptions { minify: false, ..Default::default() }).await;
    assert!(read_all(out.path()).iter().all(|(_, code)| !code.contains("MARKER_HIDDEN_FILE")), "the marker is in an output file");
    let Err(error) = result else { panic!("the build must fail") };
    assert_eq!(error.code(), "unsupported_import", "{error}");

    let source = "import x from 'data:text/javascript,export default 7'\nexport default function Page() { return String(x) }\n";
    let app = app_with(&[("app/index.tsx", source)]);
    let out = tempfile::tempdir().unwrap();
    ferrobase_build::build_web(app.path(), out.path(), &ferrobase_build::BuildOptions { minify: false, ..Default::default() })
        .await
        .unwrap();
}

/// On a file system that ignores case (macOS, Windows), `../packages/notes/Server` opens `server.ts`:
/// the guard judges the file on disk, not the case of the import. On a file system that keeps case
/// apart, the import does not resolve. Either way the build fails and the server marker is in no file.
#[tokio::test]
async fn a_package_server_file_imported_with_other_letter_case_is_refused() {
    let server = "export default { notes: {} }\nexport const MARKER_SERVER_ONLY = 'x'\n";
    for import in ["../packages/notes/Server", "../packages/notes/SERVER.ts", "../Packages/notes/server"] {
        let source = format!("import hooks from '{import}'\nexport default function Page() {{ return String(hooks) }}\n");
        let app = app_with(&[("app/index.tsx", source.as_str()), ("packages/notes/server.ts", server)]);
        let out = tempfile::tempdir().unwrap();
        let result =
            ferrobase_build::build_web(app.path(), out.path(), &ferrobase_build::BuildOptions { minify: false, ..Default::default() })
                .await;
        // A file system that ignores case: the guard's error. One that keeps case apart: an unresolved import.
        assert!(
            matches!(&result, Err(BuildError::ServerCodeImported { .. } | BuildError::Web(_))),
            "{import}: the build must fail: {:?}",
            result.map(|o| o.files)
        );
        let files = read_all(out.path());
        assert!(files.iter().all(|(_, code)| !code.contains("MARKER_SERVER_ONLY")), "{import}: the marker is in an output file");
    }
}
