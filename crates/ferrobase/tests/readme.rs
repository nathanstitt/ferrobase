//! The quick start of README.md must work: its `create-user` lines make the fixed users of the example, its `serve`
//! command line runs, with this test's port and data directory, the first user signs in with the password of its line,
//! and a `hello` with that access token gets `ready`; then each command of the part "Auth" runs beside the server
//! (the token of `auth token` also gets `ready`). Each JSON condition of the part "Filters and rules as JSON" must
//! be read by the server, so the README cannot show a form that the server refuses. No file names the removed dev mode.
use std::{
    io::{BufRead, BufReader, Write as _},
    path::Path,
    process::{Child, Command, Stdio},
};

use ferrobase_data::{CollectionName, PackageName, Schema, condition_from_str};
use ferrobase_sync::test_support::Client;
use serde_json::json;

const ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");

/// `command` with the test home of this process as `HOME` and `XDG_RUNTIME_DIR` (the ruling after Task 20).
fn home(command: &mut Command) -> &mut Command {
    ferrobase_auth::test_support::process_home().apply(command)
}

/// The marker on the line before the fenced code block of the quick start.
const MARKER: &str = "<!-- test: quick-start-serve -->";

/// The server process; dropping it stops it.
struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// The marker on the line before the fenced code block of the commands of the part "Auth".
const AUTH_MARKER: &str = "<!-- test: auth-commands -->";

/// The lines of the code block of README.md after `marker`.
fn block_lines(marker: &str) -> Vec<String> {
    let readme = std::fs::read_to_string(Path::new(ROOT).join("README.md")).unwrap();
    let (_, after) = readme.split_once(marker).unwrap_or_else(|| panic!("README.md has no {marker}"));
    let block = after.trim_start().strip_prefix("```bash\n").expect("a ```bash block follows the marker");
    let (block, _) = block.split_once("```").expect("the block ends");
    block.lines().map(str::to_string).collect()
}

/// The lines of the marked code block of the quick start.
fn quick_start_lines() -> Vec<String> {
    block_lines(MARKER)
}

/// The arguments after `command` on `line`.
fn args_after(line: &str, command: &str) -> Vec<String> {
    line.split_whitespace().skip_while(|w| *w != command).skip(1).map(str::to_string).collect()
}

/// The arguments after `serve` on the `serve` line of the marked code block of README.md.
fn quick_start_serve_args() -> Vec<String> {
    let lines = quick_start_lines();
    let line = lines.iter().find(|l| l.split_whitespace().any(|w| w == "serve")).expect("the block has a serve line");
    args_after(line, "serve")
}

/// One `create-user` line of the quick start: the password that `printf` gives on stdin, and the arguments after
/// `create-user`.
struct CreateUser {
    password: String,
    args: Vec<String>,
}

/// The `create-user` lines of the marked code block of README.md, in order.
fn quick_start_create_users() -> Vec<CreateUser> {
    quick_start_lines()
        .iter()
        .filter(|line| line.split_whitespace().any(|w| w == "create-user"))
        .map(|line| {
            let (_, after) = line.split_once("printf '%s\\n' '").unwrap_or_else(|| panic!("no printf of the password: {line}"));
            let (password, _) = after.split_once("' |").unwrap_or_else(|| panic!("no pipe after the password: {line}"));
            CreateUser { password: password.to_string(), args: args_after(line, "create-user") }
        })
        .collect()
}

/// The value after `flag` in `args`.
fn value_of(args: &[String], flag: &str) -> String {
    args.windows(2).find(|pair| pair[0] == flag).map_or_else(|| panic!("no {flag} in {args:?}"), |pair| pair[1].clone())
}

/// The arguments with `--data` and `--port` set to the test's own values.
fn with_test_data_and_port(args: &[String], data: &Path) -> Vec<String> {
    let mut out = Vec::new();
    let mut words = args.iter();
    while let Some(word) = words.next() {
        out.push(word.clone());
        match word.as_str() {
            "--data" => {
                words.next().expect("--data has a value");
                out.push(data.to_str().unwrap().to_string());
            }
            "--port" => {
                words.next().expect("--port has a value");
                out.push("0".to_string());
            }
            _ => {}
        }
    }
    out
}

/// The ids of the fixed users of the example, in the order of `example/lib/users.ts`.
fn example_user_ids() -> Vec<String> {
    let users = std::fs::read_to_string(Path::new(ROOT).join("example/lib/users.ts")).unwrap();
    users.split("id: '").skip(1).map(|rest| rest.split('\'').next().unwrap().to_string()).collect()
}

#[tokio::test]
async fn the_quick_start_of_the_readme_signs_in_its_first_user() {
    let data = ferrobase_testlog::private_tempdir();
    let users = quick_start_create_users();
    let ids: Vec<String> = users.iter().map(|user| value_of(&user.args, "--id")).collect();
    assert_eq!(ids, example_user_ids(), "the quick start creates the fixed users of the example");
    for user in &users {
        let args = with_test_data_and_port(&user.args, data.path());
        let mut child = home(&mut Command::new(env!("CARGO_BIN_EXE_ferrobase")))
            .args(["auth", "create-user"])
            .args(&args)
            .current_dir(ROOT)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(format!("{}\n", user.password).as_bytes()).unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success(), "{args:?}: {}", String::from_utf8_lossy(&output.stderr));
    }
    let args = quick_start_serve_args();
    assert!(args.iter().any(|a| a == "--data") && args.iter().any(|a| a == "--port"), "{args:?}");
    let args = with_test_data_and_port(&args, data.path());
    let mut server = Running(
        home(&mut Command::new(env!("CARGO_BIN_EXE_ferrobase")))
            .arg("serve")
            .args(&args)
            .current_dir(ROOT)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut line = String::new();
    BufReader::new(server.0.stdout.take().unwrap()).read_line(&mut line).unwrap();
    let ready: serde_json::Value = serde_json::from_str(&line).unwrap_or_else(|_| panic!("no ready line for {args:?}: {line:?}"));
    let url = ready["url"].as_str().unwrap();
    let port: u16 = url.rsplit(':').next().unwrap().parse().unwrap();
    let sign_in = json!({"name": value_of(&users[0].args, "--email"), "password": users[0].password});
    let answer = ureq::post(&format!("{url}/api/auth/sign-in")).set("Content-Type", "application/json").send_string(&sign_in.to_string());
    let body: serde_json::Value = serde_json::from_str(&answer.unwrap().into_string().unwrap()).unwrap();
    let token = body["accessToken"].as_str().unwrap_or_else(|| panic!("no access token: {body}"));
    let (_client, ready) = Client::connect_with_token(port, token).await;
    assert_eq!(ready["user"]["id"], ids[0].as_str(), "{ready}");

    // The commands of the part "Auth" run beside the server, through its control socket.
    let commands = block_lines(AUTH_MARKER);
    assert!(!commands.is_empty(), "the part Auth has commands");
    for command in &commands {
        let words = args_after(command, "--");
        assert_eq!(words.first().map(String::as_str), Some("auth"), "{command}");
        let output = home(&mut Command::new(env!("CARGO_BIN_EXE_ferrobase")))
            .args(with_test_data_and_port(&words, data.path()))
            .current_dir(ROOT)
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout).to_string();
        assert!(output.status.success(), "{command}: {}", String::from_utf8_lossy(&output.stderr));
        if words.get(1).map(String::as_str) == Some("token") {
            let (_client, ready) = Client::connect_with_token(port, stdout.trim()).await;
            assert_eq!(ready["user"]["id"], ids[0].as_str(), "the token of `auth token`: {ready}");
        }
    }
}

/// The texts of the removed dev mode, put together so that this file holds none of them.
fn dev_mode_texts() -> [String; 3] {
    [["insecure", "-dev-auth"].concat(), ["dev", "-user"].concat(), ["unknown", "_user"].concat()]
}

/// The files below `dir`, without `node_modules`, the build output and the hidden directories.
fn source_files(dir: &Path) -> Vec<std::path::PathBuf> {
    let skipped = ["node_modules", "target", "dist", "test-results", "playwright-report"];
    let mut files = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap_or_else(|error| panic!("{}: {error}", dir.display())) {
        let entry = entry.unwrap();
        let name = entry.file_name().to_string_lossy().to_string();
        let kind = entry.file_type().unwrap();
        if kind.is_dir() {
            if !name.starts_with('.') && !skipped.contains(&name.as_str()) {
                files.extend(source_files(&entry.path()));
            }
        } else if kind.is_file() {
            files.push(entry.path());
        }
    }
    files
}

/// Spec 4, 9.3 and 25 (plan Task 19): no file of the crates, the client, the browser tests, the example and the README
/// names a flag of the removed dev mode or its error code ([`dev_mode_texts`]). The positive control: the list of files
/// is not empty, and the check finds each text in a sample.
#[test]
fn no_file_names_the_dev_mode() {
    let root = Path::new(ROOT);
    let mut files: Vec<_> =
        ["crates", "client/src", "client/tests", "e2e", "example"].iter().flat_map(|dir| source_files(&root.join(dir))).collect();
    files.push(root.join("README.md"));
    assert!(files.len() > 100, "the test read few files: {}", files.len());
    let texts = dev_mode_texts();
    let names = |text: &str| texts.iter().filter(|needle| text.contains(needle.as_str())).cloned().collect::<Vec<_>>();
    assert_eq!(names(&texts.join(" ")).len(), 3, "the check finds each text");
    let found: Vec<String> = files
        .iter()
        .filter_map(|path| {
            let text = String::from_utf8(std::fs::read(path).ok()?).ok()?;
            let named = names(&text);
            (!named.is_empty()).then(|| format!("{}: {named:?}", path.strip_prefix(root).unwrap_or(path).display()))
        })
        .collect();
    assert_eq!(found, Vec::<String>::new(), "files that name the dev mode");
}

/// The heading of the README part with the JSON conditions.
const JSON_PART: &str = "\n## Filters and rules as JSON\n";

/// The languages of a fenced block in the README part "Filters and rules as JSON" that is not a JSON example.
/// A block of another language, or with no language, fails the test: its conditions would not be checked.
const OTHER_LANGUAGES: &[&str] = &["ts"];

/// The number of JSON conditions in the README part "Filters and rules as JSON". A changed count is a changed
/// README: update it here on purpose.
const JSON_CONDITION_COUNT: usize = 9;

/// Each line of each fenced `json` block of the README part "Filters and rules as JSON": one condition a line.
/// Panics at a fenced block whose language is not `json` and not in `OTHER_LANGUAGES`, and at a block that does not end.
fn json_conditions() -> Vec<String> {
    let readme = std::fs::read_to_string(Path::new(ROOT).join("README.md")).unwrap();
    let (_, part) = readme.split_once(JSON_PART).unwrap_or_else(|| panic!("README.md has no part {JSON_PART:?}"));
    let part = part.split("\n## ").next().unwrap();
    let mut conditions = Vec::new();
    let mut lines = part.lines();
    while let Some(line) = lines.next() {
        let Some(language) = line.trim_start().strip_prefix("```") else { continue };
        let language = language.trim();
        let is_json = language == "json";
        assert!(
            is_json || OTHER_LANGUAGES.contains(&language),
            "a fenced block of the language {language:?} in the README part {JSON_PART:?}: write a condition as `json`, or add the language to OTHER_LANGUAGES"
        );
        let mut ended = false;
        for line in lines.by_ref() {
            if line.trim_start().starts_with("```") {
                ended = true;
                break;
            }
            if is_json && !line.trim().is_empty() {
                conditions.push(line.to_string());
            }
        }
        assert!(ended, "a fenced block of the language {language:?} in the README part {JSON_PART:?} does not end");
    }
    conditions
}

/// A compiled schema of the package `notes` whose collection `tasks` has `read` as its read rule, with every
/// field that the examples name, and a collection `members` for `_exists`.
fn schema_with_read_rule(read: &str) -> String {
    let text = |name: &str| format!(r#""{name}":{{"type":"text","required":false}}"#);
    let int = |name: &str| format!(r#""{name}":{{"type":"int","required":false}}"#);
    let task_fields = [
        text("owner"),
        text("author"),
        text("project"),
        text("state"),
        text("title"),
        text("a"),
        text("b"),
        r#""private":{"type":"bool","required":false}"#.to_string(),
        r#""locked":{"type":"bool","required":false}"#.to_string(),
        int("due"),
        int("starts"),
        int("ends"),
    ]
    .join(",");
    let member_fields = [text("project"), text("user"), text("role")].join(",");
    let rules = |read: &str| format!(r#"{{"read":{read},"create":null,"update":null,"delete":null}}"#);
    format!(
        r#"{{"formatVersion":7,"collections":{{"members":{{"fields":{{{member_fields}}},"indexes":[],"rules":{}}},"tasks":{{"fields":{{{task_fields}}},"indexes":[],"rules":{}}}}}}}"#,
        rules("null"),
        rules(read)
    )
}

#[test]
fn each_json_condition_of_the_readme_is_read_by_the_server() {
    let conditions = json_conditions();
    assert_eq!(conditions.len(), JSON_CONDITION_COUNT, "the part shows the examples of the grammar: {conditions:?}");
    let package = PackageName::parse("notes").unwrap();
    for condition in &conditions {
        // As a row rule: read, then checked against the fields of the collection.
        let schema = Schema::from_compiled(&package, &schema_with_read_rule(condition))
            .unwrap_or_else(|error| panic!("the rule {condition} is refused: {error}"));
        if condition.contains("\"_exists\"") {
            continue;
        }
        // As a filter or a field rule: no `_exists`; a filter also has no `_user`.
        let expr = condition_from_str(condition).unwrap_or_else(|error| panic!("the condition {condition} is refused: {error}"));
        if !condition.contains("\"_user\"") {
            let tasks = &schema.collections[&CollectionName::parse("notes/tasks").unwrap()];
            expr.check(&tasks.fields, false).unwrap_or_else(|error| panic!("the filter {condition} is refused: {error}"));
        }
    }
}

/// The README names each code, flag, key and directive of React Compiler that a user reads in a message or writes.
#[test]
fn the_readme_names_each_flag_of_dev_and_of_dev_device() {
    let readme = std::fs::read_to_string(format!("{ROOT}/README.md")).unwrap();
    for args in [vec!["dev", "--help"], vec!["dev", "device", "--help"], vec!["dev", "trust", "--help"]] {
        let output = Command::new(env!("CARGO_BIN_EXE_ferrobase")).args(&args).output().unwrap();
        assert!(output.status.success(), "{args:?}");
        let help = String::from_utf8(output.stdout).unwrap();
        // An option line of clap's help: two spaces, an optional short flag, then the long flag.
        let flags: Vec<&str> = help
            .lines()
            .filter_map(|line| line.split_whitespace().find(|word| word.starts_with("--")))
            .map(|word| word.trim_end_matches(','))
            .filter(|flag| *flag != "--help")
            .collect();
        assert!(!flags.is_empty(), "no flag in the help of {args:?}");
        for flag in flags {
            assert!(readme.contains(&format!("`{flag}")), "the README does not name {flag} of `ferrobase {}`", args.join(" "));
        }
    }
}

/// What a user must read before `dev trust` changes a trust store (rulings of Task 33 and its review): the command
/// changes only this computer unless a device is named, `--all-booted` is every booted device, the installers get the
/// checked copy, and S10 is not built on Windows.
#[test]
fn the_readme_warns_about_all_booted_and_names_the_install_file_and_the_windows_limit() {
    let readme = std::fs::read_to_string(format!("{ROOT}/README.md")).unwrap();
    for text in [
        "With no `--udid`, `--serial` or `--all-booted` it changes this computer only.",
        "**`--all-booted` includes EVERY booted iOS simulator and EVERY running Android emulator**",
        "`ca.install.pem`",
        "`FERROBASE_DEV_CA_DIR` must be an absolute path.",
        "is not built on Windows",
        "docs/checklists/5e-real-phones.md",
    ] {
        assert!(readme.contains(text), "the README does not say: {text}");
    }
    assert!(!readme.contains("This is every booted simulator"), "the README still says that dev trust takes every simulator");
    assert!(std::path::Path::new(ROOT).join("docs/checklists/5e-real-phones.md").is_file(), "the checklist file is missing");
}

#[test]
fn the_readme_names_each_react_compiler_code_and_option() {
    let readme = std::fs::read_to_string(format!("{ROOT}/README.md")).unwrap();
    for text in [
        "`react_compiler_config`",
        "`react_compiler_react_version`",
        "`react_compiler_other_react`",
        "`cache_dir_invalid`",
        "`react_compiler_failed`",
        "`react_compiler_cache`",
        "`react_compiler_restart`",
        "`--no-react-compiler`",
        "`--cache <dir>`",
        "\"reactCompiler\": false",
        "\"use no memo\"",
        "### React Compiler\n",
        "React Compiler: still compiling",
    ] {
        assert!(readme.contains(text), "the README does not name {text}");
    }
    assert!(readme.contains("oxc_react_compiler"), "the README does not name the compiler crate");
}

/// The README's catch-parameter limit is the rule of `catch_capture.rs` (a use at any depth declines the function),
/// with the way out that its test proves (`a_catch_in_a_module_level_function_keeps_the_component_compiled`), and
/// not the copy into a `const`, which does not keep the function compiled
/// (`a_copy_of_the_catch_parameter_does_not_keep_the_function_compiled`). A column of the report counts UTF-16 code
/// units (`tests/columns.rs`).
#[test]
fn the_readme_states_the_catch_rule_and_the_column_unit() {
    let readme = std::fs::read_to_string(format!("{ROOT}/README.md")).unwrap();
    for text in [
        "A component or hook in which a `catch` parameter is used, at any depth",
        "move the `try`/`catch` into a function declared at module level (outside each component and hook) and call that function",
        "That function must not have a component name (capitalised, and it gives JSX) or a hook name (`use…`)",
        "In the report, a column counts UTF-16 code units, as editors and source maps do: an emoji counts two.",
    ] {
        assert!(readme.contains(text), "the README does not say: {text}");
    }
    for text in [
        "copy the parameter into a `const`",
        "A `catch` in a callback (an event handler, an effect) is optimised",
        "A column counts characters.",
    ] {
        assert!(!readme.contains(text), "the README still says: {text}");
    }
}

/// What the README says of `"use memo"`: in mode `infer`, an opt-in directive makes a function a compile candidate
/// whatever its name (`is_candidate` in `crates/ferrobase-react-compiler/src/candidates.rs`, and the row
/// `function x() { 'use memo'; … }` of its table test).
#[test]
fn the_readme_says_what_use_memo_does() {
    let readme = std::fs::read_to_string(format!("{ROOT}/README.md")).unwrap();
    assert!(!readme.contains("`\"use memo\"` has no effect"), "the README says that \"use memo\" has no effect");
    assert!(
        readme.contains("In a function body, `\"use memo\"` (or `\"use forget\"`) as the first statement makes the compiler compile that function, also when its name is not a component or hook name."),
        "the README does not say what \"use memo\" does"
    );
    let candidates = std::fs::read_to_string(format!("{ROOT}/crates/ferrobase-react-compiler/src/candidates.rs")).unwrap();
    assert!(candidates.contains("const OPT_IN_DIRECTIVES: &[&str] = &[\"use forget\", \"use memo\"];"));
}

/// The heading of the README part with the table of rules and null.
const NULL_PART: &str = "\n### Rules and null\n";

/// The header of the column of the table whose cells hold the JSON of each rewritten rule.
const REWRITE_COLUMN: &str = "Write this to keep the result of before";

/// The JSON of each row of the table "Rules and null": the code span of the column `REWRITE_COLUMN`. A row
/// whose cell is "no change" holds no JSON.
fn null_table_rewrites() -> Vec<String> {
    let readme = std::fs::read_to_string(Path::new(ROOT).join("README.md")).unwrap();
    let (_, part) = readme.split_once(NULL_PART).unwrap_or_else(|| panic!("README.md has no part {NULL_PART:?}"));
    let part = part.split("\n#").next().unwrap();
    let cells = |line: &str| line.trim().trim_matches('|').split(" | ").map(|cell| cell.trim().to_string()).collect::<Vec<_>>();
    let mut rows = part.lines().filter(|line| line.trim_start().starts_with('|'));
    let header = cells(rows.next().unwrap_or_else(|| panic!("the part {NULL_PART:?} has no table")));
    let column =
        header.iter().position(|cell| cell == REWRITE_COLUMN).unwrap_or_else(|| panic!("no column {REWRITE_COLUMN:?}: {header:?}"));
    rows.skip(1)
        .filter_map(|line| {
            let cell = cells(line).get(column).cloned().unwrap_or_default();
            cell.strip_prefix('`').and_then(|rest| rest.strip_suffix('`')).map(str::to_string)
        })
        .collect()
}

#[test]
fn each_rewritten_rule_of_the_null_table_is_read_by_the_server() {
    let rewrites = null_table_rewrites();
    assert_eq!(rewrites.len(), 4, "the table has the four rewritten rules of the null design: {rewrites:?}");
    let package = PackageName::parse("notes").unwrap();
    for rewrite in &rewrites {
        condition_from_str(rewrite).unwrap_or_else(|error| panic!("the rule {rewrite} is refused: {error}"));
        Schema::from_compiled(&package, &schema_with_read_rule(rewrite))
            .unwrap_or_else(|error| panic!("the rule {rewrite} is refused: {error}"));
    }
}

/// The heading of the README part with the table of the codes of OTA updates.
const OTA_CODES_PART: &str = "\n### Error codes of updates\n";

/// Each code of the OTA design (`docs/specs/2026-12-07-build-5c-ota-design.md`, section 16) and each state code of
/// the client module: the server's refusals, the commands, the launcher and the module.
const OTA_CODES: &[&str] = &[
    "update_app",
    "no_update",
    "invalid_request",
    "ota_unavailable",
    "ota_record_conflict",
    "ota_bundle_invalid",
    "ota_no_fingerprint",
    "plain_js_refused",
    "ota_unknown_update",
    "no_earlier_release",
    "ota_ambiguous_fingerprint",
    "ota_unknown_line",
    "line_retired",
    "ota_limit",
    "ota_store_invalid",
    "ota_patch_missing",
    "unsupported_version",
    "package_missing",
    "patch_conflict",
    "workspace_invalid",
    "patch_outside_app",
    "patch_unreadable",
    "ota_fingerprint_mismatch",
    "worklets_reload_crash",
    "ios_group_not_linked",
    "ios_link_set_invalid",
    "ios_link_set_missing",
    "ios_link_set_mismatch",
    "fingerprint_mismatch",
    "E_UPDATES_REFUSED",
    "E_UPDATES_BAD_UPDATE",
    "E_UPDATES_CHECK",
    "E_UPDATES_FETCH",
    "E_UPDATES_DISABLED",
    "E_UPDATES_NOT_APPLIED",
    "E_UPDATES_GATE",
    "E_UPDATES_NOT_CHECKED",
    // Final review, S9: the codes of the client module, of each file error, and the reasons of the state `refused`
    // that the README table did not have.
    "E_UPDATES_UNKNOWN",
    "invalid_server_url",
    "invalid_channel",
    "io_error",
    "server_error",
    "bad_update",
];

/// Each OTA code has a row of its own in the table of the part "Error codes of updates": a line that starts with
/// `` | `code` ``, alone or with other codes in the same cell.
#[test]
fn the_readme_has_a_row_for_each_ota_code() {
    let readme = std::fs::read_to_string(Path::new(ROOT).join("README.md")).unwrap();
    let (_, after) = readme.split_once(OTA_CODES_PART).unwrap_or_else(|| panic!("the README has no part{OTA_CODES_PART}"));
    let part = after.split("\n#").next().unwrap_or_default();
    let rows: Vec<&str> = part.lines().filter(|line| line.starts_with("| `")).collect();
    for code in OTA_CODES {
        let cell = format!("`{code}`");
        assert!(
            rows.iter().any(|row| row.split('|').nth(1).is_some_and(|first| first.split(", ").any(|c| c.trim() == cell))),
            "the table of OTA codes has no row for {code}"
        );
    }
}

/// The README states the rules of OTA updates that an operator or an app developer must know.
#[test]
fn the_readme_states_the_ota_rules() {
    let readme = std::fs::read_to_string(Path::new(ROOT).join("README.md")).unwrap();
    for text in [
        "\n## Serve updates to native apps\n",
        "the path `/ota/v1` and each path below it are reserved",
        "a path below `/ota/v1` is the web app's",
        // Final review, S9.
        "for at most 256 pairs",
        "An asset answer is 503 `ota_unavailable`",
        "| `--configuration <release\\|debug>` |",
        "`generation`: one line, `<number> <nonce>`",
        "A new line of `ota publish` retires the other lines of its channel and platform",
        "`connectUpdates(confirmConnect(request))`",
        "`confirmConnect` is a rule for the app's own code, not a security boundary",
        "Open the app's screens only for `current`, and for `offline` with `usable: true`.",
        "A release rollback moves only the client bundle",
        "`react-native-worklets` 0.14 or later",
    ] {
        assert!(readme.contains(text), "the README does not say: {text:?}");
    }
}

#[test]
fn no_list_of_in_or_nin_in_the_readme_holds_null() {
    let readme = std::fs::read_to_string(Path::new(ROOT).join("README.md")).unwrap();
    let lists: Vec<&str> = readme.lines().filter(|line| line.contains(r#""_in": ["#) || line.contains(r#""_nin": ["#)).collect();
    assert!(!lists.is_empty(), "the README shows a list of _in or _nin");
    for line in lists {
        for (_, after) in line.match_indices(r#"_in": ["#).map(|(index, _)| line.split_at(index)) {
            let list = after.split(']').next().unwrap_or_default();
            assert!(!list.contains("null"), "a list holds null: {line}");
        }
    }
}

/// The heading of the README section about server code.
const SERVER_CODE_PART: &str = "\n## Server code\n";

/// The text of the section "Server code" of README.md, up to the next heading of the same level.
fn server_code_part() -> String {
    let readme = std::fs::read_to_string(Path::new(ROOT).join("README.md")).unwrap();
    let (_, part) = readme.split_once(SERVER_CODE_PART).unwrap_or_else(|| panic!("README.md has no section \"Server code\""));
    part.split("\n## ").next().unwrap().to_string()
}

/// The 31 flags of the server code settings (spec section 13, task 6, the data step of a migration, the wall limit for
/// hooks, the hold of a read as a user, the largest memory of a call, the most loaded size, and the wall backstop of the
/// call limit of plan g88), the 11 flags of routes and of `fetch` (ruling 33 of plan 3b, Task 11 of small-fixes-8), the
/// flag of the log, and the flag of the WAL.
const SERVER_CODE_FLAGS: [&str; 45] = [
    "--write-runtimes",
    "--shared-threads",
    "--runtime-memory-mb",
    "--shared-call-memory-mb",
    "--shared-thread-memory-mb",
    "--call-memory-max-mb",
    "--loaded-memory-max-mb",
    "--shared-turn-limit-ms",
    "--shared-idle-runtimes",
    "--server-sessions",
    "--after-hook-concurrency",
    "--runtime-load-limit-ms",
    "--hook-limit-ms",
    "--before-commit-limit-ms",
    "--transaction-hook-limit-ms",
    "--hook-wall-limit-ms",
    "--guard-limit-ms",
    "--call-limit-ms",
    "--call-wall-limit-ms",
    "--transaction-limit-ms",
    "--transaction-wall-limit-ms",
    "--migration-step-limit-ms",
    "--read-hold-max-ms",
    "--hook-depth",
    "--runtime-queue-limit",
    "--runtime-queue-wait-ms",
    "--after-hook-backlog",
    "--job-concurrency",
    "--job-attempts",
    "--job-retry-base-ms",
    "--job-retry-max-ms",
    "--failed-job-retention-days",
    "--route-calls",
    "--route-wait-ms",
    "--route-body-limit-mb",
    "--route-stream-limit-mb",
    "--route-stream-limit-ms",
    "--route-stream-calls",
    "--route-stream-grace-ms",
    "--route-stream-min-bytes-per-second",
    "--fetch-allow-cidr",
    "--fetch-calls",
    "--fetch-connections",
    "--log-format",
    "--wal-ceiling-mb",
];

#[test]
fn the_readme_names_each_flag_of_the_server_code_settings() {
    let part = server_code_part();
    let help = Command::new(env!("CARGO_BIN_EXE_ferrobase")).args(["serve", "--help"]).output().unwrap();
    let help = String::from_utf8(help.stdout).unwrap();
    for flag in SERVER_CODE_FLAGS {
        assert!(help.contains(flag), "`serve --help` has no flag {flag}: the list of this test is wrong");
        assert!(part.contains(&format!("`{flag}")), "the section \"Server code\" does not name {flag}");
    }
}

/// The subjects of the table of spec section 7.3, one for each row.
const RUNTIME_SUBJECTS: [&str; 9] = [
    "Module state",
    "Cost of a call",
    "A loop of other code",
    "The memory limit",
    "JS with no `await`",
    "A record write with hooks",
    "The hooks of that write",
    "`db.transaction`",
    "`fetch`, timers (3b)",
];

#[test]
fn the_readme_has_the_table_of_the_two_kinds_of_runtime() {
    let part = server_code_part();
    let (_, table) = part.split_once("### Where code runs").unwrap_or_else(|| panic!("the section has no part \"Where code runs\""));
    let table = table.split("\n### ").next().unwrap();
    let rows: Vec<Vec<&str>> = table
        .lines()
        .filter(|line| line.starts_with('|'))
        .map(|line| line.trim().trim_matches('|').split(" | ").map(str::trim).collect())
        .collect();
    assert_eq!(rows[0].len(), 3, "the table has three columns: {:?}", rows[0]);
    for subject in RUNTIME_SUBJECTS {
        let row = rows.iter().find(|row| row[0] == subject).unwrap_or_else(|| panic!("the table has no row {subject:?}"));
        assert_eq!(row.len(), 3, "the row {subject:?} has three cells: {row:?}");
        assert!(row.iter().all(|cell| !cell.is_empty()), "a cell of the row {subject:?} is empty");
    }
    assert_eq!(rows.len(), RUNTIME_SUBJECTS.len() + 2, "the table has the header, the rule line and one row for each subject");
}

#[test]
fn the_readme_names_each_export_of_ferrobase_server() {
    let part = server_code_part();
    for name in ["hooks", "jobs", "db", "can", "authorize", "reject", "log", "newId"] {
        let import = format!("{name},");
        let alone = format!("{{ {name} }}");
        let in_import = part.lines().any(|line| {
            line.contains("from 'ferrobase:server'")
                && (line.contains(&import) || line.contains(&alone) || line.contains(&format!(" {name} ")))
        });
        assert!(in_import, "no example of the section imports {name} from 'ferrobase:server'");
        assert!(part.contains(&format!("`{name}")), "the section does not describe `{name}`");
    }
}

#[test]
fn the_readme_names_each_error_code_of_server_code() {
    let part = server_code_part();
    for code in [
        "rejected",
        "server_error",
        "hook_timeout",
        "server_busy",
        "unavailable_here",
        "forbidden_sql",
        "unknown_job",
        "transaction_closed",
        "too_large",
        "upload_cut",
        "conflict",
    ] {
        assert!(part.contains(&format!("`{code}`")), "the section does not name the code {code}");
    }
}

/// The blocks of code marked `ts` in `part`.
fn ts_blocks(part: &str) -> Vec<String> {
    part.split("```ts\n").skip(1).map(|rest| rest.split("```").next().unwrap().to_string()).collect()
}

#[cfg(unix)]
#[test]
fn the_code_blocks_of_the_server_code_section_compile() {
    let blocks = ts_blocks(&server_code_part());
    assert!(blocks.len() > 5, "the section has {} blocks of code", blocks.len());
    let client = Path::new(ROOT).join("client");
    let fixture = client.join("tests/fixtures/server");
    let app = ferrobase_testlog::private_tempdir();
    copy_tree(&fixture, app.path());
    std::fs::create_dir_all(app.path().join("node_modules/@ferrobase")).unwrap();
    std::os::unix::fs::symlink(client.canonicalize().unwrap(), app.path().join("node_modules/@ferrobase/client")).unwrap();
    let mut files =
        vec!["packages/notes/server/ferrobase-env.d.ts", "packages/notes/server/ferrobase-fields.ts", "packages/notes/schema.ts"]
            .into_iter()
            .map(String::from)
            .collect::<Vec<_>>();
    for (index, block) in blocks.iter().enumerate() {
        let name = format!("packages/notes/server/readme-{index}.ts");
        std::fs::write(app.path().join(&name), block).unwrap();
        files.push(name);
    }
    let config = app.path().join("readme.tsconfig.json");
    std::fs::write(&config, json!({ "extends": "./tsconfig.json", "files": files }).to_string()).unwrap();
    let tsc = client.join("node_modules/.bin/tsc");
    let output = Command::new(tsc).args(["--noEmit", "--pretty", "false", "-p"]).arg(&config).current_dir(&client).output().unwrap();
    assert!(
        output.status.success(),
        "a block of the section does not compile:\n{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn copy_tree(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.path().is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), target).unwrap();
        }
    }
}

/// The documents of the repository: each `.md` file outside the plans and the specs (which keep their history), and
/// outside build output, installed packages and the directories whose name starts with `.` (the tools of a working
/// copy and of an editor, not documents of the product). A walk of the tree, not `git ls-files`: a copy of the
/// repository with no `.git` (the build machine of the lanes) is checked too.
fn documents() -> Vec<String> {
    let root = Path::new(ROOT).canonicalize().unwrap();
    walkdir::WalkDir::new(&root)
        .into_iter()
        .filter_entry(|entry| {
            let name = entry.file_name().to_string_lossy();
            let relative = entry.path().strip_prefix(&root).unwrap_or(entry.path()).to_string_lossy().replace('\\', "/");
            let hidden = entry.depth() > 0 && entry.file_type().is_dir() && name.starts_with('.');
            !hidden && !matches!(name.as_ref(), "target" | "node_modules") && !matches!(relative.as_str(), "docs/plans" | "docs/specs")
        })
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_file() && entry.path().extension().is_some_and(|ext| ext == "md"))
        .map(|entry| entry.path().strip_prefix(&root).unwrap_or(entry.path()).to_string_lossy().into_owned())
        .collect()
}

#[test]
fn no_document_names_the_thin_slices_hooks() {
    // Made at run time, so that this file does not hold the names (`the_thin_slices_hook_path_is_gone` of the sync
    // crate reads each source file).
    let words: Vec<String> = [
        ["define", "Hooks"],
        ["packages/<name>/", "server.ts"],
        ["packages/*/", "server.ts"],
        ["hook_", "rejected"],
        ["example/packages/notes/", "server.ts"],
    ]
    .iter()
    .map(|parts| parts.concat())
    .collect();
    let mut seen = 0;
    for file in documents() {
        let text = std::fs::read_to_string(Path::new(ROOT).join(&file)).unwrap();
        seen += 1;
        for word in &words {
            assert!(!text.contains(word.as_str()), "{file} names {word}, which the thin slice had and part 3a removed");
        }
    }
    assert!(seen > 0, "the repository has no document");
}

/// The part "Configuration" of README.md names the file, its flag, the order of the sources and the secret command.
#[test]
fn the_readme_has_a_configuration_section() {
    let readme = std::fs::read_to_string(Path::new(ROOT).join("README.md")).unwrap();
    let (_, after) = readme.split_once("\n## Configuration\n").expect("README.md has a section \"Configuration\"");
    let section = after.split("\n## ").next().unwrap_or(after);
    for needle in ["ferrobase.toml", "--config", "config show", "config secret set", "FERROBASE_SERVER_CODE_WRITE_RUNTIMES"] {
        assert!(section.contains(needle), "the section \"Configuration\" does not name {needle}");
    }
}

/// The part "Files" of README.md names the routes, the keys and the calls of server code.
#[test]
fn the_readme_has_a_files_section() {
    let readme = std::fs::read_to_string(Path::new(ROOT).join("README.md")).unwrap();
    let (_, after) = readme.split_once("\n## Files\n").expect("README.md has a section \"Files\"");
    let section = after.split("\n## ").next().unwrap_or(after);
    for needle in [
        "POST /api/files",
        "/api/files/sign",
        "GET /api/files/limits",
        "files.maxUploadMb",
        "files.urlMinutes",
        "files.unattachedHours",
        "files.uploads",
        "files.uploadsPerUser",
        "files.put",
        "files.get",
        "files.url",
        "files.delete",
    ] {
        assert!(section.contains(needle), "the section \"Files\" does not name {needle}");
    }
    assert!(!ferrobase::file_settings::FileSettings::KEYS.is_empty());
    for key in ferrobase::file_settings::FileSettings::KEYS {
        assert!(section.contains(&format!("`{}`", key.key)), "the section \"Files\" does not name the key {}", key.key);
    }
    for needle in ["migrate-store", "/thumb/", "thumb_unsupported", "s3:ListBucket", "config secret set files.s3.secretAccessKey"] {
        assert!(section.contains(needle), "the section \"Files\" does not name {needle}");
    }
    // `files.put` of a body over the limit gives `too_large` (ferrobase-js `files.rs`), not the code of the slots.
    let put = section.split("- `files.put(").nth(1).and_then(|rest| rest.split("\n- ").next()).expect("the item of files.put");
    assert!(put.contains("`too_large`") && put.contains("`upload_cut`"), "{put}");
    // The example attaches to `cover`, which the schema example limits to `image/*`: the file it puts is an image.
    let (_, example) = section.split_once("### Files in server code").expect("the part of server code");
    let block = example.split("```ts\n").nth(1).and_then(|rest| rest.split("```").next()).expect("the example");
    assert!(section.contains("cover: file({ types: ['image/*']"), "the schema example changed: check the example of files.put");
    assert!(block.contains("{ cover: stored.id }") && block.contains("type: 'image/"), "{block}");
}

/// The part "Logs" of README.md has a row for each key, and names the command, its search flag and the Sentry text.
#[test]
fn the_readme_has_a_logs_section() {
    let readme = std::fs::read_to_string(Path::new(ROOT).join("README.md")).unwrap();
    let (_, after) = readme.split_once("\n## Logs\n").expect("README.md has a section \"Logs\"");
    let section = after.split("\n## ").next().unwrap_or(after);
    for needle in ["ferrobase logs", "--grep", "[in the log database]", "config secret set log.sentry.dsn", "FERROBASE_LOG_SENTRY_DSN"] {
        assert!(section.contains(needle), "the section \"Logs\" does not name {needle}");
    }
    assert!(!ferrobase::log_settings::LogSettings::KEYS.is_empty());
    for key in ferrobase::log_settings::LogSettings::KEYS {
        let row = section.lines().find(|line| line.starts_with('|') && line.contains(&format!("`{}`", key.key)));
        assert!(row.is_some(), "the section \"Logs\" has no table row for {}", key.key);
    }
}

/// The part "Backups" of README.md has a row for each key and names the key, the commands and the kinds of a set.
#[test]
fn the_readme_has_a_backups_section() {
    let readme = std::fs::read_to_string(Path::new(ROOT).join("README.md")).unwrap();
    let (_, after) = readme.split_once("\n## Backups\n").expect("README.md has a section \"Backups\"");
    let section = after.split("\n## ").next().unwrap_or(after);
    for needle in ["FERROBASE_BACKUP_KEY", "FERROBASE_BACKUP_S3_SECRET_ACCESS_KEY", "backup restore", "backup new-key", "pre-migration"] {
        assert!(section.contains(needle), "the section \"Backups\" does not name {needle}");
    }
    assert!(!ferrobase::backup_settings::BackupSettings::KEYS.is_empty());
    for key in ferrobase::backup_settings::BackupSettings::KEYS {
        let row = section.lines().find(|line| line.starts_with('|') && line.contains(&format!("`{}`", key.key)));
        assert!(row.is_some(), "the section \"Backups\" has no table row for {}", key.key);
    }
}

/// The part "Email" of README.md names the keys (in the order of `KEYS`), the secret, the templates, the calls of server
/// code, its limits, its headers, its codes and the capture route of `test-server`.
#[test]
fn the_readme_has_an_email_section() {
    let readme = std::fs::read_to_string(Path::new(ROOT).join("README.md")).unwrap();
    let (_, after) = readme.split_once("\n## Email\n").expect("README.md has a section \"Email\"");
    let section = after.split("\n## ").next().unwrap_or(after);
    for needle in [
        "mail.transport",
        "mail.smtp.password",
        "FERROBASE_MAIL_SMTP_PASSWORD",
        "config secret set mail.smtp.password",
        "mail.sendsPerMinute",
        "mail.smtp.pool",
        "mail/reset.txt",
        "mail.send",
        "mail_template_invalid",
        "mail_refused",
        "mail_failed",
        "rate_limited",
        "limit_exceeded",
        "unavailable_here",
        "captured-mail.jsonl",
        "|safe",
        "kill -HUP",
        "`mail.limits()`",
        "`invalid_email`",
        "`X-Ferrobase-Origin: package/<name>`",
        "`Auto-Submitted`",
        "`bcc`",
        "`fromName`",
        "`{ name, type, bytes }`",
        "mails a minute",
        "`POST /_test/mail`",
        "`server.mail({ to?, kind?, settle? })`",
        "`too_many_recipients`",
        "`attachment_too_large`",
        "`routeMemoryMb`",
        "`autoSubmitted`",
        "`auto-forwarded`",
        "`{ transport, code, recipients, refused }`",
        "The option `header`",
        "`mail_deferred`",
    ] {
        assert!(section.contains(needle), "the section \"Email\" does not name {needle}");
    }
    // Each key that the binary registers has a row in the table, and the rows come in the order of `KEYS`.
    let mut before = 0;
    for key in ferrobase::mail_settings::MailSettings::KEYS {
        let row = format!("| `{}` |", key.key);
        let at = section.find(&row).unwrap_or_else(|| panic!("the section \"Email\" has no row for {}", key.key));
        assert!(at > before, "the row of {} comes before the row of the key before it in KEYS", key.key);
        before = at;
    }
}

/// The part "Push" of README.md has a row for each key and names the routes, the call, the files and the commands.
#[test]
fn the_readme_has_a_push_section() {
    let readme = std::fs::read_to_string(Path::new(ROOT).join("README.md")).unwrap();
    let (_, after) = readme.split_once("\n## Push\n").expect("README.md has a section \"Push\"");
    let section = after.split("\n## ").next().unwrap_or(after);
    for needle in [
        "/api/push/devices",
        "push.send",
        "captured-push.jsonl",
        "ferrobase push captured",
        "registerDevice",
        "removeDevice",
        "push.sendsPerMinute",
        "FERROBASE_PUSH_APNS_KEY",
        "config secret set push.apns.key",
        "server_not_running",
    ] {
        assert!(section.contains(needle), "the section \"Push\" does not name {needle}");
    }
    assert!(!ferrobase::push_settings::PushSettings::KEYS.is_empty());
    for key in ferrobase::push_settings::PushSettings::KEYS {
        let row = section.lines().find(|line| line.starts_with('|') && line.contains(&format!("`{}`", key.key)));
        assert!(row.is_some(), "the section \"Push\" has no table row for {}", key.key);
    }
}

/// The part "TLS" of README.md has a row for each key and names the modes, the rules, the ports and the loss of a
/// restore with another master key.
#[test]
fn the_readme_has_a_tls_section() {
    let readme = std::fs::read_to_string(Path::new(ROOT).join("README.md")).unwrap();
    let (_, after) = readme.split_once("\n## TLS\n").expect("README.md has a section \"TLS\"");
    let section = after.split("\n## ").next().unwrap_or(after);
    for needle in [
        "staging",
        "CAP_NET_BIND_SERVICE",
        "insecure_transport",
        "Strict-Transport-Security",
        "max-age=31536000",
        "FERROBASE_TLS_MODE",
        "FERROBASE_TLS_CERT_FILE",
        "tls-alpn-01",
        "http-01",
        "SIGHUP",
        "reset-secrets",
        "ACME account",
        "308",
        "tls_renewal_failed",
        "tls_files_cert_ended",
    ] {
        assert!(section.contains(needle), "the section \"TLS\" does not name {needle}");
    }
    assert!(!ferrobase::tls_settings::TlsSettings::KEYS.is_empty());
    for key in ferrobase::tls_settings::TlsSettings::KEYS {
        let row = section.lines().find(|line| line.starts_with('|') && line.contains(&format!("`{}`", key.key)));
        assert!(row.is_some(), "the section \"TLS\" has no table row for {}", key.key);
    }
    // The restore text names what a restore with another master key loses.
    let (_, backups) = readme.split_once("\n## Backups\n").expect("README.md has a section \"Backups\"");
    let backups = backups.split("\n## ").next().unwrap_or(backups);
    assert!(backups.contains("TLS certificates and the ACME account"), "the section \"Backups\" lacks the loss of the TLS certificates");
}
