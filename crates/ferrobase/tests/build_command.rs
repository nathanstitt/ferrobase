//! The `build` command, run as the real binary: the output contract (stdout holds only the result, the
//! diagnostics are on stderr, exit codes), the JSON shapes, the error codes with file, line and column,
//! the limits, and the source map directory.
use std::{
    path::{Path, PathBuf},
    process::{Command, Output},
    sync::OnceLock,
};

use serde_json::Value;

const EXAMPLE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../example");

/// One empty directory for the `PATH` of every command: the build needs no program on the machine (no Node).
fn empty_path_dir() -> &'static Path {
    static DIR: OnceLock<tempfile::TempDir> = OnceLock::new();
    DIR.get_or_init(|| tempfile::tempdir().unwrap()).path()
}

/// The binary with an empty environment (a test adds the variables that it needs) and an empty `PATH`.
fn ferrobase(args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_ferrobase"));
    command.args(args).env_clear().env("PATH", empty_path_dir());
    command
}

/// A copy of the example app but its `node_modules` (a link to the example's), its build output and its
/// `vite.config.ts`. Ferrobase does not read that file, and with it each build of the copy gives the warning
/// `vite_config_ignored`; the test of that warning uses the example itself.
fn example_copy() -> tempfile::TempDir {
    fn copy(from: &Path, to: &Path) {
        std::fs::create_dir_all(to).unwrap();
        for entry in std::fs::read_dir(from).unwrap() {
            let entry = entry.unwrap();
            let target = to.join(entry.file_name());
            if entry.path().is_dir() {
                copy(&entry.path(), &target);
            } else {
                std::fs::copy(entry.path(), target).unwrap();
            }
        }
    }
    let app = tempfile::tempdir().unwrap();
    for entry in std::fs::read_dir(EXAMPLE).unwrap() {
        let entry = entry.unwrap();
        let name = entry.file_name();
        if name == "node_modules" || name == "dist" || name == "vite.config.ts" {
            continue;
        }
        if entry.path().is_dir() {
            copy(&entry.path(), &app.path().join(&name));
        } else {
            std::fs::copy(entry.path(), app.path().join(&name)).unwrap();
        }
    }
    std::os::unix::fs::symlink(Path::new(EXAMPLE).join("node_modules").canonicalize().unwrap(), app.path().join("node_modules")).unwrap();
    app
}

/// `ferrobase build --app <app> --out <out>` with more arguments.
fn build(app: &Path, out: &Path, more: &[&str]) -> Output {
    ferrobase(&["build", "--app", app.to_str().unwrap(), "--out", out.to_str().unwrap()]).args(more).output().unwrap()
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

/// The one JSON object on stdout.
fn json(output: &Output) -> Value {
    let text = stdout(output);
    assert_eq!(text.lines().count(), 1, "stdout must be one line: {text:?}\nstderr: {}", stderr(output));
    serde_json::from_str(&text).unwrap_or_else(|e| panic!("stdout is not JSON ({e}): {text:?}"))
}

fn write(app: &Path, file: &str, text: &str) {
    let path = app.join(file);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

/// A copy of the example app with `app/index.tsx` replaced.
fn app_with_index(text: &str) -> tempfile::TempDir {
    let app = example_copy();
    write(app.path(), "app/index.tsx", text);
    app
}

/// A build that must fail with `--json`: the exit code 1, the `error` object, nothing else on stdout.
fn failure(app: &Path) -> (Value, Output) {
    let out = tempfile::tempdir().unwrap();
    let output = build(app, &out.path().join("web"), &["--json"]);
    assert_eq!(output.status.code(), Some(1), "stdout: {}\nstderr: {}", stdout(&output), stderr(&output));
    assert!(!out.path().join("web").exists(), "a failed build writes no output");
    (json(&output), output)
}

#[test]
fn a_build_prints_the_output_path_alone_on_stdout_and_exits_0() {
    let out = tempfile::tempdir().unwrap();
    let target = out.path().join("web");
    let output = build(Path::new(EXAMPLE), &target, &[]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(stdout(&output), format!("{}\n", target.display()));
    assert!(target.join("index.html").is_file() && target.join("build.json").is_file());
}

#[test]
fn json_success_has_the_manifest_the_out_path_the_times_and_the_warnings() {
    let out = tempfile::tempdir().unwrap();
    let target = out.path().join("web");
    let output = build(Path::new(EXAMPLE), &target, &["--json"]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let result = json(&output);
    let manifest: Value = serde_json::from_slice(&std::fs::read(target.join("build.json")).unwrap()).unwrap();
    for key in ["buildId", "entry", "styles", "routes", "files", "formatVersion", "server"] {
        assert_eq!(result[key], manifest[key], "{key}");
    }
    assert_eq!(result["formatVersion"], 2);
    assert_eq!(result["server"]["entry"], "server/index.js");
    assert!(target.join("server/index.js").is_file() && target.join("server/index.js.map").is_file());
    assert_eq!(result["out"], target.to_str().unwrap());
    assert!(result["durationMs"].is_u64(), "{result}");
    assert!(result["peakMemoryBytes"].as_u64().unwrap() > 1_000_000, "{result}");
    assert!(result["warnings"].is_array());
    assert!(stdout(&output).ends_with("}\n"));
}

#[test]
fn warnings_go_to_stderr_and_also_into_the_json() {
    let out = tempfile::tempdir().unwrap();
    // The example has a vite.config.ts.
    let plain = build(Path::new(EXAMPLE), &out.path().join("a"), &[]);
    assert!(stderr(&plain).lines().any(|l| l.starts_with("warning: ") && l.contains("vite.config.ts")), "{}", stderr(&plain));
    assert!(!stdout(&plain).contains("warning"), "{}", stdout(&plain));
    let with_json = build(Path::new(EXAMPLE), &out.path().join("b"), &["--json"]);
    assert!(stderr(&with_json).contains("warning: "), "{}", stderr(&with_json));
    let warnings = json(&with_json)["warnings"].clone();
    assert_eq!(warnings.as_array().unwrap().len(), 1, "{warnings}");
    assert_eq!(warnings[0]["code"], "vite_config_ignored");
    assert_eq!(warnings[0]["file"], "vite.config.ts");
}

#[test]
fn a_vite_config_gives_exactly_one_warning_and_no_config_gives_none() {
    let app = example_copy();
    let out = tempfile::tempdir().unwrap();
    assert!(Path::new(EXAMPLE).join("vite.config.ts").is_file() && !app.path().join("vite.config.ts").exists());
    let none = build(app.path(), &out.path().join("a"), &["--json"]);
    assert_eq!(json(&none)["warnings"], serde_json::json!([]), "{}", stderr(&none));
    for name in ["vite.config.js", "vite.config.mjs"] {
        write(app.path(), name, "export default {}\n");
        let output = build(app.path(), &out.path().join(name), &["--json"]);
        let warnings = json(&output)["warnings"].clone();
        assert_eq!(warnings.as_array().unwrap().len(), 1, "{name}: {warnings}");
        assert_eq!(warnings[0]["code"], "vite_config_ignored", "{name}");
        assert_eq!(warnings[0]["file"], name);
        std::fs::remove_file(app.path().join(name)).unwrap();
    }
}

fn error_of(app: &Path) -> Value {
    let (result, output) = failure(app);
    let error = result["error"].clone();
    // The human text on stderr starts with the place, when it is known.
    let text = stderr(&output);
    let first = text.lines().find(|l| l.starts_with("error: ")).unwrap_or_else(|| panic!("no error line: {text}"));
    if let Some(file) = error["file"].as_str() {
        assert!(first.starts_with(&format!("error: {file}")), "{first}");
        // A known place is always on the line, whatever the message says.
        if let (Some(line), Some(column)) = (error["line"].as_u64(), error["column"].as_u64()) {
            assert!(first.starts_with(&format!("error: {file}:{line}:{column}: ")), "{first}");
        }
    }
    error
}

#[test]
fn a_syntax_error_names_file_line_and_column() {
    let app = app_with_index("export default function Page() {\n  return <div>\n}\n");
    let error = error_of(app.path());
    assert_eq!(error["code"], "syntax_error", "{error}");
    assert_eq!(error["file"], "app/index.tsx");
    assert!(error["line"].as_u64().unwrap() >= 2 && error["column"].as_u64().unwrap() >= 1, "{error}");
    assert!(!error["message"].as_str().unwrap().is_empty());
}

#[test]
fn an_unresolved_import_names_file_line_and_column_of_the_specifier() {
    let app = app_with_index("import React from 'react'\nimport thing from './nope'\nexport default function Page() { return thing }\n");
    let error = error_of(app.path());
    assert_eq!(error["code"], "unresolved_import", "{error}");
    assert_eq!(error["file"], "app/index.tsx");
    assert_eq!((error["line"].as_u64(), error["column"].as_u64()), (Some(2), Some(19)), "{error}");
    assert!(error["message"].as_str().unwrap().contains("./nope"));
}

#[test]
fn a_missing_export_in_app_code_names_file_line_and_column() {
    let app = app_with_index("import { zzz } from '../lib/there'\nexport default function Page() { return zzz }\n");
    write(app.path(), "lib/there.ts", "export const other = 1\n");
    let error = error_of(app.path());
    assert_eq!(error["code"], "missing_export", "{error}");
    assert_eq!(error["file"], "app/index.tsx");
    assert_eq!(error["line"], 1, "{error}");
    assert!(error["column"].as_u64().unwrap() >= 1);
    assert!(error["message"].as_str().unwrap().contains("zzz"));
}

/// `line` and `column` are 1-based and `column` counts characters (not bytes, not UTF-16 units): a place after
/// non-ASCII text is the same for Rolldown's errors and for the unresolved-import error.
#[test]
fn columns_count_characters_after_non_ascii_text_for_each_kind_of_error() {
    // Syntax error: the `=` after `const ` on line 2.
    let app = app_with_index("export default function Page() {\n  const note = '\u{e9}\u{20ac}'; const = 1\n}\n");
    let error = error_of(app.path());
    assert_eq!(error["code"], "syntax_error", "{error}");
    assert_eq!((error["line"].as_u64(), error["column"].as_u64()), (Some(2), Some(28)), "{error}");
    // Missing export: `zzz`, after a comment with two non-ASCII characters (5 bytes).
    let app = app_with_index("/* \u{e9}\u{20ac} */ import { zzz } from '../lib/there'\nexport default function Page() { return zzz }\n");
    write(app.path(), "lib/there.ts", "export const other = 1\n");
    let error = error_of(app.path());
    assert_eq!(error["code"], "missing_export", "{error}");
    assert_eq!((error["line"].as_u64(), error["column"].as_u64()), (Some(1), Some(19)), "{error}");
    // Unresolved import: the opening quote of the specifier, after non-ASCII text (28 characters; 31 bytes).
    let app = app_with_index("/* \u{e9}\u{20ac} */ import thing from './nope'\nexport default function Page() { return thing }\n");
    let error = error_of(app.path());
    assert_eq!(error["code"], "unresolved_import", "{error}");
    assert_eq!((error["line"].as_u64(), error["column"].as_u64()), (Some(1), Some(28)), "{error}");
}

#[test]
fn a_css_error_names_file_line_and_column() {
    let app = example_copy();
    write(app.path(), "app/_layout.tsx", "import '../style.css'\nexport { Slot as default } from 'one'\n");
    write(app.path(), "style.css", ".a { color: red }\n.b {\n  color: ;;; }}}\n");
    let error = error_of(app.path());
    assert_eq!(error["code"], "css_error", "{error}");
    assert_eq!(error["file"], "style.css");
    assert!(error["line"].as_u64().unwrap() >= 2 && error["column"].as_u64().unwrap() >= 1, "{error}");
}

#[test]
fn a_route_conflict_names_both_files() {
    let app = example_copy();
    write(app.path(), "app/about.tsx", "export default function A() { return null }\n");
    write(app.path(), "app/about+ssg.tsx", "export default function B() { return null }\n");
    let error = error_of(app.path());
    assert_eq!(error["code"], "route_conflict", "{error}");
    assert!(["app/about.tsx", "app/about+ssg.tsx"].contains(&error["file"].as_str().unwrap()), "{error}");
    let message = error["message"].as_str().unwrap();
    assert!(message.contains("app/about.tsx") && message.contains("app/about+ssg.tsx"), "{message}");
}

#[test]
fn all_errors_are_reported_up_to_20_then_the_rest_is_counted() {
    let app = example_copy();
    for n in 0..25 {
        write(app.path(), &format!("app/p{n:02}.tsx"), "import x from './missing'\nexport default function P() { return x }\n");
    }
    let (result, output) = failure(app.path());
    let errors = result["errors"].as_array().expect("errors, more than one");
    assert_eq!(errors.len(), 20, "{result}");
    assert_eq!(result["error"], errors[0]);
    assert_eq!(result["omittedErrors"], 5);
    assert!(errors.iter().all(|e| e["code"] == "unresolved_import" && e["file"].as_str().unwrap().starts_with("app/p")), "{result}");
    let text = stderr(&output);
    assert_eq!(text.lines().filter(|l| l.starts_with("error: app/p")).count(), 20, "{text}");
    assert!(text.lines().any(|l| l == "error: and 5 more"), "{text}");
}

#[test]
fn two_errors_give_an_errors_array_and_one_error_gives_none() {
    let app = example_copy();
    write(app.path(), "app/a.tsx", "import x from './missing'\nexport default function P() { return x }\n");
    write(app.path(), "app/b.tsx", "import y from './missing'\nexport default function P() { return y }\n");
    let (result, _) = failure(app.path());
    assert_eq!(result["errors"].as_array().unwrap().len(), 2, "{result}");
    assert_eq!(result["error"], result["errors"][0]);
    assert!(result.get("omittedErrors").is_none());
    std::fs::remove_file(app.path().join("app/b.tsx")).unwrap();
    let (result, _) = failure(app.path());
    assert!(result.get("errors").is_none(), "{result}");
}

#[test]
fn without_json_a_failure_prints_nothing_on_stdout_and_one_error_line() {
    let app = app_with_index("import thing from './nope'\nexport default function Page() { return thing }\n");
    let out = tempfile::tempdir().unwrap();
    let output = build(app.path(), &out.path().join("web"), &[]);
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty(), "{}", stdout(&output));
    let text = stderr(&output);
    let errors: Vec<&str> = text.lines().filter(|l| l.starts_with("error: ")).collect();
    assert_eq!(errors.len(), 1, "{text}");
    assert!(errors[0].starts_with("error: app/index.tsx:1:19: "), "{}", errors[0]);
}

#[test]
fn a_server_code_error_has_a_code_and_the_file() {
    let app = example_copy();
    write(app.path(), "server/index.ts", "import { x } from './nowhere'\nexport default x\n");
    let (result, _) = failure(app.path());
    assert_eq!(result["error"]["code"], "unresolved_import", "{result}");
    assert_eq!(result["error"]["file"], "server/index.ts", "{result}");
    assert!(result["error"]["message"].as_str().unwrap().contains("nowhere"), "{result}");
}

/// A copy of the example with the server code and the npm packages of the build crate's fixture `name`: its
/// `node_modules` is a directory with a link to each package of the example's, and a copy of each fixture package.
fn example_with_server_fixture(name: &str) -> tempfile::TempDir {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("../ferrobase-build/tests").join(name);
    let app = example_copy();
    let modules = app.path().join("node_modules");
    std::fs::remove_file(&modules).unwrap();
    std::fs::create_dir(&modules).unwrap();
    for entry in std::fs::read_dir(Path::new(EXAMPLE).join("node_modules")).unwrap() {
        let entry = entry.unwrap();
        std::os::unix::fs::symlink(entry.path().canonicalize().unwrap(), modules.join(entry.file_name())).unwrap();
    }
    let mut packages = 0;
    for entry in std::fs::read_dir(fixture.join("node_modules")).unwrap() {
        let entry = entry.unwrap();
        for file in std::fs::read_dir(entry.path()).unwrap() {
            let file = file.unwrap();
            assert!(file.file_type().unwrap().is_file(), "{}: a fixture package is flat", file.path().display());
            write(
                app.path(),
                &format!("node_modules/{}/{}", entry.file_name().to_string_lossy(), file.file_name().to_string_lossy()),
                &std::fs::read_to_string(file.path()).unwrap(),
            );
        }
        packages += 1;
    }
    assert!(packages > 0, "the fixture {name} has no package");
    write(app.path(), "server/index.ts", &std::fs::read_to_string(fixture.join("server/index.ts")).unwrap());
    app
}

#[test]
fn a_server_module_error_reaches_the_command_in_json_and_in_text() {
    let app = example_with_server_fixture("fixture-server-builtin");
    let out = tempfile::tempdir().unwrap();
    let (result, output) = failure(app.path());
    assert_eq!(result["error"]["code"], "server_node_builtin", "{result}");
    let message = result["error"]["message"].as_str().unwrap();
    assert!(message.contains("reads-fs") && message.contains("server/index.ts"), "{message}");
    assert!(stderr(&output).lines().any(|l| l.starts_with("error: ") && l.contains("reads-fs")), "{}", stderr(&output));
    let text = build(app.path(), &out.path().join("text"), &[]);
    assert_eq!(text.status.code(), Some(1));
    assert!(text.stdout.is_empty(), "{}", stdout(&text));
    assert!(stderr(&text).lines().any(|l| l.starts_with("error: ") && l.contains("reads-fs")), "{}", stderr(&text));
}

#[test]
fn the_install_script_warning_of_the_server_module_reaches_the_command_in_json_and_in_text() {
    let app = example_with_server_fixture("fixture-server-install-script");
    let out = tempfile::tempdir().unwrap();
    let with_json = build(app.path(), &out.path().join("json"), &["--json"]);
    assert_eq!(with_json.status.code(), Some(0), "{}", stderr(&with_json));
    let result = json(&with_json);
    let warnings = result["warnings"].as_array().unwrap().clone();
    let codes: Vec<&str> = warnings.iter().map(|w| w["code"].as_str().unwrap()).collect();
    assert_eq!(codes, ["server_install_script"], "{warnings:?}");
    assert!(warnings[0]["message"].as_str().unwrap().contains("has-postinstall"), "{warnings:?}");
    let code = std::fs::read_to_string(out.path().join("json/server/index.js")).unwrap();
    assert!(code.contains("ferrobase:server"), "{code}");
    let text = build(app.path(), &out.path().join("text"), &[]);
    assert_eq!(text.status.code(), Some(0), "{}", stderr(&text));
    assert_eq!(stdout(&text), format!("{}\n", out.path().join("text").display()));
    let text_stderr = stderr(&text);
    let lines: Vec<&str> = text_stderr.lines().filter(|l| l.starts_with("warning: ")).collect();
    assert_eq!(lines.len(), 1, "{text_stderr}");
    assert!(lines[0].contains("has-postinstall"), "{}", lines[0]);
}

/// Each error and warning code of the server module has its row in the tables of README.md, with a cause and a
/// remedy.
#[test]
fn the_codes_of_the_server_module_are_in_the_readme() {
    let readme = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../README.md")).unwrap();
    let codes = [
        "server_node_builtin",
        "server_native_addon",
        "server_imports_schema",
        "server_external_import",
        "server_require",
        "server_optional_require",
        "server_install_script",
    ];
    for code in codes {
        let row = readme
            .lines()
            .find(|l| l.starts_with(&format!("| `{code}` |")))
            .unwrap_or_else(|| panic!("README.md has no table row for {code}"));
        let cells: Vec<&str> = row.split(" | ").collect();
        assert_eq!(cells.len(), 3, "{code}: a row has the code, the cause and the remedy: {row}");
        assert!(cells[1].len() > 10 && cells[2].len() > 10, "{row}");
    }
}

/// The output holds the server code in full text, so the README tells the user not to put it on a static host,
/// and tells what the server map holds (the test `the_server_map_holds_no_source_text...` of ferrobase-build pins it).
#[test]
fn the_readme_tells_that_the_server_bundle_is_not_for_a_static_host() {
    let readme = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../README.md")).unwrap();
    let paragraph = readme
        .split("\n\n")
        .find(|p| p.starts_with("The server bundle is the app's server code"))
        .unwrap_or_else(|| panic!("README.md has no paragraph on the server bundle"));
    for words in [
        "never minified",
        "all of the source text of the server code",
        "Do not upload or publish the output directory as it is to a static host or a CDN",
        "`ferrobase serve --prebuilt`",
        "no source text (no `sourcesContent`)",
    ] {
        assert!(paragraph.contains(words), "the paragraph does not say \"{words}\": {paragraph}");
    }
}

#[test]
fn a_directory_that_is_not_a_build_is_refused_and_the_stray_path_is_named() {
    let out = tempfile::tempdir().unwrap();
    std::fs::write(out.path().join("precious.txt"), "keep").unwrap();
    let output = build(Path::new(EXAMPLE), out.path(), &["--json"]);
    assert_eq!(output.status.code(), Some(1));
    let error = json(&output)["error"].clone();
    assert_eq!(error["code"], "output_not_a_build", "{error}");
    assert!(error["message"].as_str().unwrap().contains("precious.txt"), "{error}");
    assert_eq!(std::fs::read_to_string(out.path().join("precious.txt")).unwrap(), "keep");
}

/// A build of format 1 (before the server bundle) is a build, but the build cannot read its manifest: the message
/// says that, and tells the user to delete the directory. The directory stays as it was.
#[test]
fn a_build_of_an_older_format_in_the_output_is_refused_with_a_delete_remedy() {
    let out = tempfile::tempdir().unwrap();
    let manifest = r#"{"buildId": "x", "entry": "assets/entry-a.js", "files": {}, "formatVersion": 1, "routes": {}, "styles": []}"#;
    std::fs::write(out.path().join("build.json"), manifest).unwrap();
    std::fs::write(out.path().join("index.html"), "<!doctype html>").unwrap();
    let output = build(Path::new(EXAMPLE), out.path(), &["--json"]);
    assert_eq!(output.status.code(), Some(1));
    let error = json(&output)["error"].clone();
    assert_eq!(error["code"], "output_older_format", "{error}");
    let message = error["message"].as_str().unwrap();
    assert!(message.contains("holds a build of an older format"), "{message}");
    assert!(message.contains("formatVersion 1"), "{message}");
    assert!(message.contains("delete the directory"), "{message}");
    assert_eq!(std::fs::read_to_string(out.path().join("build.json")).unwrap(), manifest);
}

#[test]
fn a_usage_error_exits_2_and_the_cache_flag_does_not_exist() {
    let out = tempfile::tempdir().unwrap();
    let target = out.path().join("web");
    let target = target.to_str().unwrap();
    for args in [
        vec!["build", "--app", EXAMPLE],
        vec!["build", "--app", EXAMPLE, "--out", target, "--cache", "x"],
        vec!["build", "--app", EXAMPLE, "--out", target, "--time-limit", "soon"],
        vec!["build", "--app", EXAMPLE, "--out", target, "--time-limit", "-1"],
        // Too large for a `Duration`: a usage error, not a panic (exit 101).
        vec!["build", "--app", EXAMPLE, "--out", target, "--json", "--time-limit", "1e30"],
        vec!["build", "--app", EXAMPLE, "--out", target, "--max-memory", "lots"],
    ] {
        let output = ferrobase(&args).output().unwrap();
        assert_eq!(output.status.code(), Some(2), "{args:?}: {}", stderr(&output));
        assert!(output.stdout.is_empty());
    }
}

fn walk(dir: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            files.extend(walk(&path));
        } else {
            files.push(path);
        }
    }
    files
}

#[test]
fn a_source_map_directory_gets_the_maps_and_the_output_has_none() {
    let out = tempfile::tempdir().unwrap();
    let maps = out.path().join("maps");
    let target = out.path().join("web");
    let output = build(Path::new(EXAMPLE), &target, &["--source-maps", maps.to_str().unwrap()]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let in_maps: Vec<_> = walk(&maps).into_iter().filter(|p| p.extension().is_some_and(|e| e == "map")).collect();
    assert!(!in_maps.is_empty(), "no map in {}", maps.display());
    // The server bundle has its own map in the output (it is never served), whatever the flag says.
    let server_map = target.join("server/index.js.map");
    assert!(server_map.is_file());
    for file in walk(&target) {
        assert!(file == server_map || file.extension().is_none_or(|e| e != "map"), "{} is in the output", file.display());
        if file.extension().is_some_and(|e| e == "js") {
            assert!(!std::fs::read_to_string(&file).unwrap().contains("sourceMappingURL"), "{}", file.display());
        }
    }
    // Without the flag, no map of a web file is written anywhere.
    let plain = out.path().join("plain");
    assert_eq!(build(Path::new(EXAMPLE), &plain, &[]).status.code(), Some(0));
    let server_map = plain.join("server/index.js.map");
    assert!(walk(&plain).iter().all(|p| *p == server_map || p.extension().is_none_or(|e| e != "map")));
}

#[test]
fn no_minify_writes_larger_readable_code() {
    let out = tempfile::tempdir().unwrap();
    let size = |name: &str, more: &[&str]| -> u64 {
        let target = out.path().join(name);
        let output = build(Path::new(EXAMPLE), &target, &[more, &["--json"]].concat());
        assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
        json(&output)["files"].as_object().unwrap().values().map(|f| f["bytes"].as_u64().unwrap()).sum()
    };
    let minified = size("min", &[]);
    let readable = size("raw", &["--no-minify"]);
    assert!(readable > minified, "{readable} !> {minified}");
}

/// The files of a directory with their content, for a comparison.
fn snapshot(dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut files: Vec<_> =
        walk(dir).into_iter().map(|p| (p.strip_prefix(dir).unwrap().to_path_buf(), std::fs::read(&p).unwrap())).collect();
    files.sort();
    files
}

/// The time of day of a log line, in seconds: each line of the log starts with its UTC time
/// (`2026-12-08T00:09:36.064618Z`). `None` for a line with no time.
fn log_seconds(line: &str) -> Option<f64> {
    let time = line.split_whitespace().next()?.split_once('T')?.1.strip_suffix('Z')?;
    let mut parts = time.split(':');
    let hours: f64 = parts.next()?.parse().ok()?;
    let minutes: f64 = parts.next()?.parse().ok()?;
    let seconds: f64 = parts.next()?.parse().ok()?;
    Some(hours * 3600.0 + minutes * 60.0 + seconds)
}

/// The time from the first line of `log` to the first line that holds `needle`, in seconds (across midnight too).
/// The first line is the event "loading the app", logged right after the limit's clock started.
fn log_offset(log: &str, needle: &str) -> Option<f64> {
    let start = log.lines().find_map(log_seconds)?;
    let at = log.lines().find(|line| line.contains(needle)).and_then(log_seconds)?;
    Some((at - start).rem_euclid(86_400.0))
}

/// The time from the first line of `log` to its last line with a time, in seconds.
fn log_span(log: &str) -> Option<f64> {
    let start = log.lines().find_map(log_seconds)?;
    let end = log.lines().filter_map(log_seconds).next_back()?;
    Some((end - start).rem_euclid(86_400.0))
}

/// A limit text that no earlier run of a sweep used: each run of a sweep has its own limit.
fn new_limit(seconds: f64, tried: &mut Vec<String>) -> String {
    let mut millis = (seconds * 1000.0).round().max(10.0);
    loop {
        let limit = format!("{}", millis / 1000.0);
        if !tried.contains(&limit) {
            tried.push(limit.clone());
            return limit;
        }
        millis += 10.0;
    }
}

/// The most runs of a sweep. Each run aims from the evidence of the runs before it, so a sweep that needs more
/// runs than this shows a machine whose step times change by more than the window at each run.
const SWEEP_RUNS: usize = 40;

/// The time limit stops the build in the web step, and the output stays as it was; beside it, only a staging
/// directory of a step that the exit killed may be left, and the next build sweeps it (races, item 4). The window is
/// the web step, whose length depends on the machine and its load: the first build (no limit) is the evidence that
/// aims the first limit at the middle of the web step, and each run that misses the window gives the evidence for
/// the next limit. A run that ended in an earlier step moves the limit later by one eighth (at least 20 ms); a run
/// that passed the web step (the build ended) aims again at the middle of the web step of that run.
#[test]
fn the_time_limit_stops_the_build_and_leaves_the_output_as_it_was() {
    let app = example_copy();
    let parent = tempfile::tempdir().unwrap();
    let target = parent.path().join("web");
    let first = build(app.path(), &target, &[]);
    assert_eq!(first.status.code(), Some(0), "{}", stderr(&first));
    let mut before = snapshot(&target);
    let entries = |dir: &Path| -> Vec<_> {
        let mut names: Vec<_> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name()).collect();
        names.sort();
        names
    };
    let parent_before = entries(parent.path());
    // The middle of the web step of a build that ran to its end.
    let aim = |log: &str| -> f64 {
        let web = log_offset(log, "building the web app").unwrap_or_else(|| panic!("no start of the web step in the log:\n{log}"));
        let end = log_span(log).unwrap_or(web);
        web + (end - web) / 2.0
    };
    let mut seconds = aim(&stderr(&first));
    let mut tried = Vec::new();
    let mut runs = Vec::new();
    for _ in 0..SWEEP_RUNS {
        let limit = new_limit(seconds, &mut tried);
        let output = build(app.path(), &target, &["--json", "--time-limit", &limit]);
        let log = stderr(&output);
        if output.status.code() == Some(0) {
            // The limit came after the web step of this run: the build wrote its output again (the same files).
            runs.push(format!("{limit} s: the build ended"));
            before = snapshot(&target);
            seconds = aim(&log);
            continue;
        }
        assert_eq!(output.status.code(), Some(1), "{log}");
        let error = json(&output)["error"].clone();
        assert_eq!(error["code"], "time_limit", "{error}");
        let message = error["message"].as_str().unwrap();
        assert!(message.contains("time limit") && message.contains(&limit), "{message}");
        assert_eq!(snapshot(&target), before, "the output changed at {limit} s");
        // A step that the exit killed in a long synchronous section can leave its staging directory (races, item 4):
        // only such a directory may be new beside the output, and nothing else changed there.
        let after = entries(parent.path());
        assert!(parent_before.iter().all(|name| after.contains(name)), "an entry beside the output is gone at {limit} s: {after:?}");
        let left: Vec<_> = after.iter().filter(|name| !parent_before.contains(name)).collect();
        assert!(
            left.iter().all(|name| name.to_string_lossy().starts_with(".web.building-")),
            "a directory that is not a staging directory is left at {limit} s: {left:?}"
        );
        // The next build sweeps it at its start (`remove_leftovers`), and writes the same output. 0 means no limit.
        let next = build(app.path(), &target, &["--time-limit", "0"]);
        assert_eq!(next.status.code(), Some(0), "{}", stderr(&next));
        assert_eq!(entries(parent.path()), parent_before, "the next build left a staging directory after the stop at {limit} s");
        before = snapshot(&target);
        if message.contains("building the web app") {
            return;
        }
        runs.push(format!("{limit} s: {message}"));
        seconds += (seconds / 8.0).max(0.02);
    }
    panic!("no limit stopped the build inside the web step in {SWEEP_RUNS} runs: {runs:#?}");
}

/// After a limit the process exits at once: a blocking task that still runs does not hold the exit. The
/// blocking task is the evaluation of a `schema.ts` that loops: QuickJS runs it on a blocking thread until its own
/// load limit (5 s), and the `schema_evaluation` span closes on that thread when the evaluation ends. The proof is
/// by events, not by a clock: the limit stopped the build while the evaluation ran (the bundle of the schema was
/// done, and the result is `time_limit`, not the schema's own timeout), and the process ended before the
/// evaluation did (no `schema_evaluation` line). A close line of the bundle with its `duration_ms` shows that the
/// bundle future ended, and the evaluation starts in the same poll (no wait between the two); a bundle that a limit
/// stopped closes with no `duration_ms`. A limit that fires before the end of the bundle proves nothing, because
/// then no blocking task runs; one that fires after the evaluation's own limit (5 s after the bundle) gives the
/// schema's error, not `time_limit`. The bundle time depends on the machine and its load, so the limit is aimed
/// from evidence: a first run with no limit (the schema's own limit ends it) shows when the bundle ended, the limit
/// is aimed one second after that, and each run that misses the window gives the evidence for the next limit.
#[test]
fn a_limit_ends_the_process_promptly() {
    let app = example_copy();
    write(app.path(), "packages/notes/schema.ts", "let n = 0\nwhile (n >= 0) {\n    n++\n}\nexport default n\n");
    let parent = tempfile::tempdir().unwrap();
    let target = parent.path().join("web");
    let bundle_closed = |log: &str| log.lines().any(|line| line.contains("schema_bundle{package=\"notes\" duration_ms="));
    // One second after the end of the bundle of a run that passed the window.
    let aim = |log: &str| -> f64 {
        log_offset(log, "schema_bundle{package=\"notes\" duration_ms=").unwrap_or_else(|| panic!("no end of the bundle in the log:\n{log}"))
            + 1.0
    };
    let mut limit_seconds = None;
    let mut tried = Vec::new();
    let mut runs = Vec::new();
    for _ in 0..SWEEP_RUNS {
        let limit = match limit_seconds {
            Some(seconds) => new_limit(seconds, &mut tried),
            None => "0".to_string(),
        };
        let output = build(app.path(), &target, &["--json", "--time-limit", &limit]);
        let log = stderr(&output);
        assert_eq!(output.status.code(), Some(1), "{log}");
        assert!(!target.exists());
        let error = json(&output)["error"].clone();
        if error["code"] != "time_limit" {
            // The window was passed: the evaluation ran to its own limit. Its log shows when the bundle ended.
            assert_eq!(error["code"], "app_invalid", "{error}\n{log}");
            assert!(error["message"].as_str().unwrap().contains("time limit of 5000 ms"), "{error}");
            assert!(log.contains("schema_evaluation"), "{log}");
            runs.push(format!("{limit} s: the evaluation ended by its own limit"));
            limit_seconds = Some(aim(&log));
            continue;
        }
        assert!(error["message"].as_str().unwrap().contains("loading the app"), "{error}");
        assert!(!log.contains("schema_evaluation"), "the process waited for the evaluation to end:\n{log}");
        if bundle_closed(&log) {
            return;
        }
        // The limit fired before the end of the bundle: one more second, less than the 5 s window.
        runs.push(format!("{limit} s: the limit fired before the end of the bundle"));
        limit_seconds = limit_seconds.map(|seconds| seconds + 1.0);
    }
    panic!("no limit fired after the bundle of the schema was done in {SWEEP_RUNS} runs: {runs:#?}");
}

#[test]
fn the_memory_limit_is_checked_by_sampling_the_resident_size() {
    let app = example_copy();
    let parent = tempfile::tempdir().unwrap();
    let target = parent.path().join("web");
    // The process is above 1 MB before it starts.
    let output = build(app.path(), &target, &["--json", "--max-memory", "1"]);
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    let error = json(&output)["error"].clone();
    assert_eq!(error["code"], "memory_limit", "{error}");
    assert!(error["message"].as_str().unwrap().contains("1 MB"), "{error}");
    assert!(!target.exists());
    assert_eq!(std::fs::read_dir(parent.path()).unwrap().count(), 0, "a temporary directory is left");
    let ok = build(app.path(), &target, &["--json", "--max-memory", "100000"]);
    assert_eq!(ok.status.code(), Some(0), "{}", stderr(&ok));
    assert!(json(&ok)["peakMemoryBytes"].as_u64().unwrap() < 100_000 * 1024 * 1024);
}

#[test]
fn json_output_has_no_absolute_path_of_the_machine() {
    let app = example_copy();
    write(app.path(), "app/bad.tsx", "import x from './nope'\nexport default function P() { return x }\n");
    let cwd = app.path().parent().unwrap().to_path_buf();
    let name = app.path().file_name().unwrap().to_str().unwrap().to_string();
    let out_name = format!("{name}-out");
    let run = || {
        let mut command = ferrobase(&["build", "--app", &name, "--out", &out_name, "--json"]);
        command.current_dir(&cwd);
        command.output().unwrap()
    };
    let failed = run();
    assert_eq!(failed.status.code(), Some(1));
    std::fs::remove_file(app.path().join("app/bad.tsx")).unwrap();
    let ok = run();
    assert_eq!(ok.status.code(), Some(0), "{}", stderr(&ok));
    let _ = std::fs::remove_dir_all(cwd.join(&out_name));
    let canonical = cwd.canonicalize().unwrap();
    for output in [&failed, &ok] {
        let text = stdout(output);
        for root in [cwd.to_str().unwrap(), canonical.to_str().unwrap(), "/Users/", "/home/", "/private/"] {
            assert!(!text.contains(root), "{root} is in: {text}");
        }
    }
}

/// Builds `app` by its absolute path, from a cwd that is another directory, and checks that no byte on stdout, and no `error:` line on stderr, names the app, its real path, the temp directory or a home
/// directory. Returns the JSON error.
fn error_without_paths(app: &tempfile::TempDir) -> Value {
    let cwd = tempfile::tempdir().unwrap();
    let mut command = ferrobase(&["build", "--app", app.path().to_str().unwrap(), "--out", "web-out", "--json"]);
    command.current_dir(cwd.path());
    let output = command.output().unwrap();
    assert_eq!(output.status.code(), Some(1), "stdout: {}\nstderr: {}", stdout(&output), stderr(&output));
    let canonical = app.path().canonicalize().unwrap();
    let temp = std::env::temp_dir();
    // The log lines of `tracing` on stderr name the app (a span field); the `error:` lines do not.
    let error_lines: String = stderr(&output).lines().filter(|l| l.starts_with("error: ")).collect::<Vec<_>>().join("\n");
    for text in [stdout(&output), error_lines] {
        for root in [
            app.path().to_str().unwrap(),
            canonical.to_str().unwrap(),
            cwd.path().to_str().unwrap(),
            temp.to_str().unwrap().trim_end_matches('/'),
            "/Users/",
            "/home/",
            "/private/",
            "/var/folders",
        ] {
            assert!(!text.contains(root), "{root} is in: {text}");
        }
    }
    json(&output)["error"].clone()
}

#[test]
fn a_server_file_with_an_unresolved_import_has_no_absolute_path_and_a_place() {
    let app = example_copy();
    write(app.path(), "server/index.ts", "import { x } from './nowhere'\nexport default x\n");
    let error = error_without_paths(&app);
    assert_eq!(error["code"], "unresolved_import", "{error}");
    assert_eq!(error["file"], "server/index.ts", "{error}");
    assert_eq!((error["line"].as_u64(), error["column"].as_u64()), (Some(1), Some(19)), "{error}");
    assert!(error["message"].as_str().unwrap().contains("./nowhere"), "{error}");
}

#[test]
fn a_broken_schema_has_no_absolute_path() {
    let app = example_copy();
    write(app.path(), "packages/notes/schema.ts", "export default {\n");
    let error = error_without_paths(&app);
    assert!(error["message"].as_str().unwrap().contains("schema.ts"), "{error}");
}

#[test]
fn server_code_that_throws_at_load_has_no_absolute_path() {
    let app = example_copy();
    write(app.path(), "server/index.ts", "throw new Error('boom at load')\n");
    let error = error_without_paths(&app);
    assert_eq!(error["code"], "server_code_invalid", "{error}");
    assert!(error["message"].as_str().unwrap().contains("boom at load"), "{error}");
}

/// An app that has Tailwind: the example, with a `node_modules` of its own that links each package of the
/// example's and adds `tailwindcss` from the test fixture of the build crate.
fn tailwind_app(css: &str) -> tempfile::TempDir {
    let app = example_copy();
    std::fs::remove_file(app.path().join("node_modules")).unwrap();
    let modules = app.path().join("node_modules");
    std::fs::create_dir(&modules).unwrap();
    for entry in std::fs::read_dir(Path::new(EXAMPLE).join("node_modules")).unwrap() {
        let entry = entry.unwrap();
        if !entry.file_name().to_string_lossy().starts_with('.') {
            std::os::unix::fs::symlink(entry.path().canonicalize().unwrap(), modules.join(entry.file_name())).unwrap();
        }
    }
    let tailwind = Path::new(env!("CARGO_MANIFEST_DIR")).join("../ferrobase-build/tests/fixture-uniwind/node_modules/tailwindcss");
    std::os::unix::fs::symlink(tailwind.canonicalize().unwrap(), modules.join("tailwindcss")).unwrap();
    write(app.path(), "global.css", css);
    write(app.path(), "app/_layout.tsx", "import '../global.css'\nexport { Slot as default } from 'one'\n");
    app
}

#[test]
fn debug_star_in_the_environment_stops_a_tailwind_build_with_the_tailwind_code_and_writes_no_log() {
    let good = tailwind_app("@import 'tailwindcss';\n");
    let out = tempfile::tempdir().unwrap();
    let cwd = tempfile::tempdir().unwrap();
    let run = |app: &Path, dir: &str, debug: bool| {
        let mut command = ferrobase(&["build", "--app", app.to_str().unwrap(), "--out", out.path().join(dir).to_str().unwrap(), "--json"]);
        command.current_dir(cwd.path());
        if debug {
            command.env("DEBUG", "*");
        }
        command.output().unwrap()
    };
    // Without DEBUG the Tailwind app builds.
    let ok = run(good.path(), "plain", false);
    assert_eq!(ok.status.code(), Some(0), "{}", stderr(&ok));
    // With DEBUG the scanner would write log files into the working directory: the build stops.
    let failed = run(good.path(), "debug", true);
    assert_eq!(failed.status.code(), Some(1), "{}", stderr(&failed));
    let error = json(&failed)["error"].clone();
    assert_eq!(error["code"], "tailwind_error", "{error}");
    assert_eq!(error["file"], "global.css");
    assert!(error["message"].as_str().unwrap().contains("DEBUG"), "{error}");
    assert!(!out.path().join("debug").exists());
    assert_eq!(std::fs::read_dir(cwd.path()).unwrap().count(), 0, "a log file was written");
    // An app with no Tailwind does not care.
    let example = run(Path::new(EXAMPLE), "example", true);
    assert_eq!(example.status.code(), Some(0), "{}", stderr(&example));
}
