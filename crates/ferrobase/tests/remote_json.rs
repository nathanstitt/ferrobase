//! The JSON documents of `ferrobase remote` through the binary (spec 2c, spec test 9): the variant gives its arguments
//! to the client crate, which writes its own usage errors; each command with `--json` gives exactly one document.

use std::{collections::BTreeSet, os::unix::fs::PermissionsExt as _, path::Path, process::Output};

use serde_json::{Value, json};

use crate::{
    common::ferrobase,
    remote_support::{RemoteApp, credential_file, run, run_with_stdin},
};

/// The six keys of the object of each error document (`seq` since owner decision D13).
const ERROR_KEYS: [&str; 6] = ["code", "message", "hint", "status", "requestId", "seq"];

/// The documents of the stdout of `output`.
fn documents(output: &Output) -> Vec<Value> {
    serde_json::Deserializer::from_slice(&output.stdout).into_iter().collect::<Result<_, _>>().unwrap_or_default()
}

/// The checks of J2: each case is a label, an output and the expected result. A problem is kept, not a panic, so that one
/// run shows each command that does not keep the rule.
#[derive(Default)]
struct Checks {
    problems: Vec<String>,
    /// Each case that ran: the label and the kind (`success`, `failure` or `usage`).
    cases: BTreeSet<(String, &'static str)>,
}

impl Checks {
    /// The one document of `output`, or a problem; the case `(label, kind)` is recorded.
    fn one(&mut self, (label, kind): (&str, &'static str), output: &Output) -> Option<Value> {
        self.cases.insert((label.to_owned(), kind));
        let found = documents(output);
        if found.len() == 1 && output.stdout.iter().filter(|byte| **byte == b'\n').count() == 1 {
            return found.into_iter().next();
        }
        self.problems.push(format!(
            "{label}: stdout is not exactly one JSON document: {:?}; stderr: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ));
        None
    }

    /// A success: exit 0 and `"format": 1`. Gives the document.
    fn success(&mut self, label: &str, output: &Output) -> Value {
        let doc = self.one((label, "success"), output).unwrap_or(Value::Null);
        if output.status.code() != Some(0) || doc["format"] != json!(1) {
            self.problems.push(format!("{label}: a success needs exit 0 and format 1: {:?} {doc}", output.status.code()));
        }
        doc
    }

    /// A failure: the exit code `exit`, and an error document with the six keys and the code `code`.
    fn failure(&mut self, label: &str, output: &Output, expected: (i32, &str)) {
        self.error_case((label, "failure"), output, expected);
    }

    /// A usage error: exit 2 and the code `usage`.
    fn usage(&mut self, label: &str, output: &Output) {
        self.error_case((label, "usage"), output, (2, "usage"));
    }

    /// An error document of the case `(label, kind)` with the exit code `exit`, the six keys and the code `code`.
    fn error_case(&mut self, (label, kind): (&str, &'static str), output: &Output, (exit, code): (i32, &str)) {
        let Some(doc) = self.one((label, kind), output) else { return };
        let keys: BTreeSet<&str> = doc["error"].as_object().map_or_default(|error| error.keys().map(String::as_str).collect());
        let top: BTreeSet<&str> = doc.as_object().map_or_default(|top| top.keys().map(String::as_str).collect());
        let expected = (Some(exit), Some(code), BTreeSet::from(ERROR_KEYS), BTreeSet::from(["error"]));
        if (output.status.code(), doc["error"]["code"].as_str(), keys, top) != expected {
            self.problems
                .push(format!("{label}: expected exit {exit} and the error {code} with the six keys: {:?} {doc}", output.status.code()));
        }
    }
}

/// The configuration directory of the client below `home` (the place of spec 2b), made with mode 0700, with a
/// contexts file that does not parse.
fn broken_contexts(home: &Path) {
    let config = credential_file(home, "x").parent().and_then(Path::parent).expect("the configuration directory").to_path_buf();
    std::fs::create_dir_all(&config).unwrap();
    std::fs::set_permissions(&config, std::fs::Permissions::from_mode(0o700)).unwrap();
    let file = config.join("contexts.toml");
    std::fs::write(&file, "this is [ not toml").unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
}

/// J2 (spec test 9): for each command of step 1 with `--json` and a closed stdin (`login --token-stdin` reads its token
/// from stdin), a success, a failure and a usage error each give exactly one JSON document on stdout: `format` 1 on
/// success, the six error keys on failure. `record list --all --json` is a usage error that names `--ndjson`.
#[test]
fn each_command_gives_one_document() {
    let app = RemoteApp::start();
    let token = app.scoped_token("ann", &["read", "write"]);
    let owner = RemoteApp::user_id("ann");
    let home = ferrobase_testlog::private_tempdir();
    let empty = ferrobase_testlog::private_tempdir();
    let broken = ferrobase_testlog::private_tempdir();
    broken_contexts(broken.path());
    let mut checks = Checks::default();
    let at = |home: &Path, args: &[&str]| {
        let mut args = args.to_vec();
        args.push("--json");
        run(&mut app.remote(home, &args))
    };
    let login = |context: &str| {
        run_with_stdin(
            &mut app.remote(home.path(), &["login", "--url", app.url(), "--context", context, "--token-stdin", "--json"]),
            &format!("{token}\n"),
        )
    };

    // login, status, context.
    let output = login("main");
    checks.success("login", &output);
    let output = login("spare");
    checks.success("login of a second context", &output);
    checks.failure("login", &at(home.path(), &["login", "--url", "http://0.0.0.0:9", "--token-stdin"]), (2, "insecure_url"));
    checks.usage("login", &at(home.path(), &["login", "--email", "ann@example.test"]));
    checks.success("status", &at(home.path(), &["status"]));
    checks.failure("status", &at(empty.path(), &["status"]), (4, "not_signed_in"));
    checks.usage("status", &at(home.path(), &["status", "extra"]));
    checks.success("context list", &at(home.path(), &["context", "list"]));
    checks.failure("context list", &at(broken.path(), &["context", "list"]), (1, "token_store"));
    checks.usage("context list", &at(home.path(), &["context", "list", "extra"]));
    checks.success("context use", &at(home.path(), &["context", "use", "main"]));
    checks.failure("context use", &at(home.path(), &["context", "use", "nope"]), (4, "not_signed_in"));
    checks.usage("context use", &at(home.path(), &["context", "use"]));
    checks.success("context remove", &at(home.path(), &["context", "remove", "spare"]));
    checks.failure("context remove", &at(home.path(), &["context", "remove", "nope"]), (4, "not_signed_in"));
    checks.usage("context remove", &at(home.path(), &["context", "remove"]));

    // record.
    let data = json!({"title": "j2", "owner": owner}).to_string();
    let created = checks.success("record create", &at(home.path(), &["record", "create", "rmt/items", "--data", &data]));
    let id = created["id"].as_str().unwrap_or_default().to_owned();
    let refused = json!({"title": "guard-no", "owner": owner}).to_string();
    checks.failure("record create", &at(home.path(), &["record", "create", "rmt/items", "--data", &refused]), (7, "rejected"));
    checks.usage("record create", &at(home.path(), &["record", "create", "rmt/items"]));
    checks.success("record list", &at(home.path(), &["record", "list", "rmt/items"]));
    checks.failure("record list", &at(home.path(), &["record", "list", "rmt/nothing"]), (6, "unknown_collection"));
    checks.usage("record list", &at(home.path(), &["record", "list"]));
    checks.success("record get", &at(home.path(), &["record", "get", "rmt/items", &id]));
    checks.failure("record get", &at(home.path(), &["record", "get", "rmt/items", "nosuchrecord"]), (6, "not_found"));
    checks.usage("record get", &at(home.path(), &["record", "get", "rmt/items"]));
    checks.success("record update", &at(home.path(), &["record", "update", "rmt/items", &id, "--data", r#"{"title":"j2b"}"#]));
    checks.failure("record update", &at(home.path(), &["record", "update", "rmt/items", "nosuchrecord", "--data", "{}"]), (6, "not_found"));
    checks.usage("record update", &at(home.path(), &["record", "update", "rmt/items", &id]));
    let op =
        json!({"op": "insert", "collection": "rmt/items", "row": {"id": "01JFZ0000000000000000000J2", "title": "j2c", "owner": owner}})
            .to_string();
    checks.success("record batch", &at(home.path(), &["record", "batch", "--data", &op]));
    let no_id = json!({"op": "insert", "collection": "rmt/items", "row": {"title": "j2d", "owner": owner}}).to_string();
    checks.failure("record batch", &at(home.path(), &["record", "batch", "--data", &no_id]), (7, "invalid_request"));
    checks.usage("record batch", &at(home.path(), &["record", "batch"]));
    checks.failure("record delete", &at(home.path(), &["record", "delete", "rmt/items", &id]), (3, "decision_needed"));
    checks.success("record delete", &at(home.path(), &["record", "delete", "rmt/items", &id, "--yes"]));
    checks.usage("record delete", &at(home.path(), &["record", "delete", "rmt/items"]));
    let all = at(home.path(), &["record", "list", "rmt/items", "--all"]);
    checks.usage("record list --all", &all);
    let message = documents(&all).first().map_or_default(|doc| doc["error"]["message"].to_string());
    if !message.contains("--ndjson") {
        checks.problems.push(format!("record list --all --json: the usage error does not name --ndjson: {message}"));
    }

    // call, route, file.
    checks.success("call", &at(home.path(), &["call", "rmt.echo", "--data", r#"{"a":1}"#]));
    checks.failure("call", &at(home.path(), &["call", "rmt.nothing"]), (6, "unknown_function"));
    checks.usage("call", &at(home.path(), &["call"]));
    checks.success("route", &at(home.path(), &["route", "GET", "/api/rmt/export"]));
    checks.failure("route", &at(home.path(), &["route", "GET", "/api/rmt/nothing"]), (6, "not_found"));
    checks.usage("route", &at(home.path(), &["route", "GET"]));
    let source = home.path().join("j2.txt");
    std::fs::write(&source, b"the bytes of j2").unwrap();
    let source = source.to_str().expect("a UTF-8 path");
    let uploaded = checks.success("file upload", &at(home.path(), &["file", "upload", source]));
    let file_id = uploaded["file"]["id"].as_str().unwrap_or_default().to_owned();
    checks.failure("file upload", &at(empty.path(), &["file", "upload", source]), (4, "not_signed_in"));
    checks.usage("file upload", &at(home.path(), &["file", "upload"]));
    let target = home.path().join("back.txt");
    let target = target.to_str().expect("a UTF-8 path");
    checks.success("file download", &at(home.path(), &["file", "download", &file_id, "--output", target]));
    let missing = home.path().join("missing.txt");
    let missing = missing.to_str().expect("a UTF-8 path");
    checks.failure("file download", &at(home.path(), &["file", "download", "nosuchfile", "--output", missing]), (6, "not_found"));
    checks.usage("file download", &at(home.path(), &["file", "download", &file_id, "--output", "-"]));

    // logout last: it deletes the local copy of `main`.
    checks.failure("logout", &at(home.path(), &["--context", "nope", "logout"]), (4, "not_signed_in"));
    checks.usage("logout", &at(home.path(), &["logout", "--revoke", "--local-only"]));
    checks.success("logout", &at(home.path(), &["logout"]));

    let cases: BTreeSet<(String, &str)> =
        checks.cases.iter().map(|(label, kind)| (label.trim_end_matches(" of a second context").to_owned(), *kind)).collect();
    let commands = [
        "login",
        "status",
        "context list",
        "context use",
        "context remove",
        "logout",
        "record list",
        "record get",
        "record create",
        "record update",
        "record delete",
        "record batch",
        "call",
        "route",
        "file upload",
        "file download",
    ];
    // Each command has a success, a failure and a usage error; `record list --all --json` is one more usage error.
    let mut expected: BTreeSet<(String, &str)> =
        commands.iter().flat_map(|command| ["success", "failure", "usage"].map(|kind| ((*command).to_owned(), kind))).collect();
    expected.insert(("record list --all".to_owned(), "usage"));
    assert_eq!(cases, expected, "each command of step 1 has its three cases");
    assert!(checks.problems.is_empty(), "{}", checks.problems.join("\n"));
}

/// J1.
#[test]
fn the_binary_gives_the_usage_document() {
    let output = ferrobase(&["remote", "record", "list", "--bogus", "--json"]).stdin(std::process::Stdio::null()).output().unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(2), "stderr: {stderr}");
    let documents: Vec<Value> = serde_json::Deserializer::from_slice(&output.stdout).into_iter().collect::<Result<_, _>>().unwrap();
    assert_eq!(documents.len(), 1, "one document: {:?}", String::from_utf8_lossy(&output.stdout));
    assert_eq!(documents[0]["error"]["code"], "usage", "{}", documents[0]);
    assert!(stderr.contains("--bogus"), "the clap text: {stderr}");
}

/// J1, the twin: `--help` after `remote` is the help of the client (the variant has no help flag of its own).
#[test]
fn the_binary_gives_the_help_of_the_client() {
    let output = ferrobase(&["remote", "--help"]).stdin(std::process::Stdio::null()).output().unwrap();
    assert_eq!(output.status.code(), Some(0), "stderr: {}", String::from_utf8_lossy(&output.stderr));
    assert!(String::from_utf8_lossy(&output.stdout).contains("Usage: ferrobase remote"), "{}", String::from_utf8_lossy(&output.stdout));
}
