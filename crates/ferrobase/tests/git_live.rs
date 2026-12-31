//! Packages from git on a running server, and the token-leak tests (lane git, Task 13): a live install through the
//! control socket, and a run of each git path at `RUST_LOG=trace` whose outputs, records and backup set hold no token.
//! Each test starts a `FakeForge` of kind gitea and a `FakeRegistry` in the test process (the scene of `git_ops.rs`), and
//! runs the real binary on a copy of `tests/fixtures/ops`.
//!
//! Test rules: no sleep, no poll, no time bound, no random input, no fixed port, no network. Data and app directories are
//! `tempdir`s with mode 0700; a test waits on the ready line, the answer of a command or the exit of a process.
use crate::common;
use crate::git_ops::{
    CALENDAR, archive_path, calendar_spec, codeload_forge, crm_spec, env_of, forge, private_forge, started, store_git_token,
};

use std::{path::Path, sync::Arc};

use common::npm_scene::{Fixture, Run, database, get, registry, strings};
use ferrobase_sync::test_support::test_id;

/// L1: an install from git on a running server, through its control socket: the route of the package answers with no
/// restart.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_live_install_from_git() {
    let (registry, forge) = (registry().await, forge().await);
    let fixture = Arc::new(Fixture::new());
    let serving = fixture.serve(&env_of(&registry, &forge));
    assert_eq!(get(&serving.url("/api/crm/hello")).0, 404, "no route of crm before the install");

    let value = fixture.op_async(&["install", &crm_spec(&forge, "main")]).await.done();
    assert_eq!(value["plan"]["npm"]["packages"][0]["git"]["spec"], format!("git+http://{}/acme/crm", forge.host_item()), "{value}");
    assert_eq!(get(&serving.url("/api/crm/hello")), (200, "crm 1.0.0 debug-4.0.0+ms-2.1.0".to_owned()));
}

/// The token of the private forge.
const TOKEN: &str = "git-secret-token-1";
/// The signed query of the redirect of each archive to the download host.
const SIGNED: &str = "token=signed-secret-2";
/// The texts that no output, record or backup file may hold.
const SECRETS: [&str; 3] = [TOKEN, "signed-secret-2", "?token="];

/// Each file below `dir`, with its bytes.
fn files_below(dir: &Path) -> Vec<(String, Vec<u8>)> {
    let mut found = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else { return found };
    for entry in entries {
        let path = entry.unwrap().path();
        let metadata = std::fs::symlink_metadata(&path).unwrap();
        if metadata.is_dir() {
            found.extend(files_below(&path));
        } else if metadata.is_file() {
            found.push((path.display().to_string(), std::fs::read(&path).unwrap()));
        }
    }
    found
}

/// The texts that hold a secret, each with the place it came from.
fn leaks(place: &str, text: &[u8]) -> Vec<String> {
    let text = String::from_utf8_lossy(text);
    SECRETS.iter().filter(|secret| text.contains(*secret)).map(|secret| format!("{place} holds {secret}")).collect()
}

/// The outputs of one command: its place, stdout and stderr.
fn run_leaks(place: &str, run: &Run) -> Vec<String> {
    [leaks(&format!("{place} stdout"), run.stdout.as_bytes()), leaks(&format!("{place} stderr"), run.stderr.as_bytes())].concat()
}

/// R15, C9: each git path at `RUST_LOG=trace` (reqwest and hyper included): a dry run, an install, a failed install (404),
/// `package fetch` of a lost store, `backup now`, and a start that fills a lost store, with `GET operator/packages` of a
/// superuser. The forge is private (a stored `packages.gitTokens` item) and redirects each archive to a second host of
/// `packages.gitHosts` with a signed query. No stdout, no stderr, no plan or error of `_package_ops`, no
/// `_packages.source`, no column of `_package_lock`, no answer and no file of the backup set holds the token, the signed
/// value or `?token=`. The set holds the `packages.gitTokens` row in its wrapped form only, and no `secret.key`. The forge
/// got the token on each request; the download host got none.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn no_token_leaks_at_trace() {
    let (registry, forge) = (registry().await, private_forge(TOKEN).await);
    let download = codeload_forge(&forge.host_item()).await;
    forge.redirect_archives(&download.url(), SIGNED);
    let fixture = Arc::new(started());
    store_git_token(fixture.data(), &forge, TOKEN);
    let mut env = env_of(&registry, &forge);
    env.retain(|(key, _)| *key != "FERROBASE_PACKAGES_GIT_HOSTS");
    env.push(("FERROBASE_PACKAGES_GIT_HOSTS", format!("{}=gitea,{}=gitea", forge.host_item(), download.host_item())));
    env.push(("RUST_LOG", "trace".to_owned()));
    let mut found = Vec::new();

    let dry = fixture.op(&["install", &crm_spec(&forge, "main"), "--dry-run"], &env);
    assert_eq!(dry.code, Some(0), "{}\n{}", dry.stdout, dry.stderr);
    // The hold of the binary keeps each dependency at `debug` at most: their most verbose lines are on.
    assert!(dry.stderr.contains("DEBUG reqwest::") && dry.stderr.contains("DEBUG hyper_util::"), "{}", dry.stderr);
    found.extend(run_leaks("the dry run", &dry));
    let install = fixture.op(&["install", &crm_spec(&forge, "main")], &env);
    install.done();
    found.extend(run_leaks("the install", &install));
    forge.answer(&archive_path("calendar", CALENDAR), 404);
    let failed = fixture.op(&["install", &calendar_spec(&forge)], &env);
    assert_eq!(failed.refused(), "git_not_found", "{}", failed.stdout);
    found.extend(run_leaks("the failed install", &failed));
    fixture.lose_the_store(&["modules", "sources"]);
    let fetch = fixture.op(&["fetch"], &env);
    assert_eq!(fetch.code, Some(0), "{}\n{}", fetch.stdout, fetch.stderr);
    found.extend(run_leaks("package fetch", &fetch));
    let mut now = common::ferrobase(&["backup", "now", "--json", "--public-url", "http://127.0.0.1:1"]);
    now.arg("--data").arg(fixture.data());
    for (key, value) in &env {
        now.env(key, value);
    }
    let backup = Run::of(&mut now);
    assert_eq!(backup.code, Some(0), "{}\n{}", backup.stdout, backup.stderr);
    found.extend(run_leaks("backup now", &backup));

    // The token of a superuser is made after the change of the user (the first token makes the user).
    let data = fixture.data().to_path_buf();
    let superuser = ferrobase_log::spawn_blocking(move || {
        common::token_for(&data, "ann");
        let set = common::auth_json(&data, &["set-superuser", "--user", &test_id("ann"), "--on"], "");
        assert_eq!(set["ok"], true, "{set}");
        common::token_for(&data, "ann")
    })
    .await
    .unwrap();
    // The start fills a lost store too, at trace.
    fixture.lose_the_store(&["modules", "sources"]);
    let served_before = download.requests().len();
    let serving = fixture.serve(&env);
    assert!(download.requests().len() > served_before, "the start fill fetched the archives");
    let url = serving.url("/api/ferrobase/v1/operator/packages");
    let (status, packages) = ferrobase_log::spawn_blocking(move || {
        let response = match ureq::get(&url).set("authorization", &format!("Bearer {superuser}")).call() {
            Ok(response) | Err(ureq::Error::Status(_, response)) => response,
            Err(error) => panic!("GET operator/packages: {error}"),
        };
        (response.status(), response.into_string().unwrap())
    })
    .await
    .unwrap();
    assert_eq!(status, 200, "{packages}");
    assert!(packages.contains("\"crm\""), "{packages}");
    found.extend(leaks("GET operator/packages", packages.as_bytes()));
    serving.signal(nix::sys::signal::Signal::SIGTERM);
    let (_, lines) = serving.exit();
    assert!(lines.iter().any(|line| line.contains("DEBUG")), "serve logs at debug and below");
    found.extend(leaks("the log of serve", lines.join("\n").as_bytes()));

    let conn = database(fixture.data());
    let records = [
        ("_package_ops", "SELECT plan, coalesce(error, '') FROM _package_ops"),
        ("_packages.source", "SELECT source FROM _packages"),
        ("_package_lock", "SELECT * FROM _package_lock"),
    ];
    for (place, sql) in records {
        let rows = strings(&conn, sql, []);
        assert!(!rows.is_empty(), "{place} has rows");
        found.extend(leaks(place, rows.concat().join("\n").as_bytes()));
    }
    let set = files_below(&fixture.data().join("backups/local"));
    let set_paths: Vec<&String> = set.iter().map(|(path, _)| path).collect();
    assert!(set_paths.iter().any(|path| path.ends_with("manifest.json")), "the backup set: {set_paths:?}");
    for (path, bytes) in &set {
        found.extend(leaks(path, bytes));
    }
    // Item (b), as `packages.npmTokens`: the set holds the row of `packages.gitTokens` in its wrapped form only, and no
    // key file that unwraps it.
    assert!(set_paths.iter().all(|path| !path.ends_with("secret.key") && !path.ends_with(".env")), "{set_paths:?}");
    let set_db = set_paths.iter().find(|path| path.ends_with("/db.sqlite")).unwrap_or_else(|| panic!("no db.sqlite: {set_paths:?}"));
    let set_conn = ferrobase_data::connection::open_with_flags(set_db.as_str(), rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let wrapped: Vec<u8> = set_conn.query_row("SELECT value FROM _secrets WHERE key = 'packages.gitTokens'", [], |row| row.get(0)).unwrap();
    assert!(!wrapped.is_empty() && leaks("the wrapped row", &wrapped).is_empty(), "the row is wrapped");
    assert!(!String::from_utf8_lossy(&wrapped).contains(&forge.host_item()), "the wrapped row holds no item text");
    assert_eq!(found, Vec::<String>::new());

    let to_forge = forge.requests();
    assert!(!to_forge.is_empty() && to_forge.iter().all(|request| request.authorized), "{to_forge:?}");
    let to_download = download.requests();
    assert!(to_download.iter().any(|request| request.path.starts_with("/codeload/")), "the archives came by the redirect: {to_download:?}");
    assert!(to_download.iter().all(|request| !request.any_authorization), "{to_download:?}");
}
