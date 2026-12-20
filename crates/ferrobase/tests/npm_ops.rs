//! Package operations from npm with no server (plan 4g, Task 13): `ferrobase package install|upgrade|downgrade|uninstall`
//! of a package that a registry serves. Each test starts a `FakeRegistry` in the test process and runs the real binary on a
//! copy of `tests/fixtures/ops` with `FERROBASE_PACKAGES_NPM_REGISTRY=<the fake>` (loopback http is allowed, ruling 13).
//!
//! The registry serves `@acme/crm` (package `crm`: collection `deals`, migration `0001`, and from 1.1.0 `0002` with a
//! down; a route that imports `debug`; 1.0.0 depends on `debug@^4` only, 1.1.0 and 2.0.0 on `debug@^4` and `nanoid@^5`;
//! 2.0.0 needs `calendar: ^2` with `peerSources`), `@acme/calendar` (1.0.0, 2.0.0; 2.0.0 asks `capabilities.fetch`),
//! `@acme/todo` (a dependency on `debug@^4`), `debug` 4.0.0 (on `ms@^2`), `ms` 2.0.0 and 2.1.0, `nanoid` 5.0.0.
//!
//! Test rules: no sleep, no poll, no time bound, no random input, no fixed port. Data and app directories are `tempdir`s
//! with mode 0700; a test waits on the exit of a process or the ready line.
#[allow(dead_code, reason = "this binary uses a part of the helpers")]
mod common;
#[path = "common/dev.rs"]
#[allow(dead_code, reason = "the harness of the dev session is shared; this file uses only the app copy")]
mod dev;
#[path = "common/dev_server.rs"]
#[allow(dead_code, reason = "this binary uses a part of the harness of `ferrobase dev`")]
mod dev_server;

use std::{
    os::unix::fs::PermissionsExt as _,
    path::{Path, PathBuf},
    process::Command,
};

use common::{copy_dir, exit_output, ferrobase, start_app};
use ferrobase_packages::npm::{
    Integrity,
    fake::{FakePackage, FakeRegistry, FakeVersion, RawEntry, raw_tgz},
    store::make_writable_for_tests,
};
use serde_json::{Value, json};

const FIXTURE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/ops");

/// A directory with mode 0700.
fn private_dir() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    dir
}

fn bytes(text: &str) -> Vec<u8> {
    text.as_bytes().to_vec()
}

// ---- the packages of the fake registry ----

fn manifest_ts(name: &str, version: &str, peers: &str, more: &str) -> String {
    format!(
        "import {{ defineManifest }} from '@ferrobase/client/manifest'\n\nexport default defineManifest({{\n    name: '{name}',\n    version: '{version}',\n    description: 'A package of the npm tests',\n    peerVersions: {{ ferrobase: '*', demo: '^1'{peers} }},\n{more}}})\n"
    )
}

const DEALS_1: &str = "import { collection, defineSchema, text } from '@ferrobase/client/schema'\nimport { and } from '@ferrobase/client/schema'\n\nexport default defineSchema({\n    deals: collection({\n        fields: { title: text({ required: true }) },\n        rules: { read: () => and(), create: () => and(), update: () => and(), delete: () => and() },\n    }),\n})\n";
const DEALS_2: &str = "import { and, collection, defineSchema, text } from '@ferrobase/client/schema'\n\nexport default defineSchema({\n    deals: collection({\n        fields: { title: text({ required: true }), note: text() },\n        rules: { read: () => and(), create: () => and(), update: () => and(), delete: () => and() },\n    }),\n})\n";
const INIT: &str = "-- ferrobase migration, format 1\n-- up\nCREATE TABLE \"crm_deals\" (\n    \"id\" TEXT PRIMARY KEY NOT NULL,\n    \"title\" TEXT NOT NULL,\n    \"_version\" INTEGER NOT NULL DEFAULT 1,\n    \"_seq\" INTEGER NOT NULL DEFAULT 0\n) STRICT;\nCREATE INDEX \"ix_crm_deals:_seq\" ON \"crm_deals\" (\"_seq\");\n-- down\n-- This step loses the data of: crm_deals\nDROP TABLE \"crm_deals\";\n";
const NOTE: &str = "-- ferrobase migration, format 1\n-- up\nALTER TABLE \"crm_deals\" ADD COLUMN \"note\" TEXT;\n-- down\n-- This step loses the data of: crm_deals.note\nCREATE TABLE \"_new_crm_deals\" (\n    \"id\" TEXT PRIMARY KEY NOT NULL,\n    \"title\" TEXT NOT NULL,\n    \"_version\" INTEGER NOT NULL DEFAULT 1,\n    \"_seq\" INTEGER NOT NULL DEFAULT 0\n) STRICT;\nINSERT INTO \"_new_crm_deals\" (\"id\", \"title\", \"_version\", \"_seq\")\nSELECT \"id\", \"title\", \"_version\", \"_seq\" FROM \"crm_deals\";\nDROP TABLE \"crm_deals\";\nALTER TABLE \"_new_crm_deals\" RENAME TO \"crm_deals\";\nCREATE INDEX \"ix_crm_deals:_seq\" ON \"crm_deals\" (\"_seq\");\n";

fn file(path: &str, text: &str) -> (String, Vec<u8>) {
    (path.to_string(), bytes(text))
}

fn package_json(npm: &str, version: &str) -> (String, Vec<u8>) {
    file("package.json", &format!("{{\"name\":\"{npm}\",\"version\":\"{version}\",\"main\":\"index.js\"}}"))
}

fn pairs(list: &[(&str, &str)]) -> Vec<(String, String)> {
    list.iter().map(|(name, range)| ((*name).to_string(), (*range).to_string())).collect()
}

fn crm_version(version: &str) -> FakeVersion {
    let later = version != "1.0.0";
    let (peers, more) =
        if version == "2.0.0" { (", calendar: '^2'", "    peerSources: { calendar: '@acme/calendar' },\n") } else { ("", "") };
    let mut files = vec![
        package_json("@acme/crm", version),
        file("manifest.ts", &manifest_ts("crm", version, peers, more)),
        file("schema.ts", if later { DEALS_2 } else { DEALS_1 }),
        file("migrations/0001_init.sql", INIT),
        file(
            "server/index.ts",
            if later {
                "import { routes } from 'ferrobase:server'\nimport debug from 'debug'\nimport { id } from 'nanoid'\nroutes.get('/hello', async () => new Response(`crm ${debug.tag} ${id}`), { public: true })\n"
            } else {
                "import { routes } from 'ferrobase:server'\nimport debug from 'debug'\nroutes.get('/hello', async () => new Response(`crm ${debug.tag}`), { public: true })\n"
            },
        ),
    ];
    if later {
        files.push(file("migrations/0002_note.sql", NOTE));
    }
    let dependencies = if later { pairs(&[("debug", "^4"), ("nanoid", "^5")]) } else { pairs(&[("debug", "^4")]) };
    FakeVersion { version: version.to_string(), files, dependencies, ..FakeVersion::default() }
}

fn calendar_version(version: &str) -> FakeVersion {
    let capabilities = if version == "2.0.0" { "    capabilities: { fetch: ['127.0.0.1'] },\n" } else { "" };
    let files = vec![package_json("@acme/calendar", version), file("manifest.ts", &manifest_ts("calendar", version, "", capabilities))];
    FakeVersion { version: version.to_string(), files, ..FakeVersion::default() }
}

fn plain(npm: &str, version: &str, dependencies: &[(&str, &str)], source: &str) -> FakeVersion {
    FakeVersion {
        version: version.to_string(),
        files: vec![package_json(npm, version), file("index.js", source)],
        dependencies: pairs(dependencies),
        ..FakeVersion::default()
    }
}

fn package(name: &str, versions: Vec<FakeVersion>, latest: &str) -> FakePackage {
    FakePackage { name: name.to_string(), versions, dist_tags: vec![("latest".to_string(), latest.to_string())], tarball_base: None }
}

/// The package `@acme/<slug>` with a manifest named `package` and the dependencies `dependencies`.
fn simple(slug: &str, package_name: &str, version: &str, peers: &str, dependencies: &[(&str, &str)]) -> FakePackage {
    let npm = format!("@acme/{slug}");
    let files = vec![package_json(&npm, version), file("manifest.ts", &manifest_ts(package_name, version, peers, ""))];
    let latest = version.to_string();
    let version = FakeVersion { version: latest.clone(), files, dependencies: pairs(dependencies), ..FakeVersion::default() };
    package(&npm, vec![version], &latest)
}

fn libraries() -> Vec<FakePackage> {
    vec![
        package(
            "debug",
            vec![plain("debug", "4.0.0", &[("ms", "^2")], "import ms from 'ms'\nexport default { tag: 'debug-4.0.0+' + ms.tag }\n")],
            "4.0.0",
        ),
        package(
            "ms",
            vec![
                plain("ms", "2.0.0", &[], "export default { tag: 'ms-2.0.0' }\n"),
                plain("ms", "2.1.0", &[], "export default { tag: 'ms-2.1.0' }\n"),
            ],
            "2.1.0",
        ),
        package("nanoid", vec![plain("nanoid", "5.0.0", &[], "export const id = 'nanoid-5.0.0'\n")], "5.0.0"),
    ]
}

fn acme() -> Vec<FakePackage> {
    vec![
        package("@acme/crm", vec![crm_version("1.0.0"), crm_version("1.1.0"), crm_version("2.0.0")], "1.1.0"),
        package("@acme/calendar", vec![calendar_version("1.0.0"), calendar_version("2.0.0")], "2.0.0"),
        package(
            "@acme/todo",
            vec![FakeVersion {
                version: "1.0.0".to_string(),
                files: vec![
                    package_json("@acme/todo", "1.0.0"),
                    file("manifest.ts", &manifest_ts("todo", "1.0.0", "", "")),
                    file(
                        "server/index.ts",
                        "import { routes } from 'ferrobase:server'\nimport debug from 'debug'\nroutes.get('/hello', async () => new Response(`todo ${debug.tag}`), { public: true })\n",
                    ),
                ],
                dependencies: pairs(&[("debug", "^4")]),
                ..FakeVersion::default()
            }],
            "1.0.0",
        ),
    ]
}

async fn registry() -> FakeRegistry {
    let mut all = libraries();
    all.extend(acme());
    FakeRegistry::start(all).await
}

// ---- the harness ----

/// A copy of the fixture (the app and the operator directories) and a data directory where the app started once.
struct Fixture {
    root: tempfile::TempDir,
    data: tempfile::TempDir,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        // The store holds read-only entries; the directory must be removable.
        let _ = make_writable_for_tests(self.data.path());
    }
}

impl Fixture {
    fn started() -> Fixture {
        let root = private_dir();
        copy_dir(Path::new(FIXTURE), root.path());
        let modules = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../example/node_modules").canonicalize().unwrap();
        std::os::unix::fs::symlink(modules, root.path().join("app/node_modules")).unwrap();
        let fixture = Fixture { root, data: private_dir() };
        drop(start_app(&fixture.app(), fixture.data()));
        fixture
    }

    fn app(&self) -> PathBuf {
        self.root.path().join("app")
    }

    fn data(&self) -> &Path {
        self.data.path()
    }

    /// `ferrobase package <args> --app <app> --data <data> --json`, with `env` in the environment of the child.
    fn op(&self, args: &[&str], env: &[(&str, String)]) -> Run {
        let mut command = ferrobase(&["package"]);
        command.args(args).arg("--app").arg(self.app()).arg("--data").arg(self.data()).arg("--json");
        for (key, value) in env {
            command.env(key, value);
        }
        Run::of(&mut command)
    }

    /// What a refusal must leave as it was: the database file and its WAL, the rows of `_package_ops`, the lock and the
    /// package rows.
    fn state(&self) -> Vec<Vec<String>> {
        let digest = |bytes: Vec<u8>| data_encoding::HEXLOWER.encode(&<sha2::Sha256 as sha2::Digest>::digest(bytes));
        let db = digest(std::fs::read(self.data().join("db/data.sqlite")).unwrap());
        let conn = database(self.data());
        let mut all = vec![vec![db]];
        all.extend(strings(&conn, "SELECT id, kind, state FROM _package_ops ORDER BY rowid", []));
        all.extend(strings(&conn, "SELECT name, version FROM _package_lock ORDER BY name, version", []));
        all.extend(strings(&conn, "SELECT name, version, source FROM _packages ORDER BY name", []));
        all
    }

    /// Adds the app package `extra` (the fixture `extra-1.1.0`: its `0002` has a data step, so `migrate down` loads the
    /// server code of the set), and a start installs it.
    fn with_data_step_package(&self) {
        copy_dir(&Path::new(FIXTURE).join("extra-1.1.0"), &self.app().join("packages/extra"));
        drop(start_app(&self.app(), self.data()));
    }

    /// `ferrobase seed --production-seed --json` with no server.
    fn seed(&self) -> Run {
        let mut command = ferrobase(&["seed", "--production-seed", "--json"]);
        command.env("FERROBASE_HTTP_PUBLIC_URL", "http://127.0.0.1:1").arg("--app").arg(self.app()).arg("--data").arg(self.data());
        Run::of(&mut command)
    }

    /// `ferrobase migrate down --package extra --to 0001_init` with no server (it runs the down of the data step).
    fn migrate_down(&self) -> Run {
        let mut command = ferrobase(&["migrate", "down", "--package", "extra", "--to", "0001_init"]);
        command.arg("--app").arg(self.app()).arg("--data").arg(self.data());
        Run::of(&mut command)
    }

    /// Removes the store entry of the lock row of `name`.
    fn lose_the_store_entry_of(&self, name: &str) {
        let integrity = strings(&database(self.data()), "SELECT integrity FROM _package_lock WHERE name = ?1", [name]);
        let hex = Integrity::parse(&integrity[0][0]).unwrap().hexes().into_iter().next().unwrap();
        let entry = self.data().join(format!("packages/store/sha512/{}/{}/{hex}", &hex[..2], &hex[2..4]));
        assert!(entry.is_dir(), "{}", entry.display());
        make_writable_for_tests(self.data()).unwrap();
        std::fs::remove_dir_all(entry).unwrap();
    }

    /// The names of the entries of the store, of the module tree and of `sources/`: what the trim leaves.
    fn tree(&self) -> (Vec<PathBuf>, Vec<String>, Vec<PathBuf>) {
        let packages = self.data().join("packages");
        let relative = |paths: Vec<PathBuf>| paths.into_iter().map(|path| path.strip_prefix(&packages).unwrap().to_path_buf()).collect();
        let modules = std::fs::read_dir(packages.join("modules"))
            .map(|entries| {
                let mut names: Vec<String> = entries
                    .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
                    .filter(|name| !name.starts_with('.'))
                    .collect();
                names.sort();
                names
            })
            .unwrap_or_default();
        // `modules/tmp` and `store/tmp` are listed too: they must be empty (a name `tmp` then shows only when it is not).
        let modules =
            modules.into_iter().filter(|name| name != "tmp" || !entries_below(&packages.join("modules/tmp"), 1).is_empty()).collect();
        let mut store = entries_below(&packages.join("store/sha512"), 3);
        store.extend(entries_below(&packages.join("store/tmp"), 1));
        (relative(store), modules, relative(entries_below(&packages.join("sources"), 2)))
    }

    /// Each path of the module tree with its link target (a name `tmp` and the marker are left out): what a failed
    /// operation must leave as the last good state had it.
    fn module_tree(&self) -> Vec<String> {
        fn walk(root: &Path, dir: &Path, found: &mut Vec<String>) {
            let Ok(entries) = std::fs::read_dir(dir) else { return };
            let mut paths: Vec<PathBuf> = entries.map(|entry| entry.unwrap().path()).collect();
            paths.sort();
            for path in paths {
                let shown = path.strip_prefix(root).unwrap().display().to_string();
                let metadata = std::fs::symlink_metadata(&path).unwrap();
                if metadata.file_type().is_symlink() {
                    found.push(format!("{shown} -> {}", std::fs::read_link(&path).unwrap().display()));
                } else if metadata.is_dir() {
                    found.push(format!("{shown}/"));
                    walk(root, &path, found);
                } else {
                    found.push(shown);
                }
            }
        }
        let root = self.data().join("packages/modules");
        let mut found = Vec::new();
        walk(&root, &root, &mut found);
        found.retain(|line| !line.starts_with("tmp") && !line.starts_with('.'));
        found
    }
}

/// The count of the files below `dir` (not through links).
fn count_files(dir: &Path) -> usize {
    let Ok(entries) = std::fs::read_dir(dir) else { return 0 };
    entries
        .map(|entry| {
            let path = entry.unwrap().path();
            let metadata = std::fs::symlink_metadata(&path).unwrap();
            if metadata.is_dir() { count_files(&path) } else { 1 }
        })
        .sum()
}

/// The inode of a file.
fn inode(path: &Path) -> u64 {
    std::os::unix::fs::MetadataExt::ino(&std::fs::metadata(path).unwrap())
}

/// The files named `name` below `dir` (not through links).
fn files_named(dir: &Path, name: &str) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else { return found };
    for entry in entries {
        let path = entry.unwrap().path();
        let metadata = std::fs::symlink_metadata(&path).unwrap();
        if metadata.is_dir() {
            found.extend(files_named(&path, name));
        } else if metadata.is_file() && path.file_name().is_some_and(|file| file == name) {
            found.push(path);
        }
    }
    found
}

/// The paths `depth` levels below `dir`, sorted.
fn entries_below(dir: &Path, depth: usize) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut found = Vec::new();
    for entry in entries {
        let path = entry.unwrap().path();
        if depth <= 1 {
            found.push(path);
        } else {
            found.extend(entries_below(&path, depth - 1));
        }
    }
    found.sort();
    found
}

struct Run {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

impl Run {
    fn of(command: &mut Command) -> Run {
        let output = exit_output(command);
        Run {
            code: output.status.code(),
            stdout: String::from_utf8(output.stdout).unwrap(),
            stderr: String::from_utf8(output.stderr).unwrap(),
        }
    }

    fn json(&self) -> Value {
        serde_json::from_str(&self.stdout)
            .unwrap_or_else(|e| panic!("stdout is not one JSON document ({e}): {}\nstderr: {}", self.stdout, self.stderr))
    }

    /// The JSON of an operation that ended `done`.
    fn done(&self) -> Value {
        let value = self.json();
        assert_eq!((self.code, value["state"].as_str()), (Some(0), Some("done")), "{}\nstderr: {}", self.stdout, self.stderr);
        value
    }

    /// The JSON of a refusal, whose code is `code`.
    fn refused(&self, code: &str) -> Value {
        let value = self.json();
        assert_eq!((self.code, value["status"].as_str()), (Some(1), Some("error")), "{}\nstderr: {}", self.stdout, self.stderr);
        assert_eq!(value["code"], code, "{}\nstderr: {}", self.stdout, self.stderr);
        value
    }
}

fn database(data: &Path) -> rusqlite::Connection {
    ferrobase_data::connection::open_with_flags(data.join("db/data.sqlite"), rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap()
}

fn strings(conn: &rusqlite::Connection, sql: &str, bound: impl rusqlite::Params) -> Vec<Vec<String>> {
    let mut statement = conn.prepare(sql).unwrap();
    let width = statement.column_count();
    statement
        .query_map(bound, |row| (0..width).map(|index| row.get::<_, Option<String>>(index).map(Option::unwrap_or_default)).collect())
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

/// The (name, kind, origin, version, source) of the row of `name` in `_packages`.
fn package_row(data: &Path, name: &str) -> Vec<Vec<String>> {
    strings(&database(data), "SELECT name, kind, origin, version, source FROM _packages WHERE name = ?1", [name])
}

/// The `name@version` of each row of the lock.
fn lock(data: &Path) -> Vec<String> {
    strings(&database(data), "SELECT name || '@' || version FROM _package_lock ORDER BY name, version", [])
        .into_iter()
        .map(|row| row[0].clone())
        .collect()
}

fn registry_env(registry: &FakeRegistry) -> Vec<(&'static str, String)> {
    vec![("FERROBASE_PACKAGES_NPM_REGISTRY", registry.url()), ("FERROBASE_FETCH_ALLOW_CIDR", "127.0.0.0/8".to_string())]
}

fn columns(data: &Path, table: &str) -> Vec<String> {
    strings(&database(data), "SELECT name FROM pragma_table_info(?1) ORDER BY name", [table])
        .into_iter()
        .map(|row| row[0].clone())
        .collect()
}

// ---- N1 ----

/// N1: a dry run reads the registry, prints the plan with its `npm` part, and leaves nothing: no row, no store entry, no
/// module entry, no link.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_dry_run_plans_and_leaves_nothing() {
    let registry = registry().await;
    let fixture = Fixture::started();
    let before = fixture.state();
    let run = fixture.op(&["install", "@acme/crm@^1", "--dry-run"], &registry_env(&registry));
    let value = run.json();
    assert_eq!(run.code, Some(0), "{}\n{}", run.stdout, run.stderr);
    assert_eq!(value["operation"], Value::Null, "{value}");
    let npm = &value["plan"]["npm"];
    let integrity = npm["packages"][0]["integrity"].as_str().unwrap_or_default().to_string();
    assert!(integrity.starts_with("sha512-"), "{value}");
    assert_eq!(
        npm["packages"],
        json!([{"package": "crm", "npm": "@acme/crm", "version": "1.1.0", "integrity": integrity, "range": "^1", "reason": "asked"}]),
        "{value}"
    );
    assert_eq!(npm["added"], json!([["@acme/crm", "1.1.0"], ["debug", "4.0.0"], ["ms", "2.1.0"], ["nanoid", "5.0.0"]]), "{value}");
    assert_eq!(npm["removed"], json!([]), "{value}");
    assert_eq!(value["plan"]["up"], json!([["crm", "0001_init"], ["crm", "0002_note"]]), "{value}");
    assert!(!value.to_string().contains("resolved"), "the plan has no URL of a tarball: {value}");
    assert!(!value.to_string().contains("127.0.0.1"), "{value}");
    assert_eq!(fixture.state(), before, "a dry run writes nothing");
    assert_eq!(fixture.tree(), (Vec::new(), Vec::new(), Vec::new()), "the trim leaves no entry that the lock does not name");
    assert!(package_row(fixture.data(), "crm").is_empty());
}

// ---- N2 ----

/// N2: an install from npm by its tag records the row, the lock and the files; the next start serves the route that
/// imports a dependency.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_install_records_the_package_and_its_lock() {
    let registry = registry().await;
    let fixture = Fixture::started();
    let value = fixture.op(&["install", "@acme/crm"], &registry_env(&registry)).done();
    assert_eq!(value["plan"]["npm"]["packages"][0]["range"], "^1.1.0", "a tag is stored as a range of its version: {value}");

    let rows = package_row(fixture.data(), "crm");
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0][..4], ["crm", "js", "operator", "1.1.0"]);
    let source: Value = serde_json::from_str(&rows[0][4]).unwrap();
    assert_eq!(source["npm"], "@acme/crm");
    assert_eq!(source["range"], "^1.1.0");
    assert!(source["integrity"].as_str().unwrap().starts_with("sha512-"), "{source}");
    assert_eq!(lock(fixture.data()), ["@acme/crm@1.1.0", "debug@4.0.0", "ms@2.1.0", "nanoid@5.0.0"]);
    let roots = strings(&database(fixture.data()), "SELECT name FROM _package_lock WHERE package IS NOT NULL", []);
    assert_eq!(roots, [vec!["@acme/crm".to_string()]]);
    assert_eq!(columns(fixture.data(), "crm_deals"), ["_seq", "_version", "id", "note", "title"]);
    let ledger = strings(&database(fixture.data()), "SELECT name FROM _migrations WHERE package = 'crm' ORDER BY name", []);
    assert_eq!(ledger, [vec!["0001_init.sql".to_string()], vec!["0002_note.sql".to_string()]]);

    let (store, modules, sources) = fixture.tree();
    assert_eq!(store.len(), 4, "one store entry for each lock row: {store:?}");
    assert_eq!(modules.len(), 4, "one module entry for each lock row: {modules:?}");
    assert_eq!(sources, [PathBuf::from("sources/crm/1.1.0")]);
    assert!(fixture.data().join("packages/sources/crm/1.1.0/manifest.ts").is_file());
    assert!(
        !fixture.data().join("packages/ops").read_dir().is_ok_and(|mut entries| entries.next().is_some()),
        "the build output is removed"
    );

    let server = start_app(&fixture.app(), fixture.data());
    let answer = ureq::get(&format!("{}/api/crm/hello", server.url)).call().unwrap().into_string().unwrap();
    assert_eq!(answer, "crm debug-4.0.0+ms-2.1.0 nanoid-5.0.0");
}

/// N2b (plan 9-1, Task 9): `ferrobase build --data` fills the store as a start does. After the install, the store, the
/// module tree and the sources are gone (a restore to a new machine); the build fetches each tarball that the lock names
/// from the registry of its `--set` (the environment of the process is not read), makes the tree again, and builds the
/// set with `crm`. The lock does not change.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_build_of_data_fills_the_store() {
    let registry = registry().await;
    let fixture = Fixture::started();
    fixture.op(&["install", "@acme/crm"], &registry_env(&registry)).done();
    let rows = lock(fixture.data());
    make_writable_for_tests(fixture.data()).unwrap();
    for name in ["store", "modules", "sources"] {
        std::fs::remove_dir_all(fixture.data().join("packages").join(name)).unwrap();
    }
    let out = private_dir();
    let (registry_set, cidr_set) = (format!("packages.npmRegistry={}", registry.url()), "fetch.allowCidr=127.0.0.0/8".to_string());
    let mut command = ferrobase(&["build", "--app", fixture.app().to_str().unwrap(), "--data", fixture.data().to_str().unwrap()]);
    command.args(["--out", out.path().to_str().unwrap(), "--json", "--set", &registry_set, "--set", &cidr_set]);
    let run = Run::of(&mut command);
    assert_eq!(run.code, Some(0), "{}\nstderr: {}", run.stdout, run.stderr);
    let (store, modules, sources) = fixture.tree();
    assert_eq!((store.len(), modules.len()), (4, 4), "the store and the tree of the lock: {store:?} {modules:?}");
    assert_eq!(sources, [PathBuf::from("sources/crm/1.1.0")]);
    assert_eq!(lock(fixture.data()), rows, "the lock is unchanged");
    let packages = &run.json()["server"]["packages"];
    assert!(packages.as_array().is_some_and(|list| list.iter().any(|entry| entry["name"] == "crm")), "{packages}");
    // The inputs of the build name each row of the lock, the dependencies of crm included (Task 9 fix round 2).
    let locked: Vec<String> = run.json()["inputs"]["npmLock"]
        .as_array()
        .map(|list| {
            list.iter()
                .map(|entry| format!("{}@{}", entry["name"].as_str().unwrap_or(""), entry["version"].as_str().unwrap_or("")))
                .collect()
        })
        .unwrap_or_default();
    assert_eq!(locked, rows, "the inputs hold the lock rows");
}

// ---- N3 ----

/// N3: a version that needs a missing peer installs the peer from its `peerSources`; the peer asks a capability, so the
/// command needs its grant. A refusal writes nothing and leaves no entry in the store.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_missing_peer_is_installed_with_its_grants() {
    let registry = registry().await;
    let fixture = Fixture::started();
    let env = registry_env(&registry);
    let before = fixture.state();
    let refused = fixture.op(&["install", "@acme/crm@2"], &env).refused("grant_missing");
    assert!(refused["details"][0].as_str().unwrap().starts_with("calendar:fetch"), "{refused}");
    assert_eq!(fixture.state(), before);
    assert_eq!(fixture.tree(), (Vec::new(), Vec::new(), Vec::new()), "the refusal ended with the trim");

    let value = fixture.op(&["install", "@acme/crm@2", "--grant", "calendar:fetch"], &env).done();
    let reasons: Vec<(&str, &str)> = value["plan"]["npm"]["packages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|each| (each["package"].as_str().unwrap(), each["reason"].as_str().unwrap()))
        .collect();
    assert_eq!(reasons, [("calendar", "peer of crm"), ("crm", "asked")], "{value}");
    assert_eq!(package_row(fixture.data(), "calendar")[0][3], "2.0.0");
    assert_eq!(package_row(fixture.data(), "crm")[0][3], "2.0.0");
    let grants = strings(&database(fixture.data()), "SELECT grants FROM _packages WHERE name = 'calendar'", []);
    assert_eq!(grants[0][0], r#"{"fetch":["127.0.0.1"],"sql":false,"listen":[]}"#, "the stored grant");

    // F24: a later install keeps the grants that calendar has stored (it is not asked again, and not reset).
    fixture.op(&["install", "@acme/todo@^1"], &env).done();
    let after =
        strings(&database(fixture.data()), "SELECT name, grants FROM _packages WHERE name IN ('calendar', 'crm') ORDER BY name", []);
    assert_eq!(after[0], ["calendar".to_string(), grants[0][0].clone()], "{after:?}");
    assert_eq!(after[1][0], "crm");
}

// ---- N4 ----

/// N4: `upgrade crm` takes the stored range; `upgrade crm@<req>` stores the new range; a downgrade needs an exact version.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_upgrade_and_a_downgrade_follow_the_stored_range() {
    let registry = registry().await;
    let fixture = Fixture::started();
    let env = registry_env(&registry);
    fixture.op(&["install", "@acme/crm@1.0.0"], &env).done();
    assert_eq!(lock(fixture.data()), ["@acme/crm@1.0.0", "debug@4.0.0", "ms@2.1.0"]);

    let before = fixture.state();
    fixture.op(&["upgrade", "crm"], &env).refused("not_an_upgrade");
    assert_eq!(fixture.state(), before, "the stored range 1.0.0 picks the installed version");

    let value = fixture.op(&["upgrade", "crm@^1"], &env).done();
    assert_eq!(value["plan"]["up"], json!([["crm", "0002_note"]]), "{value}");
    let source: Value = serde_json::from_str(&package_row(fixture.data(), "crm")[0][4]).unwrap();
    assert_eq!(source["range"], "^1");
    assert_eq!(lock(fixture.data()), ["@acme/crm@1.1.0", "debug@4.0.0", "ms@2.1.0", "nanoid@5.0.0"]);

    let before = fixture.state();
    fixture.op(&["downgrade", "crm"], &env).refused("npm_version_needed");
    fixture.op(&["downgrade", "crm@^1.0"], &env).refused("npm_version_needed");
    assert_eq!(fixture.state(), before);

    let value = fixture.op(&["downgrade", "crm@1.0.0"], &env).done();
    assert_eq!(value["plan"]["down"], json!([["crm", "0002_note"]]), "{value}");
    assert_eq!(package_row(fixture.data(), "crm")[0][3], "1.0.0");
    let source: Value = serde_json::from_str(&package_row(fixture.data(), "crm")[0][4]).unwrap();
    assert_eq!(source["range"], "=1.0.0");
    assert_eq!(lock(fixture.data()), ["@acme/crm@1.0.0", "debug@4.0.0", "ms@2.1.0"], "the dependency of 1.1.0 only is gone");
    assert_eq!(columns(fixture.data(), "crm_deals"), ["_seq", "_version", "id", "title"]);
    assert_eq!(fixture.tree().0.len(), 3, "the store holds the entries of the lock only");

    // An upgrade to a range that needs a missing peer installs the peer, and stores the range.
    let value = fixture.op(&["upgrade", "crm@^2", "--grant-all"], &env).done();
    let reasons: Vec<(&str, &str)> = value["plan"]["npm"]["packages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|each| (each["package"].as_str().unwrap(), each["reason"].as_str().unwrap()))
        .collect();
    assert_eq!(reasons, [("calendar", "peer of crm"), ("crm", "asked")], "{value}");
    assert_eq!(package_row(fixture.data(), "calendar")[0][3], "2.0.0");
    let source: Value = serde_json::from_str(&package_row(fixture.data(), "crm")[0][4]).unwrap();
    assert_eq!((package_row(fixture.data(), "crm")[0][3].as_str(), source["range"].as_str()), ("2.0.0", Some("^2")));
}

// ---- N5 ----

/// N5: a request with no solution is refused with the text of the solver; nothing changes, and the trim removes the
/// tarball that the solver fetched for its manifest.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn no_solution_leaves_nothing_changed() {
    let registry = registry().await;
    let fixture = Fixture::started();
    let env = registry_env(&registry);
    fixture.op(&["install", "@acme/calendar@2", "--grant", "calendar:fetch"], &env).done();
    fixture.op(&["downgrade", "calendar@1.0.0"], &env).done();
    let before = fixture.state();
    let tree = fixture.tree();
    assert_eq!(tree.0.len(), 1);
    let backups = || count_files(&fixture.data().join("backups"));
    let backups_before = backups();
    // calendar =1.0.0 is installed and not named, so crm 2 (which needs calendar ^2) has no solution.
    let refused = fixture.op(&["install", "@acme/crm@2"], &env).refused("no_solution");
    let text = refused["message"].as_str().unwrap();
    assert!(text.contains("crm") && text.contains("^2") && text.contains("=1.0.0"), "{refused}");
    assert_eq!(fixture.state(), before, "a refusal writes nothing");
    assert_eq!(fixture.tree(), tree, "the manifest of crm that the solver fetched is trimmed");
    assert_eq!(backups(), backups_before, "a refusal takes no backup");

    // F13: naming calendar in the same request makes a solution; so does the upgrade of calendar first.
    fixture.op(&["upgrade", "calendar@^2", "--grant", "calendar:fetch"], &env).done();
    // The positive twin: an operation that runs does take a backup, so the counts above are not blind to one.
    assert!(backups() > backups_before, "the backup of the upgrade is a file below <data>/backups");
    let after_upgrade = backups();
    fixture.op(&["install", "@acme/crm@^2"], &env).done();
    assert_eq!(package_row(fixture.data(), "crm")[0][3], "2.0.0");
    assert!(backups() > after_upgrade, "the backup of the install is a file below <data>/backups");
}

// ---- N6 ----

fn hostile_registry_packages() -> Vec<FakePackage> {
    let entry = raw_tgz(&[RawEntry::File(b"package/../escape.txt".to_vec(), b"x".to_vec())]);
    let escape = FakeVersion {
        version: "1.0.0".to_string(),
        files: vec![package_json("@acme/escape", "1.0.0")],
        integrity_override: Some(Integrity::of_bytes(&entry).to_sri()),
        tarball_override: Some(entry),
        ..FakeVersion::default()
    };
    let noint = FakeVersion {
        version: "1.0.0".to_string(),
        files: vec![package_json("@acme/noint", "1.0.0"), file("manifest.ts", &manifest_ts("noint", "1.0.0", "", ""))],
        integrity_override: Some(String::new()),
        ..FakeVersion::default()
    };
    // Only a sha1 value (the weak form that a registry may still give): as good as none.
    let weak = FakeVersion {
        version: "1.0.0".to_string(),
        files: vec![package_json("@acme/weak", "1.0.0"), file("manifest.ts", &manifest_ts("weak", "1.0.0", "", ""))],
        integrity_override: Some("sha1-2jmj7l5rSw0yVb/vlWAYkK/YBwk=".to_string()),
        ..FakeVersion::default()
    };
    vec![
        package("@acme/escape", vec![escape], "1.0.0"),
        package("@acme/noint", vec![noint], "1.0.0"),
        package("@acme/weak", vec![weak], "1.0.0"),
    ]
}

/// N6: hostile bytes are refused with the codes of the npm layer, and nothing stays: a manifest tarball that is not the
/// bytes of its integrity, an entry that leaves the package, a version with no integrity, and a dependency that is changed
/// after the plan (the fetch step fails, the row of the operation says `failed`, and the trim runs).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn hostile_bytes_are_refused_and_leave_nothing() {
    let registry = registry().await;
    for hostile in hostile_registry_packages() {
        registry.publish(hostile);
    }
    let fixture = Fixture::started();
    let env = registry_env(&registry);
    let before = fixture.state();

    registry.replace_tarball("@acme/todo", "1.0.0", b"not the bytes of the integrity".to_vec());
    fixture.op(&["install", "@acme/todo"], &env).refused("npm_integrity_mismatch");
    fixture.op(&["install", "@acme/escape"], &env).refused("tarball_entry");
    fixture.op(&["install", "@acme/noint"], &env).refused("npm_integrity_missing");
    fixture.op(&["install", "@acme/weak"], &env).refused("npm_integrity_missing");
    assert_eq!(fixture.state(), before);
    assert_eq!(fixture.tree(), (Vec::new(), Vec::new(), Vec::new()), "no store entry, no module entry, and `store/tmp` is empty");
    let outside = fixture.data().parent().unwrap();
    assert!(!outside.join("escape.txt").exists() && !fixture.data().join("packages/escape.txt").exists(), "no file outside the package");

    // A dependency whose bytes change after its packument: the plan reads only the packuments and the manifests of the
    // asked packages, so the failure comes in the fetch step, after the record of the operation.
    registry.replace_tarball("debug", "4.0.0", b"changed after the plan".to_vec());
    let run = fixture.op(&["install", "@acme/crm@1.0.0"], &env);
    let value = run.json();
    assert_eq!((run.code, value["state"].as_str()), (Some(1), Some("failed")), "{}\n{}", run.stdout, run.stderr);
    assert_eq!(value["error"]["code"], "npm_integrity_mismatch", "{value}");
    assert!(value["error"]["message"].as_str().unwrap().contains("debug@4.0.0"), "the package is named: {value}");
    assert_eq!(value["error"]["step"], "fetch", "{value}");
    assert!(package_row(fixture.data(), "crm").is_empty());
    assert!(lock(fixture.data()).is_empty());
    assert_eq!(fixture.tree(), (Vec::new(), Vec::new(), Vec::new()), "the trim ran after the failure");
}

// ---- N6b ----

/// F25: an operation that fails after its build leaves the module tree as the last good state had it, and the trim
/// makes the tree of the lock again when an entry of it is damaged.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_failed_install_leaves_the_last_good_tree() {
    let registry = registry().await;
    let fixture = Fixture::started();
    let env = registry_env(&registry);
    fixture.op(&["install", "@acme/todo"], &env).done();
    let tree = fixture.module_tree();
    let rows = lock(fixture.data());
    assert_eq!(rows, ["@acme/todo@1.0.0", "debug@4.0.0", "ms@2.1.0"]);

    let mut failing = env.clone();
    failing.push(("FERROBASE_TEST_OP_FAULT", "migrate".to_string()));
    let run = fixture.op(&["install", "@acme/crm@1"], &failing);
    assert_eq!(run.json()["state"], "failed", "{}\n{}", run.stdout, run.stderr);
    assert_eq!(fixture.module_tree(), tree, "the entries of crm and nanoid went with the failure");
    assert_eq!(lock(fixture.data()), rows);
    assert_eq!(fixture.tree().0.len(), 3);

    // A damaged entry (a leftover of a crash) comes back with the next operation that ends: here a refusal.
    std::fs::remove_dir_all(fixture.data().join("packages/modules/ms@2.1.0")).unwrap();
    assert_ne!(fixture.module_tree(), tree);
    fixture.op(&["install", "@acme/crm@2"], &env).refused("grant_missing");
    assert_eq!(fixture.module_tree(), tree, "the trim made the tree of the lock again");
}

/// F5: a record that cannot be written, and an end that cannot be written, still end with the trim.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_trim_runs_when_the_record_fails() {
    let registry = registry().await;
    let fixture = Fixture::started();
    let env = registry_env(&registry);
    for fault in ["begin", "end"] {
        let mut failing = env.clone();
        failing.push(("FERROBASE_TEST_OP_FAULT", fault.to_string()));
        let run = fixture.op(&["install", "@acme/todo"], &failing);
        assert_ne!(run.code, Some(0), "{fault}: {}\n{}", run.stdout, run.stderr);
        let (store, _, sources) = fixture.tree();
        if fault == "begin" {
            assert_eq!((store, sources), (Vec::new(), Vec::new()), "begin: the manifest of the plan is trimmed");
        } else {
            // The operation committed before its end could not be written: its tree stands, and the trim kept it.
            assert_eq!(lock(fixture.data()), ["@acme/todo@1.0.0", "debug@4.0.0", "ms@2.1.0"]);
            assert_eq!(store.len(), 3);
        }
    }
}

/// F11: an operation that ends before anything is written leaves the live entry of a root as it was.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_refusal_leaves_the_live_entries() {
    let registry = registry().await;
    let fixture = Fixture::started();
    let env = registry_env(&registry);
    fixture.op(&["install", "@acme/crm@1.0.0"], &env).done();
    let tree = fixture.module_tree();
    fixture.op(&["upgrade", "crm"], &env).refused("not_an_upgrade");
    assert_eq!(fixture.module_tree(), tree);
}

/// F9: a link of `sources/` that someone points outside the module tree is not followed: the load refuses it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_source_link_outside_the_tree_is_refused() {
    let registry = registry().await;
    let fixture = Fixture::started();
    let env = registry_env(&registry);
    fixture.op(&["install", "@acme/todo"], &env).done();
    let outside = private_dir();
    std::fs::write(outside.path().join("manifest.ts"), manifest_ts("todo", "1.0.0", "", "")).unwrap();
    let link = fixture.data().join("packages/sources/todo/1.0.0");
    std::fs::remove_file(&link).unwrap();
    std::os::unix::fs::symlink(outside.path(), &link).unwrap();
    let run = fixture.op(&["install", "@acme/calendar@2", "--grant", "calendar:fetch"], &env);
    let value = run.json();
    assert_eq!(run.code, Some(1), "{}\n{}", run.stdout, run.stderr);
    assert!(value.to_string().contains("package_source_gone") && value.to_string().contains("leaves the module tree"), "{value}");
}

// ---- N7 ----

/// N7: an uninstall keeps the dependencies that another package uses, and removes the rest from the lock, the store and the
/// tree; a package that a staying package needs as a peer is refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_uninstall_keeps_the_shared_dependencies() {
    let registry = registry().await;
    let fixture = Fixture::started();
    let env = registry_env(&registry);
    fixture.op(&["install", "@acme/todo"], &env).done();
    let tarballs = |registry: &FakeRegistry, name: &str| {
        registry.requests().iter().filter(|request| request.path.starts_with(&format!("/-/t/{name}/"))).count()
    };
    let (debug_before, ms_before) = (tarballs(&registry, "debug"), tarballs(&registry, "ms"));
    assert_eq!((debug_before, ms_before), (1, 1));
    fixture.op(&["install", "@acme/crm@1"], &env).done();
    assert_eq!(
        (tarballs(&registry, "debug"), tarballs(&registry, "ms")),
        (debug_before, ms_before),
        "the store has debug and ms: the second install does not fetch them again"
    );
    assert_eq!(lock(fixture.data()), ["@acme/crm@1.1.0", "@acme/todo@1.0.0", "debug@4.0.0", "ms@2.1.0", "nanoid@5.0.0"]);
    // One entry of debug and one of ms serve both packages, and their files are the store's files (one inode).
    let packages = fixture.data().join("packages");
    for (entry, file_name) in [("debug@4.0.0/node_modules/debug", "index.js"), ("ms@2.1.0/node_modules/ms", "index.js")] {
        let module_file = packages.join("modules").join(entry).join(file_name);
        let in_store =
            files_named(&packages.join("store/sha512"), file_name).into_iter().filter(|path| inode(path) == inode(&module_file)).count();
        assert_eq!(in_store, 1, "{entry} shares its inode with the store");
    }

    fixture.op(&["uninstall", "crm"], &env).done();
    assert_eq!(lock(fixture.data()), ["@acme/todo@1.0.0", "debug@4.0.0", "ms@2.1.0"], "debug and ms are todo's too");
    let (store, modules, sources) = fixture.tree();
    assert_eq!(store.len(), 3, "{store:?}");
    assert_eq!(modules.len(), 3, "{modules:?}");
    assert_eq!(sources, [PathBuf::from("sources/todo/1.0.0")]);
    assert!(package_row(fixture.data(), "crm").is_empty());
    fixture.op(&["uninstall", "crm"], &env).refused("package_not_installed");
    // After a restart the remaining package loads, with its dependencies in the tree.
    let server = start_app(&fixture.app(), fixture.data());
    let answer = ureq::get(&format!("{}/api/todo/hello", server.url)).call().unwrap().into_string().unwrap();
    assert_eq!(answer, "todo debug-4.0.0+ms-2.1.0", "todo still serves, with debug and ms from the shared entries");
    drop(server);

    fixture.op(&["install", "@acme/crm@2", "--grant-all"], &env).done();
    let before = fixture.state();
    fixture.op(&["uninstall", "calendar"], &env).refused("package_required_by");
    // The app's own package is refused for its origin (a deploy removes it), before anything asks who needs it.
    fixture.op(&["uninstall", "demo"], &env).refused("package_origin_app");
    assert_eq!(fixture.state(), before);
    fixture.op(&["uninstall", "todo"], &env).done();
    assert!(!lock(fixture.data()).iter().any(|row| row.starts_with("@acme/todo")), "{:?}", lock(fixture.data()));
}

// ---- N8 ----

/// N8: the name of a package is one namespace: an npm package with the name of a package of the app or of the binary is
/// refused; an installed package is not installed again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn names_are_one_namespace() {
    let registry = registry().await;
    // The twin of `demo` cannot have `demo` as a peer.
    let twin = FakeVersion {
        version: "1.0.0".to_string(),
        files: vec![
            package_json("@acme/demo-twin", "1.0.0"),
            file(
                "manifest.ts",
                "import { defineManifest } from '@ferrobase/client/manifest'\n\nexport default defineManifest({\n    name: 'demo',\n    version: '1.0.0',\n    description: 'A package of the npm tests',\n    peerVersions: { ferrobase: '*' },\n})\n",
            ),
        ],
        ..FakeVersion::default()
    };
    registry.publish(package("@acme/demo-twin", vec![twin], "1.0.0"));
    registry.publish(simple("fb-twin", "fbtest", "1.0.0", "", &[]));
    let fixture = Fixture::started();
    let env = registry_env(&registry);
    let before = fixture.state();
    fixture.op(&["install", "@acme/demo-twin"], &env).refused("package_name_taken");
    fixture.op(&["install", "@acme/fb-twin"], &env).refused("package_name_reserved_by_binary");
    assert_eq!(fixture.state(), before);
    assert_eq!(fixture.tree(), (Vec::new(), Vec::new(), Vec::new()));

    // An operator package from a directory has the name too.
    let local = fixture.root.path().join("local-calendar");
    std::fs::create_dir_all(&local).unwrap();
    std::fs::write(local.join("manifest.ts"), manifest_ts("calendar", "1.0.0", "", "")).unwrap();
    fixture.op(&["install", local.to_str().unwrap()], &env).done();
    let before = fixture.state();
    fixture.op(&["install", "@acme/calendar@^2"], &env).refused("package_name_taken");
    assert_eq!(fixture.state(), before);
    assert_eq!(fixture.tree(), (Vec::new(), Vec::new(), Vec::new()));
    fixture.op(&["uninstall", "calendar"], &env).done();

    fixture.op(&["install", "@acme/crm@1"], &env).done();
    let before = fixture.state();
    let requests = registry.requests().len();
    fixture.op(&["install", "@acme/crm@1"], &env).refused("package_installed");
    assert_eq!(registry.requests().len(), requests, "the check of an installed package comes before the registry is read");
    assert_eq!(fixture.state(), before);
}

// ---- N9 ----

/// N9: the token goes to the registry only: the tarballs come from another origin and have no `Authorization`; the token is
/// in no output, no row of the database and no log line.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_token_reaches_only_the_registry() {
    let mut all = libraries();
    all.extend(acme());
    let tarballs = FakeRegistry::start(all.clone()).await;
    let registry =
        FakeRegistry::start(all.into_iter().map(|package| FakePackage { tarball_base: Some(tarballs.url()), ..package }).collect()).await;
    let fixture = Fixture::started();
    let mut env = registry_env(&registry);
    env.push(("FERROBASE_PACKAGES_NPM_TOKEN", "test-token".to_string()));
    let run = fixture.op(&["install", "@acme/crm@1"], &env);
    run.done();
    assert!(!run.stdout.contains("test-token") && !run.stderr.contains("test-token"), "{}\n{}", run.stdout, run.stderr);
    let packuments = registry.requests();
    assert!(!packuments.is_empty() && packuments.iter().all(|request| request.authorized), "{packuments:?}");
    let tarball_requests = tarballs.requests();
    assert!(!tarball_requests.is_empty() && tarball_requests.iter().all(|request| !request.any_authorization), "{tarball_requests:?}");
    let dump = strings(&database(fixture.data()), "SELECT group_concat(plan || coalesce(error, ''), ' ') FROM _package_ops", []);
    assert!(!dump[0][0].contains("test-token"), "{dump:?}");
}

// ---- N10 ----

/// N10: `ferrobase dev` runs no package operation: the CLI shows `operations_need_serve` for an npm install too.
#[test]
fn dev_runs_no_npm_operation() {
    let (dir, app, data) = dev_server::dev_copy();
    let server = dev_server::start_dev(&app, &data, &[]);
    let mut command = ferrobase(&["package", "install", "@acme/crm", "--json"]);
    command.arg("--data").arg(&data);
    Run::of(&mut command).refused("operations_need_serve");
    drop(server);
    drop(dir);
}

// ---- N11 ----

/// N11: the packages of a scope come from the registry of the scope with the token of its host; the other packages come from
/// the default registry and never get that token. A registry that answers 401 is `npm_auth`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_scoped_private_registry_gets_its_token() {
    let public = FakeRegistry::start(libraries()).await;
    let private = FakeRegistry::start_private(acme()).await;
    let fixture = Fixture::started();
    let mut env = vec![
        ("FERROBASE_PACKAGES_NPM_REGISTRY", public.url()),
        ("FERROBASE_PACKAGES_NPM_SCOPES", format!("@acme={}", private.url())),
        ("FERROBASE_FETCH_ALLOW_CIDR", "127.0.0.0/8".to_string()),
    ];
    // No token configured: the private registry answers 401 by itself.
    let before = fixture.state();
    fixture.op(&["install", "@acme/crm@1"], &env).refused("npm_auth");
    assert_eq!(fixture.state(), before);
    assert!(private.requests().iter().all(|request| !request.authorized), "no token was sent");

    env.push(("FERROBASE_PACKAGES_NPM_TOKENS", format!("127.0.0.1:{}=test-token", private.port())));
    let run = fixture.op(&["install", "@acme/crm@1"], &env);
    run.done();
    let dump = strings(&database(fixture.data()), "SELECT group_concat(plan || coalesce(error, ''), ' ') FROM _package_ops", []);
    assert!(
        ![&run.stdout, &run.stderr, &dump[0][0]].iter().any(|text| text.contains("test-token")),
        "the token is in no output, no plan and no log line"
    );
    let private_requests = private.requests().split_off(1);
    assert!(!private_requests.is_empty() && private_requests.iter().all(|request| request.authorized), "{private_requests:?}");
    let public_requests = public.requests();
    assert!(!public_requests.is_empty() && public_requests.iter().all(|request| !request.any_authorization), "{public_requests:?}");

    private.answer("/@acme%2ftodo", 401);
    let before = fixture.state();
    fixture.op(&["install", "@acme/todo"], &env).refused("npm_auth");
    assert_eq!(fixture.state(), before);
}

// ---- N12 ----

/// N12: the forms of a spec (ruling 7): `npm:` is npm for an install and `npm_spec` for the other kinds; a path stays a
/// path; a text with an `@` after its first character is an npm install; a bad name or range has its own code.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_forms_of_a_spec() {
    let registry = registry().await;
    let fixture = Fixture::started();
    let env = registry_env(&registry);
    let before = fixture.state();
    let refusals = [
        (vec!["install", "npm:"], "npm_spec"),
        (vec!["upgrade", "npm:crm"], "npm_spec"),
        (vec!["install", "npm:@acme/crm@file:../x"], "npm_spec_unsupported"),
        (vec!["install", "./@acme/crm"], "package_source_gone"),
        (vec!["install", "Not A Name"], "invalid_spec"),
        (vec!["install", "unknown-package@^1"], "npm_not_found"),
        (vec!["upgrade", "@acme/crm"], "invalid_spec"),
    ];
    for (args, code) in refusals {
        fixture.op(&args, &env).refused(code);
        assert_eq!(fixture.state(), before, "{args:?}");
    }
    // `npm:` and a name with a range give the same install as the scoped form.
    let value = fixture.op(&["install", "npm:@acme/todo@^1", "--dry-run"], &env).json();
    assert_eq!(value["plan"]["npm"]["packages"][0]["npm"], "@acme/todo", "{value}");
    assert_eq!(value["plan"]["npm"]["packages"][0]["range"], "^1", "{value}");
}

// ---- N13 ----

/// N13: a Rust package of the binary that a version needs as a peer is installed with it (the test binary has `fbtest`).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_rust_peer_is_installed_with_its_dependant() {
    let registry = registry().await;
    registry.publish(simple("needsfb", "needsfb", "1.0.0", ", fbtest: '*'", &[]));
    let fixture = Fixture::started();
    let value = fixture.op(&["install", "@acme/needsfb@^1", "--grant-all"], &registry_env(&registry)).done();
    let changes = value["plan"]["changes"].as_array().unwrap();
    let rust = changes.iter().find(|change| change["package"] == "fbtest").unwrap_or_else(|| panic!("{value}"));
    assert_eq!(rust["kind"], "rust", "{value}");
    let grant = value["plan"]["grants"].as_array().unwrap().iter().find(|line| line["package"] == "fbtest");
    assert_eq!(grant.map(|line| line["state"].clone()), Some(json!("binary")), "{value}");
    assert_eq!(package_row(fixture.data(), "fbtest")[0][1], "rust");
    assert_eq!(package_row(fixture.data(), "needsfb")[0][3], "1.0.0");
}

// ---- N14 ----

/// N14: a token stored with `config secret set packages.npmToken` (no server running) reaches the registry of an install.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stored_token_reaches_the_registry() {
    let registry = registry().await;
    let fixture = Fixture::started();
    let mut set = ferrobase(&["config", "secret", "set", "packages.npmToken", "--value-stdin"]);
    set.arg("--data").arg(fixture.data()).arg("--public-url").arg("http://127.0.0.1:1");
    set.stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped());
    let mut child = set.spawn().unwrap();
    std::io::Write::write_all(&mut child.stdin.take().unwrap(), b"test-token\n").unwrap();
    let done = child.wait_with_output().unwrap();
    assert!(done.status.success(), "{}{}", String::from_utf8_lossy(&done.stdout), String::from_utf8_lossy(&done.stderr));
    let run = fixture.op(&["install", "@acme/crm@1"], &registry_env(&registry));
    run.done();
    let packuments = registry.requests();
    assert!(!packuments.is_empty() && packuments.iter().all(|request| request.authorized), "{packuments:?}");
}

// ---- a panic and a crash ----

/// An operation with no server that panics after its build (the module tree of the new set is made) ends with the trim:
/// the tree of the lock comes back.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_panic_after_the_build_ends_with_the_trim() {
    let registry = registry().await;
    let fixture = Fixture::started();
    let env = registry_env(&registry);
    fixture.op(&["install", "@acme/todo"], &env).done();
    let (tree, rows) = (fixture.module_tree(), lock(fixture.data()));
    let mut failing = env.clone();
    failing.push(("FERROBASE_TEST_OP_FAULT", "panic-after-build".to_string()));
    let run = fixture.op(&["install", "@acme/crm@1"], &failing);
    assert_ne!(run.code, Some(0), "{}\n{}", run.stdout, run.stderr);
    assert!(run.stderr.contains("panics after its build"), "{}", run.stderr);
    assert_eq!(lock(fixture.data()), rows);
    assert_eq!(fixture.module_tree(), tree, "the entries of crm and nanoid went with the panic");
    assert_eq!(fixture.tree().0.len(), 3, "the store holds the entries of the lock only");
}

/// A process that dies after the build of its operation leaves a module tree that is not the tree of the lock. The next
/// start of `serve` marks the operation and makes the tree of the lock again, also when the database has no lock row and no
/// npm package; an operation with no server (here a dry run of a local package), `seed`, `migrate down` (a data step: it
/// loads the server code of the set) and `ferrobase dev` make it before they plan or load.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_crash_after_the_build_is_repaired_before_the_next_use() {
    let registry = registry().await;
    let fixture = Fixture::started();
    fixture.with_data_step_package();
    let env = registry_env(&registry);
    let mut killing = env.clone();
    killing.push(("FERROBASE_TEST_OP_FAULT", "kill-in-hold".to_string()));
    let interrupted = || strings(&database(fixture.data()), "SELECT state FROM _package_ops ORDER BY rowid DESC LIMIT 1", []);

    let run = fixture.op(&["install", "@acme/crm@1"], &killing);
    assert_ne!(run.code, Some(0), "{}\n{}", run.stdout, run.stderr);
    assert!(lock(fixture.data()).is_empty());
    assert!(!fixture.module_tree().is_empty(), "the build made the entries of the operation");
    drop(start_app(&fixture.app(), fixture.data()));
    assert_eq!(interrupted(), [vec!["interrupted".to_string()]]);
    assert_eq!(fixture.tree(), (Vec::new(), Vec::new(), Vec::new()), "no lock row: the start left no entry");

    fixture.op(&["install", "@acme/todo"], &env).done();
    let tree = fixture.module_tree();
    let crash = || {
        let run = fixture.op(&["install", "@acme/crm@1"], &killing);
        assert_ne!(run.code, Some(0), "{}\n{}", run.stdout, run.stderr);
        assert_ne!(fixture.module_tree(), tree, "the build of the killed operation changed the tree");
    };

    crash();
    let seeded = fixture.seed();
    assert_eq!(seeded.code, Some(0), "{}\n{}", seeded.stdout, seeded.stderr);
    assert_eq!(fixture.module_tree(), tree, "seed made the tree of the lock before it loaded the app");

    crash();
    let down = fixture.migrate_down();
    assert_eq!(down.code, Some(0), "{}\n{}", down.stdout, down.stderr);
    assert_eq!(fixture.module_tree(), tree, "migrate down made the tree of the lock before it loaded the server code");

    crash();
    let dev = dev_server::start_dev(&fixture.app(), fixture.data(), &[]);
    assert_eq!(fixture.module_tree(), tree, "dev made the tree of the lock before it loaded the app");
    drop(dev);

    // An operation (not a dry run) after a crash: the marks make the tree, and the operation does not make it a second time.
    crash();
    let mut logged = env.clone();
    logged.push(("RUST_LOG", "info".to_string()));
    let run = fixture.op(&["install", "@acme/calendar@^1"], &logged);
    run.done();
    assert_eq!(run.stderr.matches("npm_tree_of_the_lock:").count(), 1, "{}", run.stderr);
    fixture.op(&["uninstall", "calendar"], &env).done();
    assert_eq!(fixture.module_tree(), tree);

    crash();
    let local = Path::new(FIXTURE).join("extra-1.0.0");
    let _ = fixture.op(&["install", local.to_str().unwrap(), "--dry-run"], &env);
    assert_eq!(fixture.module_tree(), tree, "the operation made the tree of the lock before its plan");
    assert_eq!(fixture.tree().0.len(), 3);
    drop(start_app(&fixture.app(), fixture.data()));
    assert_eq!(interrupted(), [vec!["interrupted".to_string()]]);
    assert_eq!(fixture.module_tree(), tree);
}

/// A store entry that a lock row needs is gone: the repair of the tree cannot make its entry, so each command that repairs
/// stops with `package_store_missing` and the hint `ferrobase package fetch` (an operation with no server, its dry run, the
/// marks of a process that died, `seed`, `migrate down`), and writes nothing. Another failure of the repair keeps its own
/// text, with no such hint.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_lost_store_entry_stops_the_repair_with_its_code() {
    let registry = registry().await;
    let fixture = Fixture::started();
    fixture.with_data_step_package();
    let env = registry_env(&registry);
    fixture.op(&["install", "@acme/todo"], &env).done();
    let mut killing = env.clone();
    killing.push(("FERROBASE_TEST_OP_FAULT", "kill-in-hold".to_string()));
    assert_ne!(fixture.op(&["install", "@acme/crm@1"], &killing).code, Some(0));
    fixture.lose_the_store_entry_of("ms");
    let before = fixture.state();
    let stopped = |run: &Run, what: &str| {
        let text = format!("{}{}", run.stdout, run.stderr);
        assert_ne!(run.code, Some(0), "{what}: {text}");
        // The code leads the message, or is the `code` of the JSON of a refusal of an operation.
        let coded = text.contains("package_store_missing: ms@2.1.0")
            || serde_json::from_str::<Value>(&run.stdout).is_ok_and(|value| {
                value["code"] == "package_store_missing" && value["message"].as_str().is_some_and(|text| text.starts_with("ms@2.1.0 "))
            });
        assert!(coded && text.contains("ferrobase package fetch"), "{what}: {text}");
        assert_eq!(fixture.state(), before, "{what} wrote nothing");
    };
    let local = Path::new(FIXTURE).join("extra-1.0.0");
    let dry = fixture.op(&["install", local.to_str().unwrap(), "--dry-run"], &env);
    assert_eq!(dry.json()["code"], "package_store_missing", "{}", dry.stdout);
    stopped(&dry, "a dry run");
    // Not a dry run: the marks of the operation that the kill left come first, and stop before they mark it.
    stopped(&fixture.op(&["install", "@acme/calendar@^1"], &env), "an operation");
    let state = strings(&database(fixture.data()), "SELECT state FROM _package_ops ORDER BY rowid DESC LIMIT 1", []);
    assert_eq!(state, [vec!["running".to_string()]], "the operation is not marked before the tree is made");
    stopped(&fixture.seed(), "seed");
    stopped(&fixture.migrate_down(), "migrate down");

    // Another failure of the repair (a file where the module tree must be) keeps its own text.
    let modules = fixture.data().join("packages/modules");
    std::fs::rename(&modules, fixture.data().join("packages/modules-aside")).unwrap();
    std::fs::write(&modules, b"not a directory").unwrap();
    let run = fixture.op(&["install", local.to_str().unwrap(), "--dry-run"], &env);
    let text = format!("{}{}", run.stdout, run.stderr);
    assert_ne!(run.code, Some(0), "{text}");
    assert!(!text.contains("package_store_missing") && !text.contains("ferrobase package fetch"), "{text}");
}

// ---- local and npm packages in one command ----

/// One command installs a local package and an npm package whose peer is that local package: the solve takes the local
/// package of the command as the source of the peer. The reverse: a local package whose optional peer is an npm package of
/// the same command.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn local_and_npm_packages_of_one_command_are_peers() {
    let registry = registry().await;
    registry.publish(simple("needslocal", "needslocal", "1.0.0", ", localpkg: '^1'", &[]));
    let fixture = Fixture::started();
    let env = registry_env(&registry);
    let local = fixture.root.path().join("localpkg");
    std::fs::create_dir_all(&local).unwrap();
    std::fs::write(local.join("manifest.ts"), manifest_ts("localpkg", "1.0.0", "", "")).unwrap();
    fixture.op(&["install", local.to_str().unwrap(), "@acme/needslocal"], &env).done();
    assert_eq!(package_row(fixture.data(), "localpkg")[0][2..4], ["operator", "1.0.0"]);
    assert_eq!(package_row(fixture.data(), "needslocal")[0][2..4], ["operator", "1.0.0"]);
    assert_eq!(lock(fixture.data()), ["@acme/needslocal@1.0.0"]);

    let optional = fixture.root.path().join("localopt");
    std::fs::create_dir_all(&optional).unwrap();
    std::fs::write(
        optional.join("manifest.ts"),
        manifest_ts("localopt", "1.0.0", ", calendar: '^1'", "    optionalPeers: ['calendar'],\n"),
    )
    .unwrap();
    fixture.op(&["install", optional.to_str().unwrap(), "@acme/calendar"], &env).refused("no_solution");
    fixture.op(&["install", optional.to_str().unwrap(), "@acme/calendar@^1"], &env).done();
    assert_eq!(package_row(fixture.data(), "localopt")[0][3], "1.0.0");
    assert_eq!(package_row(fixture.data(), "calendar")[0][3], "1.0.0");
}

// ---- a bare name ----

/// `install <bare name>` that is not a Rust package of the binary is `package_source_later`; its text names the two npm
/// forms of the name too.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_bare_name_suggests_the_npm_forms() {
    let registry = registry().await;
    let fixture = Fixture::started();
    let refused = fixture.op(&["install", "todo"], &registry_env(&registry)).refused("package_source_later");
    let text = refused["message"].as_str().unwrap();
    assert!(text.contains("`npm:todo`") && text.contains("`todo@latest`"), "{refused}");
    assert!(registry.requests().is_empty(), "a bare name reads no registry");
}

// ---- a republished version ----

/// A module entry that is left from an earlier state (here: the rows of `todo` are gone from the database, its entry is
/// not) is not used for the plan of a `name@version` whose bytes changed in the registry: the scratch makes a fresh entry,
/// so the plan reads the new files (a migration now).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_plan_reads_a_republished_version_from_its_new_bytes() {
    let registry = registry().await;
    let fixture = Fixture::started();
    let env = registry_env(&registry);
    fixture.op(&["install", "@acme/todo"], &env).done();
    let conn = ferrobase_data::connection::open(fixture.data().join("db/data.sqlite")).unwrap();
    conn.execute_batch("DELETE FROM _packages WHERE name = 'todo'; DELETE FROM _package_lock;").unwrap();
    drop(conn);
    let tree = fixture.module_tree();
    assert!(tree.iter().any(|line| line.contains("todo@1.0.0/node_modules/@acme/todo/manifest.ts")), "{tree:#?}");

    let republished = FakeVersion {
        version: "1.0.0".to_string(),
        files: vec![
            package_json("@acme/todo", "1.0.0"),
            file("manifest.ts", &manifest_ts("todo", "1.0.0", "", "")),
            file("schema.ts", DEALS_1),
            file("migrations/0001_init.sql", &INIT.replace("crm_deals", "todo_deals")),
        ],
        ..FakeVersion::default()
    };
    registry.publish(package("@acme/todo", vec![republished], "1.0.0"));
    let value = fixture.op(&["install", "@acme/todo", "--dry-run"], &env).json();
    assert_eq!(value["plan"]["up"], json!([["todo", "0001_init"]]), "{value}");
}

// ---- types of an operator npm peer ----

/// The generated types of a local package whose optional peer the operator installed from npm import the peer's schema
/// from its directory in the module tree (`<data>/packages/modules/...`), not from `<app>/node_modules`, where the operator
/// package has no files: each import, resolved from the owner's lexical `server` directory, names a file.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn types_import_an_operator_npm_peer_from_the_module_tree() {
    let registry = registry().await;
    // A `crm` with a schema and no peer `demo` (the `crm` of `acme()` needs `demo`, which would make a cycle).
    let solo = FakeVersion {
        version: "1.0.0".to_string(),
        files: vec![
            package_json("@acme/crm-solo", "1.0.0"),
            file(
                "manifest.ts",
                "import { defineManifest } from '@ferrobase/client/manifest'\n\nexport default defineManifest({\n    name: 'crm',\n    version: '1.0.0',\n    description: 'A package of the npm tests',\n    peerVersions: { ferrobase: '*' },\n})\n",
            ),
            file("schema.ts", DEALS_1),
            file("migrations/0001_init.sql", INIT),
        ],
        ..FakeVersion::default()
    };
    registry.publish(package("@acme/crm-solo", vec![solo], "1.0.0"));
    let fixture = Fixture::started();
    let demo = fixture.app().join("packages/demo/manifest.ts");
    let original = std::fs::read_to_string(&demo).unwrap();
    let changed =
        original.replace("peerVersions: { ferrobase: '*' },", "peerVersions: { ferrobase: '*', crm: '^1' },\n    optionalPeers: ['crm'],");
    assert_ne!(original, changed);
    std::fs::write(&demo, changed).unwrap();
    fixture.op(&["install", "@acme/crm-solo"], &registry_env(&registry)).done();

    drop(start_app(&fixture.app(), fixture.data()));
    let server = fixture.app().join("packages/demo/server");
    let env = std::fs::read_to_string(server.join("ferrobase-env.d.ts")).unwrap();
    let imports: Vec<&str> = env.lines().filter(|line| line.starts_with("import type ")).collect();
    assert_eq!(imports.len(), 2, "demo and crm: {env}");
    for line in imports {
        let path = line.split('\'').nth(1).unwrap_or_else(|| panic!("no quoted path: {line}"));
        let mut file = server.clone();
        for part in path.split('/') {
            match part {
                "." => {}
                ".." => assert!(file.pop(), "{line}"),
                name => file.push(name),
            }
        }
        file.set_extension("ts");
        assert!(file.is_file(), "{line} names {}, which is not a file", file.display());
    }
}
