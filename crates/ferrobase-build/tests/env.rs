//! Env values in the web build: only names with the prefix `FERROBASE_PUBLIC_` reach a client file.
//! Each test builds a small app in a temporary directory, with a stand-in `one` package, and walks the
//! whole output directory as bytes. The environment of the build is a parameter; no test changes the
//! environment of the process.
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

use ferrobase_build::{BuildError, WebOutput};

const SECRET: &str = "abc123xyzSECRET";

fn write(root: &Path, name: &str, source: &str) {
    let file = root.join(name);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(file, source).unwrap();
}

/// An app with a stand-in `one` package (the two names that the entry imports) and `files`.
/// It sits in a subdirectory of its temporary directory, so that a test can put a file beside it.
fn app_with(files: &[(&str, &str)]) -> tempfile::TempDir {
    let dir = ferrobase_testlog::private_tempdir();
    let app = dir.path().join("app-dir");
    write(&app, "package.json", "{\"name\": \"envapp\"}");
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

fn env(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs.iter().map(|(k, v)| ((*k).to_string(), (*v).to_string())).collect()
}

/// Every file under `out`, as bytes.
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
    fn warnings_about(&self, needle: &str) -> Vec<&ferrobase_build::Diagnostic> {
        self.output.warnings.iter().filter(|w| w.message.contains(needle)).collect()
    }

    /// Every string literal of every `.js` file: what a page can read.
    fn literals(&self) -> BTreeSet<String> {
        use oxc::ast_visit::Visit;
        struct Literals(BTreeSet<String>);
        impl<'a> Visit<'a> for Literals {
            fn visit_string_literal(&mut self, it: &oxc::ast::ast::StringLiteral<'a>) {
                if let Some(text) = it.value.as_str() {
                    self.0.insert(text.to_string());
                }
            }
        }
        let mut all = Literals(BTreeSet::new());
        for (name, bytes) in self.files.iter().filter(|(n, _)| n.ends_with(".js")) {
            let source = String::from_utf8(bytes.clone()).unwrap();
            let allocator = oxc::allocator::Allocator::default();
            let parsed = oxc::parser::Parser::new(&allocator, &source, oxc::span::SourceType::mjs()).parse();
            assert!(parsed.diagnostics.is_empty(), "{name} does not parse: {:?}", parsed.diagnostics);
            all.visit_program(&parsed.program);
        }
        all.0
    }
}

async fn try_build(dir: &tempfile::TempDir, minify: bool, env: &BTreeMap<String, String>) -> Result<Built, BuildError> {
    let out = ferrobase_testlog::private_tempdir();
    let output = ferrobase_build::build_web(
        &app_path(dir),
        out.path(),
        &ferrobase_build::BuildOptions { minify, env: env.clone(), ..Default::default() },
    )
    .await?;
    let files = walk(out.path());
    // No file holds a path of this machine.
    for root in [dir.path().to_path_buf(), dir.path().canonicalize().unwrap(), out.path().to_path_buf(), out.path().canonicalize().unwrap()]
    {
        let root = root.to_string_lossy().into_owned();
        assert!(holds(&files, &root).is_empty(), "a file holds the path {root}: {:?}", holds(&files, &root));
    }
    Ok(Built { files, output })
}

async fn build(dir: &tempfile::TempDir, env: &BTreeMap<String, String>) -> Built {
    try_build(dir, false, env).await.unwrap_or_else(|e| panic!("the build failed: {e}"))
}

/// Where the secret is: a label, the env files, and the process environment.
type Placement<'a> = (&'a str, &'a [(&'a str, &'a str)], BTreeMap<String, String>);

const READS_SECRET: &str = "export const token = process.env.SECRET_TOKEN\nexport const meta = import.meta.env.SECRET_TOKEN\nexport default function Page() { return token }\n";

// The heart: a server secret never reaches a client file.

#[tokio::test]
async fn a_secret_in_any_source_never_reaches_a_file_of_the_output() {
    let secret_line = format!("SECRET_TOKEN={SECRET}\nFERROBASE_PUBLIC_API=https://x.example\n");
    let placements: [Placement; 5] = [
        (".env", &[(".env", &secret_line)], env(&[])),
        (".env.production", &[(".env.production", &secret_line)], env(&[])),
        (".env.local", &[(".env.local", &secret_line)], env(&[])),
        ("the process environment", &[], env(&[("SECRET_TOKEN", SECRET), ("FERROBASE_PUBLIC_API", "https://x.example")])),
        (
            "all of them",
            &[(".env", &secret_line), (".env.production", &secret_line), (".env.local", &secret_line)],
            env(&[("SECRET_TOKEN", SECRET)]),
        ),
    ];
    for (place, files, environment) in placements {
        for minify in [false, true] {
            let mut all = vec![("app/index.tsx", READS_SECRET)];
            all.extend_from_slice(files);
            let dir = app_with(&all);
            let built = try_build(&dir, minify, &environment).await.unwrap();
            assert!(holds(&built.files, SECRET).is_empty(), "{place} (minify {minify}): {:?}", holds(&built.files, SECRET));
            // The name reads as undefined: `{}.SECRET_TOKEN`.
            let route = built.files.iter().find(|(n, _)| n.contains("route-index")).unwrap();
            assert!(String::from_utf8_lossy(&route.1).contains("{}.SECRET_TOKEN"), "{place}");
        }
    }
}

#[tokio::test]
async fn a_public_value_is_in_the_output_and_the_page_can_read_it() {
    let source = "export const a = process.env.FERROBASE_PUBLIC_API\nexport const b = import.meta.env.FERROBASE_PUBLIC_API\nexport default function Page() { return a + b }\n";
    let dir = app_with(&[("app/index.tsx", source), (".env", "FERROBASE_PUBLIC_API=https://x.example\n")]);
    let built = build(&dir, &env(&[])).await;
    assert!(built.literals().contains("https://x.example"));
    assert!(!holds(&built.files, "https://x.example").is_empty());
    assert!(built.output.warnings.iter().all(|w| !w.message.contains("FERROBASE_PUBLIC_API")), "{:?}", built.output.warnings);
    assert_eq!(built.output.public_env, [("FERROBASE_PUBLIC_API".to_string(), "https://x.example".to_string())]);
    // Neither form is left in the route's chunk, and the values are never in the HTML.
    for (name, bytes) in &built.files {
        let text = String::from_utf8_lossy(bytes);
        assert!(!text.contains("process.env") && !text.contains("import.meta.env"), "{name}");
    }
    assert!(holds(&built.files, "https://x.example").iter().all(|n| n.ends_with(".js")));
}

#[tokio::test]
async fn the_files_that_a_production_build_never_reads_are_never_read() {
    let source = "export const a = process.env.FERROBASE_PUBLIC_X\nexport default function Page() { return a }\n";
    for name in [".env.local", ".env.development", ".env.development.local", ".env.production.local", ".env.test", ".env.test.local"] {
        let dir = app_with(&[("app/index.tsx", source), (name, "FERROBASE_PUBLIC_X=from-the-wrong-file\nSECRET_TOKEN=abc123xyzSECRET\n")]);
        let built = build(&dir, &env(&[])).await;
        assert!(holds(&built.files, "from-the-wrong-file").is_empty(), "{name} was read");
        assert!(holds(&built.files, SECRET).is_empty(), "{name}");
        assert!(built.output.public_env.is_empty(), "{name}");
    }
}

#[tokio::test]
async fn an_env_file_of_a_parent_directory_is_not_read() {
    let source = "export const a = process.env.FERROBASE_PUBLIC_X\nexport default function Page() { return a }\n";
    let dir = app_with(&[("app/index.tsx", source)]);
    write(dir.path(), ".env", "FERROBASE_PUBLIC_X=from-the-parent\n");
    let built = build(&dir, &env(&[])).await;
    assert!(holds(&built.files, "from-the-parent").is_empty());
}

#[tokio::test]
async fn the_process_environment_wins_over_env_production_over_env() {
    let source = "export const a = process.env.FERROBASE_PUBLIC_A\nexport const b = process.env.FERROBASE_PUBLIC_B\nexport const c = process.env.FERROBASE_PUBLIC_C\nexport const d = process.env.FERROBASE_PUBLIC_D\nexport default function Page() { return a + b + c + d }\n";
    let dir = app_with(&[
        ("app/index.tsx", source),
        (".env", "FERROBASE_PUBLIC_A=env-a\nFERROBASE_PUBLIC_B=env-b\nFERROBASE_PUBLIC_C=env-c\nFERROBASE_PUBLIC_D=env-d\n"),
        (".env.production", "FERROBASE_PUBLIC_A=prod-a\nFERROBASE_PUBLIC_B=prod-b\nFERROBASE_PUBLIC_C=prod-c\n"),
    ]);
    let built = build(&dir, &env(&[("FERROBASE_PUBLIC_A", "process-a"), ("FERROBASE_PUBLIC_B", "process-b")])).await;
    let pairs: Vec<(&str, &str)> = built.output.public_env.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    assert_eq!(
        pairs,
        [
            ("FERROBASE_PUBLIC_A", "process-a"),
            ("FERROBASE_PUBLIC_B", "process-b"),
            ("FERROBASE_PUBLIC_C", "prod-c"),
            ("FERROBASE_PUBLIC_D", "env-d")
        ]
    );
    let literals = built.literals();
    for wanted in ["process-a", "process-b", "prod-c", "env-d"] {
        assert!(literals.contains(wanted), "{wanted}");
    }
    for unwanted in ["env-a", "prod-a", "env-b", "prod-b", "env-c"] {
        assert!(!literals.contains(unwanted), "{unwanted}");
    }
}

#[tokio::test]
async fn node_env_and_the_mode_are_production() {
    let source = "export const a = process.env.NODE_ENV\nexport const b = import.meta.env.MODE\nexport const c = import.meta.env.PROD\nexport const d = import.meta.env.DEV\nexport default function Page() { return a }\n";
    let dir = app_with(&[("app/index.tsx", source)]);
    // A process NODE_ENV of the build machine does not change it.
    let built = build(&dir, &env(&[("NODE_ENV", "development"), ("MODE", "development")])).await;
    assert!(built.literals().contains("production"));
    assert!(!built.literals().contains("development"));
    let route = built.files.iter().find(|(n, _)| n.contains("route-index")).expect("the route chunk");
    let text = String::from_utf8_lossy(&route.1);
    assert!(text.contains("= true") && text.contains("= false"), "{text}");
    assert!(built.output.warnings.iter().all(|w| !w.message.contains("not public")), "{:?}", built.output.warnings);
}

// What is not defined.

#[tokio::test]
async fn a_name_that_is_not_public_warns_once_with_the_first_file_and_becomes_undefined() {
    let dir = app_with(&[
        (
            "app/index.tsx",
            "export const a = process.env.SECRET_KEY\nexport const b = import.meta.env.OTHER_KEY\nexport default function Page() { return a }\n",
        ),
        ("app/about.tsx", "export const a = process.env.SECRET_KEY\nexport default function Page() { return a }\n"),
        ("app/_layout.tsx", "export default function Layout() { return null }\n"),
    ]);
    let built = build(&dir, &env(&[("SECRET_KEY", SECRET), ("OTHER_KEY", SECRET)])).await;
    let secret = built.warnings_about("process.env.SECRET_KEY");
    assert_eq!(secret.len(), 1, "{:?}", built.output.warnings);
    assert!(
        secret[0].to_string().starts_with("app/about.tsx:1: process.env.SECRET_KEY is not public; the web build replaces it with undefined. Rename it to FERROBASE_PUBLIC_... if the browser needs it, or read it in a server hook."),
        "{}",
        secret[0]
    );
    let other = built.warnings_about("import.meta.env.OTHER_KEY");
    assert_eq!(other.len(), 1, "{:?}", built.output.warnings);
    assert!(other[0].to_string().starts_with("app/index.tsx:2: "), "{}", other[0]);
    assert!(holds(&built.files, SECRET).is_empty());
    // The same names, run again: the same warnings.
    let again = build(&dir, &env(&[])).await;
    assert_eq!(again.output.warnings, built.output.warnings);
}

#[tokio::test]
async fn the_names_that_one_needs_and_the_public_names_give_no_warning() {
    let source = "export const a = [process.env.ONE_PLATFORM, process.env.TAMAGUI_TARGET, import.meta.env.ONE_APP_NAME, process.env.FERROBASE_PUBLIC_Z, import.meta.env.SSR].join()\nexport default function Page() { return a }\n";
    let dir = app_with(&[("app/index.tsx", source), (".env", "FERROBASE_PUBLIC_Z=z\n")]);
    let built = build(&dir, &env(&[])).await;
    assert!(built.output.warnings.iter().all(|w| !w.message.contains("not public")), "{:?}", built.output.warnings);
}

#[tokio::test]
async fn the_whole_env_object_in_app_code_is_an_error_with_the_file_and_line() {
    let cases: [(&str, &str, &str); 9] = [
        ("const e = process.env", "process.env", "alias"),
        ("export const k = Object.keys(process.env)", "process.env", "keys"),
        ("export const s = { ...process.env }", "process.env", "spread"),
        ("export const v = process.env[globalThis.name]", "process.env", "computed key"),
        ("export const { SECRET_TOKEN } = process.env", "process.env", "destructuring"),
        ("export const j = JSON.stringify(import.meta.env)", "import.meta.env", "import.meta.env whole"),
        ("export const v = import.meta.env[globalThis.name]", "import.meta.env", "import.meta.env computed"),
        ("export const e = globalThis.process.env", "process.env", "globalThis"),
        ("export const t = typeof process.env", "process.env", "typeof"),
    ];
    for (statement, object, label) in cases {
        let source = format!("// line one\n// line two\n{statement}\nexport default function Page() {{ return null }}\n");
        let dir = app_with(&[("app/index.tsx", &source)]);
        let error = try_build(&dir, false, &env(&[("SECRET_TOKEN", SECRET)])).await.err().unwrap_or_else(|| panic!("{label}: must fail"));
        let text = error.to_string();
        assert!(
            matches!(&error, BuildError::EnvObject { file, line: 3, object: o, .. } if file == "app/index.tsx" && *o == object),
            "{label}: {text}"
        );
        assert!(
            text.contains("app/index.tsx:3:") && text.contains(&format!("{object} cannot be read as a whole in the web build")),
            "{label}: {text}"
        );
        assert!(!text.contains(SECRET), "{label}");
    }
}

#[tokio::test]
async fn a_mention_of_the_env_object_in_a_string_or_a_comment_is_not_a_use() {
    let source = "// process.env is not read here\nexport const text = 'process.env and import.meta.env'\nexport const other = { process: { env: 1 } }.process.env\nexport default function Page() { return text }\n";
    let dir = app_with(&[("app/index.tsx", source)]);
    build(&dir, &env(&[])).await;
}

#[tokio::test]
async fn a_library_gets_undefined_names_and_an_empty_object_with_no_warning_and_no_leak() {
    let library = "export const flag = process.env.SOME_LIB_FLAG\nexport const all = process.env\nexport const keys = Object.keys(process.env)\nexport const dump = JSON.stringify(process.env)\nexport const meta = import.meta.env.SOME_LIB_FLAG\nexport const metaAll = import.meta.env\nexport const anyName = process.env[globalThis.name]\nexport default 'M_LIB'\n";
    let route = "import lib, { dump } from 'fx-lib'\nexport default function Page() { return lib + dump }\n";
    let environment = env(&[("SECRET_TOKEN", SECRET), ("SOME_LIB_FLAG", SECRET), ("HOME", "/home/someone")]);
    let linked = ferrobase_testlog::private_tempdir();
    for (name, source) in [("package.json", r#"{"name": "fx-lib", "version": "1.0.0", "main": "index.js"}"#), ("index.js", library)] {
        write(linked.path(), name, source);
    }
    // A package installed in node_modules, and a package linked from outside the app.
    for place in ["installed", "linked"] {
        let dir = app_with(&[("app/index.tsx", route)]);
        if place == "installed" {
            write(&app_path(&dir), "node_modules/fx-lib/package.json", r#"{"name": "fx-lib", "version": "1.0.0", "main": "index.js"}"#);
            write(&app_path(&dir), "node_modules/fx-lib/index.js", library);
        } else {
            std::os::unix::fs::symlink(linked.path(), app_path(&dir).join("node_modules/fx-lib")).unwrap();
        }
        for minify in [false, true] {
            let built = try_build(&dir, minify, &environment).await.unwrap_or_else(|e| panic!("{place}: {e}"));
            assert!(built.output.warnings.iter().all(|w| !w.message.contains("env")), "{place}: {:?}", built.output.warnings);
            for secret in [SECRET, "/home/someone"] {
                assert!(holds(&built.files, secret).is_empty(), "{place}: {secret}");
            }
            assert!(!built.literals().iter().any(|l| l == "HOME" || l == "SECRET_TOKEN"), "{place}");
        }
    }
}

// Values are embedded safely.

#[tokio::test]
async fn a_hostile_value_is_embedded_as_exactly_that_string_and_stays_out_of_the_html() {
    let hostile = "quote\" backslash\\ newline\n tab\t </script><script>alert(1)</script> <!-- ${x} `y` \u{2028} \u{2029} ' end";
    let source = "export const v = process.env.FERROBASE_PUBLIC_HOSTILE\nexport const w = import.meta.env.FERROBASE_PUBLIC_HOSTILE\nexport default function Page() { return v + w }\n";
    // Through the process environment (raw) and through a double-quoted `.env` value (escapes).
    let escaped = "FERROBASE_PUBLIC_HOSTILE=\"quote\\\" backslash\\\\ newline\\n tab\t </script><script>alert(1)</script> <!-- ${x} `y` \u{2028} \u{2029} ' end\"\n";
    for (via, files, environment) in [
        ("process environment", vec![("app/index.tsx", source)], env(&[("FERROBASE_PUBLIC_HOSTILE", hostile)])),
        (".env", vec![("app/index.tsx", source), (".env", escaped)], env(&[])),
    ] {
        for minify in [false, true] {
            let dir = app_with(&files);
            let built = try_build(&dir, minify, &environment).await.unwrap_or_else(|e| panic!("{via}: {e}"));
            assert!(built.literals().contains(hostile), "{via} (minify {minify}): {:?}", built.literals());
            let html = built.files.iter().find(|(n, _)| n == "index.html").unwrap();
            let html = String::from_utf8_lossy(&html.1);
            assert!(!html.contains("alert(1)") && !html.contains("HOSTILE"), "{via}: {html}");
            // The page has its own scripts only: one `</script>` for each `<script`.
            assert_eq!(html.matches("<script").count(), html.matches("</script>").count());
        }
    }
}

// Errors of the files.

#[tokio::test]
async fn an_invalid_env_line_is_an_error_with_the_file_and_line_and_never_the_value() {
    for (name, text, line) in [
        (".env", "FERROBASE_PUBLIC_A=1\nthis is not a pair\n", 2),
        (".env.production", "A=1\n\n=novalue\n", 3),
        (".env", "1BAD=x\n", 1),
        (".env", "FERROBASE_PUBLIC_A=\"never closed SECRET-in-line\n", 1),
    ] {
        let dir = app_with(&[("app/index.tsx", "export default function Page() { return null }\n"), (name, text)]);
        let error = try_build(&dir, false, &env(&[])).await.err().expect("must fail");
        assert!(matches!(&error, BuildError::EnvFile { file, line: l, .. } if file == name && *l == line), "{name}: {error}");
        assert!(!error.to_string().contains("SECRET-in-line"), "{error}");
    }
}

#[tokio::test]
async fn the_same_environment_gives_the_same_bytes() {
    let source = "export const a = process.env.FERROBASE_PUBLIC_B\nexport const b = process.env.FERROBASE_PUBLIC_A\nexport const c = process.env.FERROBASE_PUBLIC_C\nexport default function Page() { return a + b + c }\n";
    let dir = app_with(&[("app/index.tsx", source), (".env", "FERROBASE_PUBLIC_B=2\nFERROBASE_PUBLIC_A=1\n")]);
    let first = build(&dir, &env(&[("FERROBASE_PUBLIC_C", "3")])).await;
    let second = build(&dir, &env(&[("FERROBASE_PUBLIC_C", "3")])).await;
    assert_eq!(first.files, second.files);
    let names: Vec<&str> = first.output.public_env.iter().map(|(k, _)| k.as_str()).collect();
    assert_eq!(names, ["FERROBASE_PUBLIC_A", "FERROBASE_PUBLIC_B", "FERROBASE_PUBLIC_C"]);
    // A different value is a different bundle.
    let third = build(&dir, &env(&[("FERROBASE_PUBLIC_C", "4")])).await;
    assert_ne!(first.files, third.files);
}

// The forms through `globalThis` and `global`, and the names that One needs.

#[tokio::test]
async fn a_public_value_read_through_globalthis_or_global_reaches_the_page() {
    let source = "export const a = globalThis.process.env.FERROBASE_PUBLIC_G\nexport const b = global.process.env.FERROBASE_PUBLIC_G\nexport default function Page() { return a + b }\n";
    let dir = app_with(&[("app/index.tsx", source), (".env", "FERROBASE_PUBLIC_G=value-g\n")]);
    for minify in [false, true] {
        let built = try_build(&dir, minify, &env(&[])).await.unwrap();
        let route = built.files.iter().find(|(n, _)| n.contains("route-index")).expect("the route chunk");
        let text = String::from_utf8_lossy(&route.1);
        assert!(text.matches("value-g").count() >= 2 && !text.contains("FERROBASE_PUBLIC_G"), "minify {minify}: {text}");
        assert!(built.output.warnings.iter().all(|w| !w.message.contains("FERROBASE_PUBLIC_G")), "{:?}", built.output.warnings);
    }
}

#[tokio::test]
async fn a_name_that_one_needs_is_the_builds_constant_never_the_environments_value() {
    let source = "export const a = [process.env.ONE_PLATFORM, process.env.TAMAGUI_TARGET, import.meta.env.ONE_APP_NAME, process.env.ONE_APP_NAME].join()\nexport default function Page() { return a }\n";
    let dir = app_with(&[("app/index.tsx", source)]);
    let environment =
        env(&[("ONE_PLATFORM", SECRET), ("TAMAGUI_TARGET", SECRET), ("ONE_APP_NAME", SECRET), ("TAMAGUI_ENVIRONMENT", SECRET)]);
    let built = build(&dir, &environment).await;
    assert!(holds(&built.files, SECRET).is_empty(), "{:?}", holds(&built.files, SECRET));
    let literals = built.literals();
    assert!(literals.contains("web") && literals.contains("envapp"), "{literals:?}");
}

#[tokio::test]
async fn an_app_that_uses_no_env_holds_no_secret_of_the_environment() {
    let dir = app_with(&[("app/index.tsx", "export default function Page() { return 'plain' }\n")]);
    let built = build(&dir, &env(&[("SECRET_TOKEN", SECRET), ("DATABASE_URL", SECRET)])).await;
    assert!(holds(&built.files, SECRET).is_empty(), "{:?}", holds(&built.files, SECRET));
}
