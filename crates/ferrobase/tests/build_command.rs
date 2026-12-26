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
    DIR.get_or_init(ferrobase_testlog::private_tempdir).path()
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
    let app = ferrobase_testlog::private_tempdir();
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
    let out = ferrobase_testlog::private_tempdir();
    let output = build(app, &out.path().join("web"), &["--json"]);
    assert_eq!(output.status.code(), Some(1), "stdout: {}\nstderr: {}", stdout(&output), stderr(&output));
    assert!(!out.path().join("web").exists(), "a failed build writes no output");
    (json(&output), output)
}

#[test]
fn a_build_prints_the_output_path_alone_on_stdout_and_exits_0() {
    let out = ferrobase_testlog::private_tempdir();
    let target = out.path().join("web");
    let output = build(Path::new(EXAMPLE), &target, &[]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(stdout(&output), format!("{}\n", target.display()));
    assert!(target.join("index.html").is_file() && target.join("build.json").is_file());
}

#[test]
fn json_success_has_the_manifest_the_out_path_the_times_and_the_warnings() {
    let out = ferrobase_testlog::private_tempdir();
    let target = out.path().join("web");
    let output = build(Path::new(EXAMPLE), &target, &["--json"]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let result = json(&output);
    let manifest: Value = serde_json::from_slice(&std::fs::read(target.join("build.json")).unwrap()).unwrap();
    for key in ["build", "buildId", "entry", "styles", "routes", "files", "formatVersion", "server"] {
        assert_eq!(result[key], manifest[key], "{key}");
    }
    assert_eq!(result["formatVersion"], 5);
    // One entry module for each package with server code, in the load order: `drive` needs `notes`.
    let entries: Vec<&str> = result["server"]["packages"].as_array().unwrap().iter().map(|p| p["entry"].as_str().unwrap()).collect();
    assert_eq!(entries, ["server/calendar.js", "server/contacts.js", "server/driveref.js", "server/notes.js", "server/drive.js"]);
    for entry in entries {
        assert!(target.join(entry).is_file() && target.join(format!("{entry}.map")).is_file(), "{entry}");
    }
    assert_eq!(result["out"], target.to_str().unwrap());
    assert!(result["durationMs"].is_u64(), "{result}");
    assert!(result["peakMemoryBytes"].as_u64().unwrap() > 1_000_000, "{result}");
    assert!(result["warnings"].is_array());
    assert!(stdout(&output).ends_with("}\n"));
}

/// E6 (plan 4e, Task 4): the command gives the client parts of the manifests to the build, so a package whose manifest
/// names `client.routes` is mounted at `/<package>/`. With no `client.routes` the same files give no mount.
#[test]
fn ferrobase_build_mounts_the_routes() {
    let app = example_copy();
    write(app.path(), "packages/notes/routes/index.tsx", "export default function Index() { return 'MARKER_NOTES_INDEX' }\n");
    write(app.path(), "packages/notes/routes/[id].tsx", "export default function Note() { return 'MARKER_NOTES_ID' }\n");
    let out = ferrobase_testlog::private_tempdir();
    let output = build(app.path(), &out.path().join("web"), &["--json"]);
    assert_eq!(output.status.code(), Some(0), "stdout: {}\nstderr: {}", stdout(&output), stderr(&output));
    let result = json(&output);
    let routes = &result["routes"];
    for route in ["/notes/index", "/notes/[id]"] {
        let chunk = routes[route].as_str().unwrap_or_else(|| panic!("no route {route}: {routes}"));
        let text = std::fs::read_to_string(out.path().join("web").join(chunk)).unwrap();
        assert!(text.contains("MARKER_NOTES_"), "{route}: {chunk}");
    }
    let manifest: Value = serde_json::from_slice(&std::fs::read(out.path().join("web/build.json")).unwrap()).unwrap();
    assert_eq!(manifest["routes"], *routes);

    // The twin: a package with no `routes` directory mounts nothing.
    let plain = example_copy();
    std::fs::remove_dir_all(plain.path().join("packages/notes/routes")).unwrap();
    let output = build(plain.path(), &out.path().join("plain"), &["--json"]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert!(json(&output)["routes"].as_object().unwrap().keys().all(|route| !route.starts_with("/notes")));
}

#[test]
fn warnings_go_to_stderr_and_also_into_the_json() {
    let out = ferrobase_testlog::private_tempdir();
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
    let out = ferrobase_testlog::private_tempdir();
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
    let out = ferrobase_testlog::private_tempdir();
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
    write(app.path(), "packages/notes/server/index.ts", "import { x } from './nowhere'\nexport default x\n");
    let (result, _) = failure(app.path());
    assert_eq!(result["error"]["code"], "unresolved_import", "{result}");
    assert_eq!(result["error"]["file"], "packages/notes/server/index.ts", "{result}");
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
    write(app.path(), "packages/notes/server/index.ts", &std::fs::read_to_string(fixture.join("packages/notes/server/index.ts")).unwrap());
    app
}

#[test]
fn a_server_module_error_reaches_the_command_in_json_and_in_text() {
    let app = example_with_server_fixture("fixture-server-builtin");
    let out = ferrobase_testlog::private_tempdir();
    let (result, output) = failure(app.path());
    assert_eq!(result["error"]["code"], "server_node_builtin", "{result}");
    let message = result["error"]["message"].as_str().unwrap();
    assert!(message.contains("reads-fs") && message.contains("packages/notes/server/index.ts"), "{message}");
    assert!(stderr(&output).lines().any(|l| l.starts_with("error: ") && l.contains("reads-fs")), "{}", stderr(&output));
    let text = build(app.path(), &out.path().join("text"), &[]);
    assert_eq!(text.status.code(), Some(1));
    assert!(text.stdout.is_empty(), "{}", stdout(&text));
    assert!(stderr(&text).lines().any(|l| l.starts_with("error: ") && l.contains("reads-fs")), "{}", stderr(&text));
}

/// Plan wrong-side-imports, Task 2: server code that reaches `react-dom/client` through an npm module fails with
/// `client_code_imported`, and the message has the whole import chain.
#[test]
fn a_client_module_in_the_server_code_reaches_the_command_with_its_chain() {
    let app = example_with_server_fixture("fixture-server-client-code");
    let (result, _) = failure(app.path());
    assert_eq!(result["error"]["code"], "client_code_imported", "{result}");
    assert_eq!(result["error"]["file"], "node_modules/mailer/index.js", "{result}");
    let message = result["error"]["message"].as_str().unwrap_or_default();
    assert!(
        message.contains("import chain: packages/notes/server/index.ts > node_modules/mailer/index.js > react-dom/client"),
        "{message}"
    );
}

#[test]
fn the_install_script_warning_of_the_server_module_reaches_the_command_in_json_and_in_text() {
    let app = example_with_server_fixture("fixture-server-install-script");
    let out = ferrobase_testlog::private_tempdir();
    let with_json = build(app.path(), &out.path().join("json"), &["--json"]);
    assert_eq!(with_json.status.code(), Some(0), "{}", stderr(&with_json));
    let result = json(&with_json);
    let warnings = result["warnings"].as_array().unwrap().clone();
    let codes: Vec<&str> = warnings.iter().map(|w| w["code"].as_str().unwrap()).collect();
    assert_eq!(codes, ["server_install_script"], "{warnings:?}");
    assert!(warnings[0]["message"].as_str().unwrap().contains("has-postinstall"), "{warnings:?}");
    let code = std::fs::read_to_string(out.path().join("json/server/notes.js")).unwrap();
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
        "server_cross_package_import",
        "package_import_not_pure",
        "server_import_outside_package",
        "server_dir_removed",
        "client_code_imported",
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

/// The text that server code throws at its load is escaped where the pool reads it (review 4 of part 3a, item 4): a line
/// end of the text is the two characters `\n` on stderr, a backslash of the text is `\\`, and a control character is
/// `\u{..}`. So the text cannot make a line of stderr of its own, and the error is one `error:` line.
#[test]
fn a_thrown_text_with_a_line_end_is_one_escaped_line_on_stderr() {
    let app = example_copy();
    write(app.path(), "packages/notes/server/index.ts", "throw new Error('first line\\nsecond \\u001b[31mline \\\\n')\n");
    let out = ferrobase_testlog::private_tempdir();
    let output = build(app.path(), &out.path().join("web"), &[]);
    assert_eq!(output.status.code(), Some(1));
    let text = stderr(&output);
    let errors: Vec<&str> = text.lines().filter(|line| line.contains("first line")).collect();
    assert_eq!(errors.len(), 1, "{text}");
    assert!(errors[0].starts_with("error: ") && errors[0].contains(r"first line\nsecond \u{1b}[31mline \\n"), "{text}");
    assert!(!text.contains('\u{1b}'), "{text}");
}

#[test]
fn a_directory_that_is_not_a_build_is_refused_and_the_stray_path_is_named() {
    let out = ferrobase_testlog::private_tempdir();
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
    let out = ferrobase_testlog::private_tempdir();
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
fn a_usage_error_exits_2() {
    let out = ferrobase_testlog::private_tempdir();
    let target = out.path().join("web");
    let target = target.to_str().unwrap();
    for args in [
        vec!["build", "--app", EXAMPLE],
        vec!["build", "--app", EXAMPLE, "--out", target, "--cache"],
        vec!["build", "--app", EXAMPLE, "--out", target, "--no-react-compiler=true"],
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
    let out = ferrobase_testlog::private_tempdir();
    let maps = out.path().join("maps");
    let target = out.path().join("web");
    let output = build(Path::new(EXAMPLE), &target, &["--source-maps", maps.to_str().unwrap()]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let in_maps: Vec<_> = walk(&maps).into_iter().filter(|p| p.extension().is_some_and(|e| e == "map")).collect();
    assert!(!in_maps.is_empty(), "no map in {}", maps.display());
    // The server bundle has its own maps in the output (they are never served), whatever the flag says: the map of each
    // entry module (one for each package with server code) and of each shared chunk, as `build.json` names them.
    let server_maps = |dir: &Path| -> Vec<std::path::PathBuf> {
        let manifest: Value = serde_json::from_slice(&std::fs::read(dir.join("build.json")).unwrap()).unwrap();
        let server = &manifest["server"];
        let named = server["packages"].as_array().unwrap().iter().chain(server["modules"].as_array().unwrap());
        named.map(|item| dir.join(item["map"].as_str().unwrap())).collect()
    };
    let maps_of_target = server_maps(&target);
    assert!(maps_of_target.len() >= 2 && maps_of_target.iter().all(|map| map.is_file()), "{maps_of_target:?}");
    for file in walk(&target) {
        assert!(maps_of_target.contains(&file) || file.extension().is_none_or(|e| e != "map"), "{} is in the output", file.display());
        if file.extension().is_some_and(|e| e == "js") {
            assert!(!std::fs::read_to_string(&file).unwrap().contains("sourceMappingURL"), "{}", file.display());
        }
    }
    // Without the flag, no map of a web file is written anywhere.
    let plain = out.path().join("plain");
    assert_eq!(build(Path::new(EXAMPLE), &plain, &[]).status.code(), Some(0));
    let maps_of_plain = server_maps(&plain);
    assert!(walk(&plain).iter().all(|p| maps_of_plain.contains(p) || p.extension().is_none_or(|e| e != "map")));
}

#[test]
fn no_minify_writes_larger_readable_code() {
    let out = ferrobase_testlog::private_tempdir();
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
    let parent = ferrobase_testlog::private_tempdir();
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

/// After a limit the process exits at once: a blocking task that still runs does not hold the exit. The proof is by
/// events, with two test hooks of the binary (feature `test-support`):
/// - `FERROBASE_TEST_HOLD_SCHEMA_EVALUATION`: the evaluation of a `schema.ts` is held on its blocking thread, after
///   its bundle, until the process ends; the hook logs `test hook: the schema evaluation is held` first.
/// - `FERROBASE_TEST_TIME_LIMIT_ON_STDIN`: the time limit fires when a line comes on stdin, not after its time.
///
/// The test waits for the line of the held evaluation, then fires the limit, then waits for the end of the process
/// (`HANG_GUARD` is a failure, not a wait). A process that waited for the blocking task would never end.
#[test]
fn a_limit_ends_the_process_promptly() {
    use std::io::{BufRead, Write};
    use std::process::Stdio;
    use std::sync::mpsc;

    use ferrobase_sync::test_support::HANG_GUARD;

    let app = example_copy();
    let parent = ferrobase_testlog::private_tempdir();
    let target = parent.path().join("web");
    let mut child = ferrobase(&["build", "--app", app.path().to_str().unwrap(), "--out", target.to_str().unwrap()])
        .args(["--json", "--time-limit", "1000"])
        .env("FERROBASE_TEST_HOLD_SCHEMA_EVALUATION", "1")
        .env("FERROBASE_TEST_TIME_LIMIT_ON_STDIN", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let (lines, log) = mpsc::channel();
    let stderr = child.stderr.take().unwrap();
    let reader = ferrobase_log::spawn_thread(move || {
        for line in std::io::BufReader::new(stderr).lines().map_while(Result::ok) {
            let _ = lines.send(line);
        }
    });
    let mut seen = Vec::new();
    loop {
        let line = log.recv_timeout(HANG_GUARD).unwrap_or_else(|_| {
            let _ = child.kill();
            panic!("the schema evaluation was never held:\n{}", seen.join("\n"))
        });
        let held = line.contains("test hook: the schema evaluation is held");
        seen.push(line);
        if held {
            break;
        }
    }
    assert!(
        // The text log of part 3a quotes each field: the close of a span is `message="close"`. The first schema of the
        // example in the load order is the one of `calendar`, the first package after the Rust package `dav`.
        seen.iter().any(|line| line.contains("schema_bundle{package=\"calendar\" ") && line.contains("message=\"close\"")),
        "the bundle of the schema ended before the hold:\n{}",
        seen.join("\n")
    );
    // The limit fires now, while the evaluation is held on its blocking thread.
    child.stdin.take().unwrap().write_all(b"limit\n").unwrap();
    // The waiter thread owns the child; a failed guard kills the process by its id, so no held process stays.
    let pid = child.id().to_string();
    let (ended, end) = mpsc::channel();
    let waiter = ferrobase_log::spawn_thread(move || {
        let status = child.wait();
        let mut stdout = String::new();
        if let Some(mut out) = child.stdout.take() {
            let _ = std::io::Read::read_to_string(&mut out, &mut stdout);
        }
        let _ = ended.send((status, stdout));
        child
    });
    let (status, stdout) = end.recv_timeout(HANG_GUARD).unwrap_or_else(|_| {
        let _ = std::process::Command::new("kill").args(["-KILL", &pid]).status();
        panic!("the process did not end after the limit: it waits for the held schema evaluation")
    });
    let _ = waiter.join();
    reader.join().unwrap();
    seen.extend(log.try_iter());
    let log = seen.join("\n");
    assert_eq!(status.unwrap().code(), Some(1), "{log}");
    let result: Value = serde_json::from_str(stdout.trim()).unwrap_or_else(|e| panic!("stdout is not JSON ({e}): {stdout:?}"));
    assert_eq!(result["error"]["code"], "time_limit", "{result}\n{log}");
    assert!(result["error"]["message"].as_str().unwrap().contains("loading the app"), "{result}");
    assert!(!log.contains("schema_evaluation"), "the evaluation ended before the process:\n{log}");
    assert!(!target.exists());
}

#[test]
fn the_memory_limit_is_checked_by_sampling_the_resident_size() {
    let app = example_copy();
    let parent = ferrobase_testlog::private_tempdir();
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

/// The regression of the memory limit on Linux: the peak of the build is its own, not the peak of its parent. Before
/// the fix the build read `ru_maxrss`, which Linux carries over the fork and the exec, so a build that a large router
/// starts failed `memory_limit` at once. Here the parent touches more memory than the limit before the start: the test
/// process holds the build's own peak plus 512 MiB (about 700 MB) while the second build runs.
#[cfg(target_os = "linux")]
#[test]
fn the_memory_limit_does_not_count_the_peak_of_the_parent() {
    let app = example_copy();
    let parent = ferrobase_testlog::private_tempdir();
    let target = parent.path().join("web");
    let first = build(app.path(), &target, &["--json", "--max-memory", "100000"]);
    assert_eq!(first.status.code(), Some(0), "{}", stderr(&first));
    let own_mb = json(&first)["peakMemoryBytes"].as_u64().unwrap() >> 20;
    std::fs::remove_dir_all(&target).unwrap();
    // The limit has room above the build's own peak, and the parent holds more than the limit.
    let limit_mb = own_mb + 256;
    let large = vec![1u8; usize::try_from((limit_mb + 256) << 20).unwrap()];
    let again = build(app.path(), &target, &["--json", "--max-memory", &limit_mb.to_string()]);
    assert_eq!(again.status.code(), Some(0), "the build of a large parent: {}\n{}", stdout(&again), stderr(&again));
    assert!(std::hint::black_box(&large).iter().step_by(4096).all(|byte| *byte == 1));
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
    let cwd = ferrobase_testlog::private_tempdir();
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
    write(app.path(), "packages/notes/server/index.ts", "import { x } from './nowhere'\nexport default x\n");
    let error = error_without_paths(&app);
    assert_eq!(error["code"], "unresolved_import", "{error}");
    assert_eq!(error["file"], "packages/notes/server/index.ts", "{error}");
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
    write(app.path(), "packages/notes/server/index.ts", "throw new Error('boom at load')\n");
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
    let out = ferrobase_testlog::private_tempdir();
    let cwd = ferrobase_testlog::private_tempdir();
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

/// The React Compiler fixture of the build crate. The compiler changes 3 of its files (`app/_layout.tsx`,
/// `app/index.tsx`, `app/memo.tsx`), reads 1 and does not change it (`lib/render-log.ts`), and does not compile
/// one function (`Violator` in `app/memo.tsx`, which writes a ref during render).
const COMPILER_FIXTURE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../ferrobase-build/tests/fixture-react-compiler");

/// The text of `app/many.tsx`: 25 components that each write a ref during render, as `Violator` does, and a page
/// that renders them.
fn many_violators() -> String {
    let mut text = String::from("import { useRef } from 'react'\nimport { Text, View } from 'react-native'\n\n");
    for n in 0..25 {
        text.push_str(&format!(
            "function Bad{n}() {{\n    const renders = useRef(0)\n    renders.current += 1\n    return <Text>{{`bad {n}`}}</Text>\n}}\n\n"
        ));
    }
    let all: String = (0..25).map(|n| format!("<Bad{n} />")).collect();
    text.push_str(&format!("export default function Many() {{\n    return <View>{all}</View>\n}}\n"));
    text
}

/// A copy of the React Compiler fixture with the example's `node_modules`.
fn compiler_fixture() -> tempfile::TempDir {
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
    let app = ferrobase_testlog::private_tempdir();
    copy(Path::new(COMPILER_FIXTURE), app.path());
    std::os::unix::fs::symlink(Path::new(EXAMPLE).join("node_modules").canonicalize().unwrap(), app.path().join("node_modules")).unwrap();
    app
}

/// `build --json` with more arguments, which must succeed: its JSON.
fn built(app: &Path, out: &Path, more: &[&str]) -> Value {
    let output = build(app, out, &[&["--json"], more].concat());
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    json(&output)
}

/// The fields of the report in the JSON, sorted.
fn report_fields(report: &Value) -> Vec<String> {
    let mut fields: Vec<String> = report.as_object().unwrap_or_else(|| panic!("no report: {report}")).keys().cloned().collect();
    fields.sort();
    fields
}

/// The fields of `reactCompiler`: the public form of the report.
const REPORT_FIELDS: [&str; 14] = [
    "alreadyCompiledFiles",
    "cacheHits",
    "cacheMisses",
    "compiledFiles",
    "compiler",
    "failed",
    "failedFiles",
    "flowFiles",
    "notes",
    "optedOutFunctions",
    "skipped",
    "skippedFunctions",
    "state",
    "unchangedFiles",
];

#[test]
fn the_json_has_the_react_compiler_report() {
    let app = compiler_fixture();
    let out = ferrobase_testlog::private_tempdir();
    let result = built(app.path(), &out.path().join("web"), &[]);
    let report = &result["reactCompiler"];
    assert_eq!(report["state"], "on", "{report}");
    assert_eq!(report["compiler"], "oxc_react_compiler 0.158.0", "{report}");
    assert_eq!(report["compiledFiles"], 3, "{report}");
    assert_eq!(report["unchangedFiles"], 1, "{report}");
    assert_eq!(report["skippedFunctions"], 1, "{report}");
    assert_eq!(report["skipped"][0]["file"], "app/memo.tsx", "{report}");
    assert_eq!(report["skipped"][0]["name"], "Violator", "{report}");
    assert_eq!(report["cacheHits"], 0, "{report}");
    assert!(report.get("omittedSkipped").is_none(), "{report}");
    assert_eq!(report_fields(report), REPORT_FIELDS, "{report}");
}

#[test]
fn no_react_compiler_turns_it_off_and_changes_the_build_id() {
    let app = compiler_fixture();
    let out = ferrobase_testlog::private_tempdir();
    let on = built(app.path(), &out.path().join("on"), &[]);
    assert_eq!(on["reactCompiler"]["state"], "on", "{on}");
    let off = built(app.path(), &out.path().join("off"), &["--no-react-compiler"]);
    assert_eq!(off["reactCompiler"]["state"], "off (option)", "{off}");
    assert_eq!(off["reactCompiler"]["compiledFiles"], 0, "{off}");
    assert!(off["reactCompiler"].get("compiler").is_none(), "{off}");
    assert_ne!(on["buildId"], off["buildId"]);
}

#[test]
fn the_text_output_names_the_counts_on_stderr() {
    let app = compiler_fixture();
    let out = ferrobase_testlog::private_tempdir();
    let target = out.path().join("web");
    let output = build(app.path(), &target, &[]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(stdout(&output), format!("{}\n", target.display()));
    let text = stderr(&output);
    let lines: Vec<&str> = text.lines().filter(|l| l.starts_with("React Compiler")).collect();
    // The place, the name and the reason of the function, as the JSON gives them.
    let skipped = built(app.path(), &out.path().join("json"), &[])["reactCompiler"]["skipped"][0].clone();
    let place = format!("{}:{}:{}", skipped["file"].as_str().unwrap(), skipped["line"], skipped["column"]);
    let function = format!("React Compiler: not compiled: {place}: Violator: {}", skipped["reason"].as_str().unwrap());
    assert_eq!(lines, ["React Compiler: 3 files compiled, 1 unchanged, 0 failed, 1 functions not compiled", function.as_str()], "{text}");
    // With the compiler off, the output says nothing about it.
    let off = build(app.path(), &out.path().join("off"), &["--no-react-compiler"]);
    assert_eq!(off.status.code(), Some(0), "{}", stderr(&off));
    assert!(!stderr(&off).contains("React Compiler"), "{}", stderr(&off));
}

/// The JSON of a build without the values that a second build changes: the times, the memory and the two counts
/// of the cache.
fn without_cache_counts_and_times(mut result: Value) -> Value {
    let object = result.as_object_mut().unwrap();
    for key in ["durationMs", "peakMemoryBytes"] {
        object.remove(key);
    }
    let report = object.get_mut("reactCompiler").and_then(Value::as_object_mut).unwrap();
    for key in ["cacheHits", "cacheMisses"] {
        report.remove(key).unwrap_or_else(|| panic!("no {key}"));
    }
    result
}

#[test]
fn the_cache_flag_fills_the_cache_and_the_second_build_reads_it() {
    let app = compiler_fixture();
    let work = ferrobase_testlog::private_tempdir();
    let cache = work.path().join("c");
    let cache = cache.to_str().unwrap();
    let target = work.path().join("web");
    let counts = |result: &Value| (result["reactCompiler"]["cacheHits"].as_u64(), result["reactCompiler"]["cacheMisses"].as_u64());
    let cold = built(app.path(), &target, &["--cache", cache]);
    assert_eq!(counts(&cold), (Some(0), Some(4)), "{cold}");
    assert!(work.path().join("c/CACHEDIR.TAG").is_file());
    let warm = built(app.path(), &target, &["--cache", cache]);
    assert_eq!(counts(&warm), (Some(4), Some(0)), "{warm}");
    assert_eq!(cold["buildId"], warm["buildId"]);
    // A cold and a warm cache, and no cache, give the same JSON, but for the two counts of the cache (and the times).
    let none = built(app.path(), &target, &[]);
    assert_eq!(counts(&none), (Some(0), Some(0)), "{none}");
    let cold = without_cache_counts_and_times(cold);
    assert_eq!(cold, without_cache_counts_and_times(warm));
    assert_eq!(cold, without_cache_counts_and_times(none));
}

#[test]
fn a_cache_directory_inside_the_output_is_refused_before_the_build_writes() {
    let app = compiler_fixture();
    let work = ferrobase_testlog::private_tempdir();
    let target = work.path().join("web");
    let output = build(app.path(), &target, &["--json", "--cache", target.join("c").to_str().unwrap()]);
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    assert_eq!(json(&output)["error"]["code"], "cache_dir_invalid", "{}", stdout(&output));
    assert!(!target.exists());
}

/// With the compiler off, by the flag or by the key of `package.json`, the build does not touch the `--cache`
/// directory: it does not check it, create it or tag it.
#[test]
fn with_the_compiler_off_the_cache_is_not_touched() {
    let app = compiler_fixture();
    let work = ferrobase_testlog::private_tempdir();
    let target = work.path().join("web");
    // A file is a place that the build refuses with the compiler on.
    let file = work.path().join("file");
    std::fs::write(&file, "not a directory").unwrap();
    let file = file.to_str().unwrap();
    let refused = build(app.path(), &target, &["--json", "--cache", file]);
    assert_eq!(refused.status.code(), Some(1), "{}", stderr(&refused));
    assert_eq!(json(&refused)["error"]["code"], "cache_dir_invalid", "{}", stdout(&refused));
    let new = work.path().join("new");
    let new = new.to_str().unwrap();
    for cache in [file, new] {
        let off = built(app.path(), &target, &["--no-react-compiler", "--cache", cache]);
        assert_eq!(off["reactCompiler"]["state"], "off (option)", "{off}");
    }
    assert!(!work.path().join("new").exists());
    set_react_compiler_key(app.path(), false);
    for cache in [file, new] {
        let off = built(app.path(), &target, &["--cache", cache]);
        assert_eq!(off["reactCompiler"]["state"], "off (package.json)", "{off}");
    }
    assert!(!work.path().join("new").exists());
    assert_eq!(std::fs::read_to_string(file).unwrap(), "not a directory");
}

/// Sets `"ferrobase": { "reactCompiler": on }` in the `package.json` of `app`.
fn set_react_compiler_key(app: &Path, on: bool) {
    let package = app.join("package.json");
    let mut value: Value = serde_json::from_str(&std::fs::read_to_string(&package).unwrap()).unwrap();
    value["ferrobase"] = serde_json::json!({ "reactCompiler": on });
    std::fs::write(&package, value.to_string()).unwrap();
}

/// With the flag and the key of `package.json` both off, the state is the one of the flag: `off (option)`.
#[test]
fn the_flag_and_the_key_both_off_give_the_state_of_the_flag() {
    let app = compiler_fixture();
    set_react_compiler_key(app.path(), false);
    let out = ferrobase_testlog::private_tempdir();
    let key = built(app.path(), &out.path().join("key"), &[]);
    assert_eq!(key["reactCompiler"]["state"], "off (package.json)", "{key}");
    let both = built(app.path(), &out.path().join("both"), &["--no-react-compiler"]);
    assert_eq!(both["reactCompiler"]["state"], "off (option)", "{both}");
}

#[test]
fn more_than_20_skipped_functions_are_counted() {
    let app = compiler_fixture();
    write(app.path(), "app/many.tsx", &many_violators());
    let out = ferrobase_testlog::private_tempdir();
    let result = built(app.path(), &out.path().join("json"), &[]);
    let report = &result["reactCompiler"];
    assert_eq!(report["skippedFunctions"], 26, "{report}");
    assert_eq!(report["skipped"].as_array().unwrap().len(), 20, "{report}");
    assert_eq!(report["omittedSkipped"], 6, "{report}");
    // The text output lists the same 20 and counts the rest.
    let output = build(app.path(), &out.path().join("text"), &[]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let text = stderr(&output);
    let lines: Vec<&str> = text.lines().filter(|l| l.starts_with("React Compiler")).collect();
    assert_eq!(lines.len(), 22, "{text}");
    assert_eq!(lines[0], "React Compiler: 4 files compiled, 1 unchanged, 0 failed, 26 functions not compiled", "{text}");
    for (line, skipped) in lines[1..21].iter().zip(report["skipped"].as_array().unwrap()) {
        let place = format!("{}:{}:{}", skipped["file"].as_str().unwrap(), skipped["line"], skipped["column"]);
        assert!(line.starts_with(&format!("React Compiler: not compiled: {place}: {}: ", skipped["name"].as_str().unwrap())), "{line}");
    }
    // The JSON also lists only 20, so the line does not send the reader to it for the others.
    assert_eq!(lines[21], "React Compiler: … and 6 more functions not compiled", "{text}");
}

#[test]
fn react_18_fails_with_its_code() {
    let app = ferrobase_testlog::private_tempdir();
    write(app.path(), "package.json", "{\"name\": \"tiny\"}");
    write(app.path(), "node_modules/one/package.json", "{\"name\": \"one\", \"main\": \"index.js\"}");
    write(app.path(), "node_modules/one/index.js", "export function createApp() {}\nexport function registerPreloadedRoute() {}\n");
    write(app.path(), "node_modules/react/package.json", r#"{"name": "react", "version": "18.3.1"}"#);
    write(app.path(), "app/index.tsx", "export default function Page() { return 'MARKER_PAGE' }\n");
    let (result, _) = failure(app.path());
    assert_eq!(result["error"]["code"], "react_compiler_react_version", "{result}");
    // The compiler did not run: there is no report.
    assert!(result.get("reactCompiler").is_none(), "{result}");
}

/// A bundle step that fails after React Compiler ran keeps the report and the warnings: in the JSON error, and in
/// the text on stderr.
#[test]
fn a_failed_build_keeps_the_react_compiler_report_and_the_warnings() {
    let app = compiler_fixture();
    // A syntax error: Rolldown's error, and the compiler's warning for the file that it cannot read.
    write(app.path(), "app/index.tsx", "export default function Home() {\n    return <View>\n}\n");
    let (result, _) = failure(app.path());
    assert_eq!(result["error"]["code"], "syntax_error", "{result}");
    let report = &result["reactCompiler"];
    assert_eq!(report["state"], "on", "{result}");
    assert_eq!(report["failedFiles"], 1, "{result}");
    assert_eq!(report["failed"][0]["file"], "app/index.tsx", "{result}");
    assert_eq!(report["skipped"][0]["file"], "app/memo.tsx", "{result}");
    assert!(report["compiledFiles"].as_u64().unwrap() >= 1, "{result}");
    let warnings = result["warnings"].as_array().unwrap_or_else(|| panic!("no warnings: {result}"));
    assert!(warnings.iter().any(|w| w["code"] == "react_compiler_failed" && w["file"] == "app/index.tsx"), "{result}");
    // Without --json: the warning, the counts and the error on stderr, nothing on stdout.
    let out = ferrobase_testlog::private_tempdir();
    let output = build(app.path(), &out.path().join("web"), &[]);
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    assert!(output.stdout.is_empty(), "{}", stdout(&output));
    let text = stderr(&output);
    assert!(text.lines().any(|l| l.starts_with("warning: app/index.tsx") && l.contains("React Compiler")), "{text}");
    let counts = text.lines().find(|l| l.starts_with("React Compiler: ") && l.contains(" files compiled, "));
    assert!(counts.is_some_and(|l| l.contains(", 1 failed, ")), "{text}");
    assert!(text.lines().any(|l| l.starts_with("error: app/index.tsx")), "{text}");
}

/// The lines of the long help of `command` from the line of `first` to the line before the next flag.
fn help_lines(command: &str, first: &str) -> String {
    let output = ferrobase(&[command, "--help"]).output().unwrap();
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let text = stdout(&output);
    let mut lines = text.lines().skip_while(|l| !l.trim_start().starts_with(first));
    let head = lines.next().unwrap_or_else(|| panic!("no {first} in the help of {command}:\n{text}"));
    let body: Vec<&str> = lines.take_while(|l| !l.trim_start().starts_with('-')).collect();
    format!("{head}\n{}", body.join("\n"))
}

/// The help text of the two flags, as `--help` shows it (clap removes the last period of a one-paragraph text, as for
/// each other flag).
#[test]
fn the_help_of_build_and_build_native_names_the_react_compiler_flags() {
    let no_compiler = "      --no-react-compiler
          Do not run React Compiler. The key \"ferrobase\": { \"reactCompiler\": false } of package.json does the same for each command
";
    let cache = "      --cache <DIR>
          Keep the output of React Compiler for each file in this directory, and read it in the next build. The directory must be outside --out and outside the app's sources. Protect it as you protect the source. A relative path starts at the current directory, not at --app
";
    for command in ["build", "build-native"] {
        assert_eq!(help_lines(command, "--no-react-compiler"), no_compiler, "{command}");
        assert_eq!(help_lines(command, "--cache"), cache, "{command}");
    }
}

/// The ids of a build of `app`: (the build id, the client build id) of its `build.json`.
fn ids_of_build(app: &Path) -> (String, String) {
    let out = ferrobase_testlog::private_tempdir();
    let target = out.path().join("web");
    let output = build(app, &target, &[]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let manifest: Value = serde_json::from_slice(&std::fs::read(target.join("build.json")).unwrap()).unwrap();
    let text = |key: &str| manifest[key].as_str().unwrap_or_default().to_string();
    (text("buildId"), text("clientBuildId"))
}

/// 4c plan, CB1: the client build id hashes the files of the client and the public env, and no file of the server, so a
/// swap that changes server code only keeps the id that a web client sends. A change of a client file changes both ids.
#[test]
fn a_server_only_change_keeps_the_client_build_id() {
    let base = ids_of_build(example_copy().path());
    assert_eq!(base.1.len(), 64, "the client build id is a SHA-256: {base:?}");
    assert_ne!(base.0, base.1, "the client id has no server part: {base:?}");
    // The same app twice: the same ids (the ids name content).
    assert_eq!(ids_of_build(example_copy().path()), base);

    let server = example_copy();
    write(server.path(), "packages/notes/server/index.ts", "export const marker = 'A_SERVER_ONLY_CHANGE'\n");
    let after_server = ids_of_build(server.path());
    assert_eq!(after_server.1, base.1, "a server file changed: the client id stays");
    assert_ne!(after_server.0, base.0, "a server file changed: the build id changes");

    let client = app_with_index("export default function Index() { return null }\n");
    let after_client = ids_of_build(client.path());
    assert_ne!(after_client.1, base.1, "a client file changed: the client id changes");
    assert_ne!(after_client.0, base.0, "a client file changed: the build id changes");
}

/// The check load of the server code reads `--runtime-load-limit-ms`, as `serve` does: a limit of 1 ms refuses server
/// code that runs a loop at load, and the twin with a limit of one hour builds it. The default stays 5 s (no flag).
#[test]
fn the_check_load_of_the_server_code_reads_the_runtime_load_limit() {
    let app = example_copy();
    write(
        app.path(),
        "packages/notes/server/index.ts",
        "let sum = 0\nfor (let i = 0; i < 2000000; i++) sum += i\nexport const total = sum\n",
    );
    let out = ferrobase_testlog::private_tempdir();
    let output = build(app.path(), &out.path().join("web"), &["--json", "--runtime-load-limit-ms", "1"]);
    assert_eq!(output.status.code(), Some(1), "stdout: {}\nstderr: {}", stdout(&output), stderr(&output));
    let result = json(&output);
    assert_eq!(result["error"]["code"], "server_code_invalid", "{result}");
    let message = result["error"]["message"].as_str().unwrap_or_default();
    assert!(message.contains("time limit of 1 ms"), "{message}");
    assert!(!out.path().join("web").exists(), "a failed build writes no output");

    let output = build(app.path(), &out.path().join("web"), &["--json", "--runtime-load-limit-ms", "3600000"]);
    assert_eq!(output.status.code(), Some(0), "stdout: {}\nstderr: {}", stdout(&output), stderr(&output));
}
