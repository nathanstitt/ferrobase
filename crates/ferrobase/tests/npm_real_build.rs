//! A package that uses real npm packages (plan 4g, Task 15, RP5): the fake registry serves the recorded packuments and
//! tarballs of `debug`, `ms`, `nanoid` and `zustand` (`ferrobase-packages/tests/fixtures/npm-real`) and one package of the
//! test, `@acme/realuse`. The test installs it with the real binary, starts `serve` and reads its route.
//!
//! Test rules: no sleep, no poll, no time bound, no random input, no fixed port, no network. Data and app directories are
//! `tempdir`s with mode 0700.
#[allow(dead_code, reason = "this binary uses a part of the helpers")]
mod common;

use std::{io::Read as _, os::unix::fs::PermissionsExt as _, path::Path};

use common::{copy_dir, ferrobase, guarded_output, start_app};
use ferrobase_packages::npm::{
    fake::{FakePackage, FakeRegistry, FakeVersion},
    store::make_writable_for_tests,
};
use serde_json::Value;

const FIXTURE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/ops");
const RECORDED: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../ferrobase-packages/tests/fixtures/npm-real");

fn private_dir() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    dir
}

fn file(path: &str, text: &str) -> (String, Vec<u8>) {
    (path.to_string(), text.as_bytes().to_vec())
}

const MANIFEST: &str = "import { defineManifest } from '@ferrobase/client/manifest'\n\nexport default defineManifest({\n    name: 'realuse',\n    version: '1.0.0',\n    description: 'A package that uses real npm packages',\n    peerVersions: { ferrobase: '*', demo: '^1' },\n})\n";

/// The route answers from three real packages: `zustand/vanilla` (a subpath of its `exports`), `nanoid` and `debug`.
const SERVER: &str = "import { routes } from 'ferrobase:server'\nimport debug from 'debug'\nimport { nanoid } from 'nanoid'\nimport { createStore } from 'zustand/vanilla'\n\nroutes.get(\n    '/state',\n    async () => {\n        const log = debug('realuse')\n        log('state')\n        const store = createStore(() => ({ n: 1 }))\n        return Response.json({ n: store.getState().n, nanoid: typeof nanoid })\n    },\n    { public: true }\n)\n";

/// `@acme/realuse` with the exact versions that the recorder read (a range would pick a version with no tarball).
fn realuse() -> FakePackage {
    let version = FakeVersion {
        version: "1.0.0".to_string(),
        files: vec![
            file("package.json", "{\"name\":\"@acme/realuse\",\"version\":\"1.0.0\"}"),
            file("manifest.ts", MANIFEST),
            file("server/index.ts", SERVER),
        ],
        dependencies: [("debug", "4.4.1"), ("nanoid", "5.1.5"), ("zustand", "5.0.6")]
            .iter()
            .map(|(name, range)| ((*name).to_string(), (*range).to_string()))
            .collect(),
        ..FakeVersion::default()
    };
    FakePackage {
        name: "@acme/realuse".to_string(),
        versions: vec![version],
        dist_tags: vec![("latest".to_string(), "1.0.0".to_string())],
        tarball_base: None,
    }
}

struct Fixture {
    _root: tempfile::TempDir,
    data: tempfile::TempDir,
    app: std::path::PathBuf,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        // The store holds read-only entries; the directory must be removable.
        let _ = make_writable_for_tests(self.data.path());
    }
}

impl Fixture {
    fn new() -> Fixture {
        let root = private_dir();
        copy_dir(Path::new(FIXTURE), root.path());
        let modules = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../example/node_modules").canonicalize().unwrap();
        std::os::unix::fs::symlink(modules, root.path().join("app/node_modules")).unwrap();
        let app = root.path().join("app");
        let fixture = Fixture { _root: root, data: private_dir(), app };
        // The first start makes the database that the direct command needs.
        drop(start_app(&fixture.app, fixture.data.path()));
        fixture
    }

    fn env(registry: &FakeRegistry) -> Vec<(&'static str, String)> {
        vec![("FERROBASE_PACKAGES_NPM_REGISTRY", registry.url()), ("FERROBASE_FETCH_ALLOW_CIDR", "127.0.0.0/8".to_string())]
    }

    /// `ferrobase package <args>` (direct: no server runs), with the registry of the test.
    fn package(&self, args: &[&str], registry: &FakeRegistry) -> (Option<i32>, Value, String) {
        let mut command = ferrobase(&["package"]);
        command.args(args).arg("--app").arg(&self.app).arg("--data").arg(self.data.path()).arg("--json");
        for (key, value) in Fixture::env(registry) {
            command.env(key, value);
        }
        let output = guarded_output(&mut command);
        let stdout = String::from_utf8(output.stdout).unwrap();
        let stderr = String::from_utf8(output.stderr).unwrap();
        let json = serde_json::from_str(&stdout).unwrap_or_else(|e| panic!("not JSON ({e}): {stdout}\nstderr: {stderr}"));
        (output.status.code(), json, stderr)
    }
}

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

/// RP5: a package that imports `debug`, `nanoid` and `zustand/vanilla` installs from the registry, and its route runs them.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_package_that_uses_real_packages_builds_and_runs() {
    let registry = FakeRegistry::start_recorded(Path::new(RECORDED), vec![realuse()]).await;
    let fixture = Fixture::new();
    let (code, json, stderr) = fixture.package(&["install", "@acme/realuse@^1"], &registry);
    assert_eq!((code, json["state"].as_str()), (Some(0), Some("done")), "{json}\nstderr: {stderr}");
    let server = start_app(&fixture.app, fixture.data.path());
    let url = format!("{}/api/realuse/state", server.url);
    let (status, body) = ferrobase_log::spawn_blocking(move || get(&url)).await.unwrap();
    assert_eq!(status, 200, "{body}");
    let answer: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(answer, serde_json::json!({"n": 1, "nanoid": "function"}), "{body}");
}
