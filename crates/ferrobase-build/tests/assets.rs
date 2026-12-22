//! Hashed assets from code and the `public/` directory in the web build. Each test builds a small app in a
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
fn app_with(files: &[(&str, &[u8])]) -> tempfile::TempDir {
    let dir = ferrobase_testlog::private_tempdir();
    let app = dir.path().join("app-dir");
    write(&app, "package.json", "{\"name\": \"styled\"}");
    write(&app, "node_modules/one/package.json", "{\"name\": \"one\", \"main\": \"index.js\"}");
    write(&app, "node_modules/one/index.js", "export function createApp() {}\nexport function registerPreloadedRoute() {}\n");
    for (name, bytes) in files {
        write(&app, name, bytes);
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
    assert!(output.stylesheets.is_empty());
    assert!(output.public_files.iter().all(|f| output.files.contains(f)));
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

const PNG_A: &[u8] = &[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 1];
const PNG_B: &[u8] = &[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 2];
const LAYOUT: &[u8] = b"export default function Layout() { return null }\n";

/// SHA-256 of `bytes`, first 16 hex characters: the hash of an asset name.
fn hash(bytes: &[u8]) -> String {
    use std::fmt::Write;
    <sha2::Sha256 as sha2::Digest>::digest(bytes).iter().take(8).fold(String::new(), |mut s, b| {
        write!(s, "{b:02x}").unwrap();
        s
    })
}

fn page(import: &str) -> String {
    format!("{import}\nexport default function Page() {{ return logo }}\n")
}

fn route_text(built: &Built) -> String {
    built
        .files
        .iter()
        .filter(|(n, _)| n.ends_with(".js"))
        .map(|(_, b)| String::from_utf8_lossy(b).into_owned())
        .collect::<Vec<_>>()
        .join("\n")
}

// Assets imported from code.

#[tokio::test]
async fn an_imported_file_is_copied_with_a_content_hash_and_the_import_is_its_absolute_url() {
    let source = page("import logo from './logo.png'");
    let dir = app_with(&[("app/_layout.tsx", LAYOUT), ("app/index.tsx", source.as_bytes()), ("app/logo.png", PNG_A)]);
    let built = build(&dir).await;
    let name = format!("assets/logo-{}.png", hash(PNG_A));
    assert_eq!(built.file(&name), PNG_A);
    assert!(built.output.files.contains(&name));
    assert!(route_text(&built).contains(&format!("/{name}")), "{}", route_text(&built));
}

#[tokio::test]
async fn every_listed_type_is_copied_and_the_url_keeps_the_lower_case_extension() {
    let types = [
        "png", "jpg", "jpeg", "gif", "webp", "avif", "svg", "ico", "woff", "woff2", "ttf", "otf", "eot", "mp4", "webm", "mp3", "wav",
        "ogg", "pdf",
    ];
    let mut imports = String::new();
    let mut files: Vec<(String, Vec<u8>)> = vec![("app/_layout.tsx".into(), LAYOUT.to_vec())];
    for (i, ext) in types.iter().enumerate() {
        imports.push_str(&format!("import f{i} from './files/file.{ext}'\n"));
        files.push((format!("app/files/file.{ext}"), format!("bytes of {ext}").into_bytes()));
    }
    // An upper-case extension is the same type.
    imports.push_str("import upper from './files/Photo.JPG'\n");
    files.push(("app/files/Photo.JPG".into(), b"upper".to_vec()));
    let uses: String = (0..types.len()).map(|i| format!("f{i}")).chain(["upper".to_string()]).collect::<Vec<_>>().join(", ");
    files.push(("app/index.tsx".into(), format!("{imports}export default function Page() {{ return [{uses}] }}\n").into_bytes()));
    let refs: Vec<(&str, &[u8])> = files.iter().map(|(n, b)| (n.as_str(), b.as_slice())).collect();
    let dir = app_with(&refs);
    let built = build(&dir).await;
    for ext in types {
        let name = format!("assets/file-{}.{ext}", hash(format!("bytes of {ext}").as_bytes()));
        assert!(built.output.files.contains(&name), "{name} in {:?}", built.output.files);
    }
    assert!(built.output.files.contains(&format!("assets/Photo-{}.jpg", hash(b"upper"))), "{:?}", built.output.files);
    // An SVG is copied as it is.
    assert_eq!(built.file(&format!("assets/file-{}.svg", hash(b"bytes of svg"))), b"bytes of svg");
}

#[tokio::test]
async fn one_file_imported_from_two_places_is_copied_once_and_two_files_of_one_name_are_two_files() {
    let a = page(
        "import logo from './logo.png'\nimport other from './more/logo.png'\nimport helper from './helper'\nexport const all = [logo, other, helper]",
    );
    let dir = app_with(&[
        ("app/_layout.tsx", LAYOUT),
        ("app/index.tsx", a.as_bytes()),
        ("app/helper.ts", b"import logo from './logo.png'\nexport default logo\n"),
        ("app/logo.png", PNG_A),
        ("app/more/logo.png", PNG_B),
        // The same bytes under another path: one file.
        ("app/copy/logo.png", PNG_A),
        ("app/about.tsx", b"import copy from './copy/logo.png'\nexport default function Page() { return copy }\n"),
    ]);
    let built = build(&dir).await;
    let logos: Vec<&String> = built.output.files.iter().filter(|f| f.starts_with("assets/logo-")).collect();
    assert_eq!(logos.len(), 2, "{logos:?}");
    assert!(logos.iter().any(|f| **f == format!("assets/logo-{}.png", hash(PNG_A))));
    assert!(logos.iter().any(|f| **f == format!("assets/logo-{}.png", hash(PNG_B))));
    assert_eq!(built.output.files.len(), built.output.files.iter().collect::<std::collections::BTreeSet<_>>().len());
}

#[tokio::test]
async fn a_file_name_with_odd_characters_gets_a_safe_url() {
    let dir = app_with(&[
        ("app/_layout.tsx", LAYOUT),
        ("app/index.tsx", page("import logo from './my logo (1) é&x.png'").as_bytes()),
        ("app/my logo (1) é&x.png", PNG_A),
    ]);
    let built = build(&dir).await;
    let name = built.output.files.iter().find(|f| f.ends_with(".png")).unwrap();
    let base = name.strip_prefix("assets/").unwrap();
    assert!(base.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-')), "{name}");
    assert!(base.starts_with("my_logo__1__"), "{name}");
}

#[tokio::test]
async fn a_package_in_node_modules_can_import_an_asset() {
    let dir = app_with(&[
        ("app/_layout.tsx", LAYOUT),
        ("app/index.tsx", page("import logo from 'icons'").as_bytes()),
        ("node_modules/icons/package.json", b"{\"name\": \"icons\", \"main\": \"index.js\"}"),
        ("node_modules/icons/index.js", b"import i from './icon.png'\nexport default i\n"),
        ("node_modules/icons/icon.png", PNG_A),
    ]);
    let built = build(&dir).await;
    assert!(built.output.files.contains(&format!("assets/icon-{}.png", hash(PNG_A))));
}

#[tokio::test]
async fn the_url_form_of_an_asset_import_is_the_same_url() {
    let dir = app_with(&[
        ("app/_layout.tsx", LAYOUT),
        ("app/index.tsx", page("import logo from './logo.png?url'").as_bytes()),
        ("app/logo.png", PNG_A),
    ]);
    let built = build(&dir).await;
    assert!(route_text(&built).contains(&format!("/assets/logo-{}.png", hash(PNG_A))));
}

#[tokio::test]
async fn a_file_type_that_is_no_code_and_no_asset_is_an_error_that_names_it() {
    let dir = app_with(&[
        ("app/_layout.tsx", LAYOUT),
        ("app/index.tsx", page("import logo from './data.xyz'").as_bytes()),
        ("app/data.xyz", b"x"),
    ]);
    let error = build_error(&dir).await;
    assert!(
        matches!(&error, BuildError::UnsupportedImport { importer, import, reason } if importer == "app/index.tsx" && import == "./data.xyz" && reason.contains(".xyz")),
        "{error}"
    );
    let dir = app_with(&[
        ("app/_layout.tsx", LAYOUT),
        ("app/index.tsx", page("import logo from './logo.png?inline'").as_bytes()),
        ("app/logo.png", PNG_A),
    ]);
    let error = build_error(&dir).await;
    assert!(matches!(&error, BuildError::UnsupportedImport { import, .. } if import == "./logo.png?inline"), "{error}");
}

#[tokio::test]
async fn two_builds_of_one_app_write_the_same_bytes() {
    let dir = app_with(&[
        ("app/_layout.tsx", LAYOUT),
        ("app/index.tsx", page("import logo from './logo.png'").as_bytes()),
        ("app/logo.png", PNG_A),
        ("public/favicon.ico", b"ico"),
    ]);
    let first = build(&dir).await;
    let second = build(&dir).await;
    assert_eq!(first.files, second.files);
    assert_eq!(first.output.files, second.output.files);
}

// `public/`.

fn public_app(files: &[(&str, &[u8])]) -> tempfile::TempDir {
    let mut all: Vec<(&str, &[u8])> = vec![("app/_layout.tsx", LAYOUT), ("app/index.tsx", LAYOUT)];
    all.extend_from_slice(files);
    app_with(&all)
}

#[tokio::test]
async fn public_files_are_copied_with_the_same_path_and_no_hash() {
    let dir = public_app(&[
        ("public/favicon.ico", b"ICO"),
        ("public/robots.txt", b"User-agent: *"),
        ("public/img/deep/logo.png", PNG_A),
        ("public/Mixed Case/file name.txt", b"spaces"),
        ("public/.well-known/assetlinks.json", b"[]"),
    ]);
    let built = build(&dir).await;
    for (name, bytes) in [
        ("favicon.ico", &b"ICO"[..]),
        ("robots.txt", b"User-agent: *"),
        ("img/deep/logo.png", PNG_A),
        ("Mixed Case/file name.txt", b"spaces"),
        (".well-known/assetlinks.json", b"[]"),
    ] {
        assert_eq!(built.file(name), bytes, "{name}");
    }
    assert_eq!(
        built.output.public_files,
        [".well-known/assetlinks.json", "Mixed Case/file name.txt", "favicon.ico", "img/deep/logo.png", "robots.txt"]
    );
    // The hashed assets and the public files are different lists; no file is listed twice.
    assert!(built.output.files.iter().filter(|f| f.as_str() == "favicon.ico").count() == 1);
}

#[tokio::test]
async fn names_that_start_with_a_dot_are_skipped_except_well_known_in_the_root() {
    let dir = public_app(&[
        ("public/.DS_Store", b"x"),
        ("public/.gitkeep", b""),
        ("public/img/.DS_Store", b"x"),
        ("public/.hidden/secret.txt", b"SECRET"),
        ("public/img/.cache/x.txt", b"SECRET"),
        ("public/.well-known/.DS_Store", b"x"),
        ("public/.well-known/apple-app-site-association", b"{}"),
        ("public/img/.well-known/x.txt", b"SECRET"),
        ("public/ok.txt", b"ok"),
    ]);
    let built = build(&dir).await;
    assert_eq!(built.output.public_files, [".well-known/apple-app-site-association", "ok.txt"]);
    assert!(built.output.warnings.is_empty(), "{:?}", built.output.warnings);
    assert!(holds(&built.files, "SECRET").is_empty());
}

#[tokio::test]
async fn an_app_with_no_public_directory_or_an_empty_one_copies_nothing() {
    let dir = public_app(&[]);
    assert!(build(&dir).await.output.public_files.is_empty());
    let dir = public_app(&[("public/.gitkeep", b"")]);
    assert!(build(&dir).await.output.public_files.is_empty());
}

#[tokio::test]
async fn a_public_file_that_collides_with_a_file_of_the_build_is_an_error_that_names_both_sides() {
    for (path, other) in [
        ("public/assets/logo.png", "assets/"),
        ("public/Assets/logo.png", "assets/"),
        ("public/index.html", "index.html"),
        ("public/INDEX.HTML", "index.html"),
        ("public/build.json", "build.json"),
        ("public/maps/entry.js.map", "maps/"),
    ] {
        let dir = public_app(&[(path, b"x")]);
        let error = build_error(&dir).await;
        let rel = path.strip_prefix("public/").unwrap();
        assert!(matches!(&error, BuildError::Public { path: p, reason } if p == rel && reason.contains(other)), "{path}: {error}");
        assert!(error.to_string().starts_with(&format!("public/{rel}: ")), "{error}");
    }
}

#[tokio::test]
async fn two_public_paths_that_differ_only_by_case_are_an_error_that_names_both() {
    // Only on a case-sensitive file system can both files exist; on others the second write replaces the first.
    let dir = public_app(&[("public/img/Logo.png", PNG_A)]);
    write(&app_path(&dir), "public/img/logo.png", PNG_B);
    let both = std::fs::read_dir(app_path(&dir).join("public/img")).unwrap().count() == 2;
    if both {
        let error = build_error(&dir).await;
        assert!(
            matches!(&error, BuildError::Public { reason, .. } if reason.contains("public/img/Logo.png") && reason.contains("only by case")),
            "{error}"
        );
    } else {
        assert!(build(&dir).await.output.public_files.len() == 1);
    }
}

#[tokio::test]
async fn a_symlink_under_public_is_an_error_and_is_never_followed() {
    let dir = public_app(&[("public/ok.txt", b"ok")]);
    write(dir.path(), "outside/secret.txt", b"OUTSIDE_SECRET");
    std::os::unix::fs::symlink(dir.path().join("outside/secret.txt"), app_path(&dir).join("public/link.txt")).unwrap();
    let error = build_error(&dir).await;
    assert!(matches!(&error, BuildError::Public { path, reason } if path == "link.txt" && reason.contains("symlink")), "{error}");
    // A symlink to a directory is the same error; a symlink named with a dot is skipped like any dot name.
    std::fs::remove_file(app_path(&dir).join("public/link.txt")).unwrap();
    std::os::unix::fs::symlink(dir.path().join("outside"), app_path(&dir).join("public/dir")).unwrap();
    let error = build_error(&dir).await;
    assert!(matches!(&error, BuildError::Public { path, .. } if path == "dir"), "{error}");
    std::fs::remove_file(app_path(&dir).join("public/dir")).unwrap();
    // `public` itself.
    std::fs::remove_dir_all(app_path(&dir).join("public")).unwrap();
    std::os::unix::fs::symlink(dir.path().join("outside"), app_path(&dir).join("public")).unwrap();
    let error = build_error(&dir).await;
    assert!(matches!(&error, BuildError::Public { .. }) && error.to_string().contains("symlink"), "{error}");
}
