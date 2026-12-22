//! Plain CSS in the web build: one stylesheet for the whole app, bundled and minified with Lightning
//! CSS, `@import` and `url()` resolved, errors with the file and line. Each test builds a small app in a
//! temporary directory, with a stand-in `one` package, and walks the whole output directory.
use std::path::Path;

use ferrobase_build::{BuildError, WebOutput};

fn write(root: &Path, name: &str, bytes: impl AsRef<[u8]>) {
    let file = root.join(name);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(file, bytes).unwrap();
}

/// An app with a stand-in `one` package and `files`, in a subdirectory of its temporary directory (so
/// that a test can put a file beside it).
fn app_with(files: &[(&str, &str)]) -> tempfile::TempDir {
    let dir = ferrobase_testlog::private_tempdir();
    let app = dir.path().join("app-dir");
    write(&app, "package.json", "{\"name\": \"styled\"}");
    write(&app, "node_modules/one/package.json", "{\"name\": \"one\", \"main\": \"index.js\"}");
    write(&app, "node_modules/one/index.js", "export function createApp() {}\nexport function registerPreloadedRoute() {}\n");
    for (name, source) in files {
        write(&app, name, source);
    }
    dir
}

fn app_path(dir: &tempfile::TempDir) -> std::path::PathBuf {
    dir.path().join("app-dir")
}

/// Every file under `out`, as bytes, sorted by path.
fn walk(out: &Path) -> Vec<(String, Vec<u8>)> {
    let mut files: Vec<(String, Vec<u8>)> = walkdir::WalkDir::new(out)
        .into_iter()
        .map(Result::unwrap)
        .filter(|e| e.file_type().is_file())
        .map(|e| (e.path().strip_prefix(out).unwrap().to_string_lossy().into_owned(), std::fs::read(e.path()).unwrap()))
        .collect();
    files.sort();
    files
}

fn holds(files: &[(String, Vec<u8>)], needle: &str) -> Vec<String> {
    files.iter().filter(|(_, bytes)| bytes.windows(needle.len()).any(|w| w == needle.as_bytes())).map(|(n, _)| n.clone()).collect()
}

struct Built {
    files: Vec<(String, Vec<u8>)>,
    output: WebOutput,
}

impl Built {
    fn file(&self, name: &str) -> &[u8] {
        &self.files.iter().find(|(n, _)| n == name).unwrap_or_else(|| panic!("no file {name}")).1
    }

    /// The text of the one stylesheet.
    fn css(&self) -> String {
        assert_eq!(self.output.stylesheets.len(), 1, "{:?}", self.output.stylesheets);
        String::from_utf8(self.file(&self.output.stylesheets[0]).to_vec()).unwrap()
    }

    fn html(&self) -> String {
        String::from_utf8(self.file("index.html").to_vec()).unwrap()
    }
}

fn at(css: &str, marker: &str) -> usize {
    css.find(marker).unwrap_or_else(|| panic!("{marker} is not in the CSS: {css}"))
}

/// Builds `dir`. Every file of the output is listed once and sorted, the lists agree, and no file holds a
/// path of this machine.
async fn try_build(dir: &tempfile::TempDir, minify: bool) -> Result<Built, BuildError> {
    let out = ferrobase_testlog::private_tempdir();
    let output =
        ferrobase_build::build_web(&app_path(dir), out.path(), &ferrobase_build::BuildOptions { minify, ..Default::default() }).await?;
    let files = walk(out.path());
    let on_disk: Vec<&str> = files.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(on_disk, output.files.iter().map(String::as_str).collect::<Vec<_>>(), "the result lists every file once, sorted");
    assert!(output.stylesheets.iter().all(|f| output.files.contains(f)));
    for root in [dir.path().to_path_buf(), dir.path().canonicalize().unwrap(), out.path().to_path_buf(), out.path().canonicalize().unwrap()]
    {
        let root = root.to_string_lossy().into_owned();
        assert!(holds(&files, &root).is_empty(), "a file holds the path {root}: {:?}", holds(&files, &root));
    }
    Ok(Built { files, output })
}

async fn build(dir: &tempfile::TempDir) -> Built {
    try_build(dir, true).await.unwrap_or_else(|e| panic!("the build failed: {e}"))
}

async fn build_error(dir: &tempfile::TempDir) -> BuildError {
    let out = ferrobase_testlog::private_tempdir();
    ferrobase_build::build_web(&app_path(dir), out.path(), &ferrobase_build::BuildOptions { minify: true, ..Default::default() })
        .await
        .unwrap_err()
}

const PAGE: &str = "export default function Page() { return null }\n";
const LAYOUT: &str = "export default function Layout() { return null }\n";

// What a build writes.

#[tokio::test]
async fn a_css_import_from_a_layout_and_a_route_is_one_minified_hashed_stylesheet_before_the_entry_script() {
    let dir = app_with(&[
        ("app/_layout.tsx", "import './layout.css'\nexport default function Layout() { return null }\n"),
        ("app/index.tsx", "import './page.css'\nexport default function Page() { return null }\n"),
        ("app/layout.css", "/* a comment */\n.marker-layout {\n    color: #010203;\n}\n"),
        ("app/page.css", ".marker-page { color: #040506 }\n"),
    ]);
    let built = build(&dir).await;
    let css = built.css();
    assert!(css.contains(".marker-layout{color:#010203}") && css.contains(".marker-page{color:#040506}"), "{css}");
    assert!(!css.contains("comment") && !css.contains('\n'), "{css}");
    let name = &built.output.stylesheets[0];
    let hash = name.strip_prefix("assets/app-").unwrap().strip_suffix(".css").unwrap();
    assert!(hash.len() == 16 && hash.chars().all(|c| c.is_ascii_hexdigit()), "{name}");
    // One file: the CSS files are not copied one by one, and no JS file holds a rule.
    assert_eq!(built.output.files.iter().filter(|f| f.ends_with(".css")).count(), 1);
    assert!(holds(&built.files, "marker-").iter().all(|n| n.ends_with(".css")), "{:?}", holds(&built.files, "marker-"));
    // The link is in the head, before the entry script.
    let html = built.html();
    let link = html.find(&format!("<link rel=\"stylesheet\" href=\"/{name}\">")).expect("the link");
    assert!(link < html.find("<script type=\"module\"").unwrap(), "{html}");
    assert_eq!(html.matches("rel=\"stylesheet\"").count(), 1);
}

#[tokio::test]
async fn without_css_there_is_no_stylesheet_and_no_link() {
    let dir = app_with(&[("app/_layout.tsx", LAYOUT), ("app/index.tsx", PAGE)]);
    let built = build(&dir).await;
    assert!(built.output.stylesheets.is_empty());
    assert!(!built.output.files.iter().any(|f| f.ends_with(".css")), "{:?}", built.output.files);
    assert!(!built.html().contains("stylesheet"));
    // A CSS file that prints to nothing is no stylesheet either.
    let dir = app_with(&[
        ("app/_layout.tsx", LAYOUT),
        ("app/index.tsx", "import './empty.css'\nexport default function P() { return null }\n"),
        ("app/empty.css", "/* nothing */\n"),
    ]);
    let built = build(&dir).await;
    assert!(built.output.stylesheets.is_empty() && !built.html().contains("stylesheet"));
}

#[tokio::test]
async fn the_order_is_the_import_order_depth_first_with_the_entry_first_and_then_the_routes_in_route_order() {
    // `index.tsx` imports a.css, then a module that imports c.css, then b.css: a, c, b. A file that two
    // modules import counts at its first place. The routes follow in the sorted route order: `_layout`, `/`, `/about`.
    let dir = app_with(&[
        ("app/_layout.tsx", "import './z-layout.css'\nexport default function Layout() { return null }\n"),
        ("app/index.tsx", "import './a.css'\nimport '../lib/helper'\nimport './b.css'\nexport default function Page() { return null }\n"),
        ("app/about.tsx", "import './shared.css'\nimport './d.css'\nexport default function Page() { return null }\n"),
        ("lib/helper.ts", "import '../app/c.css'\nimport '../app/shared.css'\nexport const x = 1\n"),
        ("app/z-layout.css", ".marker-layout { color: #000001 }"),
        ("app/a.css", ".marker-a { color: #000002 }"),
        ("app/c.css", ".marker-c { color: #000003 }"),
        ("app/shared.css", ".marker-shared { color: #000004 }"),
        ("app/b.css", ".marker-b { color: #000005 }"),
        ("app/d.css", ".marker-d { color: #000006 }"),
    ]);
    let first = build(&dir).await;
    let css = first.css();
    // The layout, then `/` (a, the helper's c and shared, b), then `/about` (d: shared is counted already).
    let found: Vec<&str> = css.split(".marker-").skip(1).map(|r| r.split('{').next().unwrap()).collect();
    assert_eq!(found, ["layout", "a", "c", "shared", "b", "d"], "{css}");
    // The same app builds to the same bytes.
    let second = build(&dir).await;
    assert_eq!(first.files, second.files);
    assert_eq!(first.output.stylesheets, second.output.stylesheets);
}

#[tokio::test]
async fn the_order_does_not_depend_on_the_file_system_or_the_names() {
    // The files are written in the reverse of the import order, and their names sort the other way.
    let dir = app_with(&[
        ("app/_layout.tsx", LAYOUT),
        ("app/index.tsx", "import './z.css'\nimport './m.css'\nimport './a.css'\nexport default function Page() { return null }\n"),
        ("app/a.css", ".marker-a { color: #000001 }"),
        ("app/m.css", ".marker-m { color: #000002 }"),
        ("app/z.css", ".marker-z { color: #000003 }"),
    ]);
    let css = build(&dir).await.css();
    let found: Vec<&str> = css.split(".marker-").skip(1).map(|r| r.split('{').next().unwrap()).collect();
    assert_eq!(found, ["z", "m", "a"]);
}

#[tokio::test]
async fn a_package_in_node_modules_can_import_css_and_the_order_stays_the_import_order() {
    let dir = app_with(&[
        ("app/_layout.tsx", LAYOUT),
        ("app/index.tsx", "import 'ui-kit'\nimport './own.css'\nexport default function Page() { return null }\n"),
        ("app/own.css", ".marker-own { color: #000002 }"),
        ("node_modules/ui-kit/package.json", "{\"name\": \"ui-kit\", \"main\": \"index.js\"}"),
        ("node_modules/ui-kit/index.js", "import './kit.css'\nexport const kit = 1\n"),
        ("node_modules/ui-kit/kit.css", ".marker-kit { color: #000001 }"),
    ]);
    let css = build(&dir).await.css();
    assert!(at(&css, "marker-kit") < at(&css, "marker-own"), "{css}");
}

// `@import`.

#[tokio::test]
async fn at_import_of_a_relative_file_and_of_a_package_file_is_bundled_in_place() {
    let dir = app_with(&[
        ("app/_layout.tsx", "import './main.css'\nexport default function Layout() { return null }\n"),
        ("app/index.tsx", PAGE),
        (
            "app/main.css",
            "@import './base.css';\n@import \"sub/more.css\";\n@import 'some-pkg/styles.css';\n@import '@scope/pkg/theme.css';\n.marker-main { color: #000005 }\n",
        ),
        ("app/base.css", ".marker-base { color: #000001 }"),
        ("app/sub/more.css", "@import '../deep.css';\n.marker-more { color: #000003 }"),
        ("app/deep.css", ".marker-deep { color: #000002 }"),
        ("node_modules/some-pkg/package.json", "{\"name\": \"some-pkg\", \"version\": \"1.0.0\"}"),
        ("node_modules/some-pkg/styles.css", "@import './inner.css';\n.marker-pkg { color: #000004 }"),
        ("node_modules/some-pkg/inner.css", ".marker-inner { color: #00000a }"),
        ("node_modules/@scope/pkg/package.json", "{\"name\": \"@scope/pkg\", \"exports\": {\"./theme.css\": \"./dist/theme.css\"}}"),
        ("node_modules/@scope/pkg/dist/theme.css", ".marker-scoped { color: #000006 }"),
    ]);
    let built = build(&dir).await;
    let css = built.css();
    let found: Vec<&str> = css.split(".marker-").skip(1).map(|r| r.split('{').next().unwrap()).collect();
    assert_eq!(found, ["base", "deep", "more", "inner", "pkg", "scoped", "main"], "{css}");
    assert!(!css.contains("@import"), "{css}");
    // Only the stylesheet is new; no CSS file is copied one by one.
    assert_eq!(built.output.files.iter().filter(|f| f.ends_with(".css")).count(), 1);
}

#[tokio::test]
async fn a_remote_import_stays_and_an_import_that_does_not_resolve_is_an_error_with_file_and_line() {
    let dir = app_with(&[
        ("app/_layout.tsx", "import './a.css'\nexport default function Layout() { return null }\n"),
        ("app/index.tsx", PAGE),
        ("app/a.css", "@import url('https://fonts.example/css?family=Roboto&display=swap');\n.marker-a { color: #000001 }"),
    ]);
    let css = build(&dir).await.css();
    assert!(
        css.starts_with("@import \"https://fonts.example/css?family=Roboto&display=swap\";") || css.starts_with("@import url("),
        "{css}"
    );
    for (source, expected) in [
        (".a { color: red }\n@import './missing.css';\n", "app/a.css:2:"),
        ("@import 'no-such-pkg/x.css';\n", "app/a.css:1:"),
        ("@import '/etc/passwd';\n", "app/a.css:1:"),
    ] {
        let dir = app_with(&[
            ("app/_layout.tsx", "import './a.css'\nexport default function Layout() { return null }\n"),
            ("app/index.tsx", PAGE),
            ("app/a.css", source),
        ]);
        let error = build_error(&dir).await;
        assert!(matches!(&error, BuildError::Css { .. }) && error.to_string().starts_with(expected), "{source}: {error}");
    }
}

#[tokio::test]
async fn an_import_of_a_file_outside_the_app_is_an_error() {
    let dir = app_with(&[
        ("app/_layout.tsx", "import './a.css'\nexport default function Layout() { return null }\n"),
        ("app/index.tsx", PAGE),
        ("app/a.css", "@import '../../outside.css';\n"),
    ]);
    write(dir.path(), "outside.css", ".marker-outside { color: #000001 }");
    let error = build_error(&dir).await;
    assert!(matches!(&error, BuildError::Css { file, line: 1, .. } if file == "app/a.css"), "{error}");
    assert!(error.to_string().contains("outside the app"), "{error}");
}

// `url()`.

const PNG: &[u8] = &[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 1, 2, 3];

fn bytes_app(files: &[(&str, &str)], binaries: &[(&str, &[u8])]) -> tempfile::TempDir {
    let dir = app_with(files);
    for (name, bytes) in binaries {
        write(&app_path(&dir), name, bytes);
    }
    dir
}

#[tokio::test]
async fn a_relative_url_is_hashed_copied_and_rewritten_also_inside_an_imported_file() {
    let dir = bytes_app(
        &[
            ("app/_layout.tsx", "import './main.css'\nexport default function Layout() { return null }\n"),
            ("app/index.tsx", PAGE),
            (
                "app/main.css",
                "@import './sub/part.css';\n.marker-main { background: url(./a.png) }\n@font-face { font-family: F; src: url(\"./fonts/f.woff2?v=3#x\") format('woff2') }\n",
            ),
            ("app/sub/part.css", ".marker-part { background-image: url('../b.png') }\n"),
        ],
        &[("app/a.png", PNG), ("app/b.png", &[0x89, b'P', 1]), ("app/fonts/f.woff2", b"wOF2....")],
    );
    let built = build(&dir).await;
    let css = built.css();
    let hash = |bytes: &[u8]| {
        use std::fmt::Write;
        let digest = <sha2::Sha256 as sha2::Digest>::digest(bytes);
        digest.iter().take(8).fold(String::new(), |mut s, b| {
            write!(s, "{b:02x}").unwrap();
            s
        })
    };
    for (stem, ext, bytes) in [("a", "png", PNG), ("b", "png", &[0x89, b'P', 1][..]), ("f", "woff2", &b"wOF2...."[..])] {
        let name = format!("assets/{stem}-{}.{ext}", hash(bytes));
        assert!(css.contains(&format!("/{name}")), "{name} in {css}");
        assert_eq!(built.file(&name), bytes);
        assert!(built.output.files.contains(&name));
    }
    // The query and the fragment stay on the new URL; no relative url is left.
    assert!(css.contains(&format!("/assets/f-{}.woff2?v=3#x", hash(b"wOF2...."))), "{css}");
    assert!(!css.contains("./a.png") && !css.contains("../b.png") && !css.contains("fonts/"), "{css}");
}

#[tokio::test]
async fn absolute_urls_and_root_absolute_paths_are_left_as_they_are() {
    let urls = [
        "https://cdn.example/a.png",
        "http://cdn.example/a.png",
        "//cdn.example/a.png",
        "data:image/png;base64,iVBORw0KGgo=",
        "#clip",
        "/logo.png",
    ];
    let rules: String = urls.iter().enumerate().map(|(i, u)| format!(".marker-{i} {{ background: url(\"{u}\") }}\n")).collect();
    let dir = app_with(&[
        ("app/_layout.tsx", "import './a.css'\nexport default function Layout() { return null }\n"),
        ("app/index.tsx", PAGE),
        ("app/a.css", &rules),
    ]);
    let built = build(&dir).await;
    let css = built.css();
    for url in urls {
        assert!(css.contains(url), "{url} in {css}");
    }
    assert!(!built.output.files.iter().any(|f| f.ends_with(".png")), "{:?}", built.output.files);
}

#[tokio::test]
async fn a_url_that_cannot_be_copied_is_an_error_with_the_css_file_and_line() {
    let cases: [(&str, &str); 5] = [
        (".a { color: red }\n.b {\n  background: url(./missing.png);\n}\n", "app/a.css:3:"),
        (".a { background: url('../../outside.png') }\n", "app/a.css:1:"),
        (".a { background: url(./dir) }\n", "app/a.css:1:"),
        (".a { background: url(./notes.xyz) }\n", "app/a.css:1:"),
        ("@import './b.css';\n", "app/b.css:2:"),
    ];
    for (source, expected) in cases {
        let dir = bytes_app(
            &[
                ("app/_layout.tsx", "import './a.css'\nexport default function Layout() { return null }\n"),
                ("app/index.tsx", PAGE),
                ("app/a.css", source),
                ("app/b.css", "\n.c { background: url(gone.png) }\n"),
            ],
            &[("app/notes.xyz", b"x"), ("app/dir/x.png", PNG)],
        );
        write(dir.path(), "outside.png", PNG);
        let error = build_error(&dir).await;
        assert!(matches!(&error, BuildError::Css { .. }) && error.to_string().starts_with(expected), "{source}: {error}");
    }
}

#[tokio::test]
async fn a_symlink_in_the_app_to_a_file_outside_it_is_not_copied() {
    let dir = bytes_app(
        &[
            ("app/_layout.tsx", "import './a.css'\nexport default function Layout() { return null }\n"),
            ("app/index.tsx", PAGE),
            ("app/a.css", ".a { background: url(./link.png) }\n"),
        ],
        &[],
    );
    write(dir.path(), "secret.png", b"SECRET_BYTES");
    std::os::unix::fs::symlink(dir.path().join("secret.png"), app_path(&dir).join("app/link.png")).unwrap();
    let error = build_error(&dir).await;
    assert!(matches!(&error, BuildError::Css { file, line: 1, .. } if file == "app/a.css"), "{error}");
    assert!(error.to_string().contains("outside the app"), "{error}");
}

/// A CSS file that code imports is a link, and its `@import` names a link too. The imports and `url()`s of each file
/// resolve from the directory of its target, as for any CSS file and as in Tailwind's step (review of Task 18, item 5).
#[tokio::test]
async fn a_css_file_that_is_a_link_resolves_its_imports_and_urls_from_its_target() {
    let dir = bytes_app(
        &[
            ("app/_layout.tsx", "import './main.css'\nexport default function Layout() { return null }\n"),
            ("app/index.tsx", PAGE),
            ("app/theme/main.css", "@import './part.css';\n.marker-main { background: url(./bg.png) }\n"),
            ("app/theme/real/part.css", "@import './inner.css';\n.marker-part { background: url(./part.png) }\n"),
            ("app/theme/real/inner.css", ".marker-inner { color: #0a0b0c }\n"),
        ],
        &[("app/theme/bg.png", PNG), ("app/theme/real/part.png", &[0x89, b'P', 2])],
    );
    let app = app_path(&dir);
    std::os::unix::fs::symlink(app.join("app/theme/main.css"), app.join("app/main.css")).unwrap();
    std::os::unix::fs::symlink(app.join("app/theme/real/part.css"), app.join("app/theme/part.css")).unwrap();
    let built = build(&dir).await;
    let css = built.css();
    let main = at(&css, ".marker-main");
    assert!(at(&css, ".marker-inner") < at(&css, ".marker-part") && at(&css, ".marker-part") < main, "{css}");
    let assets: Vec<&String> = built.output.files.iter().filter(|file| file.ends_with(".png")).collect();
    assert_eq!(assets.len(), 2, "{assets:?}");
    for asset in assets {
        assert!(css.contains(&format!("/{asset}")), "{asset} in {css}");
    }
    let part = built.output.files.iter().find(|file| file.starts_with("assets/part-")).expect("the asset of part.png");
    assert_eq!(built.file(part), [0x89, b'P', 2]);
}

/// Review of Task 19 (probe p1): an import of a CSS file through a link to it gives the same output as an import of
/// its target. A link to a directory under `app/` is refused by the route walk (a route cannot be a link).
#[tokio::test]
async fn a_css_link_gives_the_output_of_its_target() {
    let files: &[(&str, &str)] = &[
        ("app/index.tsx", PAGE),
        ("app/styles/main.css", "@import './part.css';\n.marker-main { background: url(./bg.png) }\n"),
        ("app/styles/part.css", ".marker-part { color: #123456; background: url('../top.png') }\n"),
    ];
    let binaries: &[(&str, &[u8])] = &[("app/styles/bg.png", PNG), ("app/top.png", &[0x89, b'P', 7])];
    let with_layout = |import: &'static str| [files, &[("app/_layout.tsx", import)][..]].concat();
    let direct = bytes_app(&with_layout("import './styles/main.css'\n"), binaries);
    let linked = bytes_app(&with_layout("import './main.css'\n"), binaries);
    std::os::unix::fs::symlink(app_path(&linked).join("app/styles/main.css"), app_path(&linked).join("app/main.css")).unwrap();
    let direct = build(&direct).await;
    let linked = build(&linked).await;
    assert_eq!(linked.css(), direct.css());
    assert_eq!(linked.output.files, direct.output.files);
    assert!(direct.css().contains(".marker-part") && direct.output.files.iter().any(|file| file.starts_with("assets/top-")));

    let dir_linked = bytes_app(&with_layout("import './d/main.css'\n"), binaries);
    std::os::unix::fs::symlink(app_path(&dir_linked).join("app/styles"), app_path(&dir_linked).join("app/d")).unwrap();
    let error = build_error(&dir_linked).await.to_string();
    assert!(error.contains("a route cannot be a link"), "{error}");
}

/// Review of Task 19 (probe p2): a CSS file that code imports is a link to a file outside the app: refused by the read
/// rule, so nothing beside the target (an `@import`, a `url()`) is read.
#[tokio::test]
async fn a_css_link_to_a_file_outside_the_app_is_refused() {
    for (text, beside) in [("@import './secret.css';\n.m { color: red }\n", "secret.css"), (".m { background: url(./x.png) }\n", "x.png")] {
        let dir = app_with(&[("app/index.tsx", PAGE), ("app/_layout.tsx", "import './main.css'\n")]);
        write(dir.path(), "outside/main.css", text);
        write(dir.path(), &format!("outside/{beside}"), ".secret-marker { color: blue }\n");
        std::os::unix::fs::symlink(dir.path().join("outside/main.css"), app_path(&dir).join("app/main.css")).unwrap();
        let error = build_error(&dir).await.to_string();
        assert!(error.contains("app/_layout.tsx imports ./main.css") && error.contains("outside the app directory"), "{error}");
    }
}

#[tokio::test]
async fn a_url_in_a_node_modules_package_resolves_from_its_css_file() {
    let dir = bytes_app(
        &[
            ("app/_layout.tsx", "import 'ui-kit/kit.css'\nexport default function Layout() { return null }\n"),
            ("app/index.tsx", PAGE),
            ("node_modules/ui-kit/package.json", "{\"name\": \"ui-kit\"}"),
            ("node_modules/ui-kit/kit.css", ".marker-kit { background: url(./img/k.png) }"),
        ],
        &[("node_modules/ui-kit/img/k.png", PNG)],
    );
    let built = build(&dir).await;
    assert!(built.css().contains("/assets/k-"), "{}", built.css());
    assert!(built.output.files.iter().any(|f| f.starts_with("assets/k-") && f.ends_with(".png")));
}

// Errors of the CSS itself.

#[tokio::test]
async fn a_css_syntax_error_is_an_error_with_file_and_line_never_a_dropped_rule() {
    for (source, line) in [
        (".ok { color: red }\n.bad {\n  color red;\n  margin: 0;\n}\n", "app/a.css:3:"),
        (".ok { color: red }\n\n@media (min-width: ) { .x { color: blue } }\n", "app/a.css:3:"),
        (".ok { color: red }\n.x { color: red }\n@keyframes 12 { from { color: red } }\n", "app/a.css:3:"),
        (".ok { color: red }\n@supports { .x { color: red } }\n", "app/a.css:2:"),
    ] {
        let dir = app_with(&[
            ("app/_layout.tsx", "import './a.css'\nexport default function Layout() { return null }\n"),
            ("app/index.tsx", PAGE),
            ("app/a.css", source),
        ]);
        let error = build_error(&dir).await;
        assert!(matches!(&error, BuildError::Css { .. }) && error.to_string().starts_with(line), "{source:?}: {error}");
    }
    // The same error in an imported file names that file.
    let dir = app_with(&[
        ("app/_layout.tsx", "import './a.css'\nexport default function Layout() { return null }\n"),
        ("app/index.tsx", PAGE),
        ("app/a.css", "@import './b.css';\n"),
        ("app/b.css", "\n\n.x { color red }\n"),
    ]);
    let error = build_error(&dir).await;
    assert!(error.to_string().starts_with("app/b.css:3:"), "{error}");
}

#[tokio::test]
async fn css_modules_sass_less_stylus_and_the_inline_and_raw_forms_are_errors_that_name_the_importer() {
    let cases = [
        (
            "import styles from './x.module.css'\nexport default function Page() { return String(styles) }\n",
            "./x.module.css",
            "CSS modules are not supported in this version",
        ),
        (
            "import './x.scss'\nexport default function Page() { return null }\n",
            "./x.scss",
            "the .scss format is not supported in this version",
        ),
        (
            "import './x.sass'\nexport default function Page() { return null }\n",
            "./x.sass",
            "the .sass format is not supported in this version",
        ),
        (
            "import './x.less'\nexport default function Page() { return null }\n",
            "./x.less",
            "the .less format is not supported in this version",
        ),
        (
            "import './x.styl'\nexport default function Page() { return null }\n",
            "./x.styl",
            "the .styl format is not supported in this version",
        ),
        (
            "import css from './a.css?inline'\nexport default function Page() { return css }\n",
            "./a.css?inline",
            "?inline form is not supported in this version",
        ),
        (
            "import css from './a.css?raw'\nexport default function Page() { return css }\n",
            "./a.css?raw",
            "?raw form is not supported in this version",
        ),
    ];
    for (source, import, reason) in cases {
        let dir = app_with(&[
            ("app/_layout.tsx", LAYOUT),
            ("app/index.tsx", source),
            ("app/a.css", ".a{color:red}"),
            ("app/x.module.css", ".a{color:red}"),
            ("app/x.scss", ""),
            ("app/x.sass", ""),
            ("app/x.less", ""),
            ("app/x.styl", ""),
        ]);
        let error = build_error(&dir).await;
        assert!(
            matches!(&error, BuildError::UnsupportedImport { importer, import: i, reason: r } if importer == "app/index.tsx" && i == import && r.contains(reason)),
            "{import}: {error}"
        );
    }
}

#[tokio::test]
async fn the_url_form_of_a_css_import_gives_the_hashed_url_of_the_file() {
    let dir = app_with(&[
        ("app/_layout.tsx", LAYOUT),
        ("app/index.tsx", "import href from './a.css?url'\nexport default function Page() { return href }\n"),
        ("app/a.css", ".marker-url { color: #000001 }"),
    ]);
    let built = build(&dir).await;
    // The file is copied as it is, it is no part of the stylesheet, and the page gets its URL.
    assert!(built.output.stylesheets.is_empty());
    let name = built.output.files.iter().find(|f| f.starts_with("assets/a-") && f.ends_with(".css")).expect("the copied file");
    assert_eq!(built.file(name), b".marker-url { color: #000001 }");
    assert!(String::from_utf8_lossy(&built.files.iter().find(|(n, _)| n.contains("route-index")).unwrap().1).contains(&format!("/{name}")));
}

// Targets and minify.

#[tokio::test]
async fn prefixes_follow_the_targets_and_minify_follows_the_build() {
    let source = ".marker-a {\n    user-select: none;\n    color: #010203;\n}\n";
    let dir = app_with(&[
        ("app/_layout.tsx", "import './a.css'\nexport default function Layout() { return null }\n"),
        ("app/index.tsx", PAGE),
        ("app/a.css", source),
    ]);
    let minified = try_build(&dir, true).await.unwrap().css();
    // Safari needs the prefix for `user-select`; the unprefixed form stays for the others.
    assert!(minified.contains("-webkit-user-select:none") && minified.contains("user-select:none"), "{minified}");
    assert!(!minified.contains('\n'), "{minified}");
    let plain = try_build(&dir, false).await.unwrap().css();
    assert!(plain.contains('\n') && plain.contains("color: #010203"), "{plain}");
    assert!(plain.contains("-webkit-user-select: none"), "{plain}");
}
