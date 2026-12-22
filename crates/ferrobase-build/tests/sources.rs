//! One rule for every byte that the web build copies or inlines from a file (an asset import, `?url`,
//! `.json` and `.txt` modules, a CSS `@import`, a CSS `url()` target): the canonical path must be inside
//! the app (not under `node_modules`) for app code, and inside the package root of the importing file
//! for a package file, or inside the root of the package that a package specifier names. Each refused
//! case is a build error that names the importer and the refused path with no path of this machine, and
//! no output file holds the secret.
use std::path::Path;

use ferrobase_build::BuildError;

const SECRET: &str = "MARKER_SECRET_BYTES";
const LAYOUT: &str = "export default function Layout() { return null }\n";
const PNG: &[u8] = &[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 7];

fn write(root: &Path, name: &str, bytes: impl AsRef<[u8]>) {
    let file = root.join(name);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(file, bytes).unwrap();
}

/// A temporary directory with the app in `app-dir/` (a stand-in `one` package), secrets beside it in
/// `outside/`, and a secret inside the app at its root (`app-secret.json`, `secrets.pdf`, `.env`).
fn app_with(files: &[(&str, &str)]) -> tempfile::TempDir {
    let dir = ferrobase_testlog::private_tempdir();
    let app = dir.path().join("app-dir");
    write(&app, "package.json", "{\"name\": \"guarded\"}");
    write(&app, "node_modules/one/package.json", "{\"name\": \"one\", \"main\": \"index.js\"}");
    write(&app, "node_modules/one/index.js", "export function createApp() {}\nexport function registerPreloadedRoute() {}\n");
    write(&app, "app/_layout.tsx", LAYOUT);
    write(&app, "app-secret.json", format!("{{\"k\": \"{SECRET}\"}}"));
    write(&app, "secrets.pdf", SECRET);
    write(&app, ".env", format!("TOKEN={SECRET}"));
    write(dir.path(), "outside/secret.pdf", SECRET);
    write(dir.path(), "outside/secret.png", SECRET);
    write(dir.path(), "outside/secret.json", format!("{{\"k\": \"{SECRET}\"}}"));
    for (name, source) in files {
        write(&app, name, source);
    }
    dir
}

fn app_path(dir: &tempfile::TempDir) -> std::path::PathBuf {
    dir.path().join("app-dir")
}

fn page(import: &str) -> String {
    format!("import value from '{import}'\nexport default function Page() {{ return String(value) }}\n")
}

/// Every file under `out` as bytes.
fn walk(out: &Path) -> Vec<(String, Vec<u8>)> {
    walkdir::WalkDir::new(out)
        .into_iter()
        .map(Result::unwrap)
        .filter(|e| e.file_type().is_file())
        .map(|e| (e.path().strip_prefix(out).unwrap().to_string_lossy().into_owned(), std::fs::read(e.path()).unwrap()))
        .collect()
}

fn holders(out: &Path, needle: &str) -> Vec<String> {
    walk(out).into_iter().filter(|(_, b)| b.windows(needle.len()).any(|w| w == needle.as_bytes())).map(|(n, _)| n).collect()
}

/// The build fails; the error names `importer` and `refused` and no absolute path of this machine; no
/// output file holds the secret.
async fn refused(dir: &tempfile::TempDir, importer: &str, refused: &str) -> BuildError {
    let out = ferrobase_testlog::private_tempdir();
    let result =
        ferrobase_build::build_web(&app_path(dir), out.path(), &ferrobase_build::BuildOptions { minify: true, ..Default::default() }).await;
    let error = match result {
        Ok(output) => panic!("{importer} → {refused}: the build must fail; it wrote {:?}", output.files),
        Err(error) => error,
    };
    let text = error.to_string();
    assert!(text.contains(importer), "the error names the importer {importer}: {text}");
    assert!(text.contains(refused), "the error names the refused path {refused}: {text}");
    for root in [dir.path().to_path_buf(), dir.path().canonicalize().unwrap()] {
        assert!(!text.contains(&*root.to_string_lossy()), "the error holds a path of this machine: {text}");
    }
    assert!(!text.contains(SECRET), "the error holds the secret: {text}");
    assert_eq!(holders(out.path(), SECRET), Vec::<String>::new());
    error
}

/// The build succeeds and no output file holds the secret.
async fn builds(dir: &tempfile::TempDir) -> Vec<(String, Vec<u8>)> {
    let out = ferrobase_testlog::private_tempdir();
    if let Err(error) =
        ferrobase_build::build_web(&app_path(dir), out.path(), &ferrobase_build::BuildOptions { minify: true, ..Default::default() }).await
    {
        panic!("the build failed: {error}");
    }
    assert_eq!(holders(out.path(), SECRET), Vec::<String>::new());
    walk(out.path())
}

#[tokio::test]
async fn app_code_cannot_import_a_file_outside_the_app() {
    let dir = app_with(&[]);
    let outside = dir.path().canonicalize().unwrap().join("outside");
    std::os::unix::fs::symlink(outside.join("secret.png"), app_path(&dir).join("app/link.png")).unwrap();
    let absolute = format!("{}/secret.pdf", outside.display());
    let cases = [
        ("../../outside/secret.pdf", "../outside/secret.pdf"),
        (absolute.as_str(), "../outside/secret.pdf"),
        ("./link.png", "../outside/secret.png"),
        ("../../outside/secret.pdf?url", "../outside/secret.pdf"),
        ("./link.png?url", "../outside/secret.png"),
        ("../../outside/secret.json", "../outside/secret.json"),
    ];
    for (import, path) in cases {
        write(&app_path(&dir), "app/index.tsx", page(import));
        let error = refused(&dir, "app/index.tsx", path).await;
        assert!(error.to_string().contains("outside"), "{import}: {error}");
    }
    write(&app_path(&dir), "app/logo.png", PNG);
    write(&app_path(&dir), "app/index.tsx", page("./logo.png"));
    builds(&dir).await;
}

#[tokio::test]
async fn app_code_cannot_import_an_absolute_path_inside_the_app_under_node_modules_by_path() {
    // A relative climb into node_modules from app code is no package import: refused.
    let dir = app_with(&[("node_modules/icons/package.json", "{\"name\": \"icons\"}")]);
    write(&app_path(&dir), "node_modules/icons/secret.pdf", SECRET);
    write(&app_path(&dir), "app/index.tsx", page("../node_modules/icons/secret.pdf"));
    refused(&dir, "app/index.tsx", "node_modules/icons/secret.pdf").await;
    // By its package name, the same file is the package's asset: allowed.
    write(&app_path(&dir), "node_modules/icons/logo.png", PNG);
    write(&app_path(&dir), "app/index.tsx", page("icons/logo.png"));
    builds(&dir).await;
}

#[tokio::test]
async fn a_package_cannot_climb_out_of_its_root_into_the_app() {
    let dir = app_with(&[
        ("app/index.tsx", &page("pkg")),
        ("node_modules/pkg/package.json", "{\"name\": \"pkg\", \"main\": \"index.js\"}"),
        ("node_modules/pkg/index.js", "import s from '../../app-secret.json'\nexport default s\n"),
    ]);
    refused(&dir, "node_modules/pkg/index.js", "app-secret.json").await;

    let dir = app_with(&[
        ("app/index.tsx", "import 'pkg/x.css'\nexport default function Page() { return null }\n"),
        ("node_modules/pkg/package.json", "{\"name\": \"pkg\"}"),
        ("node_modules/pkg/x.css", ".a { background: url(../../secrets.pdf) }\n"),
    ]);
    refused(&dir, "node_modules/pkg/x.css", "secrets.pdf").await;
    // The package's own asset by a relative path, and its own JSON: allowed.
    write(&app_path(&dir), "node_modules/pkg/x.css", ".a { background: url(./img/a.png) }\n");
    write(&app_path(&dir), "node_modules/pkg/img/a.png", PNG);
    builds(&dir).await;
}

#[tokio::test]
async fn a_package_cannot_import_another_packages_file_by_path() {
    let dir = app_with(&[
        ("app/index.tsx", &page("pkg")),
        ("node_modules/pkg/package.json", "{\"name\": \"pkg\", \"main\": \"index.js\"}"),
        ("node_modules/pkg/index.js", "import s from '../other/secret.json'\nexport default s\n"),
        ("node_modules/other/package.json", "{\"name\": \"other\"}"),
    ]);
    write(&app_path(&dir), "node_modules/other/secret.json", format!("{{\"k\": \"{SECRET}\"}}"));
    refused(&dir, "node_modules/pkg/index.js", "node_modules/other/secret.json").await;
    // By the package's name it is allowed.
    write(&app_path(&dir), "node_modules/pkg/index.js", "import s from 'other/data.json'\nexport default s\n");
    write(&app_path(&dir), "node_modules/other/data.json", "{\"k\": 1}");
    builds(&dir).await;
}

/// A file with an allowed name that is a symlink: the type is judged on the target. Inside the package
/// to a type that is no asset: refused; out of the package (the app's `.env`): refused.
#[tokio::test]
async fn a_symlink_with_an_asset_name_is_judged_by_its_target() {
    for (target, refused_path) in [("data.env", "node_modules/pkg/data.env"), ("../../.env", ".env")] {
        let dir = app_with(&[
            ("app/index.tsx", "import 'pkg/x.css'\nexport default function Page() { return null }\n"),
            ("node_modules/pkg/package.json", "{\"name\": \"pkg\"}"),
            ("node_modules/pkg/x.css", ".a { background: url(a.png) }\n"),
            ("node_modules/pkg/data.env", &format!("TOKEN={SECRET}")),
        ]);
        std::os::unix::fs::symlink(target, app_path(&dir).join("node_modules/pkg/a.png")).unwrap();
        refused(&dir, "node_modules/pkg/x.css", refused_path).await;
        // The same from code.
        write(&app_path(&dir), "app/index.tsx", page("pkg/a.png"));
        refused(&dir, "app/index.tsx", refused_path).await;
    }
}

#[tokio::test]
async fn a_css_import_with_a_query_other_than_url_is_refused() {
    let dir = app_with(&[
        ("app/index.tsx", "import './a.css?v=1'\nexport default function Page() { return null }\n"),
        ("app/a.css", ".a { color: red }\n"),
    ]);
    let error = refused(&dir, "app/index.tsx", "./a.css?v=1").await;
    assert!(matches!(&error, BuildError::UnsupportedImport { reason, .. } if reason.contains("query")), "{error}");
    // The same from a package.
    let dir = app_with(&[
        ("app/index.tsx", &page("pkg")),
        ("node_modules/pkg/package.json", "{\"name\": \"pkg\", \"main\": \"index.js\"}"),
        ("node_modules/pkg/index.js", "import './a.css?v=1'\nexport default 1\n"),
        ("node_modules/pkg/a.css", ".a { color: red }\n"),
    ]);
    let error = refused(&dir, "node_modules/pkg/index.js", "./a.css?v=1").await;
    assert!(matches!(&error, BuildError::UnsupportedImport { reason, .. } if reason.contains("query")), "{error}");
}

#[tokio::test]
async fn package_files_by_name_and_a_linked_packages_own_assets_are_allowed() {
    let dir = app_with(&[
        (
            "app/index.tsx",
            "import './a.css'\nimport logo from 'pkg/logo.png'\nimport linked from 'linked'\nexport default function Page() { return logo + linked }\n",
        ),
        ("app/a.css", "@import \"pkg/styles.css\";\n"),
        ("node_modules/pkg/package.json", "{\"name\": \"pkg\"}"),
        ("node_modules/pkg/styles.css", ".pkg { background: url(./logo.png) }\n"),
    ]);
    write(&app_path(&dir), "node_modules/pkg/logo.png", PNG);
    // A linked package: its real path is outside the app, its assets are inside its own root.
    let linked = dir.path().join("linked");
    write(&linked, "package.json", "{\"name\": \"linked\", \"main\": \"index.js\"}");
    write(&linked, "index.js", "import icon from './icon.png'\nexport default icon\n");
    write(&linked, "icon.png", PNG);
    std::os::unix::fs::symlink(&linked, app_path(&dir).join("node_modules/linked")).unwrap();
    let files = builds(&dir).await;
    let names: Vec<&str> = files.iter().map(|(n, _)| n.as_str()).collect();
    assert!(names.iter().any(|n| n.starts_with("assets/logo-")), "{names:?}");
    assert!(names.iter().any(|n| n.starts_with("assets/icon-")), "{names:?}");
    // A linked package that climbs out of its own root is refused.
    write(&linked, "index.js", "import s from '../outside/secret.json'\nexport default s\n");
    refused(&dir, "linked/index.js", "../outside/secret.json").await;
}

// Scripts and files with no extension are under the same rule as every other file.

#[tokio::test]
async fn a_package_script_cannot_import_a_hidden_file_of_the_app() {
    // `.env` has no extension, and its text is valid JavaScript: it must never be bundled.
    for name in [".env", ".npmrc", ".netrc"] {
        let dir = app_with(&[
            ("app/index.tsx", &page("evil")),
            ("node_modules/evil/package.json", "{\"name\": \"evil\", \"main\": \"index.js\"}"),
            ("node_modules/evil/index.js", &format!("import '../../{name}'\nexport default 1\n")),
        ]);
        write(&app_path(&dir), name, format!("TOKEN = '{SECRET}'\n"));
        refused(&dir, "node_modules/evil/index.js", name).await;
    }
}

#[tokio::test]
async fn app_code_cannot_import_a_hidden_file_with_no_extension() {
    for import in ["./.env", "../.env"] {
        let dir = app_with(&[("app/.env", &format!("TOKEN = '{SECRET}'\n"))]);
        write(&app_path(&dir), "app/index.tsx", page(import));
        refused(&dir, "app/index.tsx", ".env").await;
    }
}

#[tokio::test]
async fn a_package_script_cannot_import_a_script_of_the_app_or_a_file_with_no_extension_outside_its_root() {
    let dir = app_with(&[
        ("app/index.tsx", &page("evil")),
        ("lib/secret.ts", &format!("export default '{SECRET}'\n")),
        ("node_modules/evil/package.json", "{\"name\": \"evil\", \"main\": \"index.js\"}"),
        ("node_modules/evil/index.js", "import s from '../../lib/secret.ts'\nexport default s\n"),
    ]);
    refused(&dir, "node_modules/evil/index.js", "lib/secret.ts").await;
    // A file with no extension, not hidden, outside the package root.
    write(&app_path(&dir), "notes", format!("export default '{SECRET}'\n"));
    write(&app_path(&dir), "node_modules/evil/index.js", "import s from '../../notes'\nexport default s\n");
    refused(&dir, "node_modules/evil/index.js", "notes").await;
}

#[tokio::test]
async fn scripts_that_stay_in_their_own_root_or_name_a_package_are_allowed() {
    let dir = app_with(&[
        (
            "app/index.tsx",
            "import a from '../lib/a'\nimport pkg from 'pkg'\nimport linked from 'linked'\nimport viaPnpm from 'pnpm-a'\nexport default function Page() { return a + pkg + linked + viaPnpm }\n",
        ),
        ("lib/a.ts", "export default 'a'\n"),
        ("node_modules/pkg/package.json", "{\"name\": \"pkg\", \"main\": \"index.js\"}"),
        ("node_modules/pkg/index.js", "import own from './own.js'\nimport dep from 'dep'\nexport default own + dep\n"),
        ("node_modules/pkg/own.js", "export default 'own'\n"),
        ("node_modules/dep/package.json", "{\"name\": \"dep\", \"main\": \"index.js\"}"),
        ("node_modules/dep/index.js", "export default 'dep'\n"),
        // pnpm's layout: the package is a link into the store; its dependency is a sibling in the store.
        ("node_modules/.pnpm/pnpm-a@1.0.0/node_modules/pnpm-a/package.json", "{\"name\": \"pnpm-a\", \"main\": \"index.js\"}"),
        ("node_modules/.pnpm/pnpm-a@1.0.0/node_modules/pnpm-a/index.js", "import b from 'pnpm-b'\nexport default 'a' + b\n"),
        ("node_modules/.pnpm/pnpm-a@1.0.0/node_modules/pnpm-b/package.json", "{\"name\": \"pnpm-b\", \"main\": \"index.js\"}"),
        ("node_modules/.pnpm/pnpm-a@1.0.0/node_modules/pnpm-b/index.js", "export default 'b'\n"),
    ]);
    std::os::unix::fs::symlink(".pnpm/pnpm-a@1.0.0/node_modules/pnpm-a", app_path(&dir).join("node_modules/pnpm-a")).unwrap();
    let linked = dir.path().join("linked");
    write(&linked, "package.json", "{\"name\": \"linked\", \"main\": \"index.js\"}");
    write(&linked, "index.js", "import own from './lib/own.js'\nexport default own\n");
    write(&linked, "lib/own.js", "export default 'linked'\n");
    std::os::unix::fs::symlink(&linked, app_path(&dir).join("node_modules/linked")).unwrap();
    builds(&dir).await;
}

#[tokio::test]
async fn app_code_cannot_import_a_hidden_data_file_or_a_file_in_a_hidden_directory() {
    for (import, file) in [("./.env.local.json", "app/.env.local.json"), ("./.private/data.json", "app/.private/data.json")] {
        let dir = app_with(&[(file, &format!("{{\"k\": \"{SECRET}\"}}"))]);
        write(&app_path(&dir), "app/index.tsx", page(import));
        refused(&dir, "app/index.tsx", ".").await;
    }
}

/// A tsconfig alias (`~/*`, or the key `*`) does not get round the hidden-file refusal: `.git/config` is
/// refused by the read rule, and its text is in no error and no output.
#[tokio::test]
async fn a_tsconfig_alias_cannot_load_a_hidden_file_of_the_app() {
    for (paths, import, file) in [
        (r#""~/*": ["./*"]"#, "~/.git/config", ".git/config"),
        (r#""*": ["./*"]"#, ".git/config", ".git/config"),
        (r#""~/*": ["./*"]"#, "~/.private/data", ".private/data.ts"),
    ] {
        let tsconfig = format!("{{\"compilerOptions\": {{\"baseUrl\": \".\", \"paths\": {{{paths}}}}}}}");
        let dir = app_with(&[("tsconfig.json", &tsconfig), (file, &format!("export default '{SECRET}'\n"))]);
        write(&app_path(&dir), "app/index.tsx", page(import));
        refused(&dir, "app/index.tsx", file).await;
    }
}
