//! The quick start of README.md must work: its `serve` command line runs, with this test's port and
//! data directory, its `--dev-user` ids are the fixed users of the example, and a `hello` as the first
//! of them gets `ready`. Each JSON condition of the part "Filters and rules as JSON" must be read by the
//! server, so the README cannot show a form that the server refuses.
use std::{
    io::{BufRead, BufReader},
    path::Path,
    process::{Child, Command, Stdio},
};

use ferrobase_data::{CollectionName, PackageName, Schema, condition_from_str};
use ferrobase_sync::test_support::Client;
use serde_json::json;

const ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");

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

/// The arguments after `serve` on the `serve` line of the marked code block of README.md.
fn quick_start_serve_args() -> Vec<String> {
    let readme = std::fs::read_to_string(Path::new(ROOT).join("README.md")).unwrap();
    let (_, after) = readme.split_once(MARKER).unwrap_or_else(|| panic!("README.md has no {MARKER}"));
    let block = after.trim_start().strip_prefix("```bash\n").expect("a ```bash block follows the marker");
    let (block, _) = block.split_once("```").expect("the block ends");
    let line = block.lines().find(|l| l.split_whitespace().any(|w| w == "serve")).expect("the block has a serve line");
    line.split_whitespace().skip_while(|w| *w != "serve").skip(1).map(str::to_string).collect()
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
async fn the_quick_start_serve_line_of_the_readme_lets_its_first_dev_user_connect() {
    let args = quick_start_serve_args();
    assert!(args.iter().any(|a| a == "--data") && args.iter().any(|a| a == "--port"), "{args:?}");
    let data = tempfile::tempdir().unwrap();
    let args = with_test_data_and_port(&args, data.path());
    let mut server = Running(
        Command::new(env!("CARGO_BIN_EXE_ferrobase")).arg("serve").args(&args).current_dir(ROOT).stdout(Stdio::piped()).spawn().unwrap(),
    );
    let mut line = String::new();
    BufReader::new(server.0.stdout.take().unwrap()).read_line(&mut line).unwrap();
    let ready: serde_json::Value = serde_json::from_str(&line).unwrap_or_else(|_| panic!("no ready line for {args:?}: {line:?}"));
    let port: u16 = ready["url"].as_str().unwrap().rsplit(':').next().unwrap().parse().unwrap();
    // The users of the `--dev-user` arguments of the quick start, without their roles.
    let users: Vec<String> =
        args.windows(2).filter(|pair| pair[0] == "--dev-user").map(|pair| pair[1].split(':').next().unwrap().to_string()).collect();
    assert_eq!(users, example_user_ids(), "the quick start creates the fixed users of the example");
    let mut client = Client::connect_raw(port).await;
    client.send(json!({"t": "hello", "protocol": 6, "userId": users[0]})).await;
    let answer = client.next().await;
    assert_eq!(answer["t"], "ready", "{answer}");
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
        r#"{{"formatVersion":5,"collections":{{"members":{{"fields":{{{member_fields}}},"indexes":[],"rules":{}}},"tasks":{{"fields":{{{task_fields}}},"indexes":[],"rules":{}}}}}}}"#,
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
