//! `ferrobase config secret` (Task 10 of part 1e-1), with the test binary `ferrobase-test` (it has the test key
//! `probe.secret`) and with the shipped binary `ferrobase` (it has none). No test sleeps.
use std::{
    io::Write as _,
    os::unix::fs::PermissionsExt as _,
    path::Path,
    process::{Command, Output, Stdio},
};

use serde_json::{Value, json};

use crate::common;
use common::{EXAMPLE, ferrobase, ferrobase_test, start_test_server};

const MARKER: &str = "fb-marker-stored-7c27";
const URL: &str = "https://a.example";

/// Runs `command` with `stdin` as its standard input.
fn run(mut command: Command, stdin: &str) -> Output {
    let mut child = command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().expect("spawn");
    // A command that refuses a value that is too long stops reading: the write may end with a broken pipe.
    let _ = child.stdin.take().expect("stdin").write_all(stdin.as_bytes());
    child.wait_with_output().expect("output")
}

/// The value that a command stored, read with the key file of the directory.
fn stored(data: &Path) -> String {
    ferrobase_auth::config_secrets::stored_value_for_tests(data, "probe.secret").to_string()
}

/// M2, M5: a refusal makes nothing; a value over the bound is refused.
#[test]
fn a_refusal_makes_nothing_and_a_value_has_a_bound() {
    let parent = ferrobase_testlog::private_tempdir();
    let missing = parent.path().join("typo");
    for args in [
        &["set", "nope.key", "--value-stdin"][..],
        &["set", "probe.secret", "--value-stdin"],
        &["remove", "probe.secret"],
        &["remove", "nope.key"],
    ] {
        let output = secret(&missing, args, &format!("{MARKER}\n"));
        assert_eq!(output.status.code(), Some(1), "{args:?}: {}", text(&output));
        assert_eq!(answer(&output)["error"]["code"], "invalid_request", "{args:?}");
        assert!(!missing.exists(), "{args:?} made the data directory");
    }
    // The twin: the same command on a directory that exists works.
    let data = ferrobase_testlog::private_tempdir();
    let huge = "a".repeat(ferrobase_auth::config_secrets::MAX_SECRET_BYTES + 10);
    let refused = secret(data.path(), &["set", "probe.secret", "--value-stdin"], &huge);
    assert_eq!(refused.status.code(), Some(1), "{}", text(&refused));
    assert_eq!(answer(&refused)["error"]["code"], "invalid_request");
    let file = data.path().join("huge.txt");
    std::fs::write(&file, &huge).expect("the file");
    let refused = secret(data.path(), &["set", "probe.secret", "--value-file", file.to_str().expect("path")], "");
    assert_eq!(refused.status.code(), Some(1), "{}", text(&refused));
    assert_eq!(answer(&secret(data.path(), &["list"], ""))["result"]["secrets"], json!([]), "nothing was stored");
    let exact = "b".repeat(ferrobase_auth::config_secrets::MAX_SECRET_BYTES);
    assert_eq!(secret(data.path(), &["set", "probe.secret", "--value-stdin"], &format!("{exact}\n")).status.code(), Some(0));
    assert_eq!(stored(data.path()), exact);
}

/// M3, M4, M7: a stored value that the env hides is said so, and an empty env value is marked.
#[test]
fn a_hidden_or_empty_env_is_said() {
    let data = ferrobase_testlog::private_tempdir();
    let with_env = |args: &[&str], env: &str, json: bool| {
        let mut command = ferrobase_test(&["config", "secret"]);
        command.args(args).args(["--data", data.path().to_str().expect("path"), "--public-url", URL]);
        if json {
            command.arg("--json");
        }
        command.env("FERROBASE_PROBE_SECRET", env);
        run(command, &format!("{MARKER}\n"))
    };
    let set = with_env(&["set", "probe.secret", "--value-stdin"], "fb-marker-env-7c32", true);
    assert_eq!(set.status.code(), Some(0), "{}", text(&set));
    assert_eq!((answer(&set)["result"]["source"].clone(), answer(&set)["result"]["hiddenBy"].clone()), (json!("database"), json!("env")));
    let said = with_env(&["set", "probe.secret", "--value-stdin"], "fb-marker-env-7c32", false);
    assert!(text(&said).contains("hidden by env"), "{}", text(&said));
    assert!(!text(&said).contains("fb-marker-env-7c32"));
    let empty = with_env(&["list"], "", false);
    assert!(text(&empty).contains("empty"), "{}", text(&empty));
    let shown = with_env(&["list"], "", true);
    let entry = answer(&shown)["result"]["secrets"][0].clone();
    assert_eq!((entry["empty"].clone(), entry["hiddenBy"].clone()), (json!(true), json!("env")), "{entry}");
}

/// I1 through the CLI: the largest values go through the socket of a running server and read back equal.
#[test]
fn the_largest_values_reach_a_running_server() {
    let data = ferrobase_testlog::private_tempdir();
    let _server = start_test_server(Path::new(EXAMPLE), data.path());
    let largest = "a".repeat(ferrobase_auth::config_secrets::MAX_SECRET_BYTES);
    for value in [largest, "\u{1}".repeat(12_000)] {
        let set = secret(data.path(), &["set", "probe.secret", "--value-stdin"], &format!("{value}\n"));
        assert_eq!(set.status.code(), Some(0), "{} bytes: {}", value.len(), text(&set));
        assert!(stored(data.path()) == value, "the value reads back equal ({} bytes)", value.len());
    }
}

/// `packages.gitTokens` is a list secret of the shipped keys: one item for each host, and no output holds a token.
#[test]
fn git_tokens_are_items_of_a_list_secret() {
    let data = ferrobase_testlog::private_tempdir();
    let key = "packages.gitTokens";
    let value = || ferrobase_auth::config_secrets::stored_value_for_tests(data.path(), key).to_string();
    for item in ["git.example=git-token-one", "github.com=git-token-two", "GIT.example:443=git-token-three"] {
        let set = secret_with_env(data.path(), &["set", key, "--value-stdin"], &format!("{item}\n"), GIT_HOSTS);
        assert!(set.status.success() && !text(&set).contains("git-token"), "{}", text(&set));
    }
    assert_eq!(value(), "GIT.example:443=git-token-three\ngithub.com=git-token-two");
    let bare = secret(data.path(), &["set", key, "--value-stdin"], "git-token-bare\n");
    assert!(!bare.status.success() && !text(&bare).contains("git-token"), "{}", text(&bare));
    let listed = secret(data.path(), &["list"], "");
    assert!(listed.status.success() && !text(&listed).contains("git-token"), "{}", text(&listed));
    assert_eq!(answer(&secret(data.path(), &["remove", key, "git.example"], ""))["result"], json!({"removed": true}));
    assert_eq!(value(), "github.com=git-token-two");
}

/// The git hosts of a test: `git.example` is a Gitea host.
const GIT_HOSTS: &[(&str, &str)] = &[("FERROBASE_PACKAGES_GIT_HOSTS", "git.example=gitea")];

/// A token of a host that is not built in and has no item of `packages.gitHosts` is refused with the text of the start
/// check, so a start cannot fail on a stored item. Nothing is stored, and no output holds the token.
#[test]
fn a_git_token_of_an_unknown_host_is_refused() {
    let data = ferrobase_testlog::private_tempdir();
    let key = "packages.gitTokens";
    for (item, env) in
        [("other.example=git-token-x", GIT_HOSTS), ("git.example=git-token-y", &[][..]), ("github.com:444=git-token-z", &[][..])]
    {
        let set = secret_with_env(data.path(), &["set", key, "--value-stdin"], &format!("{item}\n"), env);
        assert!(!set.status.success() && !text(&set).contains("git-token"), "{item}: {}", text(&set));
        let error = &answer(&set)["error"];
        let host = item.split('=').next().unwrap_or_default();
        let message = format!(
            "the setting packages.gitTokens: the item of \"{host}\": the host {host} of packages.gitTokens is not built in and has no item \
             of packages.gitHosts"
        );
        assert_eq!((error["code"].as_str(), error["message"].as_str()), (Some("invalid_config"), Some(message.as_str())), "{item}");
    }
    let listed = answer(&secret(data.path(), &["list"], ""));
    let rows = listed["result"]["secrets"].as_array().map_or(0, |rows| rows.iter().filter(|row| row["key"] == key).count());
    assert_eq!(rows, 0, "nothing was stored: {listed}");
    // The twins: a built-in host, and a host of packages.gitHosts.
    for (item, env) in [("github.com=git-token-a", &[][..]), ("git.example=git-token-b", GIT_HOSTS)] {
        let set = secret_with_env(data.path(), &["set", key, "--value-stdin"], &format!("{item}\n"), env);
        assert!(set.status.success(), "{item}: {}", text(&set));
    }
}

/// `ferrobase-test config secret <args> --data <data> --public-url <URL> --json`.
fn secret(data: &Path, args: &[&str], stdin: &str) -> Output {
    secret_with_env(data, args, stdin, &[])
}

/// [`secret`] with `env` in the environment of the command.
fn secret_with_env(data: &Path, args: &[&str], stdin: &str, env: &[(&str, &str)]) -> Output {
    let mut command = ferrobase_test(&["config", "secret"]);
    command.args(args).args(["--data", data.to_str().expect("path"), "--public-url", URL, "--json"]);
    command.envs(env.iter().copied());
    run(command, stdin)
}

fn answer(output: &Output) -> Value {
    serde_json::from_slice(&output.stdout).unwrap_or_else(|_| panic!("no JSON: {}", String::from_utf8_lossy(&output.stdout)))
}

fn text(output: &Output) -> String {
    format!("{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr))
}

/// X1: a set with no server stores a sealed row; no file of the database holds the value.
#[test]
fn cli_secret_without_server() {
    let data = ferrobase_testlog::private_tempdir();
    let stdin = format!("{MARKER}\n");
    let set = secret(data.path(), &["set", "probe.secret", "--value-stdin"], &stdin);
    assert_eq!(set.status.code(), Some(0), "{}", text(&set));
    assert_eq!(answer(&set)["ok"], true);
    let listed = secret(data.path(), &["list"], "");
    assert_eq!(listed.status.code(), Some(0), "{}", text(&listed));
    let secrets = answer(&listed)["result"]["secrets"].as_array().expect("a list").clone();
    assert_eq!(secrets.len(), 1, "{secrets:?}");
    assert_eq!((secrets[0]["key"].as_str(), secrets[0]["source"].as_str()), (Some("probe.secret"), Some("database")));
    assert!(!text(&set).contains(MARKER) && !text(&listed).contains(MARKER));
    assert_eq!(stored(data.path()), MARKER, "the line end is not part of the value");
    let mut files = 0;
    for entry in std::fs::read_dir(data.path().join("db")).expect("the database directory") {
        let bytes = std::fs::read(entry.expect("entry").path()).expect("a file");
        files += 1;
        assert!(!bytes.windows(MARKER.len()).any(|window| window == MARKER.as_bytes()), "a database file holds the value");
    }
    assert!(files > 0, "the database files were read");
    // The twin: the check sees the marker where it is.
    assert!(stdin.as_bytes().windows(MARKER.len()).any(|window| window == MARKER.as_bytes()));
}

/// X2: through the socket of a running server.
#[test]
fn cli_secret_beside_server() {
    let data = ferrobase_testlog::private_tempdir();
    let _server = start_test_server(Path::new(EXAMPLE), data.path());
    let set = secret(data.path(), &["set", "probe.secret", "--value-stdin"], &format!("{MARKER}\n"));
    assert_eq!(set.status.code(), Some(0), "{}", text(&set));
    assert_eq!(stored(data.path()), MARKER);
    let listed = answer(&secret(data.path(), &["list"], ""));
    let entry = listed["result"]["secrets"].as_array().expect("a list").iter().find(|entry| entry["key"] == "probe.secret").cloned();
    assert_eq!(entry.expect("the entry")["source"], "database", "{listed}");
    assert_eq!(answer(&secret(data.path(), &["remove", "probe.secret"], ""))["result"], json!({"removed": true}));
    assert_eq!(answer(&secret(data.path(), &["remove", "probe.secret"], ""))["result"], json!({"removed": false}));
}

/// X3: a value is never an argument, and no output holds it.
#[test]
fn the_value_is_never_an_argument_or_in_output() {
    let data = ferrobase_testlog::private_tempdir();
    let usage = secret(data.path(), &["set", "probe.secret", MARKER], "");
    assert_eq!(usage.status.code(), Some(2), "{}", text(&usage));
    assert!(!data.path().join("db").exists(), "a usage error makes nothing");
    let none = secret(data.path(), &["set", "probe.secret"], "");
    assert_eq!(none.status.code(), Some(2), "one of --value-stdin and --value-file is needed: {}", text(&none));
    let file = data.path().join("value.txt");
    std::fs::write(&file, format!("{MARKER}\n")).expect("the value file");
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).expect("mode");
    let set = secret(data.path(), &["set", "probe.secret", "--value-file", file.to_str().expect("path")], "");
    assert_eq!(set.status.code(), Some(0), "{}", text(&set));
    let listed = secret(data.path(), &["list"], "");
    assert!(!text(&set).contains(MARKER) && !text(&listed).contains(MARKER));
    assert!(!text(&set).contains("readable"), "a private file gets no warning: {}", text(&set));
    assert_eq!(stored(data.path()), MARKER, "the value is the one in the file, with its line end removed");
    // The twin: a file that others can read gets the warning.
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).expect("mode");
    let warned = secret(data.path(), &["set", "probe.secret", "--value-file", file.to_str().expect("path")], "");
    assert_eq!(warned.status.code(), Some(0), "{}", text(&warned));
    assert!(String::from_utf8_lossy(&warned.stderr).contains("readable"), "a file that others read is warned: {}", text(&warned));
    assert!(!text(&warned).contains(MARKER));
}

/// X4: a key that nothing reads is refused with the list of keys.
#[test]
fn an_unknown_key() {
    let data = ferrobase_testlog::private_tempdir();
    let output = secret(data.path(), &["set", "nope.key", "--value-stdin"], &format!("{MARKER}\n"));
    assert_eq!(output.status.code(), Some(1), "{}", text(&output));
    let failed = answer(&output);
    assert_eq!(failed["error"]["code"], "invalid_request", "{failed}");
    assert!(failed["error"]["message"].as_str().expect("message").contains("probe.secret"), "{failed}");
    assert!(!text(&output).contains(MARKER));
    let rows = secret(data.path(), &["list"], "");
    assert_eq!(answer(&rows)["result"]["secrets"], json!([]), "no row was written");
}

/// Task 3 of 4b: a secret that a package of the app declares is a key `pkg.<package>.<key>` of the command; the same
/// command on an app whose package declares none refuses it.
#[test]
fn a_secret_of_a_package_of_the_app_is_stored() {
    let app = common::example_copy();
    let manifest = app.path().join("packages/notes/manifest.ts");
    let text_before = std::fs::read_to_string(&manifest).expect("the manifest");
    let data = ferrobase_testlog::private_tempdir();
    let set = |app: &Path| {
        let mut command = ferrobase_test(&["config", "secret", "set", "pkg.notes.token"]);
        command.args(["--data", data.path().to_str().expect("path"), "--public-url", URL, "--json", "--value-stdin"]);
        command.args(["--app", app.to_str().expect("path")]);
        run(command, &format!("{MARKER}\n"))
    };
    let refused = set(app.path());
    assert_eq!(refused.status.code(), Some(1), "{}", text(&refused));
    assert_eq!(answer(&refused)["error"]["code"], "invalid_request");
    let message = answer(&refused)["error"]["message"].as_str().expect("message").to_string();
    assert!(message.contains("is not a secret key"), "{message}");
    let declared = text_before.replace(
        "server: 'server/index.ts',",
        "server: 'server/index.ts',\n    secrets: { token: { description: 'The token of the notes' } },",
    );
    assert_ne!(declared, text_before, "the manifest changed");
    std::fs::write(&manifest, declared).expect("write the manifest");
    let stored_now = set(app.path());
    assert_eq!(stored_now.status.code(), Some(0), "{}", text(&stored_now));
    assert_eq!(answer(&stored_now)["result"]["key"], "pkg.notes.token");
    assert_eq!(ferrobase_auth::config_secrets::stored_value_for_tests(data.path(), "pkg.notes.token").as_str(), MARKER);
}

/// A directory whose `packages/web` is no ferrobase package (an ordinary JS monorepo) does not stop a command on a core
/// secret; only a package key needs the manifests, and a `list` goes on with a warning.
#[test]
fn a_bad_app_stops_a_package_key_only() {
    let app = ferrobase_testlog::private_tempdir();
    std::fs::create_dir_all(app.path().join("packages/web")).expect("dirs");
    std::fs::write(app.path().join("packages/web/package.json"), "{}").expect("package.json");
    let data = ferrobase_testlog::private_tempdir();
    let run_in = |args: &[&str]| {
        let mut command = ferrobase_test(&["config", "secret"]);
        command.args(args).args(["--data", data.path().to_str().expect("path"), "--public-url", URL, "--json"]);
        command.args(["--app", app.path().to_str().expect("path")]);
        run(command, &format!("{MARKER}\n"))
    };
    let set = run_in(&["set", "probe.secret", "--value-stdin"]);
    assert_eq!(set.status.code(), Some(0), "{}", text(&set));
    let listed = run_in(&["list"]);
    assert_eq!(listed.status.code(), Some(0), "{}", text(&listed));
    assert_eq!(answer(&listed)["result"]["secrets"][0]["key"], "probe.secret");
    assert!(String::from_utf8_lossy(&listed.stderr).contains("manifest_missing"), "the warning: {}", text(&listed));
    let removed = run_in(&["remove", "probe.secret"]);
    assert_eq!(removed.status.code(), Some(0), "{}", text(&removed));
    // The twin: a package key needs the manifests, so the load error is the answer.
    for args in [&["set", "pkg.web.token", "--value-stdin"][..], &["remove", "pkg.web.token"]] {
        let refused = run_in(args);
        assert_eq!(refused.status.code(), Some(1), "{args:?}: {}", text(&refused));
        let message = answer(&refused)["error"]["message"].as_str().expect("message").to_string();
        assert!(message.contains("manifest_missing"), "{args:?}: {message}");
    }
}

/// Final review M3, M6: a key of no key form is not echoed (the text can be a secret typed in its place), and `list`
/// prints the time as `show` does.
#[test]
fn a_name_that_is_not_a_key_is_not_echoed_and_list_prints_the_time_as_text() {
    let data = ferrobase_testlog::private_tempdir();
    let typed = "sk_live_MARKER_7c56";
    for args in [&["set", typed, "--value-stdin"][..], &["remove", typed]] {
        let output = secret(data.path(), args, &format!("{MARKER}\n"));
        assert_eq!(output.status.code(), Some(1), "{args:?}: {}", text(&output));
        assert!(!text(&output).contains(typed), "{args:?}: {}", text(&output));
        assert_eq!(answer(&output)["error"]["code"], "invalid_request", "{args:?}");
    }
    // The twin: a name of the form of a key is named.
    let output = secret(data.path(), &["set", "nope.key", "--value-stdin"], &format!("{MARKER}\n"));
    assert!(text(&output).contains("nope.key"), "{}", text(&output));
    let set = secret(data.path(), &["set", "probe.secret", "--value-stdin"], &format!("{MARKER}\n"));
    assert_eq!(set.status.code(), Some(0), "{}", text(&set));
    let mut command = ferrobase_test(&["config", "secret", "list", "--data", data.path().to_str().expect("path"), "--public-url", URL]);
    command.stdin(Stdio::null());
    let listed = command.output().expect("list");
    let line = text(&listed);
    assert!(line.contains("stored at 20") && line.contains('T') && line.contains("Z by cli"), "{line}");
    assert!(!line.contains("(ms)"), "{line}");
}

/// X6: the shipped binary has no test key.
#[test]
fn the_shipped_binary_has_no_test_key() {
    let data = ferrobase_testlog::private_tempdir();
    let mut command = ferrobase(&["config", "secret", "set", "probe.secret", "--value-stdin", "--public-url", URL, "--json"]);
    command.args(["--data", data.path().to_str().expect("path")]);
    let output = run(command, &format!("{MARKER}\n"));
    assert_eq!(output.status.code(), Some(1), "{}", text(&output));
    assert_eq!(answer(&output)["error"]["code"], "invalid_request");
    assert!(!text(&output).contains(MARKER));
}

/// X7: the shipped binary stores the password of mail; no output holds the value.
#[test]
fn the_shipped_binary_stores_the_password_of_mail() {
    let data = ferrobase_testlog::private_tempdir();
    let on_data = |args: &[&str], stdin: &str| {
        let mut command = ferrobase(&["config", "secret"]);
        command.args(args).args(["--public-url", URL, "--json", "--data", data.path().to_str().expect("path")]);
        run(command, stdin)
    };
    let set = on_data(&["set", "mail.smtp.password", "--value-stdin"], &format!("{MARKER}\n"));
    assert_eq!(set.status.code(), Some(0), "{}", text(&set));
    let listed = on_data(&["list"], "");
    assert_eq!(listed.status.code(), Some(0), "{}", text(&listed));
    let secrets = answer(&listed)["result"]["secrets"].as_array().expect("a list").clone();
    let entry = secrets.iter().find(|entry| entry["key"] == "mail.smtp.password").unwrap_or_else(|| panic!("no key: {secrets:?}"));
    assert_eq!(entry["source"], "database", "{entry}");
    assert!(!text(&set).contains(MARKER) && !text(&listed).contains(MARKER));
}

/// X8: the shipped binary stores the DSN of Sentry; no output and no file of `db/` holds the value.
#[test]
fn the_shipped_binary_stores_the_dsn() {
    const DSN: &str = "https://mk-x8@o.example/1";
    let data = ferrobase_testlog::private_tempdir();
    let on_data = |args: &[&str], stdin: &str| {
        let mut command = ferrobase(&["config", "secret"]);
        command.args(args).args(["--public-url", URL, "--json", "--data", data.path().to_str().expect("path")]);
        run(command, stdin)
    };
    let set = on_data(&["set", "log.sentry.dsn", "--value-stdin"], &format!("{DSN}\n"));
    assert_eq!(set.status.code(), Some(0), "{}", text(&set));
    let listed = on_data(&["list"], "");
    assert_eq!(listed.status.code(), Some(0), "{}", text(&listed));
    let secrets = answer(&listed)["result"]["secrets"].as_array().expect("a list").clone();
    let entry = secrets.iter().find(|entry| entry["key"] == "log.sentry.dsn").unwrap_or_else(|| panic!("no key: {secrets:?}"));
    assert_eq!(entry["source"], "database", "{entry}");
    assert!(!text(&set).contains("mk-x8") && !text(&listed).contains("mk-x8"));
    let mut files = 0;
    for file in std::fs::read_dir(data.path().join("db")).expect("the database directory") {
        let bytes = std::fs::read(file.expect("entry").path()).expect("a file");
        files += 1;
        assert!(!bytes.windows(DSN.len()).any(|window| window == DSN.as_bytes()), "a database file holds the value");
        assert!(!bytes.windows(5).any(|window| window == b"mk-x8"), "a database file holds the key of the DSN");
    }
    assert!(files > 0, "the database files were read");
}

/// X9: the shipped binary stores the secret key of S3; no output and no file of `db/` holds the value.
#[test]
fn the_shipped_binary_stores_the_s3_secret() {
    let data = ferrobase_testlog::private_tempdir();
    let on_data = |args: &[&str], stdin: &str| {
        let mut command = ferrobase(&["config", "secret"]);
        command.args(args).args(["--public-url", URL, "--json", "--data", data.path().to_str().expect("path")]);
        run(command, stdin)
    };
    let set = on_data(&["set", "files.s3.secretAccessKey", "--value-stdin"], "mk-x9-secret\n");
    assert_eq!(set.status.code(), Some(0), "{}", text(&set));
    let listed = on_data(&["list"], "");
    assert_eq!(listed.status.code(), Some(0), "{}", text(&listed));
    let secrets = answer(&listed)["result"]["secrets"].as_array().expect("a list").clone();
    let entry = secrets.iter().find(|entry| entry["key"] == "files.s3.secretAccessKey").unwrap_or_else(|| panic!("no key: {secrets:?}"));
    assert_eq!(entry["source"], "database", "{entry}");
    assert!(!text(&set).contains("mk-x9") && !text(&listed).contains("mk-x9"));
    let mut files = 0;
    for file in std::fs::read_dir(data.path().join("db")).expect("the database directory") {
        let bytes = std::fs::read(file.expect("entry").path()).expect("a file");
        files += 1;
        assert!(!bytes.windows(5).any(|window| window == b"mk-x9"), "a database file holds the value");
    }
    assert!(files > 0, "the database files were read");
}

/// A stored row whose key the server does not read any more is listed as unknown, and removed by its key.
#[test]
fn a_stale_row_is_listed_and_removed() {
    let data = ferrobase_testlog::private_tempdir();
    assert_eq!(secret(data.path(), &["set", "probe.secret", "--value-stdin"], &format!("{MARKER}\n")).status.code(), Some(0));
    {
        let conn =
            ferrobase_data::connection::open_with_flags(data.path().join("db/data.sqlite"), rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE)
                .expect("the database");
        conn.execute("INSERT INTO _secrets (key, value, updated_at, updated_by) VALUES ('old.key', x'0102', 7, 'cli')", []).expect("a row");
    }
    let listed = answer(&secret(data.path(), &["list"], ""));
    let secrets = listed["result"]["secrets"].as_array().expect("a list").clone();
    let find = |key: &str| secrets.iter().find(|entry| entry["key"] == key).cloned().unwrap_or_else(|| panic!("no {key}: {listed}"));
    assert_eq!((find("old.key")["unknown"].clone(), find("probe.secret")["unknown"].clone()), (json!(true), json!(false)));
    assert_eq!(answer(&secret(data.path(), &["remove", "old.key"], ""))["result"], json!({"removed": true}));
    let after = answer(&secret(data.path(), &["list"], ""));
    assert!(after["result"]["secrets"].as_array().expect("a list").iter().all(|entry| entry["key"] != "old.key"), "{after}");
    // A key that is neither registered nor stored is still refused.
    assert_eq!(answer(&secret(data.path(), &["remove", "old.key"], ""))["error"]["code"], "invalid_request");
}

const STORED_LONG: &str = "fb-marker-stored-long-7c29-aaaa";
const ENV_LONG: &str = "fb-marker-env-long-7c30-bbbbbbb";
const FILE_LONG: &str = "fb-marker-file-long-7c31-ccccccc";

/// Each path of `data` with its size and its modification time, in path order.
fn listing(data: &Path) -> Vec<(String, u64, std::time::SystemTime)> {
    walkdir::WalkDir::new(data)
        .sort_by_file_name()
        .into_iter()
        .map(|entry| {
            let entry = entry.expect("entry");
            let meta = entry.metadata().expect("metadata");
            (entry.path().display().to_string(), meta.len(), meta.modified().expect("mtime"))
        })
        .collect()
}

/// `ferrobase-test config show` with `env`, with no check.
fn run_show(data: &Path, env: &[(&str, &str)], json: bool) -> Output {
    let mut command = ferrobase_test(&["config", "show", "--data", data.to_str().expect("path"), "--public-url", URL]);
    if json {
        command.arg("--json");
    }
    for (name, value) in env {
        command.env(name, value);
    }
    // The twin: each marker is in the environment of the command that this test built.
    for (name, value) in env {
        assert!(command.get_envs().any(|(set, given)| set.to_str() == Some(*name) && given.and_then(|v| v.to_str()) == Some(*value)));
    }
    run(command, "")
}

/// `run_show`, and asserts that no file of `data` changed and that no marker is printed.
fn show_secrets(data: &Path, env: &[(&str, &str)], json: bool) -> Output {
    let before = listing(data);
    let output = run_show(data, env, json);
    assert_eq!(listing(data), before, "show changed a file of the data directory");
    for marker in [STORED_LONG, ENV_LONG, FILE_LONG] {
        assert!(!text(&output).contains(marker), "{marker} is printed: {}", text(&output));
    }
    output
}

fn secret_entry(output: &Output) -> Value {
    answer(output)["keys"].as_array().expect("keys").iter().find(|e| e["key"] == "probe.secret").expect("the key").clone()
}

/// X7: `show` names the source of a stored secret, and says that the env hides it. Nothing on disk changes.
#[test]
fn show_names_the_source_of_each_secret() {
    let data = ferrobase_testlog::private_tempdir();
    let line_of = |output: &Output| {
        let all = text(output);
        let found = all.lines().find(|line| line.starts_with("probe.secret:"));
        found.map_or_else(|| panic!("{all}"), str::to_string)
    };
    assert_eq!(line_of(&show_secrets(data.path(), &[], false)), "probe.secret: not set");
    let set = secret(data.path(), &["set", "probe.secret", "--value-stdin"], &format!("{STORED_LONG}\n"));
    assert_eq!(set.status.code(), Some(0), "{}", text(&set));

    let stored = show_secrets(data.path(), &[], false);
    assert_eq!(stored.status.code(), Some(0), "{}", text(&stored));
    let line = line_of(&stored);
    assert!(line.starts_with("probe.secret: secret  # the database (set "), "{line}");
    assert!(line.ends_with(" by cli)"), "{line}");
    assert!(!line.contains("hidden"), "{line}");
    let entry = secret_entry(&show_secrets(data.path(), &[], true));
    assert_eq!(entry["secret"], true, "{entry}");
    assert!(entry["source"].as_str().expect("source").starts_with("the database (set "), "{entry}");
    assert!(entry.get("value").is_none(), "{entry}");

    let hidden = show_secrets(data.path(), &[("FERROBASE_PROBE_SECRET", ENV_LONG)], false);
    let line = line_of(&hidden);
    assert!(line.contains("FERROBASE_PROBE_SECRET of the process environment"), "{line}");
    assert!(line.contains("(the stored value is hidden)"), "{line}");
    let entry = secret_entry(&show_secrets(data.path(), &[("FERROBASE_PROBE_SECRET", ENV_LONG)], true));
    assert_eq!(entry["hidden"], true, "{entry}");

    let env_file = data.path().join(".env");
    std::fs::write(&env_file, format!("FERROBASE_PROBE_SECRET={FILE_LONG}\n")).expect("the .env file");
    std::fs::set_permissions(&env_file, std::fs::Permissions::from_mode(0o600)).expect("mode");
    let filed = line_of(&show_secrets(data.path(), &[], false));
    assert!(filed.contains("FERROBASE_PROBE_SECRET of the .env file") && filed.contains("(the stored value is hidden)"), "{filed}");
    std::fs::remove_file(&env_file).expect("remove");

    // With no stored value, the env is the source and nothing is hidden.
    let empty = ferrobase_testlog::private_tempdir();
    let line = line_of(&show_secrets(empty.path(), &[("FERROBASE_PROBE_SECRET", ENV_LONG)], false));
    assert!(line.contains("of the process environment") && !line.contains("hidden"), "{line}");
}

/// X8: a stored secret is shown through the socket of a running server too.
#[test]
fn show_reads_the_secrets_through_a_running_server() {
    let data = ferrobase_testlog::private_tempdir();
    let _server = start_test_server(Path::new(EXAMPLE), data.path());
    let set = secret(data.path(), &["set", "probe.secret", "--value-stdin"], &format!("{STORED_LONG}\n"));
    assert_eq!(set.status.code(), Some(0), "{}", text(&set));
    // A running server writes its own files, so this run checks the output only.
    let output = run_show(data.path(), &[], false);
    assert!(text(&output).contains("probe.secret: secret  # the database (set "), "{}", text(&output));
    assert!(!text(&output).contains(STORED_LONG), "{}", text(&output));
}

/// X9: when the stored secrets cannot be read, `show` prints the other keys and ends with exit 1 and the error.
#[test]
fn show_prints_the_other_keys_when_the_list_fails() {
    let data = ferrobase_testlog::private_tempdir();
    let set = secret(data.path(), &["set", "probe.secret", "--value-stdin"], &format!("{STORED_LONG}\n"));
    assert_eq!(set.status.code(), Some(0), "{}", text(&set));
    std::fs::write(data.path().join("db/data.sqlite"), "this is not a database, this is long text to fill a page").expect("garbage");
    let output = show_secrets(data.path(), &[], false);
    assert_eq!(output.status.code(), Some(1), "{}", text(&output));
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("http.port = 8080  # the default"), "{stdout}");
    assert!(String::from_utf8_lossy(&output.stderr).contains("error: storage: "), "{}", text(&output));
    let json = answer(&show_secrets(data.path(), &[], true));
    assert_eq!(json["ok"], false, "{json}");
    assert!(json["error"]["code"].is_string() && json["keys"].is_array(), "{json}");
}
