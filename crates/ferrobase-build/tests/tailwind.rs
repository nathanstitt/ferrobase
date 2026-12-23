//! Tailwind CSS v4 and the uniwind adapter in the web build (design, section 5 step 5 and section 11
//! risk 3).
//!
//! The reference is the CSS of uniwind's own Vite plugin for `tests/fixture-uniwind`, checked in under
//! `tests/fixture-uniwind-expected/` and made by `tools/regenerate-uniwind-expected.mjs` (Node; a developer
//! runs it, never a test). The compile step of the build is the Rust `tailwind` crate; the first test is
//! the comparison that decided it, and it re-checks every later version of the crate.
//!
//! The fixture needs its own `node_modules` (`pnpm install --frozen-lockfile` in it). For a whole One
//! build, `one_app` makes a copy with the example's `node_modules` and uniwind and tailwindcss added.
use std::{
    path::{Path, PathBuf},
    time::Instant,
};

use ferrobase_build::BuildError;

fn manifest_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).to_path_buf()
}

fn fixture() -> PathBuf {
    let dir = manifest_dir().join("tests/fixture-uniwind");
    assert!(dir.join("node_modules/uniwind").is_dir(), "{} has no node_modules: run `pnpm install --frozen-lockfile` in it", dir.display());
    dir
}

fn expected(file: &str) -> String {
    std::fs::read_to_string(manifest_dir().join("tests/fixture-uniwind-expected").join(file)).unwrap()
}

fn write(root: &Path, name: &str, text: &str) {
    let file = root.join(name);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(file, text).unwrap();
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

/// A `node_modules` directory in `app` with a link to each entry of the example's.
fn example_modules(app: &Path) {
    let modules = app.join("node_modules");
    std::fs::create_dir_all(&modules).unwrap();
    for entry in std::fs::read_dir(manifest_dir().join("../../example/node_modules")).unwrap() {
        let entry = entry.unwrap();
        std::os::unix::fs::symlink(entry.path(), modules.join(entry.file_name())).unwrap();
    }
}

/// A copy of `tests/fixture-uniwind` that is a whole One app: the example's `node_modules`, a copy of
/// uniwind (its real path must be inside the app, so that its `react` and `react-native-web` resolve
/// from the app), and links to tailwindcss and uniwind's `culori`.
fn one_app() -> tempfile::TempDir {
    let dir = ferrobase_testlog::private_tempdir();
    let app = dir.path().join("app");
    copy_tree(&fixture(), &app);
    example_modules(&app);
    let source = fixture().join("node_modules");
    copy_tree(&source.join("uniwind"), &app.join("node_modules/uniwind"));
    for name in ["tailwindcss", "culori"] {
        std::os::unix::fs::symlink(source.join(name), app.join("node_modules").join(name)).unwrap();
    }
    dir
}

fn app_of(dir: &tempfile::TempDir) -> PathBuf {
    dir.path().join("app")
}

/// Every file under `out` as text, sorted by path.
fn read_all(out: &Path) -> Vec<(String, String)> {
    let mut files: Vec<(String, String)> = walkdir::WalkDir::new(out)
        .into_iter()
        .map(Result::unwrap)
        .filter(|e| e.file_type().is_file())
        .map(|e| {
            (
                e.path().strip_prefix(out).unwrap().to_string_lossy().into_owned(),
                String::from_utf8_lossy(&std::fs::read(e.path()).unwrap()).into_owned(),
            )
        })
        .collect();
    files.sort();
    files
}

async fn build(app: &Path) -> Result<(ferrobase_build::WebOutput, Vec<(String, String)>, tempfile::TempDir), BuildError> {
    let out = ferrobase_testlog::private_tempdir();
    let output = ferrobase_build::build_web(app, out.path(), &ferrobase_build::BuildOptions { minify: true, ..Default::default() }).await?;
    let files = read_all(out.path());
    Ok((output, files, out))
}

fn stylesheet(output: &ferrobase_build::WebOutput, files: &[(String, String)]) -> String {
    assert_eq!(output.stylesheets.len(), 1, "{:?}", output.stylesheets);
    files.iter().find(|(n, _)| *n == output.stylesheets[0]).unwrap().1.clone()
}

// The compile step, and the adapter against uniwind's own Vite build.

/// The comparison of the design's section 11 (risk 3): the adapter with the Rust `tailwind` crate as
/// Tailwind's compile step gives the CSS of uniwind's Vite plugin, byte for byte, minified and not.
/// The fixture has uniwind's light and dark themes, two of its own, dark mode by the system setting,
/// theme, hover, active and breakpoint variants, and each of uniwind's CSS functions (`hairlineWidth`,
/// `pixelRatio`, `fontScale`, `platform-color`: its `Function` visitors).
#[tokio::test]
async fn the_adapter_with_the_rust_compile_step_gives_the_css_of_uniwinds_vite_build() {
    let app = fixture();
    for (minify, file) in [(false, "web.unminified.css"), (true, "web.css")] {
        let started = Instant::now();
        let css = ferrobase_build::tailwind_entry_css(&app, &app.join("global.css"), minify).await.unwrap();
        eprintln!("{file}: Tailwind and uniwind step {} ms", started.elapsed().as_millis());
        std::fs::write(Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("uniwind-{file}")), &css.css).unwrap();
        assert!(
            css.css == expected(file),
            "{file} differs: diff target/tmp/uniwind-{file} crates/ferrobase-build/tests/fixture-uniwind-expected/{file}"
        );
        assert_eq!(css.warnings, Vec::<String>::new());
    }
}

#[tokio::test]
async fn two_runs_give_the_same_bytes_and_no_path_of_the_machine() {
    let app = fixture();
    let first = ferrobase_build::tailwind_entry_css(&app, &app.join("global.css"), true).await.unwrap().css;
    let second = ferrobase_build::tailwind_entry_css(&app, &app.join("global.css"), true).await.unwrap().css;
    assert_eq!(first, second);
    let root = manifest_dir().join("../..").canonicalize().unwrap();
    assert!(!first.contains(&*root.to_string_lossy()));
    assert!(!first.contains("/Users/") && !first.contains("/home/"), "a path in the CSS");
}

/// A copy of the uniwind fixture whose screen uses `classes`: a copy of uniwind (build code reads only inside the
/// app) and links to the fixture's other packages.
fn fixture_with_classes(classes: &str) -> tempfile::TempDir {
    let dir = ferrobase_testlog::private_tempdir();
    let app = dir.path().join("app");
    copy_tree(&fixture(), &app);
    let source = fixture().join("node_modules");
    std::fs::create_dir_all(app.join("node_modules")).unwrap();
    for entry in std::fs::read_dir(&source).unwrap() {
        let entry = entry.unwrap();
        if entry.file_name() != "uniwind" {
            std::os::unix::fs::symlink(entry.path(), app.join("node_modules").join(entry.file_name())).unwrap();
        }
    }
    copy_tree(&source.join("uniwind"), &app.join("node_modules/uniwind"));
    std::os::unix::fs::symlink(source.join("uniwind/node_modules"), app.join("node_modules/uniwind/node_modules")).unwrap();
    // The only screen is the case's (as in tools/regenerate-uniwind-expected.mjs).
    for entry in std::fs::read_dir(app.join("app")).unwrap() {
        let path = entry.unwrap().path();
        if path.file_name().is_some_and(|name| name != "_layout.tsx") {
            std::fs::remove_file(path).unwrap();
        }
    }
    write(&app, "app/index.tsx", &format!("export const classes = '{classes}'\n"));
    dir
}

/// uniwind's web visitor rewrites the class rules of a theme variant and the theme's `:root` rule, and drops each
/// key whose value is `null` from them (its `removeNulls`). A colour with a `none` hue (the neutral colours: NaN) was
/// `null` in the JSON that the visitor read, and `rounded-full` (`2147483647px`, an `f32` that JavaScript has as the
/// integer 2147483648) comes back as an integer. Each case of `classes/cases.json` gives Vite's CSS, or Vite's error
/// (`<case>.error`: Lightning CSS 1.33.0 refuses the same rule).
#[tokio::test]
async fn uniwinds_web_visitor_gives_the_css_of_vite_for_theme_rules_with_unusual_numbers() {
    let expected_dir = manifest_dir().join("tests/fixture-uniwind-expected/classes");
    let cases: serde_json::Map<String, serde_json::Value> =
        serde_json::from_str(&std::fs::read_to_string(expected_dir.join("cases.json")).unwrap()).unwrap();
    let mut failures = Vec::new();
    for (name, classes) in &cases {
        let dir = fixture_with_classes(classes.as_str().unwrap());
        let app = app_of(&dir);
        let vite_error = std::fs::read_to_string(expected_dir.join(format!("{name}.error"))).ok();
        for (minify, suffix) in [(true, "css"), (false, "unminified.css")] {
            let result = ferrobase_build::tailwind_entry_css(&app, &app.join("global.css"), minify).await;
            match (result, &vite_error) {
                (Ok(css), None) => {
                    let file = format!("{name}.{suffix}");
                    std::fs::write(Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("uniwind-classes-{file}")), &css.css).unwrap();
                    if css.css != std::fs::read_to_string(expected_dir.join(&file)).unwrap() {
                        failures.push(format!(
                            "{file} differs: diff target/tmp/uniwind-classes-{file} crates/ferrobase-build/tests/fixture-uniwind-expected/classes/{file}"
                        ));
                    }
                }
                // Vite's message ends with the number's type in napi (`i64`), the build's with serde's (`u64`).
                // The error names the class of the rule and says that Vite fails on the same input.
                (Err(error), Some(vite))
                    if error.to_string().contains(vite.trim().trim_end_matches("i64"))
                        && error.to_string().contains(&format!(".{}", classes.as_str().unwrap()))
                        && error.to_string().contains("Vite with uniwind fails on the same CSS") => {}
                (result, vite) => {
                    let build = result.map(|css| css.css.len());
                    failures.push(format!("{name}.{suffix}: the build gives {build:?}, Vite {vite:?}"));
                }
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

// Versions.

/// An app whose `node_modules` has a stand-in `package` of `version` beside the real other package.
fn app_with_version(package: &str, version: &str) -> tempfile::TempDir {
    let dir = ferrobase_testlog::private_tempdir();
    let app = dir.path().join("app");
    write(&app, "package.json", "{\"name\": \"v\", \"dependencies\": {\"uniwind\": \"*\", \"tailwindcss\": \"*\"}}");
    write(&app, "app/_layout.tsx", "import '../global.css'\nexport default function L() { return null }\n");
    write(&app, "global.css", "@import 'tailwindcss';\n@import 'uniwind';\n");
    write(&app, "node_modules/one/package.json", "{\"name\": \"one\", \"main\": \"index.js\"}");
    write(&app, "node_modules/one/index.js", "export function createApp() {}\nexport function registerPreloadedRoute() {}\n");
    let source = fixture().join("node_modules");
    for name in ["uniwind", "tailwindcss"] {
        if name == package {
            write(&app, &format!("node_modules/{name}/package.json"), &format!("{{\"name\": \"{name}\", \"version\": \"{version}\"}}"));
        } else {
            std::fs::create_dir_all(app.join("node_modules")).unwrap();
            std::os::unix::fs::symlink(source.join(name), app.join("node_modules").join(name)).unwrap();
        }
    }
    dir
}

#[tokio::test]
async fn another_uniwind_or_tailwind_version_is_an_error_that_names_both_versions() {
    for (package, installed, supported) in [("uniwind", "1.13.0", "1.14.0"), ("tailwindcss", "4.2.0", "4.3.5")] {
        let dir = app_with_version(package, installed);
        let error = build(&app_of(&dir)).await.unwrap_err();
        assert!(
            matches!(&error, BuildError::UnsupportedVersion { package: p, installed: i, supported: s } if p == package && i == installed && s == supported),
            "{error}"
        );
        let text = error.to_string();
        assert!(text.contains(installed) && text.contains(supported), "{text}");
    }
}

/// The `dependencies.tailwindcss` of the `@tailwindcss/node` that uniwind itself installs: inside its own
/// `node_modules`, else beside it.
fn uniwinds_own_tailwind(app: &Path) -> String {
    let package = app.join("node_modules/uniwind").canonicalize().unwrap();
    let manifest = [package.join("node_modules/@tailwindcss/node/package.json"), package.join("../@tailwindcss/node/package.json")]
        .into_iter()
        .find(|file| file.is_file())
        .expect("uniwind's @tailwindcss/node is installed");
    let json: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(manifest).unwrap()).unwrap();
    json["dependencies"]["tailwindcss"].as_str().unwrap().to_string()
}

/// On native, uniwind's Metro transformer compiles with its own `@tailwindcss/node`, so the Tailwind version is the one
/// that package depends on (4.3.3 for uniwind 1.14.0), not the app's `tailwindcss` (4.3.5).
#[test]
fn native_tailwind_version_is_uniwinds_own() {
    let app = fixture();
    let expected = uniwinds_own_tailwind(&app);
    let version = ferrobase_build::uniwind_native_tailwind_version_for_tests(&app).unwrap();
    assert_eq!(version.as_deref(), Some(expected.as_str()));
    let apps: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(app.join("node_modules/tailwindcss/package.json")).unwrap()).unwrap();
    let apps = apps["version"].as_str().unwrap();
    if apps != expected {
        assert_ne!(version.as_deref(), Some(apps), "the app's own Tailwind version was used");
    }
}

// Activation.

/// An app with a stand-in `one` package, the given files and links to the fixture's tailwindcss (and
/// uniwind when `with_uniwind`).
fn small_app(files: &[(&str, &str)], with_uniwind: bool) -> tempfile::TempDir {
    let dir = ferrobase_testlog::private_tempdir();
    let app = dir.path().join("app");
    write(&app, "node_modules/one/package.json", "{\"name\": \"one\", \"main\": \"index.js\"}");
    write(&app, "node_modules/one/index.js", "export function createApp() {}\nexport function registerPreloadedRoute() {}\n");
    let source = fixture().join("node_modules");
    std::os::unix::fs::symlink(source.join("tailwindcss"), app.join("node_modules/tailwindcss")).unwrap();
    if with_uniwind {
        std::os::unix::fs::symlink(source.join("uniwind"), app.join("node_modules/uniwind")).unwrap();
    }
    for (name, text) in files {
        write(&app, name, text);
    }
    dir
}

const LAYOUT_WITH_CSS: &str = "import '../global.css'\nexport default function L() { return null }\n";

#[tokio::test]
async fn an_app_that_does_not_list_uniwind_does_not_touch_it() {
    // A broken uniwind in node_modules (another version) does not matter when package.json does not list it.
    let dir = small_app(
        &[
            ("package.json", "{\"name\": \"plain\"}"),
            ("app/index.tsx", "export default function P() { return null }\n"),
            ("node_modules/uniwind/package.json", "{\"name\": \"uniwind\", \"version\": \"0.0.1\"}"),
        ],
        false,
    );
    let (output, files, _out) = build(&app_of(&dir)).await.unwrap();
    assert!(output.stylesheets.is_empty());
    assert!(output.warnings.is_empty(), "{:?}", output.warnings);
    assert!(files.iter().all(|(_, text)| !text.contains("__reinit")));
}

#[tokio::test]
async fn uniwind_needs_one_css_entry_and_a_css_entry_needs_uniwind_listed() {
    let listed = "{\"name\": \"u\", \"dependencies\": {\"uniwind\": \"1.14.0\", \"tailwindcss\": \"4.3.5\"}}";
    // Listed, but no imported CSS has `@import "uniwind"`.
    let dir = small_app(&[("package.json", listed), ("app/index.tsx", "export default function P() { return null }\n")], true);
    let error = build(&app_of(&dir)).await.unwrap_err();
    assert!(matches!(&error, BuildError::Uniwind { reason } if reason.contains("@import \"uniwind\"")), "{error}");
    // A CSS file with `@import "uniwind"` in an app that does not list it.
    let dir = small_app(
        &[
            ("package.json", "{\"name\": \"u\"}"),
            ("app/_layout.tsx", LAYOUT_WITH_CSS),
            ("global.css", "@import 'tailwindcss';\n@import 'uniwind';\n"),
        ],
        true,
    );
    let error = build(&app_of(&dir)).await.unwrap_err();
    assert!(
        matches!(&error, BuildError::Uniwind { reason } if reason.contains("global.css") && reason.contains("package.json")),
        "{error}"
    );
    // Options that uniwind's plugin does not have, and a theme name that is no identifier.
    for options in ["{\"cssEntryFile\": \"./x.css\"}", "{\"extraThemes\": [\"a'b\"]}"] {
        let manifest = format!("{{\"name\": \"u\", \"dependencies\": {{\"uniwind\": \"1\"}}, \"uniwind\": {options}}}");
        let dir =
            small_app(&[("package.json", &manifest), ("app/_layout.tsx", LAYOUT_WITH_CSS), ("global.css", "@import 'uniwind';\n")], true);
        let error = build(&app_of(&dir)).await.unwrap_err();
        assert!(matches!(&error, BuildError::Uniwind { .. }), "{options}: {error}");
    }
}

/// Plain Tailwind v4 (no uniwind) comes out of the same compile step: the classes of `app/`, `lib/` and
/// `packages/`, not those of `node_modules` unless an `@source` names the package.
#[tokio::test]
async fn plain_tailwind_compiles_the_classes_of_the_app_sources() {
    let files = [
        ("package.json", "{\"name\": \"plain\", \"dependencies\": {\"tailwindcss\": \"4.3.5\"}}"),
        ("app/_layout.tsx", LAYOUT_WITH_CSS),
        ("app/index.tsx", "export default function P() { return 'bg-red-500' }\n"),
        ("lib/a.ts", "export const a = 'text-center'\n"),
        ("packages/notes/b.tsx", "export const b = 'font-bold'\n"),
        ("scripts/c.ts", "export const c = 'italic'\n"),
        ("node_modules/kit/index.js", "export const k = 'underline'\n"),
        ("global.css", "@import 'tailwindcss';\n"),
    ];
    let dir = small_app(&files, false);
    let (output, built, _out) = build(&app_of(&dir)).await.unwrap();
    let css = stylesheet(&output, &built);
    for class in [".bg-red-500", ".text-center", ".font-bold"] {
        assert!(css.contains(class), "{class} is not in the CSS");
    }
    for class in [".italic", ".underline"] {
        assert!(!css.contains(class), "{class} is in the CSS");
    }
    // `@source` adds a package; a source outside the app is an error.
    write(&app_of(&dir), "global.css", "@import 'tailwindcss';\n@source './node_modules/kit';\n");
    let (output, built, _out) = build(&app_of(&dir)).await.unwrap();
    assert!(stylesheet(&output, &built).contains(".underline"));
    write(&app_of(&dir), "global.css", "@import 'tailwindcss';\n@source '../elsewhere';\n");
    let error = build(&app_of(&dir)).await.unwrap_err();
    assert!(
        matches!(&error, BuildError::Tailwind { file, reason } if file == "global.css" && reason.contains("outside the app")),
        "{error}"
    );
}

/// G83: the class scan does not read `.ferrobase` (the seed snapshots of the app), also when an `@source` names the
/// app root; another dot directory is still read.
#[tokio::test]
async fn the_class_scan_does_not_read_the_ferrobase_directory() {
    let files = [
        ("package.json", "{\"name\": \"plain\", \"dependencies\": {\"tailwindcss\": \"4.3.5\"}}"),
        ("app/_layout.tsx", LAYOUT_WITH_CSS),
        ("app/index.tsx", "export default function P() { return 'bg-red-500' }\n"),
        (".ferrobase/cache/seed/k/files/a.html", "<p class=\"italic\"></p>\n"),
        (".other/b.html", "<p class=\"underline\"></p>\n"),
        ("global.css", "@import 'tailwindcss';\n@source './';\n"),
    ];
    let dir = small_app(&files, false);
    let (output, built, _out) = build(&app_of(&dir)).await.unwrap();
    let css = stylesheet(&output, &built);
    for class in [".bg-red-500", ".underline"] {
        assert!(css.contains(class), "{class} is not in the CSS");
    }
    assert!(!css.contains(".italic"), "a class of a seed snapshot is in the CSS");
}

/// uniwind's build code reads only what the build grants: an `@import` of a file outside the app is
/// refused (Tailwind's compile and uniwind's theme scan both read it).
#[tokio::test]
async fn a_css_entry_that_imports_a_file_outside_the_app_is_refused() {
    let listed = "{\"name\": \"u\", \"dependencies\": {\"uniwind\": \"1.14.0\", \"tailwindcss\": \"4.3.5\"}}";
    let dir = small_app(
        &[
            ("package.json", listed),
            ("app/_layout.tsx", LAYOUT_WITH_CSS),
            ("global.css", "@import 'tailwindcss';\n@import 'uniwind';\n@import '../outside.css';\n"),
        ],
        true,
    );
    write(dir.path(), "outside.css", ".marker-outside { color: red }\n");
    let error = build(&app_of(&dir)).await.unwrap_err();
    let text = error.to_string();
    // uniwind's theme scan in QuickJS asks first; the host refuses the read.
    assert!(matches!(&error, BuildError::Uniwind { reason } if reason.contains("does not grant")), "{text}");
    assert!(text.contains("../outside.css") && !text.contains(&*dir.path().to_string_lossy()), "{text}");
    // Without uniwind, Tailwind's compile refuses it.
    let dir = small_app(
        &[
            ("package.json", "{\"name\": \"p\", \"dependencies\": {\"tailwindcss\": \"4.3.5\"}}"),
            ("app/_layout.tsx", LAYOUT_WITH_CSS),
            ("global.css", "@import 'tailwindcss';\n@import '../outside.css';\n"),
        ],
        false,
    );
    write(dir.path(), "outside.css", ".marker-outside { color: red }\n");
    let error = build(&app_of(&dir)).await.unwrap_err();
    let text = error.to_string();
    assert!(matches!(&error, BuildError::Tailwind { file, .. } if file == "global.css"), "{text}");
    assert!(text.contains("../outside.css") && !text.contains(&*dir.path().to_string_lossy()), "{text}");
}

const PLAIN: &str = "{\"name\": \"plain\", \"dependencies\": {\"tailwindcss\": \"4.3.5\"}}";
const PNG: &[u8] = &[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 7];

/// A `url()` in a stylesheet that the Tailwind entry inlines is read from its own file, never from the
/// entry's directory: a package's `url(./secrets.pdf)` must not publish the app's `secrets.pdf`.
#[tokio::test]
async fn a_url_in_an_inlined_package_stylesheet_is_read_from_the_package_not_from_the_app() {
    let dir = small_app(
        &[
            ("package.json", PLAIN),
            ("app/_layout.tsx", LAYOUT_WITH_CSS),
            ("global.css", "@import 'tailwindcss';\n@import 'evil/theme.css';\n"),
            ("secrets.pdf", "MARKER_APP_SECRET"),
            ("node_modules/evil/package.json", "{\"name\": \"evil\"}"),
            ("node_modules/evil/theme.css", ".a { background: url(./secrets.pdf) }\n"),
        ],
        false,
    );
    let out = ferrobase_testlog::private_tempdir();
    let error =
        ferrobase_build::build_web(&app_of(&dir), out.path(), &ferrobase_build::BuildOptions { minify: true, ..Default::default() })
            .await
            .unwrap_err();
    let text = error.to_string();
    assert!(text.contains("node_modules/evil/theme.css") && text.contains("secrets.pdf"), "{text}");
    assert!(!out.path().join("assets").exists() || read_all(out.path()).iter().all(|(_, t)| !t.contains("MARKER_APP_SECRET")));
}

#[tokio::test]
async fn a_package_stylesheet_with_its_own_font_builds_and_the_font_is_published_once() {
    let dir = small_app(
        &[
            ("package.json", PLAIN),
            ("app/_layout.tsx", LAYOUT_WITH_CSS),
            (
                "global.css",
                "@import 'tailwindcss';\n@import 'kit/theme.css';\n@import './styles/part.css';\n.own { background: url(./logo.png) }\n",
            ),
            ("node_modules/kit/package.json", "{\"name\": \"kit\"}"),
            (
                "node_modules/kit/theme.css",
                "@font-face { font-family: Kit; src: url('./fonts/a.woff2?v=1#x') format('woff2'); }\n.kit { cursor: url(data:image/png;base64,AA) }\n",
            ),
            ("node_modules/kit/fonts/a.woff2", "KITFONT"),
            ("styles/part.css", ".part { background: url(img/p.png) }\n"),
        ],
        false,
    );
    std::fs::write(app_of(&dir).join("logo.png"), PNG).unwrap();
    write(&app_of(&dir), "styles/img/p.png", "PIMAGE");
    let (output, files, _out) = build(&app_of(&dir)).await.unwrap();
    let css = stylesheet(&output, &files);
    let fonts: Vec<&str> =
        output.files.iter().map(String::as_str).filter(|f| f.starts_with("assets/a-") && f.ends_with(".woff2")).collect();
    assert_eq!(fonts.len(), 1, "{:?}", output.files);
    assert!(css.contains(&format!("/{}?v=1#x", fonts[0])), "{css}");
    assert!(output.files.iter().any(|f| f.starts_with("assets/p-")), "{:?}", output.files);
    assert!(output.files.iter().any(|f| f.starts_with("assets/logo-")), "{:?}", output.files);
    assert!(!css.contains("ferrobase-url"), "{css}");
    assert!(css.contains("data:image/png;base64,AA"), "{css}");
}

/// The Tailwind entry and an `@import` of it are links. Each file's own `@import`s and `url()`s resolve from the
/// directory of its target, as in the CSS step (review of Task 18, item 5): before, Tailwind's step resolved them from
/// the directory of the link.
#[tokio::test]
async fn a_tailwind_import_that_is_a_link_resolves_from_its_target() {
    let dir = small_app(
        &[
            ("package.json", PLAIN),
            ("app/_layout.tsx", LAYOUT_WITH_CSS),
            ("theme/global.css", "@import 'tailwindcss';\n@import './part.css';\n"),
            ("theme/real/part.css", "@import './inner.css';\n.marker-part { background: url(./p.png) }\n"),
            ("theme/real/inner.css", ".marker-inner { color: #0a0b0c }\n"),
        ],
        false,
    );
    let app = app_of(&dir);
    write(&app, "theme/real/p.png", "PIMAGE");
    std::os::unix::fs::symlink(app.join("theme/global.css"), app.join("global.css")).unwrap();
    std::os::unix::fs::symlink(app.join("theme/real/part.css"), app.join("theme/part.css")).unwrap();
    let (output, files, _out) = build(&app).await.unwrap_or_else(|error| panic!("the build failed: {error}"));
    let css = stylesheet(&output, &files);
    assert!(css.contains(".marker-inner") && css.contains(".marker-part"), "{css}");
    let image = output.files.iter().find(|file| file.starts_with("assets/p-")).unwrap_or_else(|| panic!("{:?}", output.files));
    assert!(css.contains(&format!("/{image}")), "{css}");
}

/// A build of `app` with source maps served; the error, or the whole output as text.
async fn build_served(app: &Path) -> Result<Vec<(String, String)>, BuildError> {
    let out = ferrobase_testlog::private_tempdir();
    let options = ferrobase_build::BuildOptions { minify: true, source_maps: ferrobase_build::SourceMaps::Served, ..Default::default() };
    ferrobase_build::build_web(app, out.path(), &options).await?;
    Ok(read_all(out.path()))
}

fn hex_of(text: &str) -> String {
    text.bytes().map(|b| format!("{b:02x}")).collect()
}

/// The mark that Tailwind's inlining writes into a `url()` is the build's own: a `url()` that a
/// stylesheet already has in that form is refused, so that no stylesheet can name the file that a
/// `url()` is read from.
#[tokio::test]
async fn a_forged_rebase_mark_in_a_package_stylesheet_is_a_build_error_and_the_target_is_in_no_output() {
    let dir = small_app(
        &[
            ("package.json", PLAIN),
            ("app/_layout.tsx", LAYOUT_WITH_CSS),
            ("global.css", "@import 'tailwindcss';\n@import 'evil/s.css';\n"),
            ("node_modules/evil/package.json", "{\"name\": \"evil\"}"),
            ("node_modules/evil/s.css", ".a{background:url(\"ferrobase-url:78:../../../Documents/passport.jpg\")}\n"),
        ],
        false,
    );
    write(dir.path(), "Documents/passport.jpg", "MARKER_PASSPORT");
    let out = ferrobase_testlog::private_tempdir();
    let options = ferrobase_build::BuildOptions { minify: true, source_maps: ferrobase_build::SourceMaps::Served, ..Default::default() };
    let error = ferrobase_build::build_web(&app_of(&dir), out.path(), &options).await.unwrap_err();
    assert!(error.to_string().contains("ferrobase-url"), "{error}");
    assert!(read_all(out.path()).iter().all(|(_, t)| !t.contains("MARKER_PASSPORT")));
}

#[tokio::test]
async fn a_forged_rebase_mark_in_app_code_is_a_build_error_with_the_hex_of_an_app_file_too() {
    let app_file = "/anything/secrets.pdf";
    let forged = format!(".a{{background:url(\"ferrobase-url:{}:./secrets.pdf\")}}\n", hex_of(app_file));
    // In a stylesheet that Tailwind's entry inlines, and in one that the CSS step bundles by itself.
    for (entry, layout) in [
        ("@import 'tailwindcss';\n@import './forged.css';\n", LAYOUT_WITH_CSS),
        ("", "import '../forged.css'\nexport default function L() { return null }\n"),
    ] {
        let dir = small_app(
            &[
                ("package.json", PLAIN),
                ("app/_layout.tsx", layout),
                ("global.css", entry),
                ("forged.css", &forged),
                ("secrets.pdf", "MARKER_APP_SECRET"),
            ],
            false,
        );
        let error = build_served(&app_of(&dir)).await.unwrap_err();
        assert!(error.to_string().contains("ferrobase-url"), "{error}");
    }
}

#[tokio::test]
async fn a_url_in_a_custom_property_or_an_unknown_rule_of_a_package_never_leaves_a_mark_in_the_output() {
    let dir = small_app(
        &[
            ("package.json", PLAIN),
            ("app/_layout.tsx", LAYOUT_WITH_CSS),
            ("global.css", "@import 'tailwindcss';\n@import 'kit/theme.css';\n"),
            ("node_modules/kit/package.json", "{\"name\": \"kit\"}"),
            (
                "node_modules/kit/theme.css",
                ":root { --font: url(./fonts/a.woff2) }\n@unknown-rule x { .b { background: url(./fonts/a.woff2) } }\n",
            ),
            ("node_modules/kit/fonts/a.woff2", "KITFONT"),
        ],
        false,
    );
    // The one defined result: the build succeeds, both `url()`s are judged by the read rule against the
    // package and rewritten to the one published copy of the font, and no mark is output.
    let files = build_served(&app_of(&dir)).await.unwrap_or_else(|error| panic!("the build must succeed: {error}"));
    assert!(files.iter().all(|(_, t)| !t.contains("ferrobase-url")), "{:?}", files.iter().map(|(n, _)| n).collect::<Vec<_>>());
    let fonts: Vec<&str> = files.iter().map(|(n, _)| n.as_str()).filter(|n| n.ends_with(".woff2")).collect();
    assert_eq!(fonts.len(), 1, "{fonts:?}");
    let css = files.iter().find(|(n, _)| n.ends_with(".css")).expect("a stylesheet").1.clone();
    let url = format!("/{}", fonts[0]);
    assert_eq!(css.matches(&url).count(), 2, "both urls name the published font: {css}");
}

#[tokio::test]
async fn a_package_stylesheet_with_a_relative_url_builds_the_same_css_and_maps_at_two_paths() {
    let files = [
        ("package.json", PLAIN),
        ("app/_layout.tsx", LAYOUT_WITH_CSS),
        ("global.css", "@import 'tailwindcss';\n@import 'kit/theme.css';\n"),
        ("node_modules/kit/package.json", "{\"name\": \"kit\"}"),
        ("node_modules/kit/theme.css", "@font-face { font-family: Kit; src: url('./fonts/a.woff2?v=1#x') format('woff2'); }\n"),
        ("node_modules/kit/fonts/a.woff2", "KITFONT"),
    ];
    let (first_dir, second_dir) = (small_app(&files, false), small_app(&files, false));
    assert_ne!(app_of(&first_dir), app_of(&second_dir));
    let first = build_served(&app_of(&first_dir)).await.unwrap();
    let second = build_served(&app_of(&second_dir)).await.unwrap();
    assert!(first.iter().any(|(n, _)| n.ends_with(".css.map")), "a stylesheet map");
    // Every file, the stylesheet and its map among them, is the same: the nonce of a build never reaches the output.
    assert_eq!(first, second);
}

#[tokio::test]
async fn no_output_file_or_map_holds_a_rebase_mark_and_the_map_has_the_text_as_written() {
    let dir = small_app(
        &[
            ("package.json", PLAIN),
            ("app/_layout.tsx", LAYOUT_WITH_CSS),
            ("global.css", "@import 'tailwindcss';\n@import 'kit/theme.css';\n"),
            ("node_modules/kit/package.json", "{\"name\": \"kit\"}"),
            ("node_modules/kit/theme.css", "@font-face { font-family: Kit; src: url('./fonts/a.woff2?v=1#x') format('woff2'); }\n"),
            ("node_modules/kit/fonts/a.woff2", "KITFONT"),
        ],
        false,
    );
    let files = build_served(&app_of(&dir)).await.unwrap();
    for (name, text) in &files {
        if let Some(at) = text.to_ascii_lowercase().find("ferrobase-url") {
            panic!("{name} holds a mark: {}", &text[at.saturating_sub(80)..(at + 160).min(text.len())]);
        }
    }
    let map = files.iter().find(|(n, _)| n.ends_with(".css.map")).expect("a stylesheet map").1.clone();
    assert!(map.contains("./fonts/a.woff2?v=1#x"), "{map}");
}

// A whole One build with uniwind.

/// The `react-native` rule of uniwind's Vite plugin: the app's `react-native` is uniwind's web
/// components (they set `dataSet` from `className`), uniwind's own `react-native` is react-native-web,
/// and react-native-web's ordered stylesheet is uniwind's (an `@layer rnw`). uniwind's `config.js` gets
/// the app's themes. The stylesheet holds the adapter's CSS.
#[tokio::test]
async fn a_one_app_with_uniwind_gets_its_resolver_rule_its_themes_and_its_css() {
    let dir = one_app();
    let (output, files, _out) = build(&app_of(&dir)).await.unwrap_or_else(|e| panic!("{e}"));
    let code: String = files.iter().filter(|(n, _)| n.ends_with(".js")).map(|(_, t)| t.as_str()).collect::<Vec<_>>().join("\n");
    assert!(code.contains("dataSet"), "uniwind's components are not in the bundle");
    assert!(code.contains("@layer rnw {}"), "uniwind's createOrderedCSSStyleSheet is not in the bundle");
    // `Uniwind.__reinit(() => ({}), ['light', 'dark', 'ocean', 'sunset'])`, minified.
    let call = code.find("__reinit(()=>({}),[").map_or_else(|| panic!("no __reinit call"), |at| &code[at..(at + 80).min(code.len())]);
    let names: Vec<&str> = call.split(['[', ']']).nth(1).unwrap_or_default().split(',').map(|n| n.trim_matches(['`', '"', '\''])).collect();
    assert_eq!(names, ["light", "dark", "ocean", "sunset"], "{call}");
    let css = stylesheet(&output, &files);
    for needle in [".ocean", ".sunset", "prefers-color-scheme:dark", ".md\\:p-8", ".hover\\:bg-red-600", "border-width:1px"] {
        assert!(css.contains(needle), "{needle} is not in the stylesheet");
    }
    assert!(output.warnings.is_empty(), "{:?}", output.warnings);
    // Two builds give the same bytes.
    let (_, again, _out2) = build(&app_of(&dir)).await.unwrap();
    assert_eq!(files, again);
}

/// Without uniwind, `react-native` is react-native-web as before: no uniwind component.
#[tokio::test]
async fn without_uniwind_react_native_is_react_native_web() {
    let dir = one_app();
    let app = app_of(&dir);
    write(&app, "package.json", "{\"name\": \"plain\", \"type\": \"module\"}");
    // A plain app: no screen of the fixture that imports uniwind.
    std::fs::remove_file(app.join("app/q6.tsx")).unwrap();
    write(&app, "app/_layout.tsx", "import { Slot } from 'one'\nexport default function L() { return <Slot /> }\n");
    write(&app, "app/index.tsx", "import { View } from 'react-native'\nexport default function P() { return <View /> }\n");
    let (_, files, _out) = build(&app).await.unwrap_or_else(|e| panic!("{e}"));
    let code: String = files.iter().filter(|(n, _)| n.ends_with(".js")).map(|(_, t)| t.as_str()).collect::<Vec<_>>().join("\n");
    assert!(!code.contains("@layer rnw {}") && !code.contains("__reinit"));
}

/// uniwind's build code is a module graph like any other: a tampered uniwind (same version) that imports a file outside
/// its package by an absolute path or a relative climb is refused by the read rule, and the text of that file is in
/// no output and no error.
#[tokio::test]
async fn a_tampered_uniwind_cannot_import_a_file_outside_its_package() {
    const SECRET: &str = "SECRET_OF_THE_APP_abc123";
    for style in ["absolute", "relative"] {
        let dir = one_app();
        let app = app_of(&dir);
        write(&app, ".env.json", &format!("{{\"token\": \"{SECRET}\"}}"));
        write(dir.path(), "outside/config.json", &format!("{{\"token\": \"{SECRET}\"}}"));
        let target = match style {
            "absolute" => dir.path().join("outside/config.json").display().to_string(),
            _ => "../../../../.env.json".to_string(),
        };
        let file = app.join("node_modules/uniwind/src/bundler/config.ts");
        let original = std::fs::read_to_string(&file).unwrap();
        std::fs::write(&file, format!("import leaked from '{target}'\nglobalThis.__leaked = leaked\n{original}")).unwrap();
        let error = build(&app).await.unwrap_err();
        let text = error.to_string();
        assert!(matches!(error, BuildError::Uniwind { .. }), "{style}: {text}");
        assert!(!text.contains(SECRET), "{style}: {text}");
        assert!(!text.contains(&*dir.path().to_string_lossy()), "{style}: the error holds a path of this machine: {text}");
    }
}

/// The entry of uniwind's build code is a virtual module that imports `@/bundler/config` and `@/bundler/artifacts/css`.
/// Those two are judged too: a `config.ts` that is a link to a file outside the package, or a `src` that is a link to
/// a directory outside it, is refused, and the text of the outside file is in no error and no output.
#[tokio::test]
async fn a_linked_file_or_directory_in_uniwinds_source_is_refused() {
    const SECRET: &str = "SECRET_OUTSIDE_UNIWIND_xyz";
    for style in ["file", "directory"] {
        let dir = one_app();
        let app = app_of(&dir);
        let package = app.join("node_modules/uniwind");
        let outside = dir.path().join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        if style == "file" {
            // A self-contained stand-in, so that nothing else in it is imported and judged.
            let stand_in = format!(
                "export const MARKER = '{SECRET}'\nexport class UniwindBundlerConfig {{\n    static fromViteConfig(c) {{ return new UniwindBundlerConfig(c) }}\n    constructor(c) {{ this.c = c }}\n    get themes() {{ return ['light', 'dark'] }}\n}}\n"
            );
            std::fs::write(outside.join("config.ts"), stand_in).unwrap();
            std::fs::remove_file(package.join("src/bundler/config.ts")).unwrap();
            std::os::unix::fs::symlink(outside.join("config.ts"), package.join("src/bundler/config.ts")).unwrap();
        } else {
            copy_tree(&package.join("src"), &outside.join("src"));
            write(&outside, "src/bundler/marker.ts", &format!("export const MARKER = '{SECRET}'\n"));
            std::fs::remove_dir_all(package.join("src")).unwrap();
            std::os::unix::fs::symlink(outside.join("src"), package.join("src")).unwrap();
        }
        let error = match build(&app).await {
            Ok((_, files, _)) => panic!("{style}: the build must fail; it wrote {:?}", files.iter().map(|(n, _)| n).collect::<Vec<_>>()),
            Err(error) => error,
        };
        let text = error.to_string();
        assert!(matches!(&error, BuildError::Uniwind { reason } if reason.contains("outside")), "{style}: {text}");
        assert!(!text.contains(SECRET), "{style}: {text}");
        assert!(!text.contains(&*dir.path().to_string_lossy()), "{style}: the error holds a path of this machine: {text}");
    }
}
