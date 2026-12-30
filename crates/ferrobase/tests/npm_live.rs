//! npm packages on a running server and at its start (plan 4g, Task 14): the live operations of an npm package, the
//! refill of the store at a start after a restore, `ferrobase package fetch`, the pins of the app after a move, a stop of
//! `serve` during the fetch, and the one-run mutex of a live dry run. Each test starts a `FakeRegistry` in the test
//! process and runs the real binary on a copy of `tests/fixtures/ops` with `FERROBASE_PACKAGES_NPM_REGISTRY=<the fake>`.
//!
//! The registry serves `@acme/crm` (package `crm`: collection `deals`; a route `/hello` that names its version and imports
//! `debug`; 1.0.0 depends on `debug@^4`, 1.1.0 and 2.0.0 on `debug@^4` and `nanoid@^5`; 2.0.0 needs `calendar: ^2` with
//! `peerSources`), `@acme/calendar` (1.0.0, 2.0.0), `@acme/todo` (on `debug@^4`), `@acme/pinned` (on `uses-react@^1`,
//! whose peer `react@^18` the app pins), `debug` 4.0.0 (on `ms@^2`), `ms` 2.0.0 and 2.1.0, and `nanoid` 5.0.0.
//!
//! Test rules: no sleep, no poll, no time bound, no random input, no fixed port, no network. Data and app directories are
//! `tempdir`s with mode 0700. A test waits on the ready line, a log line, the answer of a command, a `HoldGate` or the exit
//! of a process; `HANG_GUARD` is a failure path only.
use crate::common;

use std::{
    io::{BufRead as _, BufReader, Read as _, Write as _},
    os::unix::fs::PermissionsExt as _,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{Arc, mpsc::Receiver},
};

use common::{Server, copy_dir, exit_output, ferrobase, token_for};
use ferrobase_packages::npm::{
    Integrity, Store,
    fake::{FakePackage, FakeRegistry, FakeRequest, FakeVersion},
    store::make_writable_for_tests,
};
use ferrobase_sync::test_support::{Client, HANG_GUARD};
use serde_json::{Value, json};

const FIXTURE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/ops");
/// The app's copy of `react` (a pin of the app, listed by `git ls-files`).
const PINNED_REACT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/npm/pins/node_modules/react");
const PUBLIC_URL: &str = "http://localhost";

// ---- the packages of the fake registry ----

fn file(path: &str, text: &str) -> (String, Vec<u8>) {
    (path.to_string(), text.as_bytes().to_vec())
}

fn package_json(npm: &str, version: &str) -> (String, Vec<u8>) {
    file("package.json", &format!("{{\"name\":\"{npm}\",\"version\":\"{version}\",\"main\":\"index.js\"}}"))
}

fn pairs(list: &[(&str, &str)]) -> Vec<(String, String)> {
    list.iter().map(|(name, range)| ((*name).to_string(), (*range).to_string())).collect()
}

fn manifest_ts(name: &str, version: &str, peers: &str, more: &str) -> String {
    format!(
        "import {{ defineManifest }} from '@ferrobase/client/manifest'\n\nexport default defineManifest({{\n    name: '{name}',\n    version: '{version}',\n    description: 'A package of the npm tests',\n    peerVersions: {{ ferrobase: '*', demo: '^1'{peers} }},\n{more}}})\n"
    )
}

const DEALS: &str = "import { and, collection, defineSchema, text } from '@ferrobase/client/schema'\n\nexport default defineSchema({\n    deals: collection({\n        fields: { title: text({ required: true }) },\n        rules: { read: () => and(), create: () => and(), update: () => and(), delete: () => and() },\n    }),\n})\n";
const INIT: &str = "-- ferrobase migration, format 1\n-- up\nCREATE TABLE \"crm_deals\" (\n    \"id\" TEXT PRIMARY KEY NOT NULL,\n    \"title\" TEXT NOT NULL,\n    \"_version\" INTEGER NOT NULL DEFAULT 1,\n    \"_seq\" INTEGER NOT NULL DEFAULT 0\n) STRICT;\nCREATE INDEX \"ix_crm_deals:_seq\" ON \"crm_deals\" (\"_seq\");\n-- down\n-- This step loses the data of: crm_deals\nDROP TABLE \"crm_deals\";\n";

/// The settings and the client part of each version of `@acme/crm`: a help token and the bool of a `hiddenWhen`.
const CRM_CLIENT: &str = "    config: {\n        host: { type: 'string', default: 'crm.acme.test', description: 'The host that the help names' },\n        hideTips: { type: 'bool', default: false, description: 'Hide the tips topic' },\n    },\n    client: { helpTokens: { 'crm-host': { setting: 'host' } } },\n";
/// The help topic of `@acme/crm`.
const CRM_HELP: &str = "---\ntitle: Tips\nsummary: Short tips\nhiddenWhen: pkg.crm.hideTips\n---\nThe deals are on {{crm-host}}.\n";

/// A version of `@acme/crm` with the dependencies `dependencies`; its server route and its client route name the version,
/// and it has a help topic.
fn crm_with(version: &str, dependencies: &[(&str, &str)]) -> FakeVersion {
    let (peers, sources) =
        if version == "2.0.0" { (", calendar: '^2'", "    peerSources: { calendar: '@acme/calendar' },\n") } else { ("", "") };
    let more = format!("{sources}{CRM_CLIENT}");
    let page =
        format!("import debug from 'debug'\nexport default function Index() {{ return 'MARKER_CRM_INDEX_{version} ' + debug.tag }}\n");
    let route = if dependencies.iter().any(|(name, _)| *name == "nanoid") {
        format!(
            "import {{ routes }} from 'ferrobase:server'\nimport debug from 'debug'\nimport {{ id }} from 'nanoid'\nroutes.get('/hello', async () => new Response(`crm {version} ${{debug.tag}} ${{id}}`), {{ public: true }})\n"
        )
    } else {
        format!(
            "import {{ routes }} from 'ferrobase:server'\nimport debug from 'debug'\nroutes.get('/hello', async () => new Response(`crm {version} ${{debug.tag}}`), {{ public: true }})\n"
        )
    };
    let files = vec![
        package_json("@acme/crm", version),
        file("manifest.ts", &manifest_ts("crm", version, peers, &more)),
        file("schema.ts", DEALS),
        file("migrations/0001_init.sql", INIT),
        file("server/index.ts", &route),
        file("routes/index.tsx", &page),
        file("help/tips.md", CRM_HELP),
    ];
    FakeVersion { version: version.to_string(), files, dependencies: pairs(dependencies), ..FakeVersion::default() }
}

fn crm_version(version: &str) -> FakeVersion {
    if version == "1.0.0" { crm_with(version, &[("debug", "^4")]) } else { crm_with(version, &[("debug", "^4"), ("nanoid", "^5")]) }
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

/// A package `@acme/<slug>` (package `<slug>`) whose route `/hello` answers `<slug> <tag>` of its one dependency.
fn routed(slug: &str, dependency: &str) -> FakePackage {
    let npm = format!("@acme/{slug}");
    let route = format!(
        "import {{ routes }} from 'ferrobase:server'\nimport dep from '{dependency}'\nroutes.get('/hello', async () => new Response(`{slug} ${{dep.tag}}`), {{ public: true }})\n"
    );
    let version = FakeVersion {
        version: "1.0.0".to_string(),
        files: vec![package_json(&npm, "1.0.0"), file("manifest.ts", &manifest_ts(slug, "1.0.0", "", "")), file("server/index.ts", &route)],
        dependencies: pairs(&[(dependency, "^4")]),
        ..FakeVersion::default()
    };
    package(&npm, vec![version], "1.0.0")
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
        package(
            "uses-react",
            vec![FakeVersion {
                peer_dependencies: pairs(&[("react", "^18")]),
                ..plain("uses-react", "1.0.0", &[], "export default { tag: 'uses-react-1.0.0' }\n")
            }],
            "1.0.0",
        ),
    ]
}

fn acme() -> Vec<FakePackage> {
    let mut pinned = routed("pinned", "uses-react");
    pinned.versions[0].dependencies = pairs(&[("uses-react", "^1")]);
    vec![
        package("@acme/crm", vec![crm_version("1.0.0"), crm_version("1.1.0"), crm_version("2.0.0")], "1.1.0"),
        package("@acme/calendar", vec![calendar_version("1.0.0"), calendar_version("2.0.0")], "2.0.0"),
        routed("todo", "debug"),
        pinned,
    ]
}

async fn registry() -> FakeRegistry {
    let mut all = libraries();
    all.extend(acme());
    FakeRegistry::start(all).await
}

fn registry_env(registry: &FakeRegistry) -> Vec<(&'static str, String)> {
    vec![("FERROBASE_PACKAGES_NPM_REGISTRY", registry.url()), ("FERROBASE_FETCH_ALLOW_CIDR", "127.0.0.0/8".to_string())]
}

/// The env of a public registry and of a private registry for the scope `@acme`, with the token of its host.
fn scoped_env(public: &FakeRegistry, private: &FakeRegistry) -> Vec<(&'static str, String)> {
    vec![
        ("FERROBASE_PACKAGES_NPM_REGISTRY", public.url()),
        ("FERROBASE_PACKAGES_NPM_SCOPES", format!("@acme={}", private.url())),
        ("FERROBASE_PACKAGES_NPM_TOKENS", format!("127.0.0.1:{}=test-token", private.port())),
        ("FERROBASE_FETCH_ALLOW_CIDR", "127.0.0.0/8".to_string()),
    ]
}

/// The paths of the tarball requests of `requests`.
fn tarball_paths(requests: &[FakeRequest]) -> Vec<String> {
    requests.iter().filter(|request| request.path.starts_with("/-/t/")).map(|request| request.path.clone()).collect()
}

// ---- the harness ----

/// A copy of the fixture (the app and the operator directories) and an empty data directory.
struct Fixture {
    root: tempfile::TempDir,
    data: tempfile::TempDir,
    app: PathBuf,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        // The store holds read-only entries; the directory must be removable.
        let _ = make_writable_for_tests(self.data.path());
    }
}

impl Fixture {
    fn new() -> Fixture {
        let root = ferrobase_testlog::private_tempdir();
        copy_dir(Path::new(FIXTURE), root.path());
        let modules = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../example/node_modules").canonicalize().unwrap();
        std::os::unix::fs::symlink(modules, root.path().join("app/node_modules")).unwrap();
        let app = root.path().join("app");
        Fixture { root, data: ferrobase_testlog::private_tempdir(), app }
    }

    /// The fixture with an app that pins `react`: its `package.json` names it, and its `node_modules` holds its own copy
    /// (each other entry is a link to the entry of the example app).
    fn pinned() -> Fixture {
        let root = ferrobase_testlog::private_tempdir();
        copy_dir(Path::new(FIXTURE), root.path());
        let app = root.path().join("app");
        let modules = app.join("node_modules");
        std::fs::create_dir(&modules).unwrap();
        let example = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../example/node_modules").canonicalize().unwrap();
        for entry in std::fs::read_dir(&example).unwrap() {
            let name = entry.unwrap().file_name();
            if name != "react" {
                std::os::unix::fs::symlink(example.join(&name), modules.join(&name)).unwrap();
            }
        }
        std::fs::create_dir(modules.join("react")).unwrap();
        copy_dir(Path::new(PINNED_REACT), &modules.join("react"));
        // The app's copy of `react` is a pin and no real React: the web build runs with no React Compiler.
        let package =
            "{\"name\":\"ops-app\",\"private\":true,\"dependencies\":{\"react\":\"^18.0.0\"},\"ferrobase\":{\"reactCompiler\":false}}\n";
        std::fs::write(app.join("package.json"), package).unwrap();
        Fixture { root, data: ferrobase_testlog::private_tempdir(), app }
    }

    fn data(&self) -> &Path {
        self.data.path()
    }

    /// `ferrobase package <args> --app <app> --data <data> --json`, with `env` in the environment of the child.
    fn op(&self, args: &[&str], env: &[(&str, String)]) -> Run {
        let mut command = ferrobase(&["package"]);
        command.args(args).arg("--app").arg(&self.app).arg("--data").arg(self.data()).arg("--json");
        for (key, value) in env {
            command.env(key, value);
        }
        Run::of(&mut command)
    }

    /// [`Fixture::op`] through the server, on a blocking thread (the test keeps sockets open meanwhile).
    async fn op_async(self: &Arc<Self>, args: &[&str]) -> Run {
        let (fixture, args) = (self.clone(), args.iter().map(ToString::to_string).collect::<Vec<_>>());
        ferrobase_log::spawn_blocking(move || fixture.op(&args.iter().map(String::as_str).collect::<Vec<_>>(), &[])).await.unwrap()
    }

    /// The command `ferrobase serve` of this fixture with `env`.
    fn serve_command(&self, env: &[(&str, String)]) -> Command {
        let mut command = ferrobase(&["serve", "--app", self.app.to_str().unwrap(), "--data", self.data().to_str().unwrap()]);
        command.args(["--port", "0", "--public-url", PUBLIC_URL, "--test-held-limits"]).env("RUST_LOG", "info");
        for (key, value) in env {
            command.env(key, value);
        }
        command
    }

    /// Starts `ferrobase serve` with `env` and waits for its ready line.
    fn serve(&self, env: &[(&str, String)]) -> Serving {
        Serving::start(self.serve_command(env))
    }

    /// A start of `serve` with `env` that must stop before its ready line.
    fn refused_start(&self, env: &[(&str, String)]) -> Run {
        let output = exit_output(&mut self.serve_command(env));
        Run {
            code: output.status.code(),
            stdout: String::from_utf8(output.stdout).unwrap(),
            stderr: String::from_utf8(output.stderr).unwrap(),
        }
    }

    /// Deletes the store, the module tree and the links of `sources/`: what a restore to a new machine leaves (the
    /// database with its lock rows, and no store).
    fn lose_the_store(&self, also: &[&str]) {
        make_writable_for_tests(self.data()).unwrap();
        for name in ["store"].iter().chain(also) {
            std::fs::remove_dir_all(self.data().join("packages").join(name)).unwrap();
        }
    }

    /// The paths below `store/sha512` (each entry) and `store/tmp`.
    fn store_entries(&self) -> Vec<PathBuf> {
        let store = self.data().join("packages/store");
        let mut found = entries_below(&store.join("sha512"), 3);
        found.extend(entries_below(&store.join("tmp"), 1));
        found
    }

    /// Each path of the module tree with its link target (a name `tmp` and the marker are left out).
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

    /// The digest of the database file.
    fn database_digest(&self) -> String {
        let bytes = std::fs::read(self.data().join("db/data.sqlite")).unwrap();
        data_encoding::HEXLOWER.encode(&<sha2::Sha256 as sha2::Digest>::digest(bytes))
    }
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

/// The end of one command.
struct Run {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

impl Run {
    /// The end of `command`, under `HANG_GUARD`.
    fn of(command: &mut Command) -> Run {
        let output = common::guarded_output(command);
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

    /// The code of a refusal (the JSON `{status: error, code}` of the CLI).
    fn refused(&self) -> String {
        let value = self.json();
        assert_eq!((self.code, value["status"].as_str()), (Some(1), Some("error")), "{}\nstderr: {}", self.stdout, self.stderr);
        value["code"].as_str().unwrap_or_default().to_string()
    }
}

/// A `serve` that runs, and the lines of its log. Its drop stops it in order (`SIGTERM`).
struct Serving {
    server: Server,
    lines: Receiver<String>,
    seen: Vec<String>,
}

impl Serving {
    fn start(mut command: Command) -> Serving {
        let mut child = command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
        let stderr = child.stderr.take().unwrap();
        let (sent, lines) = std::sync::mpsc::channel();
        ferrobase_log::spawn_thread(move || {
            for line in BufReader::new(stderr).lines() {
                let Ok(line) = line else { break };
                if sent.send(line).is_err() {
                    break;
                }
            }
        });
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
        let Ok(ready) = serde_json::from_str::<Value>(&line) else {
            let ended = child.wait().unwrap();
            let log: Vec<String> = lines.try_iter().collect();
            panic!("no ready line: {line:?}; the server ended with {ended}: {}", log.join("\n"));
        };
        assert_eq!(ready["event"], "ready", "{ready}");
        let url = ready["url"].as_str().unwrap().to_string();
        Serving { server: Server { child, url }, lines, seen: Vec::new() }
    }

    fn port(&self) -> u16 {
        self.server.port()
    }

    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.server.url)
    }

    /// The next line of the log that `wanted` accepts.
    fn wait_line(&mut self, wanted: impl Fn(&str) -> bool) -> String {
        loop {
            match self.lines.recv_timeout(HANG_GUARD) {
                Ok(line) => {
                    self.seen.push(line.clone());
                    if wanted(&line) {
                        return line;
                    }
                }
                Err(error) => panic!("no wanted line on stderr in {HANG_GUARD:?}: {error}\n{}", self.seen.join("\n")),
            }
        }
    }

    fn signal(&self, signal: nix::sys::signal::Signal) {
        let pid = nix::unistd::Pid::from_raw(i32::try_from(self.server.child.id()).unwrap());
        nix::sys::signal::kill(pid, signal).unwrap();
    }

    /// Waits for the exit of the process, and gives each line of its log.
    fn exit(mut self) -> (std::process::ExitStatus, Vec<String>) {
        let status = common::wait_guarded(&mut self.server.child).unwrap();
        self.seen.extend(self.lines.iter());
        (status, std::mem::take(&mut self.seen))
    }
}

/// The status and the body of a `GET`.
fn get(url: &str) -> (u16, String) {
    let read = |response: ureq::Response| {
        let mut bytes = Vec::new();
        response.into_reader().read_to_end(&mut bytes).unwrap();
        String::from_utf8(bytes).unwrap()
    };
    match ureq::get(url).call() {
        Ok(response) => (response.status(), read(response)),
        Err(ureq::Error::Status(code, response)) => (code, read(response)),
        Err(error) => panic!("{url}: {error}"),
    }
}

fn database(data: &Path) -> rusqlite::Connection {
    ferrobase_data::connection::open_with_flags(data.join("db/data.sqlite"), rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap()
}

fn strings(conn: &rusqlite::Connection, sql: &str, bound: impl rusqlite::Params) -> Vec<Vec<String>> {
    let mut statement = conn.prepare(sql).unwrap();
    let width = statement.column_count();
    statement
        .query_map(bound, |row| {
            (0..width)
                .map(|index| match row.get_ref(index)? {
                    rusqlite::types::ValueRef::Null => Ok(String::new()),
                    rusqlite::types::ValueRef::Integer(int) => Ok(int.to_string()),
                    rusqlite::types::ValueRef::Real(real) => Ok(real.to_string()),
                    rusqlite::types::ValueRef::Text(text) | rusqlite::types::ValueRef::Blob(text) => {
                        Ok(String::from_utf8_lossy(text).into_owned())
                    }
                })
                .collect()
        })
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

/// The `name@version` of each row of the lock.
fn lock(data: &Path) -> Vec<String> {
    strings(&database(data), "SELECT name || '@' || version FROM _package_lock ORDER BY name, version", [])
        .into_iter()
        .map(|row| row[0].clone())
        .collect()
}

/// Each column of each row of the lock.
fn lock_rows(data: &Path) -> Vec<Vec<String>> {
    strings(&database(data), "SELECT * FROM _package_lock ORDER BY name, version", [])
}

/// The (kind, state) of each row of `_package_ops`, newest first, and the error of the newest.
fn ops_rows(data: &Path) -> (Vec<Vec<String>>, Value) {
    let conn = database(data);
    let rows = strings(&conn, "SELECT kind, state FROM _package_ops ORDER BY rowid DESC", []);
    let error = strings(&conn, "SELECT coalesce(error, 'null') FROM _package_ops ORDER BY rowid DESC LIMIT 1", []);
    let error = error.first().map_or(Value::Null, |row| serde_json::from_str(&row[0]).unwrap());
    (rows, error)
}

/// A socket whose `hello` got `ready`.
async fn ready(port: u16, token: &str) -> Client {
    let mut client = Client::connect_raw(port).await;
    client.send(json!({"t": "hello", "protocol": 9, "token": token})).await;
    let answer = client.next().await;
    assert_eq!(answer["t"], "ready", "{answer}");
    client
}

/// The close of `client` is 4005 `generation_changed`.
async fn closed_4005(client: &mut Client) {
    let close = client.read_close().await;
    assert_eq!(close.as_ref().map(|(code, reason)| (*code, reason.as_str())), Some((4005, "generation_changed")), "{close:?}");
}

/// The gate of a test hook of `serve`: one line to `<data>/test-gate.sock` lets the held step go on.
fn open_gate(data: &Path) {
    let mut stream = std::os::unix::net::UnixStream::connect(data.join("test-gate.sock")).unwrap();
    stream.write_all(b"go\n").unwrap();
}

/// The answer of `/api/crm/hello` of the version `version` with 1.1.0's dependencies.
fn crm_answer(version: &str) -> (u16, String) {
    (200, format!("crm {version} debug-4.0.0+ms-2.1.0 nanoid-5.0.0"))
}

// ---- the system path of an automatic upgrade ----

/// `POST operator/_test/system-op` as `ann`: the status and the body, which is the dry run, `{refused}`, the row of the
/// ended operation or an error. `HANG_GUARD` bounds a wait that does not end.
async fn system_op(url: String, token: String, body: Value) -> (u16, Value) {
    ferrobase_log::spawn_blocking(move || {
        let request =
            ureq::post(&url).timeout(HANG_GUARD).set("authorization", &format!("Bearer {token}")).set("content-type", "application/json");
        let response = match request.send_string(&body.to_string()) {
            Ok(response) | Err(ureq::Error::Status(_, response)) => response,
            Err(error) => panic!("the system operation: {error}"),
        };
        (response.status(), serde_json::from_str(&response.into_string().unwrap()).unwrap())
    })
    .await
    .unwrap()
}

const SYSTEM_OP: &str = "/api/ferrobase/v1/operator/_test/system-op";

/// A serve with `crm` 1.0.0 installed with the range `^1`, after which the registry has 1.1.0 and 2.0.0 too.
struct OldCrm {
    registry: FakeRegistry,
    fixture: Arc<Fixture>,
    serving: Serving,
    token: String,
}

impl OldCrm {
    async fn start(env: &[(&'static str, &str)]) -> OldCrm {
        let registry = FakeRegistry::start([libraries(), vec![package("@acme/crm", vec![crm_version("1.0.0")], "1.0.0")]].concat()).await;
        let fixture = Arc::new(Fixture::new());
        let mut all = registry_env(&registry);
        all.extend(env.iter().map(|(name, value)| (*name, (*value).to_string())));
        let serving = fixture.serve(&all);
        let data = fixture.data().to_path_buf();
        let token = ferrobase_log::spawn_blocking(move || token_for(&data, "ann")).await.unwrap();
        fixture.op_async(&["install", "@acme/crm@^1"]).await.done();
        registry.publish(package("@acme/crm", vec![crm_version("1.1.0"), crm_version("2.0.0")], "1.1.0"));
        OldCrm { registry, fixture, serving, token }
    }

    async fn system(&self, body: Value) -> Value {
        let (status, answer) = system_op(self.serving.url(SYSTEM_OP), self.token.clone(), body).await;
        assert_eq!(status, 200, "{answer}");
        answer
    }

    /// The stored version and range of `crm`.
    fn stored(&self) -> (String, String) {
        let rows = strings(&database(self.fixture.data()), "SELECT version, source FROM _packages WHERE name = 'crm'", []);
        let source: Value = serde_json::from_str(&rows[0][1]).unwrap();
        (rows[0][0].clone(), source["range"].as_str().unwrap().to_string())
    }

    /// The (id, kind, actor) of each operation row.
    fn op_rows(&self) -> Vec<Vec<String>> {
        strings(&database(self.fixture.data()), "SELECT id, kind, actor FROM _package_ops ORDER BY rowid", [])
    }
}

fn stored(version: &str, range: &str) -> (String, String) {
    (version.to_string(), range.to_string())
}

/// An exact system upgrade keeps the stored range, so a later upgrade with no version still moves within it; the row of
/// the operation names the actor `system`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_system_upgrade_keeps_the_stored_range() {
    let crm = OldCrm::start(&[]).await;
    assert_eq!(crm.stored(), stored("1.0.0", "^1"));
    let ended = crm.system(json!({"kind": "upgrade", "specs": ["crm@=1.1.0"], "keepRange": true, "expectFrom": {"crm": "1.0.0"}})).await;
    assert_eq!((ended["state"].as_str(), ended["actor"].as_str()), (Some("done"), Some("system")), "{ended}");
    assert_eq!(crm.stored(), stored("1.1.0", "^1"));

    crm.registry.publish(package("@acme/crm", vec![crm_version("1.2.0")], "1.2.0"));
    let dry = crm.fixture.op_async(&["upgrade", "crm", "--dry-run"]).await.json();
    assert_eq!(dry["plan"]["npm"]["packages"][0]["version"], "1.2.0", "{dry}");
}

/// A named package with another version than the caller expects, or with no row, refuses `set_changed` and begins no row.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_changed_installed_version_is_set_changed() {
    let crm = OldCrm::start(&[]).await;
    let before = crm.op_rows();
    for expected in [json!({"crm": "0.9.0"}), json!({"crm": "1.0.0", "calendar": "1.0.0"})] {
        let answer = crm.system(json!({"kind": "upgrade", "specs": ["crm@=1.1.0"], "keepRange": true, "expectFrom": expected})).await;
        assert_eq!(answer["refused"]["code"], "set_changed", "{answer}");
    }
    assert_eq!(crm.op_rows(), before, "no row is begun");
    assert_eq!(crm.stored(), stored("1.0.0", "^1"));
}

/// A dry run of the system path names the plan and writes nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_system_dry_run_names_the_plan() {
    let crm = OldCrm::start(&[]).await;
    let before = crm.op_rows();
    let answer = crm.system(json!({"kind": "upgrade", "specs": ["crm@=1.1.0"], "dryRun": true, "keepRange": true})).await;
    assert_eq!(answer["state"], "planned", "{answer}");
    let planned = &answer["plan"]["npm"]["packages"][0];
    assert_eq!((planned["version"].as_str(), planned["range"].as_str()), (Some("1.1.0"), Some("^1")), "{answer}");
    assert_eq!(crm.op_rows(), before);
}

/// The fault `swap-panic-early-upgrade` fails an upgrade only: the system downgrade that goes back ends `done`, and it
/// keeps the stored range too.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_upgrade_only_fault_spares_the_downgrade() {
    let crm = OldCrm::start(&[("FERROBASE_TEST_OP_FAULT", "swap-panic-early-upgrade")]).await;
    let up = crm.system(json!({"kind": "upgrade", "specs": ["crm@=1.1.0"], "keepRange": true})).await;
    assert_eq!((up["state"].as_str(), up["error"]["code"].as_str()), (Some("done_with_errors"), Some("swap_failed")), "{up}");
    assert_eq!(crm.stored(), stored("1.1.0", "^1"));
    let back = crm.system(json!({"kind": "downgrade", "specs": ["crm@1.0.0"], "keepRange": true, "expectFrom": {"crm": "1.1.0"}})).await;
    assert_eq!(back["state"], "done", "{back}");
    assert_eq!(crm.stored(), stored("1.0.0", "^1"));
}

/// An operation whose end is not written keeps its row `running`: the wait for it ends with an error when its task is
/// over, and does not go on for ever.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_unrecorded_end_ends_the_system_wait() {
    // The install runs on a server with no fault, then a server with the fault takes the upgrade.
    let OldCrm { registry, fixture, serving, token } = OldCrm::start(&[]).await;
    drop(serving);
    let mut env = registry_env(&registry);
    env.push(("FERROBASE_TEST_OP_FAULT", "end".to_string()));
    let mut serving = fixture.serve(&env);
    let body = json!({"kind": "upgrade", "specs": ["crm@=1.1.0"], "keepRange": true});
    let (status, answer) = system_op(serving.url(SYSTEM_OP), token, body).await;
    assert_eq!(status, 500, "{answer}");
    serving.wait_line(|line| line.contains("operation_end_unrecorded"));
}

/// The same for the command through the server, which waits with `package.ops`: it ends with the code.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_unrecorded_end_ends_the_wait_of_the_command() {
    let OldCrm { registry, fixture, serving, .. } = OldCrm::start(&[]).await;
    drop(serving);
    let mut env = registry_env(&registry);
    env.push(("FERROBASE_TEST_OP_FAULT", "end".to_string()));
    let _serving = fixture.serve(&env);
    let run = fixture.op_async(&["upgrade", "crm@^1"]).await;
    // An error of a control op has its code at the start of the message, not in `code`.
    let answer = run.json();
    let message = answer["message"].as_str().unwrap_or_default();
    assert!(run.code == Some(1) && message.starts_with("operation_end_unrecorded: "), "{}\n{}", run.stdout, run.stderr);
}

// ---- L1 ----

/// L1: an npm install on a running server: the client gets 4005, and the route that imports `debug` answers with no
/// restart.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_npm_install_on_a_running_server() {
    let registry = registry().await;
    let fixture = Arc::new(Fixture::new());
    let serving = fixture.serve(&registry_env(&registry));
    let data = fixture.data().to_path_buf();
    let token = ferrobase_log::spawn_blocking(move || token_for(&data, "ann")).await.unwrap();
    let mut client = ready(serving.port(), &token).await;
    assert_eq!(get(&serving.url("/api/crm/hello")).0, 404, "no route of crm before the install");

    let value = fixture.op_async(&["install", "@acme/crm@^1"]).await.done();
    assert_eq!(value["plan"]["npm"]["packages"][0]["version"], "1.1.0", "{value}");
    closed_4005(&mut client).await;
    assert_eq!(get(&serving.url("/api/crm/hello")), crm_answer("1.1.0"));
    assert_eq!(lock(fixture.data()), ["@acme/crm@1.1.0", "debug@4.0.0", "ms@2.1.0", "nanoid@5.0.0"]);
    assert_eq!(fixture.store_entries().len(), 4, "the store holds the entries of the lock only: {:?}", fixture.store_entries());
    // The served build has the client route of the package from the module tree, with no path of the data directory.
    let page = served_crm_route(&serving);
    assert!(page.contains("MARKER_CRM_INDEX_1.1.0") && page.contains("debug-4.0.0"), "{page}");
    assert!(!page.contains(fixture.data().to_str().unwrap()) && !page.contains("packages/modules"), "{page}");
}

/// The text of the chunk of the client route `/crm/index` of the build that `serving` serves: the entry script of `/`
/// names the route chunk.
fn served_crm_route(serving: &Serving) -> String {
    let (status, index) = get(&serving.url("/"));
    assert_eq!(status, 200, "{index}");
    let script = index.split("src=\"").nth(1).and_then(|rest| rest.split('"').next()).unwrap_or_else(|| panic!("no script: {index}"));
    let (status, entry) = get(&serving.url(script));
    assert_eq!(status, 200, "{entry}");
    let at = entry.find("route-crm-").unwrap_or_else(|| panic!("the entry names no chunk of the route of crm"));
    let end = at + entry[at..].find(".js").unwrap_or_else(|| panic!("no end of the chunk name")) + 3;
    let (status, page) = get(&serving.url(&format!("/assets/{}", &entry[at..end])));
    assert_eq!(status, 200, "{page}");
    page
}

/// The client part of an operator package from npm: after the install with no server, the load of the app with the
/// operator rows gives it with its directory in the module tree (the canonical place of its `sources/` link), outside
/// the app, with its routes and help.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_client_part_of_an_operator_npm_package_is_in_the_tree() {
    let registry = registry().await;
    let fixture = Arc::new(Fixture::new());
    // A first start makes the database; the install runs with no server.
    drop(fixture.serve(&registry_env(&registry)));
    fixture.op(&["install", "@acme/crm@^1"], &registry_env(&registry)).done();
    let rows: Vec<ferrobase_data::PackageRow> =
        ferrobase_data::packages::rows_on(&database(fixture.data())).unwrap().into_iter().filter(|row| row.origin == "operator").collect();
    let rust = ferrobase::rust_packages::compiled_in().unwrap();
    let loaded = ferrobase::app::App::load_in(&fixture.app, fixture.data(), &ferrobase::core_package::ManagerRoles::NONE, rust, &rows)
        .await
        .unwrap();
    let packages = loaded.client_packages();
    let crm = packages.iter().find(|package| package.name == "crm").unwrap_or_else(|| panic!("no crm"));
    let tree = fixture.data().join("packages/sources/crm/1.1.0").canonicalize().unwrap();
    assert_eq!(crm.dir, tree);
    assert!(!crm.dir.starts_with(fixture.app.canonicalize().unwrap()), "{}", crm.dir.display());
    assert_eq!((crm.routes.as_deref(), crm.help.as_deref()), (Some("routes"), Some("help")));
}

/// After a live install of a package with routes and help: a `SIGHUP` reload builds, the help values still name the
/// condition and the token of its topic, and `modules/tmp` is empty. Then a dry run that plans the same version, which
/// the registry published again with other bytes, leaves the live entry as it was: its stamp and its dependency links.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_reload_after_a_live_install_keeps_the_client_part() {
    let registry = registry().await;
    let fixture = Arc::new(Fixture::new());
    let mut serving = fixture.serve(&registry_env(&registry));
    let data = fixture.data().to_path_buf();
    let token = ferrobase_log::spawn_blocking(move || token_for(&data, "ann")).await.unwrap();
    fixture.op_async(&["install", "@acme/crm@^1"]).await.done();

    serving.signal(nix::sys::signal::Signal::SIGHUP);
    let line = serving.wait_line(|line| line.contains("reloaded") || line.contains("reload_failed") || line.contains("_changed"));
    assert!(line.contains("reloaded"), "{line}");
    assert!(served_crm_route(&serving).contains("MARKER_CRM_INDEX_1.1.0"));
    let values = ureq::get(&serving.url("/api/packages/help-values"))
        .set("Authorization", &format!("Bearer {token}"))
        .call()
        .unwrap()
        .into_string()
        .unwrap();
    let values: Value = serde_json::from_str(&values).unwrap();
    assert_eq!(values, json!({ "tokens": { "crm-host": "crm.acme.test" }, "conditions": { "pkg.crm.hideTips": false } }));
    let tmp = fixture.data().join("packages/modules/tmp");
    assert!(entries_below(&tmp, 1).is_empty(), "{:?}", entries_below(&tmp, 1));

    let entry = fixture.data().join("packages/modules/@acme+crm@1.1.0");
    let stamp = std::fs::read_to_string(entry.join(".integrity")).unwrap();
    let tree = fixture.module_tree();
    let mut republished = crm_version("1.1.0");
    republished.files.push(file("extra.js", "export const extra = 1\n"));
    registry.publish(package("@acme/crm", vec![crm_version("1.0.0"), republished, crm_version("2.0.0")], "1.1.0"));
    let run = fixture.op_async(&["upgrade", "crm@1.1.0", "--dry-run"]).await;
    // The plan reads the new packument; the lock row of 1.1.0 stays (its range accepts it), and the version is no upgrade.
    assert_eq!(run.refused(), "not_an_upgrade");
    assert_eq!(std::fs::read_to_string(entry.join(".integrity")).unwrap(), stamp, "the stamp of the live entry: {}", run.stdout);
    assert_eq!(fixture.module_tree(), tree, "the live tree: {}", run.stdout);
    assert!(served_crm_route(&serving).contains("MARKER_CRM_INDEX_1.1.0"));
}

// ---- L2 ----

/// L2: an upgrade on a running server moves the tree: the link of the new version is made, the old one is trimmed, and the
/// route of the new version answers.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_upgrade_on_a_running_server_moves_the_tree() {
    let registry = registry().await;
    let fixture = Arc::new(Fixture::new());
    let serving = fixture.serve(&registry_env(&registry));
    fixture.op_async(&["install", "@acme/crm@^1"]).await.done();
    let sources = fixture.data().join("packages/sources/crm");
    assert!(sources.join("1.1.0").exists());

    fixture.op_async(&["upgrade", "crm@^2", "--grant-all"]).await.done();
    assert!(sources.join("2.0.0").join("manifest.ts").is_file(), "the link of 2.0.0 names its package directory");
    assert!(std::fs::symlink_metadata(sources.join("1.1.0")).is_err(), "the link of 1.1.0 is trimmed");
    assert!(!fixture.data().join("packages/modules/@acme+crm@1.1.0").exists(), "the module entry of 1.1.0 is trimmed");
    assert_eq!(get(&serving.url("/api/crm/hello")), crm_answer("2.0.0"));
    assert_eq!(lock(fixture.data()), ["@acme/calendar@2.0.0", "@acme/crm@2.0.0", "debug@4.0.0", "ms@2.1.0", "nanoid@5.0.0"]);
}

// ---- L3 ----

/// L3 (pre-flight F15, F25): a live upgrade whose fetch fails leaves the last good state: the route of 1.1.0 answers, the
/// lock is the one of before, and the module tree is the tree of that lock.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_live_refusal_leaves_the_last_good_state() {
    let registry = registry().await;
    let fixture = Arc::new(Fixture::new());
    let serving = fixture.serve(&registry_env(&registry));
    fixture.op_async(&["install", "@acme/crm@^1"]).await.done();
    let (rows, tree) = (lock_rows(fixture.data()), fixture.module_tree());
    assert!(!rows.is_empty() && !tree.is_empty());

    registry.publish(package("@acme/crm", vec![crm_with("1.2.0", &[("debug", "^4"), ("nanoid", "^5"), ("ms", "^2.2")])], "1.2.0"));
    registry.publish(package("ms", vec![plain("ms", "2.2.0", &[], "export default { tag: 'ms-2.2.0' }\n")], "2.2.0"));
    registry.answer("/-/t/ms/2.2.0.tgz", 500);
    let run = fixture.op_async(&["upgrade", "crm@^1"]).await;
    let value = run.json();
    assert_eq!((run.code, value["state"].as_str()), (Some(1), Some("failed")), "{}\n{}", run.stdout, run.stderr);
    assert_eq!((value["error"]["code"].as_str(), value["error"]["step"].as_str()), (Some("npm_fetch_failed"), Some("fetch")), "{value}");
    assert_eq!(get(&serving.url("/api/crm/hello")), crm_answer("1.1.0"));
    assert_eq!(lock_rows(fixture.data()), rows, "the lock is the one of before");
    assert_eq!(fixture.module_tree(), tree, "each module entry is the tree of that lock");
    assert_eq!(fixture.store_entries().len(), 4, "the store holds the entries of the lock only: {:?}", fixture.store_entries());
}

// ---- L4 ----

/// L4 (Review Focus 5, pre-flight F12): a start after a restore (the lock rows and no store) fetches each tarball that the
/// lock names, makes the tree and serves the package; the lock does not change.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_start_after_a_restore_fetches_the_store() {
    let registry = registry().await;
    let fixture = Arc::new(Fixture::new());
    let env = registry_env(&registry);
    let serving = fixture.serve(&env);
    fixture.op_async(&["install", "@acme/crm"]).await.done();
    drop(serving);
    let rows = lock_rows(fixture.data());
    assert_eq!(rows.len(), 4);
    fixture.lose_the_store(&["modules", "sources"]);

    let before = registry.requests().len();
    let serving = fixture.serve(&env);
    let requests = registry.requests().split_off(before);
    assert_eq!(tarball_paths(&requests).len(), 4, "one fetch for each lock row: {requests:?}");
    assert_eq!(tarball_paths(&requests).len(), requests.len(), "the refill reads no packument: {requests:?}");
    assert_eq!(get(&serving.url("/api/crm/hello")), crm_answer("1.1.0"));
    assert_eq!(lock_rows(fixture.data()), rows, "the lock is unchanged");
    assert_eq!(fixture.store_entries().len(), 4);
}

// ---- L5 ----

/// L5: a refill whose tarball has other bytes than the integrity of its lock row stops the start with
/// `package_store_missing`, before the first write: the database file is the one of before.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_refill_with_other_bytes_stops_the_start() {
    let registry = registry().await;
    let fixture = Arc::new(Fixture::new());
    let env = registry_env(&registry);
    let serving = fixture.serve(&env);
    fixture.op_async(&["install", "@acme/crm"]).await.done();
    drop(serving);
    fixture.lose_the_store(&["modules", "sources"]);
    registry.replace_tarball("debug", "4.0.0", b"other bytes than the integrity".to_vec());
    let digest = fixture.database_digest();

    let run = fixture.refused_start(&env);
    assert_ne!(run.code, Some(0), "{}\n{}", run.stdout, run.stderr);
    for text in ["package_store_missing", "debug@4.0.0", "npm_integrity_mismatch"] {
        assert!(run.stderr.contains(text), "{text}: {}", run.stderr);
    }
    assert_eq!(fixture.database_digest(), digest, "the refill ran before the first write");
    assert!(!fixture.store_entries().iter().any(|path| path.starts_with(fixture.data().join("packages/store/tmp"))));
}

// ---- L6 ----

/// L6: `ferrobase package fetch` fills the store with no server, so the next start reads no registry; beside a running
/// server it is refused with `server_running`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn package_fetch_fills_the_store_offline() {
    let registry = registry().await;
    let fixture = Arc::new(Fixture::new());
    let env = registry_env(&registry);
    let serving = fixture.serve(&env);
    fixture.op_async(&["install", "@acme/crm"]).await.done();
    let mut fetch = ferrobase(&["package", "fetch", "--json"]);
    fetch.arg("--data").arg(fixture.data()).arg("--app").arg(&fixture.app);
    assert_eq!(Run::of(&mut fetch).refused(), "server_running");
    drop(serving);
    fixture.lose_the_store(&["modules", "sources"]);

    let mut fetch = ferrobase(&["package", "fetch", "--json"]);
    fetch.arg("--data").arg(fixture.data()).arg("--app").arg(&fixture.app);
    for (key, value) in &env {
        fetch.env(key, value);
    }
    let run = Run::of(&mut fetch);
    assert_eq!(run.code, Some(0), "{}\n{}", run.stdout, run.stderr);
    assert_eq!(
        run.json()["fetched"],
        json!(["@acme/crm@1.1.0", "debug@4.0.0", "ms@2.1.0", "nanoid@5.0.0"]),
        "{}\n{}",
        run.stdout,
        run.stderr
    );
    assert!(fixture.data().join("packages/sources/crm/1.1.0/manifest.ts").is_file(), "the tree and the links are made too");

    let before = registry.requests();
    let serving = fixture.serve(&env);
    assert_eq!(registry.requests(), before, "the start reads no registry");
    assert_eq!(get(&serving.url("/api/crm/hello")), crm_answer("1.1.0"));
}

/// L6b: the refusals of `ferrobase package fetch` have their own codes: a pin of the app that is gone is
/// `npm_pin_missing`, and a registry that does not answer is `package_store_missing` with the name of each entry.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn package_fetch_refusals() {
    let registry = registry().await;
    let fixture = Fixture::pinned();
    let env = registry_env(&registry);
    let serving = fixture.serve(&env);
    // The fake registry answers on the other workers of this runtime meanwhile.
    tokio::task::block_in_place(|| fixture.op(&["install", "@acme/pinned@^1"], &[])).done();
    drop(serving);
    let fetch = |env: &[(&str, String)]| {
        let mut command = ferrobase(&["package", "fetch", "--json"]);
        command.arg("--data").arg(fixture.data()).arg("--app").arg(&fixture.app);
        for (key, value) in env {
            command.env(key, value);
        }
        tokio::task::block_in_place(|| Run::of(&mut command))
    };

    let react = fixture.app.join("node_modules/react");
    std::fs::remove_dir_all(&react).unwrap();
    let run = fetch(&env);
    assert_eq!(run.refused(), "npm_pin_missing", "{}", run.stdout);
    std::fs::create_dir(&react).unwrap();
    copy_dir(Path::new(PINNED_REACT), &react);

    // A module tree that cannot be written is no missing store entry. A file where the directory of the tree must be
    // stops each write, also of a process that runs as root (a mode of the directory would not).
    let modules = fixture.data().join("packages/modules");
    make_writable_for_tests(fixture.data()).unwrap();
    std::fs::remove_dir_all(&modules).unwrap();
    std::fs::write(&modules, b"not a directory").unwrap();
    let run = fetch(&env);
    assert_eq!(run.refused(), "plan_internal_error", "{}", run.stdout);
    std::fs::remove_file(&modules).unwrap();
    std::fs::create_dir(&modules).unwrap();
    std::fs::set_permissions(&modules, std::fs::Permissions::from_mode(0o700)).unwrap();

    fixture.lose_the_store(&["modules", "sources"]);
    drop(registry);
    let run = fetch(&env);
    assert_eq!(run.refused(), "package_store_missing", "{}", run.stdout);
    assert!(run.stdout.contains("uses-react@1.0.0"), "{}", run.stdout);
}

// ---- L7 ----

/// L7: a peer edge `app` follows the app: after the app directory moves, the start links the pin of the new directory;
/// with the pin gone, the start stops with `npm_pin_missing`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_moved_app_relinks_the_pins() {
    let registry = registry().await;
    let mut fixture = Fixture::pinned();
    let env = registry_env(&registry);
    let serving = fixture.serve(&env);
    // The fake registry answers on the other workers of this runtime meanwhile.
    tokio::task::block_in_place(|| fixture.op(&["install", "@acme/pinned@^1"], &[])).done();
    let link = fixture.data().join("packages/modules/uses-react@1.0.0/node_modules/react");
    assert_eq!(std::fs::read_link(&link).unwrap(), fixture.app.join("node_modules/react").canonicalize().unwrap());
    drop(serving);

    let moved = fixture.root.path().join("moved");
    std::fs::rename(&fixture.app, &moved).unwrap();
    fixture.app = moved.clone();
    let serving = fixture.serve(&env);
    assert_eq!(std::fs::read_link(&link).unwrap(), moved.join("node_modules/react").canonicalize().unwrap(), "the pin of the new app");
    assert_eq!(get(&serving.url("/api/pinned/hello")), (200, "pinned uses-react-1.0.0".to_string()));
    drop(serving);

    std::fs::remove_dir_all(moved.join("node_modules/react")).unwrap();
    let run = fixture.refused_start(&env);
    assert_ne!(run.code, Some(0), "{}\n{}", run.stdout, run.stderr);
    assert!(run.stderr.contains("npm_pin_missing") && run.stderr.contains("react"), "{}", run.stderr);
}

// ---- L8 ----

/// L8 (pre-flight F16): a stop of `serve` during the fetch step cancels the fetch: `serve` ends while the registry still
/// holds the request, the row is `failed` with `stopped`, and the trim leaves only what the lock names (here nothing).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stop_during_fetch() {
    let registry = registry().await;
    let gate = registry.hold("/-/t/ms/2.1.0.tgz");
    let fixture = Arc::new(Fixture::new());
    let serving = fixture.serve(&registry_env(&registry));
    let install = ferrobase_log::spawn({
        let fixture = fixture.clone();
        async move { fixture.op_async(&["install", "@acme/crm@^1"]).await }
    });
    tokio::time::timeout(HANG_GUARD, gate.reached()).await.expect("the fetch of ms reaches the registry");
    serving.signal(nix::sys::signal::Signal::SIGTERM);
    let (status, _) = serving.exit();
    assert!(status.success(), "{status}");
    gate.release();
    drop(install.await.unwrap());
    let (rows, error) = ops_rows(fixture.data());
    assert_eq!(rows, [vec!["install".to_string(), "failed".to_string()]]);
    assert_eq!((error["code"].as_str(), error["step"].as_str()), (Some("stopped"), Some("fetch")), "{error}");
    assert!(lock(fixture.data()).is_empty());
    assert_eq!(fixture.store_entries(), Vec::<PathBuf>::new(), "the store holds only what the lock names");
}

/// L8b: a stop of `serve` during the plan cancels the fetch of the plan: `serve` ends while the registry still holds the
/// tarball that the plan reads, no row is begun, and the store is empty.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stop_during_plan() {
    let registry = registry().await;
    let gate = registry.hold("/-/t/@acme/crm/1.1.0.tgz");
    let fixture = Arc::new(Fixture::new());
    let serving = fixture.serve(&registry_env(&registry));
    let install = ferrobase_log::spawn({
        let fixture = fixture.clone();
        async move { fixture.op_async(&["install", "@acme/crm@^1"]).await }
    });
    tokio::time::timeout(HANG_GUARD, gate.reached()).await.expect("the plan reads the tarball of crm");
    serving.signal(nix::sys::signal::Signal::SIGTERM);
    let (status, _) = serving.exit();
    assert!(status.success(), "{status}");
    gate.release();
    let run = install.await.unwrap();
    assert_ne!(run.code, Some(0), "{}\n{}", run.stdout, run.stderr);
    assert_eq!(ops_rows(fixture.data()).0, Vec::<Vec<String>>::new(), "no row is begun");
    assert!(lock(fixture.data()).is_empty());
    assert_eq!(fixture.store_entries(), Vec::<PathBuf>::new(), "the store is empty");
}

/// L8c (rulings 17 and 18): an end of a live operation after its plan and before its task trims too: here the record of
/// the operation cannot be written. The plan put the tarball of crm in the store; the trim takes it away.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_failed_record_after_the_plan_trims() {
    let registry = registry().await;
    let fixture = Arc::new(Fixture::new());
    let mut env = registry_env(&registry);
    env.push(("FERROBASE_TEST_OP_FAULT", "begin".to_string()));
    let serving = fixture.serve(&env);
    let run = fixture.op_async(&["install", "@acme/crm@^1"]).await;
    assert_ne!(run.code, Some(0), "{}\n{}", run.stdout, run.stderr);
    assert!(run.stdout.contains("storage"), "{}\n{}", run.stdout, run.stderr);
    assert_eq!(ops_rows(fixture.data()).0, Vec::<Vec<String>>::new(), "no row is begun");
    assert_eq!(fixture.store_entries(), Vec::<PathBuf>::new(), "the store holds only what the lock names");
    assert_eq!(fixture.module_tree(), Vec::<String>::new(), "the module tree holds only what the lock names");
    drop(serving);
}

/// L8d (rulings 17 and 18): a panic of the task of a live operation trims before the mutex goes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_panicked_task_trims() {
    let registry = registry().await;
    let fixture = Arc::new(Fixture::new());
    let mut env = registry_env(&registry);
    env.push(("FERROBASE_TEST_OP_FAULT", "task-panic".to_string()));
    let serving = fixture.serve(&env);
    let run = fixture.op_async(&["install", "@acme/crm@^1"]).await;
    let value = run.json();
    assert_eq!(value["state"], "failed", "{}\n{}", run.stdout, run.stderr);
    assert_eq!(value["error"]["code"], "operation_panicked", "{value}");
    assert!(lock(fixture.data()).is_empty());
    assert_eq!(fixture.store_entries(), Vec::<PathBuf>::new(), "the store holds only what the lock names");
    assert_eq!(fixture.module_tree(), Vec::<String>::new(), "the module tree holds only what the lock names");
    drop(serving);
}

// ---- L9 ----

/// L9 (pre-flight F14): the refill of a scoped entry reads the private registry of its scope with the token of its host;
/// the public registry gets no token.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_scoped_entry_is_refilled_from_its_registry() {
    let public = FakeRegistry::start(libraries()).await;
    let private = FakeRegistry::start_private(acme()).await;
    let fixture = Arc::new(Fixture::new());
    let env = scoped_env(&public, &private);
    let serving = fixture.serve(&env);
    fixture.op_async(&["install", "@acme/crm@1"]).await.done();
    drop(serving);
    fixture.lose_the_store(&[]);

    let (private_before, public_before) = (private.requests().len(), public.requests().len());
    let serving = fixture.serve(&env);
    let private_requests = private.requests().split_off(private_before);
    assert!(!private_requests.is_empty() && private_requests.iter().all(|request| request.authorized), "{private_requests:?}");
    let public_requests = public.requests().split_off(public_before);
    assert!(!public_requests.is_empty() && public_requests.iter().all(|request| !request.any_authorization), "{public_requests:?}");
    assert_eq!(get(&serving.url("/api/crm/hello")), crm_answer("1.1.0"));
}

// ---- L10 ----

/// L10 (pre-flight F26): a live dry run with npm work takes the one-run mutex: beside a held install it is refused with
/// `operation_running`; after the install it plans, and its trim leaves each entry that the lock names.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_live_dry_run_takes_the_mutex() {
    let registry = registry().await;
    let fixture = Arc::new(Fixture::new());
    let mut env = registry_env(&registry);
    env.push(("FERROBASE_TEST_OP_FAULT", "hold-gate".to_string()));
    let mut serving = fixture.serve(&env);
    let install = ferrobase_log::spawn({
        let fixture = fixture.clone();
        async move { fixture.op_async(&["install", "@acme/crm@^1"]).await }
    });
    serving.wait_line(|line| line.contains("operation_hold_gate"));
    assert_eq!(fixture.op_async(&["install", "@acme/todo@^1", "--dry-run"]).await.refused(), "operation_running");
    open_gate(fixture.data());
    install.await.unwrap().done();

    let run = fixture.op_async(&["install", "@acme/todo@^1", "--dry-run"]).await;
    let value = run.json();
    assert_eq!(run.code, Some(0), "{}\n{}", run.stdout, run.stderr);
    assert_eq!(value["plan"]["npm"]["packages"][0]["npm"], "@acme/todo", "{value}");
    let store = Store::open(fixture.data()).unwrap();
    let integrities = strings(&database(fixture.data()), "SELECT integrity FROM _package_lock ORDER BY name", []);
    assert_eq!(integrities.len(), 4);
    for row in &integrities {
        assert!(store.contains(&Integrity::parse(&row[0]).unwrap()), "the store has the entry of {}", row[0]);
    }
    assert_eq!(fixture.store_entries().len(), 4, "the dry run left no entry of todo");
}
