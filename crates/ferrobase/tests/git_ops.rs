//! Package installs from git with no server (lane git, Task 10): `ferrobase package install <git spec>` of a package that a
//! fake forge serves. Each test starts a `FakeForge` of kind gitea and a `FakeRegistry` in the test process, and runs the
//! real binary on a copy of `tests/fixtures/ops` with `FERROBASE_PACKAGES_GIT_HOSTS=<the fake>=gitea`.
//!
//! The forge serves `acme/crm` (branch `main`: the files of `@acme/crm@1.0.0` of the npm scene, with a `package.json` that
//! depends on `debug@^4` of the registry and on `lib` of `acme/lib#v1`; branch `needs-build`: the same files with the
//! `package.json` of the registry, whose `main` names no file) and `acme/lib` (tag `v1`: `lib@1.0.0`).
//!
//! Test rules: no sleep, no poll, no time bound, no random input, no fixed port, no network. Data and app directories are
//! `tempdir`s with mode 0700; a test waits on the exit of a process.
use crate::common;

use std::collections::BTreeSet;

use common::npm_scene::{Fixture, Run, crm_version, database, file, registry, registry_env, strings};
use common::start_app;
use ferrobase_packages::npm::{
    fake::{FakeRegistry, RawEntry, raw_tgz},
    git::fake::{FakeComment, FakeCommit, FakeForge, FakeKind, FakeRepo},
};
use serde_json::{Value, json};

const CRM: &str = "1111111111111111111111111111111111111111";
const NEEDS_BUILD: &str = "2222222222222222222222222222222222222222";
const LIB: &str = "3333333333333333333333333333333333333333";
const MONO: &str = "4444444444444444444444444444444444444444";

/// The files of `@acme/crm@1.0.0` of the npm scene, with `package_json` in place of its `package.json`.
fn crm_files(package_json: Option<String>) -> Vec<(String, Vec<u8>)> {
    let mut files = crm_version("1.0.0").files;
    if let Some(text) = package_json {
        for entry in &mut files {
            if entry.0 == "package.json" {
                entry.1 = text.clone().into_bytes();
            }
        }
    }
    files
}

/// The files of the commit `MONO`: the package in `packages/crm` (on `debug@^4` only), and a file at the root.
fn mono_files() -> Vec<(String, Vec<u8>)> {
    let package_json = r#"{"name":"@acme/crm","version":"1.0.0","dependencies":{"debug":"^4"}}"#.to_owned();
    let mut files: Vec<(String, Vec<u8>)> =
        crm_files(Some(package_json)).into_iter().map(|(path, bytes)| (format!("packages/crm/{path}"), bytes)).collect();
    files.push(file("README.md", "a monorepo\n"));
    files
}

/// The gzip tar of `files` below the top directory `top`, with the pax comment `sha`, as `git archive` writes it.
fn archive(top: &str, sha: &str, files: &[(String, Vec<u8>)]) -> Vec<u8> {
    let mut entries = vec![RawEntry::PaxGlobal(vec![("comment".to_owned(), sha.as_bytes().to_vec())])];
    entries.extend(files.iter().map(|(path, bytes)| RawEntry::File(format!("{top}/{path}").into_bytes(), bytes.clone())));
    raw_tgz(&entries)
}

/// The forge of the tests. The `package.json` of `main` names the host of the forge, which is known only after the start:
/// the archive of `main` is set after it.
async fn forge() -> FakeForge {
    let forge = FakeForge::start(FakeKind::Gitea, repos()).await;
    let host = forge.host_item();
    let package_json = format!(
        "{{\"name\":\"@acme/crm\",\"version\":\"1.0.0\",\"dependencies\":{{\"debug\":\"^4\",\"lib\":\"git+http://{host}/acme/lib#v1\"}}}}"
    );
    forge.replace_archive(CRM, archive("crm-main", CRM, &crm_files(Some(package_json))));
    forge
}

fn repos() -> Vec<FakeRepo> {
    vec![
        FakeRepo {
            parts: vec!["acme".to_owned(), "crm".to_owned()],
            refs: vec![
                ("refs/heads/main".to_owned(), CRM.to_owned()),
                ("refs/heads/needs-build".to_owned(), NEEDS_BUILD.to_owned()),
                ("refs/heads/mono".to_owned(), MONO.to_owned()),
            ],
            peeled: Vec::new(),
            head: Some("refs/heads/main".to_owned()),
            commits: vec![
                FakeCommit { sha: CRM.to_owned(), files: crm_files(None), comment: FakeComment::Sha },
                FakeCommit { sha: NEEDS_BUILD.to_owned(), files: crm_files(None), comment: FakeComment::Sha },
                FakeCommit { sha: MONO.to_owned(), files: mono_files(), comment: FakeComment::Sha },
            ],
        },
        FakeRepo {
            parts: vec!["acme".to_owned(), "lib".to_owned()],
            refs: vec![("refs/tags/v1".to_owned(), LIB.to_owned())],
            peeled: Vec::new(),
            head: None,
            commits: vec![FakeCommit {
                sha: LIB.to_owned(),
                files: vec![file("package.json", "{\"name\":\"lib\",\"version\":\"1.0.0\"}"), file("index.js", "export default 1\n")],
                comment: FakeComment::Sha,
            }],
        },
    ]
}

/// The env of the registry and of the forge.
fn env_of(registry: &FakeRegistry, forge: &FakeForge) -> Vec<(&'static str, String)> {
    let mut env = registry_env(registry);
    env.push(("FERROBASE_PACKAGES_GIT_HOSTS", format!("{}=gitea", forge.host_item())));
    env
}

/// The fixture with a database: the app started once.
fn started() -> Fixture {
    let fixture = Fixture::new();
    drop(start_app(&fixture.app, fixture.data()));
    fixture
}

fn crm_spec(forge: &FakeForge, committish: &str) -> String {
    format!("git+http://{}/acme/crm#{committish}", forge.host_item())
}

/// `(name, version, git != '')` of each lock row.
fn lock_set(fixture: &Fixture) -> BTreeSet<(String, String, bool)> {
    strings(&database(fixture.data()), "SELECT name, version, git FROM _package_lock", [])
        .into_iter()
        .map(|row| (row[0].clone(), row[1].clone(), !row[2].is_empty()))
        .collect()
}

fn owned(name: &str, version: &str, git: bool) -> (String, String, bool) {
    (name.to_owned(), version.to_owned(), git)
}

/// The first 16 hex digits of the sha512 of `text`.
fn hex16(text: &str) -> String {
    data_encoding::HEXLOWER.encode(&<sha2::Sha512 as sha2::Digest>::digest(text.as_bytes()))[..16].to_owned()
}

/// The names of the entries of the module tree.
fn module_entries(fixture: &Fixture) -> BTreeSet<String> {
    std::fs::read_dir(fixture.data().join("packages/modules")).map_or_default(|entries| {
        entries.map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned()).filter(|name| !name.starts_with('.')).collect()
    })
}

/// An install from git records the source JSON of the spec with the commit and the tree value, the lock rows of the git
/// rows and of the registry rows, a module entry of each git row named by its identity, and the next start loads the
/// package from its `sources/` link.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_install_from_git_records_its_source_and_lock() {
    let (registry, forge) = (registry().await, forge().await);
    let fixture = started();
    let env = env_of(&registry, &forge);
    fixture.op(&["install", &crm_spec(&forge, "main")], &env).done();

    let conn = database(fixture.data());
    let root = strings(&conn, "SELECT integrity FROM _package_lock WHERE package = 'crm'", []);
    assert_eq!(root.len(), 1, "{root:?}");
    let integrity = root[0][0].clone();
    assert!(integrity.starts_with("ftree-sha512-"), "{integrity}");
    let rows = strings(&conn, "SELECT origin, version, source FROM _packages WHERE name = 'crm'", []);
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0][..2], ["operator", "1.0.0"]);
    let expected = json!({
        "git": format!("git+http://{}/acme/crm", forge.host_item()),
        "ref": "main",
        "path": null,
        "sha": CRM,
        "integrity": integrity,
    });
    assert_eq!(serde_json::from_str::<Value>(&rows[0][2]).unwrap(), expected);
    assert_eq!(
        lock_set(&fixture),
        BTreeSet::from([
            owned("@acme/crm", "1.0.0", true),
            owned("debug", "4.0.0", false),
            owned("lib", "1.0.0", true),
            owned("ms", "2.1.0", false)
        ])
    );

    let git_texts: BTreeSet<String> =
        strings(&conn, "SELECT git FROM _package_lock WHERE git != ''", []).into_iter().map(|row| row[0].clone()).collect();
    assert_eq!(git_texts.len(), 2, "{git_texts:?}");
    let entries = module_entries(&fixture);
    for text in &git_texts {
        let end = format!("-git-{}", hex16(text));
        assert_eq!(entries.iter().filter(|name| name.ends_with(&end)).count(), 1, "{text}: {entries:?}");
    }
    assert_eq!(entries.iter().filter(|name| name.contains("-git-")).count(), 2, "{entries:?}");
    drop(conn);

    let mut list = common::ferrobase(&["package", "list", "--json"]);
    let listed = Run::of(list.arg("--data").arg(fixture.data()));
    assert_eq!(listed.code, Some(0), "{}\n{}", listed.stdout, listed.stderr);
    let value = listed.json();
    let crm = value["packages"].as_array().unwrap().iter().find(|package| package["name"] == "crm").cloned();
    assert_eq!(crm.map(|crm| crm["source"].clone()), Some(expected), "{value}");
    assert!(!listed.stdout.contains("git+https://"), "no resolved text: {}", listed.stdout);

    let server = start_app(&fixture.app, fixture.data());
    let answer = ureq::get(&format!("{}/api/crm/hello", server.url)).call().unwrap().into_string().unwrap();
    assert_eq!(answer, "crm 1.0.0 debug-4.0.0+ms-2.1.0");
}

/// A dry run lists each git fetch (no token item, so `token` is false) and the commit of each git package, and writes
/// nothing. The plan has no `resolved` text.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_dry_run_lists_the_git_fetches() {
    let (registry, forge) = (registry().await, forge().await);
    let fixture = started();
    let before = fixture.database_digest();
    let run = fixture.op(&["install", &crm_spec(&forge, "main"), "--dry-run"], &env_of(&registry, &forge));
    assert_eq!(run.code, Some(0), "{}\n{}", run.stdout, run.stderr);
    let value = run.json();
    let npm = &value["plan"]["npm"];
    let fetches: BTreeSet<String> = npm["gitFetches"].as_array().unwrap().iter().map(Value::to_string).collect();
    let host = forge.host_item();
    let expected: BTreeSet<String> = [
        json!({"name": "@acme/crm", "repo": format!("{host}/acme/crm"), "sha": CRM, "token": false}),
        json!({"name": "lib", "repo": format!("{host}/acme/lib"), "sha": LIB, "token": false}),
    ]
    .iter()
    .map(Value::to_string)
    .collect();
    assert_eq!(fetches, expected, "{value}");
    assert_eq!(npm["packages"][0]["git"], json!({"spec": format!("git+http://{host}/acme/crm"), "sha": CRM}), "{value}");
    assert!(npm["packages"][0]["integrity"].as_str().unwrap_or_default().starts_with("ftree-sha512-"), "{value}");
    let text = value.to_string();
    assert!(!text.contains("resolved") && !text.contains("git+https://"), "the plan has no resolved text: {value}");
    assert_eq!(fixture.database_digest(), before, "a dry run writes nothing");
}

/// On the command line `owner/repo` is a local path (D1): the install reads no forge.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_top_level_owner_repo_is_a_path() {
    let (registry, forge) = (registry().await, forge().await);
    let fixture = started();
    let before = fixture.database_digest();
    let run = fixture.op(&["install", "acme/crm"], &env_of(&registry, &forge));
    assert_eq!(run.refused(), "package_source_gone", "{}", run.stdout);
    assert!(run.stdout.contains("acme/crm"), "{}", run.stdout);
    assert_eq!(forge.requests(), Vec::new(), "no request on the forge");
    assert_eq!(fixture.database_digest(), before);
}

/// The ssh forms are refused before any read: `git_spec_unsupported`, exit 1, nothing written.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_cli_refuses_ssh_forms() {
    let (registry, forge) = (registry().await, forge().await);
    let fixture = started();
    let before = fixture.database_digest();
    for spec in ["git@h:a/b", "git+ssh://h/a/b", "ssh://h/a/b"] {
        let run = fixture.op(&["install", spec], &env_of(&registry, &forge));
        assert_eq!(run.refused(), "git_spec_unsupported", "{spec}: {}", run.stdout);
    }
    assert_eq!(forge.requests(), Vec::new(), "no request on the forge");
    assert_eq!(fixture.database_digest(), before);
}

/// A second install of an installed git package is `package_installed`, by git and by npm, and names the way to change it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_second_install_of_one_package_is_refused() {
    let (registry, forge) = (registry().await, forge().await);
    let fixture = started();
    let env = env_of(&registry, &forge);
    fixture.op(&["install", &crm_spec(&forge, "main")], &env).done();
    let before = fixture.database_digest();
    for spec in [crm_spec(&forge, "main"), "@acme/crm".to_owned()] {
        let run = fixture.op(&["install", &spec], &env);
        assert_eq!(run.refused(), "package_installed", "{spec}: {}", run.stdout);
        assert!(run.stdout.contains("upgrade or downgrade it"), "{spec}: {}", run.stdout);
    }
    // Until upgrades of git packages exist (Task 11), an upgrade or a downgrade of one is refused, never a silent no-op.
    for args in [["upgrade", "crm"], ["downgrade", "crm@1.0.0"]] {
        let run = fixture.op(&args, &env);
        assert_eq!(run.refused(), "package_source_later", "{args:?}: {}", run.stdout);
    }
    assert_eq!(fixture.database_digest(), before);
}

/// The source JSON of a package of a subdirectory: `ref` is the selector alone, and `path` holds the subdirectory.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_path_install_stores_the_ref_and_the_path_apart() {
    let (registry, forge) = (registry().await, forge().await);
    let fixture = started();
    fixture.op(&["install", &crm_spec(&forge, "mono::path:packages/crm")], &env_of(&registry, &forge)).done();
    let conn = database(fixture.data());
    let integrity = strings(&conn, "SELECT integrity FROM _package_lock WHERE package = 'crm'", [])[0][0].clone();
    let source = strings(&conn, "SELECT source FROM _packages WHERE name = 'crm'", [])[0][0].clone();
    let expected = json!({
        "git": format!("git+http://{}/acme/crm", forge.host_item()),
        "ref": "mono",
        "path": "packages/crm",
        "sha": MONO,
        "integrity": integrity,
    });
    assert_eq!(serde_json::from_str::<Value>(&source).unwrap(), expected);
}

/// `ferrobase dev` runs no package operation: a git install is `operations_need_serve` too (no forge is read).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn dev_runs_no_git_operation() {
    let forge = forge().await;
    let (dir, app, data) = crate::dev_server::dev_copy();
    let server = crate::dev_server::start_dev(&app, &data, &[]);
    let spec = crm_spec(&forge, "main");
    let mut command = common::ferrobase(&["package", "install", &spec, "--json"]);
    command.arg("--data").arg(&data);
    assert_eq!(Run::of(&mut command).refused(), "operations_need_serve");
    assert_eq!(forge.requests(), Vec::new(), "no request on the forge");
    drop(server);
    drop(dir);
}

/// A package whose `main` names a file that the tree lacks needs a build: `git_build_needed`, nothing written.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_build_needed_package_is_refused() {
    let (registry, forge) = (registry().await, forge().await);
    let fixture = started();
    let before = fixture.database_digest();
    let run = fixture.op(&["install", &crm_spec(&forge, "needs-build")], &env_of(&registry, &forge));
    assert_eq!(run.refused(), "git_build_needed", "{}", run.stdout);
    assert_eq!(fixture.database_digest(), before);
    assert!(lock_set(&fixture).is_empty());
}

/// An archive with an entry that leaves its directory is `tarball_entry`, and nothing stays: no database change, no file
/// outside the store.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_hostile_archive_leaves_nothing() {
    let (registry, forge) = (registry().await, forge().await);
    let fixture = started();
    let before = fixture.database_digest();
    let files = [file("package.json", r#"{"name":"@acme/crm","version":"1.0.0"}"#), file("../../escape.txt", "x")];
    forge.replace_archive(CRM, archive("crm-main", CRM, &files));
    let run = fixture.op(&["install", &crm_spec(&forge, "main")], &env_of(&registry, &forge));
    assert_eq!(run.refused(), "tarball_entry", "{}", run.stdout);
    assert_eq!(fixture.database_digest(), before);
    let packages = fixture.data().join("packages");
    assert!(!fixture.data().join("escape.txt").exists() && !packages.join("escape.txt").exists(), "no file outside the store");
    assert!(common::npm_scene::entries_below(&packages.join("store/ftree-sha512"), 3).is_empty(), "no tree entry");
}
