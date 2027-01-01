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

use std::{
    collections::{BTreeMap, BTreeSet},
    io::Write as _,
    sync::Arc,
};

use common::npm_scene::{Fixture, Run, crm_version, crm_with, database, file, get, libraries, package, registry, registry_env, strings};
use common::start_app;
use ferrobase_packages::npm::{
    fake::{FakeRegistry, RawEntry, raw_tgz},
    git::fake::{FakeComment, FakeCommit, FakeForge, FakeKind, FakeRepo},
};
use serde_json::{Value, json};

pub(crate) const CRM: &str = "1111111111111111111111111111111111111111";
const NEEDS_BUILD: &str = "2222222222222222222222222222222222222222";
const LIB: &str = "3333333333333333333333333333333333333333";
const MONO: &str = "4444444444444444444444444444444444444444";
/// `@acme/crm@1.1.0` (on `nanoid` too); `main` moves to it in the upgrade tests.
pub(crate) const NEXT: &str = "5555555555555555555555555555555555555555";
/// `@acme/crm@1.0.0` again, with another server route.
pub(crate) const SAME: &str = "6666666666666666666666666666666666666666";
/// `@acme/crm@1.1.0` again: the files of `NEXT` in another commit (a tag that moves after a dry run).
pub(crate) const NEXT_AGAIN: &str = "cdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcd";
/// `@acme/crm@1.0.0` again, with an edit in its applied migration `0001_init.sql`.
const SAME_EDITED: &str = "6767676767676767676767676767676767676767";
/// `@acme/crm@2.0.0`, whose manifest needs the peer `calendar@^2` from the git `peerSources` `acme/calendar#v2`.
const WITH_PEER: &str = "efefefefefefefefefefefefefefefefefefefef";
/// A `package.json` of another npm name.
const OTHER: &str = "7777777777777777777777777777777777777777";
/// A commit that the forge has no archive of: the tag `v1` of `acme/lib` moves to it.
const LIB_MOVED: &str = "8888888888888888888888888888888888888888";
/// `@acme/crm@0.9.0`.
const OLDER: &str = "9999999999999999999999999999999999999999";
/// `@acme/calendar@2.0.0` of the repo `acme/calendar`, tag `v2`.
pub(crate) const CALENDAR: &str = "abababababababababababababababababababab";

/// The files of `@acme/crm@1.0.0` of the npm scene, with `package_json` in place of its `package.json`.
fn crm_files(package_json: Option<String>) -> Vec<(String, Vec<u8>)> {
    with_package_json(crm_version("1.0.0").files, package_json)
}

fn with_package_json(mut files: Vec<(String, Vec<u8>)>, package_json: Option<String>) -> Vec<(String, Vec<u8>)> {
    if let Some(text) = package_json {
        for entry in &mut files {
            if entry.0 == "package.json" {
                entry.1 = text.clone().into_bytes();
            }
        }
    }
    files
}

/// The `package.json` of `@acme/crm@<version>` on `debug`, `extra` and `lib` of `acme/lib#v1` of the forge at `host`.
fn crm_package_json(host: &str, version: &str, extra: &str) -> String {
    format!(
        "{{\"name\":\"@acme/crm\",\"version\":\"{version}\",\"dependencies\":{{\"debug\":\"^4\",{extra}\"lib\":\"git+http://{host}/acme/lib#v1\"}}}}"
    )
}

/// The files of the commit `SAME`: the files of `main` with a server route that answers `crm same <debug tag>`.
fn same_files(host: &str) -> Vec<(String, Vec<u8>)> {
    let mut files = crm_files(Some(crm_package_json(host, "1.0.0", "")));
    for entry in &mut files {
        if entry.0 == "server/index.ts" {
            entry.1 = b"import { routes } from 'ferrobase:server'\nimport debug from 'debug'\nroutes.get('/hello', async () => new Response(`crm same ${debug.tag}`), { public: true })\n".to_vec();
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
pub(crate) async fn forge() -> FakeForge {
    let forge = FakeForge::start(FakeKind::Gitea, repos()).await;
    set_archives(&forge, &forge.host_item());
    forge
}

/// The forge of [`forge`] as a private forge: each request needs the token header of `token`.
pub(crate) async fn private_forge(token: &str) -> FakeForge {
    let forge = FakeForge::start_private(FakeKind::Gitea, repos(), token).await;
    set_archives(&forge, &forge.host_item());
    forge
}

/// A public forge with the archives of the commits of [`forge`] whose `package.json` names the forge at `host`, which it
/// serves at `/codeload/…`: the download host of a redirect of `redirect_archives`.
pub(crate) async fn codeload_forge(host: &str) -> FakeForge {
    let forge = FakeForge::start(FakeKind::Gitea, repos()).await;
    set_archives(&forge, host);
    forge.serve_codeload();
    forge
}

/// The archives of `forge` whose `package.json` names the forge at `host`.
fn set_archives(forge: &FakeForge, host: &str) {
    forge.replace_archive(CRM, archive("crm-main", CRM, &crm_files(Some(crm_package_json(host, "1.0.0", "")))));
    let next = with_package_json(crm_version("1.1.0").files, Some(crm_package_json(host, "1.1.0", "\"nanoid\":\"^5\",")));
    forge.replace_archive(NEXT, archive("crm-next", NEXT, &next));
    forge.replace_archive(NEXT_AGAIN, archive("crm-next-again", NEXT_AGAIN, &next));
    let mut with_peer = with_package_json(
        crm_with("2.0.0", &[("debug", "^4"), ("nanoid", "^5")]).files,
        Some(crm_package_json(host, "2.0.0", "\"nanoid\":\"^5\",")),
    );
    for entry in &mut with_peer {
        if entry.0 == "manifest.ts" {
            let text = String::from_utf8_lossy(&entry.1).replace("'@acme/calendar'", &format!("'git+http://{host}/acme/calendar#v2'"));
            entry.1 = text.into_bytes();
        }
    }
    forge.replace_archive(WITH_PEER, archive("crm-with-peer", WITH_PEER, &with_peer));
    forge.replace_archive(SAME, archive("crm-same", SAME, &same_files(host)));
    let mut edited = crm_files(Some(crm_package_json(host, "1.0.0", "")));
    for entry in &mut edited {
        if entry.0 == "migrations/0001_init.sql" {
            entry.1 = String::from_utf8_lossy(&entry.1).replace("-- up\n", "-- up\n-- an edit of an applied file\n").into_bytes();
        }
    }
    forge.replace_archive(SAME_EDITED, archive("crm-same-edited", SAME_EDITED, &edited));
}

fn repos() -> Vec<FakeRepo> {
    vec![
        FakeRepo {
            parts: vec!["acme".to_owned(), "crm".to_owned()],
            refs: vec![
                ("refs/heads/main".to_owned(), CRM.to_owned()),
                ("refs/heads/needs-build".to_owned(), NEEDS_BUILD.to_owned()),
                ("refs/heads/mono".to_owned(), MONO.to_owned()),
                ("refs/tags/crm-1".to_owned(), CRM.to_owned()),
            ],
            peeled: Vec::new(),
            head: Some("refs/heads/main".to_owned()),
            commits: vec![
                FakeCommit { sha: CRM.to_owned(), files: crm_files(None), comment: FakeComment::Sha },
                FakeCommit { sha: NEEDS_BUILD.to_owned(), files: crm_files(None), comment: FakeComment::Sha },
                FakeCommit { sha: MONO.to_owned(), files: mono_files(), comment: FakeComment::Sha },
                // `forge` sets the archives of these five, whose `package.json` names the host of the forge.
                FakeCommit { sha: NEXT.to_owned(), files: Vec::new(), comment: FakeComment::Sha },
                FakeCommit { sha: SAME.to_owned(), files: Vec::new(), comment: FakeComment::Sha },
                FakeCommit { sha: NEXT_AGAIN.to_owned(), files: Vec::new(), comment: FakeComment::Sha },
                FakeCommit { sha: WITH_PEER.to_owned(), files: Vec::new(), comment: FakeComment::Sha },
                FakeCommit { sha: SAME_EDITED.to_owned(), files: Vec::new(), comment: FakeComment::Sha },
                FakeCommit {
                    sha: OTHER.to_owned(),
                    files: with_package_json(
                        crm_version("1.1.0").files,
                        Some(r#"{"name":"@acme/other","version":"1.1.0","dependencies":{"debug":"^4","nanoid":"^5"}}"#.to_owned()),
                    ),
                    comment: FakeComment::Sha,
                },
                FakeCommit {
                    sha: OLDER.to_owned(),
                    files: with_package_json(
                        crm_with("0.9.0", &[("debug", "^4")]).files,
                        Some(r#"{"name":"@acme/crm","version":"0.9.0","dependencies":{"debug":"^4"}}"#.to_owned()),
                    ),
                    comment: FakeComment::Sha,
                },
            ],
        },
        FakeRepo {
            parts: vec!["acme".to_owned(), "calendar".to_owned()],
            refs: vec![("refs/tags/v2".to_owned(), CALENDAR.to_owned())],
            peeled: Vec::new(),
            head: None,
            commits: vec![FakeCommit {
                sha: CALENDAR.to_owned(),
                files: vec![
                    file("package.json", r#"{"name":"@acme/calendar","version":"2.0.0"}"#),
                    file("manifest.ts", &manifest_of("calendar", "peerVersions: { ferrobase: '*' }")),
                ],
                comment: FakeComment::Sha,
            }],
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

/// A manifest of the package `name`, at 2.0.0 for `calendar` and else 1.0.0, with the fields `fields`.
fn manifest_of(name: &str, fields: &str) -> String {
    let version = if name == "calendar" { "2.0.0" } else { "1.0.0" };
    format!(
        "import {{ defineManifest }} from '@ferrobase/client/manifest'\n\nexport default defineManifest({{ name: '{name}', version: '{version}', description: 'Test package {name}', {fields} }})\n"
    )
}

/// The git spec of the tag `v2` of `acme/calendar`.
pub(crate) fn calendar_spec(forge: &FakeForge) -> String {
    format!("git+http://{}/acme/calendar#v2", forge.host_item())
}

/// The archive path of the commit `sha` of `acme/<repo>` on a gitea forge.
pub(crate) fn archive_path(repo: &str, sha: &str) -> String {
    format!("/api/v1/repos/acme/{repo}/archive/{sha}.tar.gz")
}

/// The env of the registry and of the forge.
pub(crate) fn env_of(registry: &FakeRegistry, forge: &FakeForge) -> Vec<(&'static str, String)> {
    let mut env = registry_env(registry);
    env.push(("FERROBASE_PACKAGES_GIT_HOSTS", format!("{}=gitea", forge.host_item())));
    env
}

/// The fixture with a database: the app started once.
pub(crate) fn started() -> Fixture {
    let fixture = Fixture::new();
    drop(start_app(&fixture.app, fixture.data()));
    fixture
}

pub(crate) fn crm_spec(forge: &FakeForge, committish: &str) -> String {
    format!("git+http://{}/acme/crm#{committish}", forge.host_item())
}

/// `config secret set packages.gitTokens` of the item `<host of forge>=<token>`, with no server running. The command
/// has the forge in `packages.gitHosts`, as the server does: it refuses a token of a host that a start would refuse.
pub(crate) fn store_git_token(data: &std::path::Path, forge: &FakeForge, token: &str) {
    let mut set = common::ferrobase(&["config", "secret", "set", "packages.gitTokens", "--value-stdin"]);
    set.arg("--data").arg(data).arg("--public-url").arg("http://127.0.0.1:1");
    set.env("FERROBASE_PACKAGES_GIT_HOSTS", format!("{}=gitea", forge.host_item()));
    set.stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped());
    let mut child = set.spawn().unwrap();
    child.stdin.take().unwrap().write_all(format!("{}={token}\n", forge.host_item()).as_bytes()).unwrap();
    let done = child.wait_with_output().unwrap();
    assert!(done.status.success(), "{}{}", String::from_utf8_lossy(&done.stdout), String::from_utf8_lossy(&done.stderr));
}

/// The hex text of the store entry of a tree value `ftree-sha512-<base64>`.
pub(crate) fn tree_hex(integrity: &str) -> String {
    let value = integrity.strip_prefix("ftree-sha512-").unwrap_or_else(|| panic!("not a tree value: {integrity}"));
    data_encoding::HEXLOWER.encode(&data_encoding::BASE64.decode(value.as_bytes()).unwrap())
}

/// The store entry of a tree value.
pub(crate) fn tree_entry(fixture: &Fixture, integrity: &str) -> std::path::PathBuf {
    let hex = tree_hex(integrity);
    fixture.data().join("packages/store/ftree-sha512").join(&hex[..2]).join(&hex[2..4]).join(&hex)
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
        "trusted": true,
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
        let end = format!("_git_{}", hex16(text));
        assert_eq!(entries.iter().filter(|name| name.ends_with(&end)).count(), 1, "{text}: {entries:?}");
    }
    assert_eq!(entries.iter().filter(|name| name.contains("_git_")).count(), 2, "{entries:?}");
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
    assert_eq!(fixture.database_digest(), before);
}

/// The source JSON of the row `crm`.
fn crm_source(fixture: &Fixture) -> Value {
    let rows = strings(&database(fixture.data()), "SELECT source FROM _packages WHERE name = 'crm'", []);
    serde_json::from_str(&rows[0][0]).unwrap()
}

/// The `git` text of the lock row of `name`.
fn lock_git(fixture: &Fixture, name: &str) -> Vec<String> {
    strings(&database(fixture.data()), "SELECT git FROM _package_lock WHERE name = ?1", [name])
        .into_iter()
        .map(|row| row[0].clone())
        .collect()
}

/// The entry of `crm` in `npm.packages` of a plan.
fn crm_entry(value: &Value) -> Value {
    value["plan"]["npm"]["packages"].as_array().unwrap().iter().find(|entry| entry["package"] == "crm").cloned().unwrap()
}

/// The answer of `/api/crm/hello` of a start of the app.
fn hello(fixture: &Fixture) -> String {
    let server = start_app(&fixture.app, fixture.data());
    ureq::get(&format!("{}/api/crm/hello", server.url)).call().unwrap().into_string().unwrap()
}

/// U1: `upgrade crm` of a package of a branch takes the head of the branch now. The dry run shows the old and the new
/// commit. The git dependency keeps its locked commit (P4), also when its tag moved (the forge has no archive of the
/// moved tag).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_upgrade_follows_the_branch() {
    let (registry, forge) = (registry().await, forge().await);
    let fixture = started();
    let env = env_of(&registry, &forge);
    fixture.op(&["install", &crm_spec(&forge, "main")], &env).done();
    forge.set_ref("refs/heads/main", NEXT);
    forge.set_ref("refs/tags/v1", LIB_MOVED);

    let dry = fixture.op(&["upgrade", "crm", "--dry-run"], &env);
    assert_eq!(dry.code, Some(0), "{}\n{}", dry.stdout, dry.stderr);
    let entry = crm_entry(&dry.json());
    let spec = format!("git+http://{}/acme/crm", forge.host_item());
    assert_eq!(entry["git"], json!({"spec": spec, "sha": NEXT, "fromSha": CRM}), "{entry}");
    assert_eq!(entry["version"], "1.1.0", "{entry}");
    assert!(entry.get("sameVersion").is_none(), "{entry}");

    fixture.op(&["upgrade", "crm"], &env).done();
    let source = crm_source(&fixture);
    assert_eq!((source["sha"].as_str(), source["ref"].as_str()), (Some(NEXT), Some("main")), "{source}");
    let root = lock_git(&fixture, "@acme/crm");
    assert_eq!(root.len(), 1, "{root:?}");
    assert!(root[0].ends_with(&format!("#{NEXT}")), "{root:?}");
    let lib = lock_git(&fixture, "lib");
    assert_eq!(lib.len(), 1, "{lib:?}");
    assert!(lib[0].ends_with(&format!("#{LIB}")), "{lib:?}");
    assert_eq!(hello(&fixture), "crm 1.1.0 debug-4.0.0+ms-2.1.0 nanoid-5.0.0");
}

/// U1: an upgrade to another commit of the installed version is allowed and the plan says `sameVersion: true`. The dry
/// run leaves the package and its `sources/` links as they were; the apply links the new commit by its own name.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_equal_version_with_a_new_sha_is_same_version() {
    let (registry, forge) = (registry().await, forge().await);
    let fixture = started();
    let env = env_of(&registry, &forge);
    fixture.op(&["install", &crm_spec(&forge, "main")], &env).done();
    forge.set_ref("refs/heads/main", SAME);
    let links = source_links(&fixture);
    let old_identity = lock_git(&fixture, "@acme/crm").remove(0);
    assert_eq!(links.len(), 1, "{links:?}");
    assert!(links.values().all(|target| target.contains(&format!("_git_{}/", hex16(&old_identity)))), "{links:?}");

    let dry = fixture.op(&["upgrade", "crm", "--dry-run"], &env);
    assert_eq!(dry.code, Some(0), "{}\n{}", dry.stdout, dry.stderr);
    let entry = crm_entry(&dry.json());
    assert_eq!(entry["sameVersion"], json!(true), "{entry}");
    assert_eq!(entry["git"]["fromSha"], json!(CRM), "{entry}");
    assert_eq!(source_links(&fixture), links, "the dry run leaves the links");
    assert_eq!(hello(&fixture), "crm 1.0.0 debug-4.0.0+ms-2.1.0", "the dry run changes nothing");

    fixture.op(&["upgrade", "crm"], &env).done();
    let source = crm_source(&fixture);
    assert_eq!(source["sha"], json!(SAME), "{source}");
    assert_eq!(strings(&database(fixture.data()), "SELECT version FROM _packages WHERE name = 'crm'", []), [["1.0.0"]]);
    let moved = source_links(&fixture);
    assert_eq!(moved.len(), 1, "the trim removes the old link: {moved:?}");
    assert!(moved.keys().all(|name| !links.contains_key(name)), "two commits of one version have two links: {moved:?}");
    assert_eq!(hello(&fixture), "crm same debug-4.0.0+ms-2.1.0");
}

/// `sameVersion` keeps the rule of an applied migration: a move to another commit of the installed version whose
/// applied migration file differs fails at the step `migrate` with `changed_checksum`, and the operation goes back: the
/// package keeps its commit, its link and its code.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_same_version_move_that_edits_an_applied_migration_fails() {
    let (registry, forge) = (registry().await, forge().await);
    let fixture = started();
    let env = env_of(&registry, &forge);
    fixture.op(&["install", &crm_spec(&forge, "main")], &env).done();
    forge.set_ref("refs/heads/main", SAME_EDITED);
    let links = source_links(&fixture);

    let run = fixture.op(&["upgrade", "crm"], &env);
    let value = run.json();
    assert_eq!(value["plan"]["npm"]["packages"][0]["sameVersion"], json!(true), "{value}");
    assert_eq!((value["state"].as_str(), value["error"]["step"].as_str()), (Some("failed"), Some("migrate")), "{value}");
    assert_eq!(value["error"]["code"], json!("changed_checksum"), "{value}");
    assert!(value["error"]["message"].as_str().is_some_and(|text| text.contains("0001_init.sql")), "{value}");
    assert_eq!(crm_source(&fixture)["sha"], json!(CRM));
    assert_eq!(source_links(&fixture), links);
    assert_eq!(hello(&fixture), "crm 1.0.0 debug-4.0.0+ms-2.1.0");
}

/// Each link of `sources/crm/` and its target.
fn source_links(fixture: &Fixture) -> BTreeMap<String, String> {
    let dir = fixture.data().join("packages/sources/crm");
    std::fs::read_dir(&dir)
        .unwrap()
        .map(|entry| {
            let entry = entry.unwrap();
            (entry.file_name().to_string_lossy().into_owned(), std::fs::read_link(entry.path()).unwrap().to_string_lossy().into_owned())
        })
        .collect()
}

/// The gate of a test hook of `serve`: one line to `<data>/test-gate.sock` lets the held step go on.
fn open_gate(fixture: &Fixture) {
    let mut stream = std::os::unix::net::UnixStream::connect(fixture.data().join("test-gate.sock")).unwrap();
    stream.write_all(b"go\n").unwrap();
}

/// On a running server, a same-version git dry run and the plan of a same-version git upgrade (held at the gate of step 3,
/// after the plan) leave each live link of `sources/` and the served code as they were; the apply then serves the new
/// commit.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_live_same_version_plan_leaves_the_live_link() {
    let (registry, forge) = (registry().await, forge().await);
    let fixture = Arc::new(started());
    let mut env = env_of(&registry, &forge);
    fixture.op(&["install", &crm_spec(&forge, "main")], &env).done();
    forge.set_ref("refs/heads/main", SAME);
    env.push(("FERROBASE_TEST_OP_FAULT", "build-gate".to_owned()));
    let mut serving = fixture.serve(&env);
    let old = (200, "crm 1.0.0 debug-4.0.0+ms-2.1.0".to_owned());
    assert_eq!(get(&serving.url("/api/crm/hello")), old);
    let links = source_links(&fixture);

    let dry = fixture.op_async(&["upgrade", "crm", "--dry-run"]).await;
    assert_eq!(dry.code, Some(0), "{}\n{}", dry.stdout, dry.stderr);
    assert_eq!(crm_entry(&dry.json())["sameVersion"], json!(true));
    assert_eq!(source_links(&fixture), links, "the dry run leaves the links");
    assert_eq!(get(&serving.url("/api/crm/hello")), old);

    let upgrade = ferrobase_log::spawn({
        let fixture = fixture.clone();
        async move { fixture.op_async(&["upgrade", "crm"]).await }
    });
    serving.wait_line(|line| line.contains("operation_build_gate"));
    let planned = source_links(&fixture);
    assert!(links.iter().all(|(name, target)| planned.get(name) == Some(target)), "the plan moved a live link: {links:?} -> {planned:?}");
    assert_eq!(get(&serving.url("/api/crm/hello")), old);
    open_gate(&fixture);
    upgrade.await.unwrap().done();
    assert_eq!(get(&serving.url("/api/crm/hello")), (200, "crm same debug-4.0.0+ms-2.1.0".to_owned()));
}

/// U1: a package pinned to a commit has no upgrade; a branch that did not move has none either. Neither reads an archive.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_pinned_sha_is_not_an_upgrade() {
    let (registry, forge) = (registry().await, forge().await);
    let env = env_of(&registry, &forge);
    let pinned = started();
    pinned.op(&["install", &crm_spec(&forge, CRM)], &env).done();
    let before = (pinned.database_digest(), forge.requests().len());
    let run = pinned.op(&["upgrade", "crm"], &env);
    assert_eq!(run.refused(), "not_an_upgrade", "{}", run.stdout);
    assert_eq!((pinned.database_digest(), forge.requests().len()), before, "no write and no forge request");

    let branch = started();
    branch.op(&["install", &crm_spec(&forge, "main")], &env).done();
    let before = branch.database_digest();
    let run = branch.op(&["upgrade", "crm"], &env);
    assert_eq!(run.refused(), "not_an_upgrade", "{}", run.stdout);
    assert_eq!(branch.database_digest(), before);
}

/// U1: a commit of a lower version is no upgrade (a downgrade names it).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_lower_version_is_not_an_upgrade() {
    let (registry, forge) = (registry().await, forge().await);
    let fixture = started();
    let env = env_of(&registry, &forge);
    fixture.op(&["install", &crm_spec(&forge, "main")], &env).done();
    forge.set_ref("refs/heads/main", OLDER);
    let before = fixture.database_digest();
    let run = fixture.op(&["upgrade", "crm"], &env);
    assert_eq!(run.refused(), "not_an_upgrade", "{}", run.stdout);
    assert!(run.stdout.contains("0.9.0"), "{}", run.stdout);
    assert_eq!(fixture.database_digest(), before);
}

/// R12: a manual upgrade of a package of a tag that moved takes the tag now, with the warning `git_tag_moved`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_moved_tag_warns() {
    let (registry, forge) = (registry().await, forge().await);
    let fixture = started();
    let env = env_of(&registry, &forge);
    fixture.op(&["install", &crm_spec(&forge, "crm-1")], &env).done();
    forge.set_ref("refs/tags/crm-1", NEXT);
    let dry = fixture.op(&["upgrade", "crm", "--dry-run"], &env);
    assert_eq!(dry.code, Some(0), "{}\n{}", dry.stdout, dry.stderr);
    let value = dry.json();
    let warnings: BTreeSet<String> =
        value["plan"]["npm"]["warnings"].as_array().unwrap().iter().filter_map(Value::as_str).map(str::to_owned).collect();
    let moved = format!("git_tag_moved: crm: the tag crm-1 moved from {} to {}", &CRM[..12], &NEXT[..12]);
    assert!(warnings.contains(&moved), "{warnings:?}");
    assert_eq!(crm_entry(&value)["git"]["sha"], json!(NEXT));
}

/// U2: a downgrade names a commit or a tag (a branch is `git_spec`) and stores the commit, so a later `upgrade crm` is
/// `not_an_upgrade`. `upgrade crm@<committish>` stores the new committish; a downgrade to a tag stores the commit of it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_downgrade_needs_a_sha_or_a_tag() {
    let (registry, forge) = (registry().await, forge().await);
    let fixture = started();
    let env = env_of(&registry, &forge);
    forge.set_ref("refs/heads/main", NEXT);
    fixture.op(&["install", &crm_spec(&forge, "main")], &env).done();
    let before = fixture.database_digest();
    let run = fixture.op(&["downgrade", "crm@main"], &env);
    assert_eq!(run.refused(), "git_spec", "{}", run.stdout);
    assert!(run.stdout.contains("a downgrade of a git package names a commit SHA or a tag"), "{}", run.stdout);
    assert_eq!(fixture.database_digest(), before);

    fixture.op(&["downgrade", &format!("crm@{CRM}")], &env).done();
    let source = crm_source(&fixture);
    assert_eq!((source["ref"].as_str(), source["sha"].as_str()), (Some(CRM), Some(CRM)), "{source}");
    let before = fixture.database_digest();
    let run = fixture.op(&["upgrade", "crm"], &env);
    assert_eq!(run.refused(), "not_an_upgrade", "{}", run.stdout);
    assert_eq!(fixture.database_digest(), before);

    fixture.op(&["upgrade", "crm@main"], &env).done();
    let source = crm_source(&fixture);
    assert_eq!((source["ref"].as_str(), source["sha"].as_str()), (Some("main"), Some(NEXT)), "{source}");
    fixture.op(&["downgrade", "crm@crm-1"], &env).done();
    let source = crm_source(&fixture);
    assert_eq!((source["ref"].as_str(), source["sha"].as_str()), (Some(CRM), Some(CRM)), "{source}");
    assert_eq!(hello(&fixture), "crm 1.0.0 debug-4.0.0+ms-2.1.0");
}

/// M2: an upgrade whose new commit names another npm package is `git_name_mismatch`; nothing changes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_upgrade_to_another_name_is_refused() {
    let (registry, forge) = (registry().await, forge().await);
    let fixture = started();
    let env = env_of(&registry, &forge);
    fixture.op(&["install", &crm_spec(&forge, "main")], &env).done();
    forge.set_ref("refs/heads/main", OTHER);
    let before = fixture.database_digest();
    let run = fixture.op(&["upgrade", "crm"], &env);
    assert_eq!(run.refused(), "git_name_mismatch", "{}", run.stdout);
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
        "trusted": true,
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

/// D6: a git operator package whose required peer is missing gets it from its git `peerSources`. The dependant is the
/// operator's, so the fetch is trusted and reaches the private origin; no token item is set, so none is sent.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_missing_peer_comes_from_git() {
    let (registry, forge) = (registry().await, forge().await);
    let fixture = started();
    forge.set_ref("refs/heads/with-peer", WITH_PEER);
    let value = fixture.op(&["install", &crm_spec(&forge, "with-peer")], &env_of(&registry, &forge)).done();
    let fetches: BTreeSet<String> = value["plan"]["npm"]["gitFetches"].as_array().unwrap().iter().map(Value::to_string).collect();
    let host = forge.host_item();
    let expected = json!({"name": "@acme/calendar", "repo": format!("{host}/acme/calendar"), "sha": CALENDAR, "token": false});
    assert!(fetches.contains(&expected.to_string()), "{value}");

    let rows = strings(&database(fixture.data()), "SELECT origin, version, source FROM _packages WHERE name = 'calendar'", []);
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0][..2], ["operator", "2.0.0"]);
    let source: Value = serde_json::from_str(&rows[0][2]).unwrap();
    assert_eq!(source["git"], json!(format!("git+http://{host}/acme/calendar")), "{source}");
    assert_eq!((&source["ref"], &source["sha"]), (&json!("v2"), &json!(CALENDAR)), "{source}");
    assert_eq!(source["trusted"], json!(true), "{source}");
    assert!(lock_set(&fixture).contains(&owned("@acme/calendar", "2.0.0", true)));
    drop(start_app(&fixture.app, fixture.data()));
}

/// A local operator package whose required peer is missing does not start the npm plan: its `peerSources`, of git or
/// of npm, is not read, and the plan refuses with `peer_missing` (as for a package with no `peerSources`). Nothing is
/// fetched.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_missing_peer_of_a_local_package_is_peer_missing() {
    let (registry, forge) = (registry().await, forge().await);
    let fixture = started();
    let env = env_of(&registry, &forge);
    for (range, source) in [("^2", calendar_spec(&forge)), ("^1", "@acme/calendar".to_string())] {
        let dir = fixture.root.path().join(format!("agenda-{}", range.trim_start_matches('^')));
        std::fs::create_dir(&dir).unwrap();
        let fields = format!("peerVersions: {{ ferrobase: '*', calendar: '{range}' }}, peerSources: {{ calendar: '{source}' }}");
        std::fs::write(dir.join("manifest.ts"), manifest_of("agenda", &fields)).unwrap();
        let before = fixture.database_digest();
        let run = fixture.op(&["install", dir.to_str().unwrap()], &env);
        assert_eq!(run.refused(), "peer_missing", "{source}: {}", run.stdout);
        assert_eq!(fixture.database_digest(), before, "{source}");
    }
    assert_eq!(forge.requests(), Vec::new(), "no request on the forge");
}

/// R6, D7: a git root that the database records as not trusted (an untrusted chain installed it) is fetched untrusted by
/// an upgrade, `package fetch` and a start, so it reaches no private origin. After the operator installs it by name, it is
/// trusted. The loopback fake cannot serve the untrusted install itself, so the test writes the record.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_untrusted_git_root_stays_untrusted_until_the_operator_installs_it() {
    let (registry, forge) = (registry().await, forge().await);
    let fixture = started();
    let env = env_of(&registry, &forge);
    fixture.op(&["install", &calendar_spec(&forge)], &env).done();
    let trusted = |fixture: &Fixture| {
        let rows = strings(&database(fixture.data()), "SELECT source FROM _packages WHERE name = 'calendar'", []);
        serde_json::from_str::<Value>(&rows[0][0]).unwrap()["trusted"].clone()
    };
    let distrust = |fixture: &Fixture| {
        ferrobase_data::connection::open(fixture.data().join("db/data.sqlite"))
            .unwrap()
            .execute("UPDATE _packages SET source = json_set(source, '$.trusted', json('false')) WHERE name = 'calendar'", [])
            .unwrap();
    };
    assert_eq!(trusted(&fixture), json!(true), "a spec of the operator");
    distrust(&fixture);
    let before = forge.requests().len();
    let run = fixture.op(&["upgrade", "calendar"], &env);
    assert_eq!(run.refused(), "git_host_unknown", "{}", run.stdout);
    assert_eq!(forge.requests().len(), before, "no request on the forge");

    // The operator installs the same root by name: it is trusted, and a lost store is fetched again.
    fixture.op(&["uninstall", "calendar"], &env).done();
    fixture.op(&["install", &calendar_spec(&forge)], &env).done();
    assert_eq!(trusted(&fixture), json!(true));
    fixture.lose_the_store(&[]);
    let run = fixture.op(&["fetch"], &env);
    assert_eq!(run.code, Some(0), "{}\n{}", run.stdout, run.stderr);

    distrust(&fixture);
    fixture.lose_the_store(&[]);
    let before = forge.requests().len();
    let run = fixture.op(&["fetch"], &env);
    assert!(run.code != Some(0) && run.stdout.contains("git_host_unknown"), "{}\n{}", run.stdout, run.stderr);
    let run = fixture.refused_start(&env);
    assert!(run.stderr.contains("git_host_unknown"), "{}\n{}", run.stdout, run.stderr);
    assert_eq!(forge.requests().len(), before, "no request on the forge");
}

/// An untrusted git root whose store is lost cannot be fetched from a private origin, so a plain `uninstall` stops with
/// `package_source_gone` (its text names `--files-gone`) before any request; `uninstall --files-gone` uninstalls it from
/// the stored down text.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_lost_untrusted_root_uninstalls_with_files_gone() {
    let (registry, forge) = (registry().await, forge().await);
    let fixture = started();
    let env = env_of(&registry, &forge);
    fixture.op(&["install", &calendar_spec(&forge)], &env).done();
    // The loopback fake cannot serve an untrusted install, so the test writes the record (as above).
    ferrobase_data::connection::open(fixture.data().join("db/data.sqlite"))
        .unwrap()
        .execute("UPDATE _packages SET source = json_set(source, '$.trusted', json('false')) WHERE name = 'calendar'", [])
        .unwrap();
    fixture.lose_the_store(&["modules", "sources"]);
    let before = forge.requests().len();

    let run = fixture.op(&["uninstall", "calendar"], &env);
    assert_eq!(run.refused(), "package_source_gone", "{}", run.stdout);
    assert!(run.stdout.contains("--files-gone"), "{}", run.stdout);
    assert_eq!(strings(&database(fixture.data()), "SELECT name FROM _packages WHERE name = 'calendar'", []).len(), 1);

    fixture.op(&["uninstall", "calendar", "--files-gone"], &env).done();
    assert_eq!(strings(&database(fixture.data()), "SELECT name FROM _packages WHERE name = 'calendar'", []), Vec::<Vec<String>>::new());
    assert_eq!(lock_set(&fixture), BTreeSet::new());
    assert_eq!(forge.requests().len(), before, "no request on the forge");
    drop(start_app(&fixture.app, fixture.data()));
}

/// D6, R6: the git `peerSources` of a registry package is fetched untrusted, so it cannot reach a private origin (the
/// loopback fake): `git_host_unknown` before any request, and nothing is written.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_registry_peer_source_cannot_reach_a_private_forge() {
    let forge = forge().await;
    let mut crm = crm_with("2.0.0", &[("debug", "^4"), ("nanoid", "^5")]);
    for entry in &mut crm.files {
        if entry.0 == "manifest.ts" {
            let text = String::from_utf8(entry.1.clone()).unwrap().replace("'@acme/calendar'", &format!("'{}'", calendar_spec(&forge)));
            assert!(text.contains(&calendar_spec(&forge)), "{text}");
            entry.1 = text.into_bytes();
        }
    }
    let mut packages = libraries();
    packages.push(package("@acme/crm", vec![crm], "2.0.0"));
    let registry = FakeRegistry::start(packages).await;
    let fixture = started();
    let before = fixture.database_digest();
    let run = fixture.op(&["install", "@acme/crm@2.0.0"], &env_of(&registry, &forge));
    assert_eq!(run.refused(), "git_host_unknown", "{}", run.stdout);
    assert_eq!(forge.requests(), Vec::new(), "no request on the forge");
    assert_eq!(fixture.database_digest(), before);
}

// ---- the start fill and `package fetch` (Task 13) ----

/// The tree value of the lock row of `name`.
fn lock_integrity(fixture: &Fixture, name: &str) -> String {
    strings(&database(fixture.data()), "SELECT integrity FROM _package_lock WHERE name = ?1", [name]).remove(0).remove(0)
}

/// The paths of the requests of `forge` after the first `before`.
fn paths_after(forge: &FakeForge, before: usize) -> BTreeSet<String> {
    forge.requests().into_iter().skip(before).map(|request| request.path).collect()
}

/// R1, Review Focus 1: after the branch moved, `package fetch` of a lost store fetches the locked commit of each git row,
/// never the head of the branch, and reads no refs. Each tree lands at the store entry of its locked value, the module
/// tree and the `sources/` link of the git package are made from the identity, and the next start serves the locked code.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_refill_fetches_the_locked_sha_after_the_branch_moved() {
    let (registry, forge) = (registry().await, forge().await);
    let fixture = started();
    let env = env_of(&registry, &forge);
    fixture.op(&["install", &crm_spec(&forge, "main")], &env).done();
    let (crm, lib) = (lock_integrity(&fixture, "@acme/crm"), lock_integrity(&fixture, "lib"));
    let identities = lock_git(&fixture, "@acme/crm");
    fixture.lose_the_store(&["modules", "sources"]);
    forge.set_ref("refs/heads/main", NEXT);
    let before = forge.requests().len();

    let run = fixture.op(&["fetch"], &env);
    assert_eq!(run.code, Some(0), "{}\n{}", run.stdout, run.stderr);
    let fetched: BTreeSet<String> = run.json()["fetched"].as_array().unwrap().iter().filter_map(Value::as_str).map(str::to_owned).collect();
    let expected = ["@acme/crm@1.0.0", "debug@4.0.0", "lib@1.0.0", "ms@2.1.0"].map(str::to_owned);
    assert_eq!(fetched, BTreeSet::from(expected), "{}", run.stdout);
    assert_eq!(paths_after(&forge, before), BTreeSet::from([archive_path("crm", CRM), archive_path("lib", LIB)]), "no refs read");

    let entries: BTreeSet<_> = fixture.store_entries().into_iter().collect();
    for integrity in [&crm, &lib] {
        assert!(entries.contains(&tree_entry(&fixture, integrity)), "{integrity}: {entries:?}");
    }
    assert_eq!(entries.len(), 4, "{entries:?}");
    let modules = module_entries(&fixture);
    assert!(modules.iter().any(|name| name.ends_with(&format!("_git_{}", hex16(&identities[0])))), "{modules:?}");
    let links = source_links(&fixture);
    assert_eq!(links.len(), 1, "{links:?}");
    assert!(links.values().all(|target| target.contains(&format!("_git_{}/", hex16(&identities[0])))), "{links:?}");
    assert_eq!(hello(&fixture), "crm 1.0.0 debug-4.0.0+ms-2.1.0");
}

/// R11, R14: a start after a restore whose archive of the locked commit has other files stops with
/// `package_store_missing`, which names the row and `git_integrity_mismatch`; the database and the store entry of the row
/// are not written.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_changed_archive_stops_the_start() {
    let (registry, forge) = (registry().await, forge().await);
    let fixture = started();
    let env = env_of(&registry, &forge);
    fixture.op(&["install", &crm_spec(&forge, "main")], &env).done();
    let crm = lock_integrity(&fixture, "@acme/crm");
    fixture.lose_the_store(&["modules", "sources"]);
    let mut files = crm_files(Some(crm_package_json(&forge.host_item(), "1.0.0", "")));
    files.push(file("added.js", "export default 'not the first install'\n"));
    forge.replace_archive(CRM, archive("crm-main", CRM, &files));
    let digest = fixture.database_digest();

    let run = fixture.refused_start(&env);
    assert_ne!(run.code, Some(0), "{}\n{}", run.stdout, run.stderr);
    for text in ["package_store_missing", "@acme/crm@1.0.0: git_integrity_mismatch"] {
        assert!(run.stderr.contains(text), "{text}: {}", run.stderr);
    }
    assert_eq!(fixture.database_digest(), digest, "the refill ran before the first write");
    assert!(!tree_entry(&fixture, &crm).exists(), "no store entry of the changed archive");
    assert!(common::npm_scene::entries_below(&fixture.data().join("packages/store/tmp"), 1).is_empty(), "no temporary entry");
}

/// R14: a start after a restore whose locked commit is gone from the forge (404) stops with `package_store_missing`,
/// which names the row and `git_not_found`; nothing is written.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_deleted_repo_stops_the_start() {
    let (registry, forge) = (registry().await, forge().await);
    let fixture = started();
    let env = env_of(&registry, &forge);
    fixture.op(&["install", &crm_spec(&forge, "main")], &env).done();
    let crm = lock_integrity(&fixture, "@acme/crm");
    fixture.lose_the_store(&["modules", "sources"]);
    forge.answer(&archive_path("crm", CRM), 404);
    let digest = fixture.database_digest();

    let run = fixture.refused_start(&env);
    assert_ne!(run.code, Some(0), "{}\n{}", run.stdout, run.stderr);
    for text in ["package_store_missing", "@acme/crm@1.0.0: git_not_found"] {
        assert!(run.stderr.contains(text), "{text}: {}", run.stderr);
    }
    assert_eq!(fixture.database_digest(), digest);
    assert!(!tree_entry(&fixture, &crm).exists());
    assert!(common::npm_scene::entries_below(&fixture.data().join("packages/store/tmp"), 1).is_empty(), "no temporary entry");
}

/// RL6: an operator row from git whose lock has no git root row at its version stops `package fetch` and a start with
/// `storage`, which names the package; nothing is fetched and nothing is written.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_git_operator_row_with_no_lock_root_stops_the_fill() {
    let (registry, forge) = (registry().await, forge().await);
    let fixture = started();
    let env = env_of(&registry, &forge);
    fixture.op(&["install", &crm_spec(&forge, "main")], &env).done();
    fixture.lose_the_store(&["modules", "sources"]);
    let conn = ferrobase_data::connection::open(fixture.data().join("db/data.sqlite")).unwrap();
    assert_eq!(conn.execute("UPDATE _packages SET version = '1.0.1' WHERE name = 'crm'", []).unwrap(), 1);
    drop(conn);
    let (digest, before) = (fixture.database_digest(), forge.requests().len());

    let text = "the operator row of \"crm\" at \"1.0.1\" is from git, and the lock has no git root row of it at that version";
    let run = fixture.op(&["fetch"], &env);
    assert_eq!(run.refused(), "storage", "{}", run.stdout);
    assert_eq!(run.json()["message"], text, "{}", run.stdout);
    let run = fixture.refused_start(&env);
    assert!(run.stderr.contains(&format!("storage: {text}")), "{}\n{}", run.stdout, run.stderr);
    assert_eq!((fixture.database_digest(), forge.requests().len()), (digest, before), "no write and no fetch");
}

/// R6, R15: a start after a restore (a backup set of a data directory with a stored git token, restored to a new data
/// directory with the key file) sends no request, so no token, for a git root that is recorded as not trusted: it stops
/// with `git_host_unknown`. The twin: the same root recorded as trusted is fetched with the restored token.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_restored_untrusted_root_sends_no_token() {
    const TOKEN: &str = "git-restore-token-3";
    let (registry, forge) = (registry().await, private_forge(TOKEN).await);
    let fixture = started();
    let env = env_of(&registry, &forge);
    store_git_token(fixture.data(), &forge, TOKEN);
    fixture.op(&["install", &calendar_spec(&forge)], &env).done();
    let installed = forge.requests();
    assert!(!installed.is_empty() && installed.iter().all(|request| request.authorized), "{installed:?}");
    set_trusted(&fixture, false);

    let mut now = common::ferrobase(&["backup", "now", "--json", "--public-url", "http://127.0.0.1:1"]);
    let made = Run::of(now.arg("--data").arg(fixture.data()));
    assert_eq!(made.code, Some(0), "{}\n{}", made.stdout, made.stderr);
    let set = made.json()["set"].as_str().unwrap().to_owned();
    let restored = Fixture::new();
    let config = restored.root.path().join("ferrobase.toml");
    std::fs::write(&config, format!("[backup]\ndir = {:?}\n", fixture.data().join("backups/local").display().to_string())).unwrap();
    std::fs::set_permissions(&config, std::os::unix::fs::PermissionsExt::from_mode(0o600)).unwrap();
    let mut restore = common::ferrobase(&["backup", "restore", &set, "--json"]);
    let done = Run::of(restore.arg("--data").arg(restored.data()).arg("--config").arg(&config));
    assert_eq!(done.code, Some(0), "{}\n{}", done.stdout, done.stderr);
    std::fs::copy(fixture.data().join("secret.key"), restored.data().join("secret.key")).unwrap();

    let before = forge.requests().len();
    let digest = restored.database_digest();
    let run = restored.refused_start(&env);
    assert_eq!(restored.database_digest(), digest, "the refused start writes nothing");
    assert!(restored.store_entries().is_empty(), "{:?}", restored.store_entries());
    assert!(run.stderr.contains("package_store_missing") && run.stderr.contains("git_host_unknown"), "{}\n{}", run.stdout, run.stderr);
    assert_eq!(forge.requests().len(), before, "no request on the forge, so no token");

    set_trusted(&restored, true);
    drop(restored.serve(&env));
    let fetched: Vec<_> = forge.requests().into_iter().skip(before).collect();
    assert_eq!(fetched.iter().map(|request| request.path.clone()).collect::<Vec<_>>(), [archive_path("calendar", CALENDAR)]);
    assert!(fetched.iter().all(|request| request.authorized), "the restored token goes to the trusted root: {fetched:?}");
}

/// Writes the `trusted` flag of the source of `calendar` (an untrusted chain cannot reach the loopback fake, so the test
/// writes the record).
fn set_trusted(fixture: &Fixture, trusted: bool) {
    let conn = ferrobase_data::connection::open(fixture.data().join("db/data.sqlite")).unwrap();
    let changed = conn
        .execute("UPDATE _packages SET source = json_set(source, '$.trusted', json(?1)) WHERE name = 'calendar'", [trusted.to_string()])
        .unwrap();
    assert_eq!(changed, 1);
}
