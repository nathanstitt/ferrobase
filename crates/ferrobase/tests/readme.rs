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
    let data = tempfile::tempdir().unwrap();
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
