//! What the proofs of Task 15 share (`authority_property.rs`, `server_sql.rs`, `server_filters.rs`): the server bundle
//! of `tests/fixtures/authority` (built one time for each test binary), the compiled schema of the package `notes` with
//! the rules of a case, a server with a pool of that bundle, and the job runner.
use std::{
    path::Path,
    sync::{Arc, LazyLock, OnceLock},
};

use ferrobase_js::{Pool, PoolSettings};
use ferrobase_sync::test_support::{TestServer, start_with_pool, test_id};
use serde_json::{Value, json};

/// The runtime of the tests: the servers, the clients and the jobs run on it.
pub static RUNTIME: LazyLock<tokio::runtime::Runtime> =
    LazyLock::new(|| tokio::runtime::Builder::new_multi_thread().worker_threads(4).enable_all().build().unwrap());

/// The three users of each case: two members and an admin. `carol` is added to `users` by each server.
pub const USERS: [(&str, &str); 3] = [("alice", "member"), ("bob", "member"), ("carol", "admin")];

/// The JSON of a user for a payload.
pub fn user_json(name: &str, role: &str) -> Value {
    json!({ "id": test_id(name), "role": role })
}

/// The server module of `tests/fixtures/authority`, built one time: a copy of the fixture with the example's
/// `node_modules` (the code imports `@ferrobase/client/filter`).
pub fn bundle() -> &'static str {
    static BUNDLE: OnceLock<String> = OnceLock::new();
    BUNDLE.get_or_init(|| {
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/authority");
        let example = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../example/node_modules").canonicalize().unwrap();
        let dir = ferrobase_testlog::private_tempdir();
        copy_dir(&fixture, dir.path());
        std::os::unix::fs::symlink(example, dir.path().join("node_modules")).unwrap();
        // Its own runtime on its own thread: the first caller can be a task of `RUNTIME`.
        let app = dir.path().to_path_buf();
        let built = ferrobase_log::spawn_thread(move || {
            let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
            runtime.block_on(async {
                let package = app.join("packages/notes");
                let inputs = [ferrobase_build::ServerPackageInput {
                    name: "notes",
                    dir: &package,
                    entry: Some("server/index.ts"),
                    version: "1.0.0",
                    fields_module: None,
                    seed: None,
                }];
                ferrobase_build::build_server_bundle_with_files(&app, &inputs, "app").await.0
            })
        });
        let server = built.join().unwrap().unwrap_or_else(|error| panic!("{error}"));
        server.modules.into_iter().find(|module| module.file == "server/notes.js").map(|module| module.code).unwrap_or_default()
    })
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.path().is_dir() {
            copy_dir(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), target).unwrap();
        }
    }
}

/// The four row rules of `items`: `None` is a missing rule (`null`: the operation is refused to every user).
#[derive(Debug, Clone)]
pub struct RowRules {
    pub read: Option<Value>,
    pub create: Option<Value>,
    pub update: Option<Value>,
    pub delete: Option<Value>,
}

impl RowRules {
    /// Every operation for every user.
    pub fn open() -> RowRules {
        RowRules { read: Some(json!({})), create: Some(json!({})), update: Some(json!({})), delete: Some(json!({})) }
    }
}

/// The compiled schema of the package `notes`: `items` (three scalar fields, a nullable relation `owner` to `users`, a
/// `secret` that only its owner reads and only an admin writes, and the `note` that the fixture's guard reads) with
/// `rules`, and `members` (open), which an `_exists` rule reads.
pub fn schema_json(rules: &RowRules) -> String {
    json!({
        "formatVersion": 6,
        "collections": {
            "items": {
                "fields": {
                    "title": { "type": "text", "required": false },
                    "n": { "type": "int", "required": false },
                    "done": { "type": "bool", "required": false },
                    "owner": { "type": "relation", "target": "users", "onDelete": "setNull", "required": false },
                    "secret": {
                        "type": "text",
                        "required": false,
                        "read": { "owner": { "_eq": { "_user": "id" } } },
                        "write": { "_user": { "role": { "_eq": "admin" } } }
                    },
                    "note": { "type": "text", "required": false }
                },
                "indexes": [],
                "rules": { "read": rules.read, "create": rules.create, "update": rules.update, "delete": rules.delete }
            },
            "members": {
                "fields": { "user": { "type": "text", "required": true }, "item": { "type": "text", "required": true } },
                "indexes": [],
                "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
            }
        }
    })
    .to_string()
}

/// A server of `schema_json` with a pool of the fixture's bundle (two write runtimes, one shared thread), and `carol`.
pub async fn serve(schema_json: &str) -> (TestServer, Arc<Pool>) {
    let settings = PoolSettings { write_runtimes: 2, server_sessions: 1, shared_threads: 1, ..PoolSettings::default() };
    let (server, pool) = start_with_pool(schema_json, bundle(), settings).await;
    server.add_user_with_role(&test_id("carol"), "admin");
    (server, pool)
}

/// The result of the job `name` with `payload`, as JSON.
pub async fn run(pool: &Arc<Pool>, name: &str, payload: &Value) -> Value {
    match pool.run_for_tests(name, &payload.to_string()).await {
        Ok(text) => serde_json::from_str(&text).unwrap_or_else(|error| panic!("the result {text} of {name} is not JSON: {error}")),
        Err(error) => panic!("the job {name} failed: {error:?}"),
    }
}
