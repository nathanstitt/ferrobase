//! The scene of the process tests of npm packages (`npm_live.rs`, `upgrade_scheduler.rs`): the packages of a
//! `FakeRegistry` in the test process, a copy of `tests/fixtures/ops` with its data directory, and `ferrobase serve` on
//! them with `FERROBASE_PACKAGES_NPM_REGISTRY=<the fake>`.
//!
//! The registry serves `@acme/crm` (package `crm`: collection `deals`; a route `/hello` that names its version and imports
//! `debug`; 1.0.0 depends on `debug@^4`, 1.1.0 and 2.0.0 on `debug@^4` and `nanoid@^5`; 2.0.0 needs `calendar: ^2` with
//! `peerSources`), `@acme/calendar` (1.0.0, 2.0.0), `@acme/todo` (on `debug@^4`), `@acme/pinned` (on `uses-react@^1`,
//! whose peer `react@^18` the app pins), `debug` 4.0.0 (on `ms@^2`), `ms` 2.0.0 and 2.1.0, and `nanoid` 5.0.0.
use std::{
    io::{BufRead as _, BufReader, Read as _},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{Arc, mpsc::Receiver},
};

use ferrobase_packages::npm::{
    fake::{FakePackage, FakeRegistry, FakeVersion},
    store::make_writable_for_tests,
};
use ferrobase_sync::test_support::HANG_GUARD;
use serde_json::{Value, json};

use super::{Server, copy_dir, exit_output, ferrobase, token_for};

const FIXTURE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/ops");
/// The app's copy of `react` (a pin of the app, listed by `git ls-files`).
pub const PINNED_REACT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/npm/pins/node_modules/react");
const PUBLIC_URL: &str = "http://localhost";

// ---- the packages of the fake registry ----

pub fn file(path: &str, text: &str) -> (String, Vec<u8>) {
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
pub fn crm_with(version: &str, dependencies: &[(&str, &str)]) -> FakeVersion {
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

pub fn crm_version(version: &str) -> FakeVersion {
    if version == "1.0.0" { crm_with(version, &[("debug", "^4")]) } else { crm_with(version, &[("debug", "^4"), ("nanoid", "^5")]) }
}

fn calendar_version(version: &str) -> FakeVersion {
    let capabilities = if version == "2.0.0" { "    capabilities: { fetch: ['127.0.0.1'] },\n" } else { "" };
    let files = vec![package_json("@acme/calendar", version), file("manifest.ts", &manifest_ts("calendar", version, "", capabilities))];
    FakeVersion { version: version.to_string(), files, ..FakeVersion::default() }
}

pub fn plain(npm: &str, version: &str, dependencies: &[(&str, &str)], source: &str) -> FakeVersion {
    FakeVersion {
        version: version.to_string(),
        files: vec![package_json(npm, version), file("index.js", source)],
        dependencies: pairs(dependencies),
        ..FakeVersion::default()
    }
}

pub fn package(name: &str, versions: Vec<FakeVersion>, latest: &str) -> FakePackage {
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

pub fn libraries() -> Vec<FakePackage> {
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

pub fn acme() -> Vec<FakePackage> {
    let mut pinned = routed("pinned", "uses-react");
    pinned.versions[0].dependencies = pairs(&[("uses-react", "^1")]);
    vec![
        package("@acme/crm", vec![crm_version("1.0.0"), crm_version("1.1.0"), crm_version("2.0.0")], "1.1.0"),
        package("@acme/calendar", vec![calendar_version("1.0.0"), calendar_version("2.0.0")], "2.0.0"),
        routed("todo", "debug"),
        pinned,
    ]
}

/// A registry with [`libraries`] and each `@acme` package.
pub async fn registry() -> FakeRegistry {
    let mut all = libraries();
    all.extend(acme());
    FakeRegistry::start(all).await
}

pub fn registry_env(registry: &FakeRegistry) -> Vec<(&'static str, String)> {
    vec![("FERROBASE_PACKAGES_NPM_REGISTRY", registry.url()), ("FERROBASE_FETCH_ALLOW_CIDR", "127.0.0.0/8".to_string())]
}

// ---- the harness ----

/// A copy of the fixture (the app and the operator directories) and an empty data directory.
pub struct Fixture {
    pub root: tempfile::TempDir,
    pub data: tempfile::TempDir,
    pub app: PathBuf,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        // The store holds read-only entries; the directory must be removable.
        let _ = make_writable_for_tests(self.data.path());
    }
}

impl Fixture {
    pub fn new() -> Fixture {
        let root = ferrobase_testlog::private_tempdir();
        copy_dir(Path::new(FIXTURE), root.path());
        let modules = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../example/node_modules").canonicalize().unwrap();
        std::os::unix::fs::symlink(modules, root.path().join("app/node_modules")).unwrap();
        let app = root.path().join("app");
        Fixture { root, data: ferrobase_testlog::private_tempdir(), app }
    }

    /// The fixture with an app that pins `react`: its `package.json` names it, and its `node_modules` holds its own copy
    /// (each other entry is a link to the entry of the example app).
    pub fn pinned() -> Fixture {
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

    pub fn data(&self) -> &Path {
        self.data.path()
    }

    /// `ferrobase package <args> --app <app> --data <data> --json`, with `env` in the environment of the child.
    pub fn op(&self, args: &[&str], env: &[(&str, String)]) -> Run {
        let mut command = ferrobase(&["package"]);
        command.args(args).arg("--app").arg(&self.app).arg("--data").arg(self.data()).arg("--json");
        for (key, value) in env {
            command.env(key, value);
        }
        Run::of(&mut command)
    }

    /// [`Fixture::op`] through the server, on a blocking thread (the test keeps sockets open meanwhile).
    pub async fn op_async(self: &Arc<Self>, args: &[&str]) -> Run {
        let (fixture, args) = (self.clone(), args.iter().map(ToString::to_string).collect::<Vec<_>>());
        ferrobase_log::spawn_blocking(move || fixture.op(&args.iter().map(String::as_str).collect::<Vec<_>>(), &[])).await.unwrap()
    }

    /// The command `ferrobase serve` of this fixture with `env`.
    pub fn serve_command(&self, env: &[(&str, String)]) -> Command {
        let mut command = ferrobase(&["serve", "--app", self.app.to_str().unwrap(), "--data", self.data().to_str().unwrap()]);
        command.args(["--port", "0", "--public-url", PUBLIC_URL, "--test-held-limits"]).env("RUST_LOG", "info");
        for (key, value) in env {
            command.env(key, value);
        }
        command
    }

    /// Starts `ferrobase serve` with `env` and waits for its ready line.
    pub fn serve(&self, env: &[(&str, String)]) -> Serving {
        Serving::start(self.serve_command(env))
    }

    /// A start of `serve` with `env` that must stop before its ready line.
    pub fn refused_start(&self, env: &[(&str, String)]) -> Run {
        let output = exit_output(&mut self.serve_command(env));
        Run {
            code: output.status.code(),
            stdout: String::from_utf8(output.stdout).unwrap(),
            stderr: String::from_utf8(output.stderr).unwrap(),
        }
    }

    /// Deletes the store, the module tree and the links of `sources/`: what a restore to a new machine leaves (the
    /// database with its lock rows, and no store).
    pub fn lose_the_store(&self, also: &[&str]) {
        make_writable_for_tests(self.data()).unwrap();
        for name in ["store"].iter().chain(also) {
            std::fs::remove_dir_all(self.data().join("packages").join(name)).unwrap();
        }
    }

    /// The paths of each entry below `store/sha512` (npm tarballs) and `store/ftree-sha512` (git trees), and below
    /// `store/tmp`.
    pub fn store_entries(&self) -> Vec<PathBuf> {
        let store = self.data().join("packages/store");
        let mut found = entries_below(&store.join("sha512"), 3);
        found.extend(entries_below(&store.join("ftree-sha512"), 3));
        found.extend(entries_below(&store.join("tmp"), 1));
        found
    }

    /// Each path of the module tree with its link target (a name `tmp` and the marker are left out).
    pub fn module_tree(&self) -> Vec<String> {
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
    pub fn database_digest(&self) -> String {
        let bytes = std::fs::read(self.data().join("db/data.sqlite")).unwrap();
        data_encoding::HEXLOWER.encode(&<sha2::Sha256 as sha2::Digest>::digest(bytes))
    }
}

/// The paths `depth` levels below `dir`, sorted.
pub fn entries_below(dir: &Path, depth: usize) -> Vec<PathBuf> {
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
pub struct Run {
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

impl Run {
    /// The end of `command`, under `HANG_GUARD`.
    pub fn of(command: &mut Command) -> Run {
        let output = super::guarded_output(command);
        Run {
            code: output.status.code(),
            stdout: String::from_utf8(output.stdout).unwrap(),
            stderr: String::from_utf8(output.stderr).unwrap(),
        }
    }

    pub fn json(&self) -> Value {
        serde_json::from_str(&self.stdout)
            .unwrap_or_else(|e| panic!("stdout is not one JSON document ({e}): {}\nstderr: {}", self.stdout, self.stderr))
    }

    /// The JSON of an operation that ended `done`.
    pub fn done(&self) -> Value {
        let value = self.json();
        assert_eq!((self.code, value["state"].as_str()), (Some(0), Some("done")), "{}\nstderr: {}", self.stdout, self.stderr);
        value
    }

    /// The code of a refusal (the JSON `{status: error, code}` of the CLI).
    pub fn refused(&self) -> String {
        let value = self.json();
        assert_eq!((self.code, value["status"].as_str()), (Some(1), Some("error")), "{}\nstderr: {}", self.stdout, self.stderr);
        value["code"].as_str().unwrap_or_default().to_string()
    }
}

/// A `serve` that runs, and the lines of its log. Its drop stops it in order (`SIGTERM`).
pub struct Serving {
    pub server: Server,
    lines: Receiver<String>,
    pub seen: Vec<String>,
}

impl Serving {
    pub fn start(mut command: Command) -> Serving {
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

    pub fn port(&self) -> u16 {
        self.server.port()
    }

    pub fn url(&self, path: &str) -> String {
        format!("{}{path}", self.server.url)
    }

    /// The next line of the log that `wanted` accepts.
    pub fn wait_line(&mut self, wanted: impl Fn(&str) -> bool) -> String {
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

    pub fn signal(&self, signal: nix::sys::signal::Signal) {
        let pid = nix::unistd::Pid::from_raw(i32::try_from(self.server.child.id()).unwrap());
        nix::sys::signal::kill(pid, signal).unwrap();
    }

    /// Waits for the exit of the process, and gives each line of its log.
    pub fn exit(mut self) -> (std::process::ExitStatus, Vec<String>) {
        let status = super::wait_guarded(&mut self.server.child).unwrap();
        self.seen.extend(self.lines.iter());
        (status, std::mem::take(&mut self.seen))
    }
}

/// The status and the body of a `GET`.
pub fn get(url: &str) -> (u16, String) {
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

pub fn database(data: &Path) -> rusqlite::Connection {
    ferrobase_data::connection::open_with_flags(data.join("db/data.sqlite"), rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap()
}

pub fn strings(conn: &rusqlite::Connection, sql: &str, bound: impl rusqlite::Params) -> Vec<Vec<String>> {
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

// ---- an installed `crm` ----

/// `POST operator/_test/system-op` as `ann`: the status and the body, which is the dry run, `{refused}`, the row of the
/// ended operation or an error. `HANG_GUARD` bounds a wait that does not end.
pub async fn system_op(url: String, token: String, body: Value) -> (u16, Value) {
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

pub const SYSTEM_OP: &str = "/api/ferrobase/v1/operator/_test/system-op";

/// A serve with `crm` 1.0.0 installed with the range `^1`, after which the registry has newer versions.
pub struct OldCrm {
    pub registry: FakeRegistry,
    pub fixture: Arc<Fixture>,
    pub serving: Serving,
    pub token: String,
}

impl OldCrm {
    /// The newer versions are 1.1.0 and 2.0.0.
    pub async fn start(env: &[(&'static str, &str)]) -> OldCrm {
        OldCrm::publishing(env, vec![crm_version("1.1.0"), crm_version("2.0.0")]).await
    }

    /// The newer versions are `later`; its first one is `latest`.
    pub async fn publishing(env: &[(&'static str, &str)], later: Vec<FakeVersion>) -> OldCrm {
        let registry = FakeRegistry::start([libraries(), vec![package("@acme/crm", vec![crm_version("1.0.0")], "1.0.0")]].concat()).await;
        let fixture = Arc::new(Fixture::new());
        let mut all = registry_env(&registry);
        all.extend(env.iter().map(|(name, value)| (*name, (*value).to_string())));
        let serving = fixture.serve(&all);
        let data = fixture.data().to_path_buf();
        let token = ferrobase_log::spawn_blocking(move || token_for(&data, "ann")).await.unwrap();
        fixture.op_async(&["install", "@acme/crm@^1"]).await.done();
        let latest = later.first().map_or_default(|version| version.version.clone());
        registry.publish(package("@acme/crm", later, &latest));
        OldCrm { registry, fixture, serving, token }
    }

    pub async fn system(&self, body: Value) -> Value {
        let (status, answer) = system_op(self.serving.url(SYSTEM_OP), self.token.clone(), body).await;
        assert_eq!(status, 200, "{answer}");
        answer
    }

    /// The stored version and range of `crm`.
    pub fn stored(&self) -> (String, String) {
        let rows = strings(&database(self.fixture.data()), "SELECT version, source FROM _packages WHERE name = 'crm'", []);
        let source: Value = serde_json::from_str(&rows[0][1]).unwrap();
        (rows[0][0].clone(), source["range"].as_str().unwrap().to_string())
    }

    /// The (id, kind, actor) of each operation row.
    pub fn op_rows(&self) -> Vec<Vec<String>> {
        strings(&database(self.fixture.data()), "SELECT id, kind, actor FROM _package_ops ORDER BY rowid", [])
    }
}

pub fn stored(version: &str, range: &str) -> (String, String) {
    (version.to_string(), range.to_string())
}

/// A system downgrade of `crm` to 1.0.0 that keeps the stored range.
pub fn back_to_1_0_0() -> Value {
    json!({"kind": "downgrade", "specs": ["crm@1.0.0"], "keepRange": true})
}
