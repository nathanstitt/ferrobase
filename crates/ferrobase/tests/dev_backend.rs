//! The backend procedure of the dev session (`docs/specs/2026-12-07-build-5d-web-dev-design.md`, section 15; Task 24)
//! on a copy of the example app: a Server batch loads the inputs again, and the backend stays, is `unchanged`, is
//! `pending`, starts again, or fails. Each test waits on the events of the session, the frames of a dev socket and the
//! messages of a sync client, never on time.
use crate::common;
use crate::dev;

use std::path::PathBuf;

use dev::{DevSocket, Harness, repo};
use ferrobase::dev::change::{ChangeKind, ChannelSource, FileChange};
use ferrobase::dev::classify::classify;
use ferrobase::dev::events::{BackendState, Event};
use ferrobase::dev::session::{BackendThreads, DevSession};
use ferrobase_data::test_id;
use ferrobase_sync::test_support::{Client, HANG_GUARD};
use serde_json::{Value, json};

/// The server code of the package `notes` of the example.
const SERVER: &str = "packages/notes/server/index.ts";
const SCHEMA: &str = "packages/notes/schema.ts";
const PRIVATE: &str = "private: bool({ required: true }),";
/// The port of a session that a test starts with no listener. It only names the lists of the guard and the sync
/// origins, so it must be a real port (1 to 65535): a session refuses an origin with port 0 (Task 17).
const NO_LISTENER_PORT: u16 = 4999;
/// The line of the `before` hook of a note of the example that sets the title; the tests change it.
const HOOK_RETURN: &str = "record.title = record.title.trim()";
/// [`HOOK_RETURN`] that puts `NEW:` before the title.
const HOOK_NEW: &str = "record.title = 'NEW:' + record.title.trim()";

fn example() -> PathBuf {
    repo().join("example")
}

/// A session on a copy of the example app. The users alice and bob are made at their first token (`token`).
async fn start() -> Harness {
    Harness::start(&example(), &[], |_| {}).await
}

/// An access token of the user with the test id of `name`, made through the control socket of the session
/// (`ferrobase auth`, part 1c); the user is made first when it is missing.
async fn token(h: &Harness, name: &str) -> String {
    let (data, name) = (h.data.clone(), name.to_string());
    ferrobase_log::spawn_blocking(move || common::token_for(&data, &name)).await.unwrap()
}

/// The next `backend` event (the events of the web task before it are skipped): its state, schema version and message.
async fn backend(h: &mut Harness) -> (BackendState, String, Option<String>) {
    loop {
        if let Event::Backend { state, schema_version, message } = h.event().await {
            return (state, schema_version, message);
        }
    }
}

/// The next `built` event: its build number and action.
async fn built(h: &mut Harness) -> (u64, ferrobase::dev::rules::Action) {
    loop {
        if let Event::Built { build, action, .. } = h.event().await {
            return (build, action);
        }
    }
}

/// `relative` with `from` replaced by `to`; the change of the file.
fn replace(h: &Harness, relative: &str, from: &str, to: &str) -> FileChange {
    let text = h.read(relative);
    assert!(text.contains(from), "{relative} has no {from:?}");
    h.write(relative, &text.replace(from, to))
}

/// A note of alice with the test id of `id`.
fn note(id: &str, title: &str) -> Value {
    json!([{"op": "insert", "collection": "notes/notes", "row": {"id": test_id(id), "title": title, "private": false, "owner": test_id("alice")}}])
}

/// A sync client of alice and its `ready`.
async fn alice(h: &Harness) -> (Client, Value) {
    Client::connect_with_token(h.port, &token(h, "alice").await).await
}

/// The notes that bob reads, by id: their titles.
async fn titles(h: &Harness) -> Vec<(String, String)> {
    let (mut bob, _) = Client::connect_with_token(h.port, &token(h, "bob").await).await;
    bob.send(json!({"t": "sub", "id": "s1", "collection": "notes/notes", "where": null})).await;
    loop {
        let message = bob.next().await;
        if message["t"] == "snapshot" {
            return message["rows"]
                .as_array()
                .unwrap()
                .iter()
                .map(|row| (row["id"].as_str().unwrap().to_string(), row["title"].as_str().unwrap().to_string()))
                .collect();
        }
    }
}

/// The arguments of `ferrobase migrate generate --app <app> --package <package> --name <name>` (as `tests/migrate.rs`
/// runs it).
fn generate_args(h: &Harness, package: &str, name: &str) -> ferrobase::migrate::GenerateArgs {
    ferrobase::migrate::GenerateArgs {
        app: h.app.clone(),
        package: package.into(),
        name: name.into(),
        flags: ferrobase::migrate::DecisionFlags::default(),
        json: false,
        dry_run: false,
    }
}

/// Plan 2d-1, Task 5, fix round 1: a socket of `dev` calls a function of its server code, as one of `serve` does. A backend
/// with no call service would answer `unknown_function`. The twin: a name that no code defines is `unknown_function`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_socket_call_on_a_dev_server_runs_the_function() {
    let server =
        "import { rpc } from 'ferrobase:server'\nrpc.define('notes.ping', async (args: { word: string }) => `pong ${args.word}`)\n";
    let h = Harness::start(&example(), &[(SERVER, server)], |_| {}).await;
    let (mut client, ready) = alice(&h).await;
    assert_eq!(ready["t"], "ready", "{ready}");
    client.send(json!({"t": "call", "id": "c1", "name": "notes.ping", "args": {"word": "dev"}})).await;
    let answer = call_result(&mut client, "c1").await;
    assert_eq!(answer["ok"], true, "{answer}");
    assert_eq!(answer["value"], "pong dev", "{answer}");

    client.send(json!({"t": "call", "id": "c2", "name": "notes.nothing", "args": null})).await;
    let answer = call_result(&mut client, "c2").await;
    assert_eq!(answer["error"]["code"], "unknown_function", "{answer}");
}

/// The `callResult` of `id`.
async fn call_result(client: &mut Client, id: &str) -> Value {
    loop {
        let frame = client.next().await;
        if frame["t"] == "callResult" && frame["id"] == id {
            return frame;
        }
    }
}

/// The HTTP status of a refused upgrade of `/ws` (`None` when it was let in). A wait for the answer is a hang, which
/// the guard ends.
async fn ws_refusal(h: &Harness) -> Option<u16> {
    let answer = tokio::time::timeout(ferrobase_sync::test_support::HANG_GUARD, Client::try_connect_raw(h.port, None));
    answer.await.expect("hang guard: the upgrade of /ws got no answer").err()
}

/// A page that opened the home route.
async fn page(h: &mut Harness) -> DevSocket {
    let (mut socket, ready) = h.socket().await;
    assert_eq!(ready["t"], "ready", "{ready}");
    h.visit(&mut socket, "app/index.tsx").await;
    socket
}

#[tokio::test]
async fn a_server_file_change_restarts_and_a_client_resumes() {
    let mut h = start().await;
    let mut page = page(&mut h).await;
    let (mut client, ready) = alice(&h).await;
    h.send_one(replace(&h, SERVER, HOOK_RETURN, HOOK_NEW));
    // The batch's `built` (a Server path only: no page update), then its `backend`.
    assert_eq!(built(&mut h).await.1, ferrobase::dev::rules::Action::None);
    assert_eq!(backend(&mut h).await.0, BackendState::Restarted);
    assert_eq!(client.read_close().await.map(|(code, _)| code), Some(1012));
    let (mut again, resumed) = Client::connect_with_token_resuming(h.port, &token(&h, "alice").await, ready["session"].as_str()).await;
    assert_eq!(resumed["resumed"], true, "{resumed}");
    let result = again.write("w1", note("n1", "one")).await;
    assert_eq!(result["ok"], true, "{result}");
    assert_eq!(titles(&h).await, [(test_id("n1"), "NEW:one".to_string())]);
    // No frame went to the page: its first frame is that of a later module change.
    h.send_one(replace(&h, "app/index.tsx", "users[0]?.role === 'admin'", "users[0]?.role === 'admins'"));
    let (build, _) = built(&mut h).await;
    let frame = page.next().await;
    assert_eq!(frame["build"], build, "{frame}");
}

/// A HEAD whose route gives no body states no `Content-Length` in `dev` too, which passes the answer through an outer
/// router.
#[tokio::test]
async fn a_head_of_a_route_with_no_body_states_no_length_in_dev() {
    let mut h = start().await;
    let code = h.read(SERVER);
    let route = "routes.get('/nobody', async (request) => new Response(request.method === 'HEAD' ? null : 'hello'), { public: true })";
    h.send_one(h.write(SERVER, &format!("{code}\n{route}\n")));
    assert_eq!(backend(&mut h).await.0, BackendState::Restarted);
    let head = format!("HEAD /api/notes/nobody HTTP/1.1\r\nHost: 127.0.0.1:{}", h.port);
    let (status, headers) = h.raw(&head).await;
    let length = headers.iter().find(|(name, _)| name.eq_ignore_ascii_case("content-length"));
    assert_eq!((status, length), (200, None), "{headers:?}");
}

/// The value of `_meta('dev')` of the database of `data`, read on a connection of its own.
fn dev_mark(data: &std::path::Path) -> Option<i64> {
    let conn = ferrobase_data::connection::open(data.join("db/data.sqlite")).unwrap();
    conn.query_row("SELECT value FROM _meta WHERE key = 'dev'", [], |row| row.get(0)).ok()
}

/// Ruling 17: each backend start of `dev` writes the mark `_meta('dev', 1)`, so `ferrobase seed` takes the database as a
/// development database.
#[tokio::test]
async fn each_backend_start_of_dev_writes_the_dev_mark() {
    let mut h = start().await;
    assert_eq!(dev_mark(&h.data), Some(1), "the first backend start");
    let conn = ferrobase_data::connection::open(h.data.join("db/data.sqlite")).unwrap();
    conn.execute("DELETE FROM _meta WHERE key = 'dev'", []).unwrap();
    drop(conn);
    assert_eq!(dev_mark(&h.data), None);
    h.send_one(replace(&h, SERVER, HOOK_RETURN, HOOK_NEW));
    assert_eq!(built(&mut h).await.1, ferrobase::dev::rules::Action::None);
    assert_eq!(backend(&mut h).await.0, BackendState::Restarted);
    assert_eq!(dev_mark(&h.data), Some(1), "the next backend start");
}

#[tokio::test]
async fn a_server_file_that_throws_then_its_fix() {
    let mut h = start().await;
    let mut page = page(&mut h).await;
    let (mut client, _) = alice(&h).await;
    let original = h.read(SERVER);
    h.send_one(h.write(SERVER, &format!("throw new Error('boom')\n{original}")));
    let (state, _, message) = backend(&mut h).await;
    assert_eq!(state, BackendState::Failed);
    assert!(message.as_deref().is_some_and(|m| m.contains("boom")), "{message:?}");
    let (frame, _) = page.next_of("error").await;
    assert_eq!(frame["kind"], "backend", "{frame}");
    // The old backend runs, with the old hook: a title of spaces is refused by it.
    let refused = client.write("w1", note("n1", "   ")).await;
    assert!(refused["error"]["message"].as_str().is_some_and(|m| m.contains("A note needs a title")), "{refused}");
    h.send_one(h.write(SERVER, &original.replace(HOOK_RETURN, HOOK_NEW)));
    assert_eq!(backend(&mut h).await.0, BackendState::Restarted);
    let (clear, _) = page.next_of("clear").await;
    assert_eq!(clear["kind"], "backend", "{clear}");
}

/// Item 6 of fix round 3 of Task 3 of g88: a server file that registers one `after` function two times on one collection
/// and operation does not start, and the message of the failed backend names `after_hook_duplicate`.
#[tokio::test]
async fn a_duplicate_after_registration_fails_the_backend_start() {
    let mut h = start().await;
    let original = h.read(SERVER);
    let twice = "const twice = async () => {}\nhooks.after('notes/notes', 'update', twice)\nhooks.after('notes/notes', 'update', twice)\n";
    h.send_one(h.write(SERVER, &format!("{original}{twice}")));
    let (state, _, message) = backend(&mut h).await;
    assert_eq!(state, BackendState::Failed);
    assert!(message.as_deref().is_some_and(|m| m.contains("after_hook_duplicate")), "{message:?}");
}

/// Plan wrong-side-imports, ruling 18: server code that imports a file of a `client.only` folder fails the backend with
/// `client_code_imported` and the chain; the fix runs it again.
#[tokio::test]
async fn a_client_only_import_fails_the_backend_then_its_fix() {
    let manifest = std::fs::read_to_string(example().join("packages/notes/manifest.ts")).unwrap();
    assert!(manifest.contains("client: {"), "{manifest}");
    let manifest = manifest.replacen("client: {", "client: {\n        only: ['client'],", 1);
    let files = [("packages/notes/manifest.ts", manifest.as_str()), ("packages/notes/client/x.ts", "export const x = 'client'\n")];
    let mut h = Harness::start(&example(), &files, |_| {}).await;
    let original = h.read(SERVER);
    h.send_one(h.write(SERVER, &format!("import {{ x }} from '../client/x'\n{original}\nlog.info(x)\n")));
    let (state, _, message) = backend(&mut h).await;
    assert_eq!(state, BackendState::Failed, "{message:?}");
    let message = message.unwrap_or_default();
    // The event carries the message of the error, not its code.
    assert!(message.contains("client code cannot be imported by server code"), "{message}");
    assert!(message.contains("import chain: packages/notes/server/index.ts > packages/notes/client/x.ts"), "{message}");
    h.send_one(h.write(SERVER, &original.replace(HOOK_RETURN, HOOK_NEW)));
    assert_eq!(backend(&mut h).await.0, BackendState::Restarted);
}

#[tokio::test]
async fn a_rule_change_gives_a_new_schema_version_and_reload() {
    let mut h = start().await;
    let mut page = page(&mut h).await;
    let (_client, ready) = alice(&h).await;
    h.send_one(replace(&h, SCHEMA, "eq(user.role, 'admin')", "eq(user.role, 'owner')"));
    let (state, version, _) = backend(&mut h).await;
    assert_eq!(state, BackendState::Restarted);
    assert_ne!(version, ready["schemaVersion"].as_str().unwrap(), "a rule is part of the schema version");
    let (frame, _) = page.next_of("reload").await;
    assert_eq!(frame["reason"], "schema version", "{frame}");
}

/// `ferrobase types --app <app>` on the copy: dev mode writes nothing in the app (spec 5d), so after a change of the
/// fields of a schema the user runs the command, and the server code of the example imports its field module.
async fn types(h: &Harness) {
    let outcome = ferrobase::types_command::run(&h.app).await.unwrap();
    assert_eq!(outcome.code, 0, "{}", outcome.stderr);
}

/// The merge of 3a and 5d: dev mode writes nothing in the app, so after a change of the fields of a schema, server code
/// that imports the field module of `ferrobase types` fails to load with `server_fields_stale`, and the running backend
/// stays. After the command, the next batch loads.
#[tokio::test]
async fn a_field_change_needs_ferrobase_types_and_the_old_backend_runs_until_then() {
    let mut h = start().await;
    let (mut client, _) = alice(&h).await;
    h.send_one(replace(&h, SCHEMA, PRIVATE, &format!("{PRIVATE}\n            pinned: bool({{ default: false }}),")));
    let (state, _, message) = backend(&mut h).await;
    assert_eq!(state, BackendState::Failed, "{message:?}");
    assert!(message.as_deref().is_some_and(|m| m.contains("ferrobase types")), "{message:?}");
    assert_eq!(client.write("w1", note("n1", "one")).await["ok"], true, "the old backend runs");
    types(&h).await;
    h.send_one(FileChange { path: h.path("packages/notes/server/ferrobase-fields.ts"), kind: ChangeKind::Update });
    assert_eq!(backend(&mut h).await.0, BackendState::Pending);
}

#[tokio::test]
async fn a_new_field_with_no_migration_is_pending() {
    let mut h = start().await;
    let mut page = page(&mut h).await;
    let (mut client, _) = alice(&h).await;
    let change = replace(&h, SCHEMA, PRIVATE, &format!("{PRIVATE}\n            pinned: bool({{ default: false }}),"));
    types(&h).await;
    h.send_one(change);
    // The web build imports the schema: the batch's `built`, then its `backend`.
    let (build, _) = built(&mut h).await;
    let (state, _, message) = backend(&mut h).await;
    assert_eq!(state, BackendState::Pending, "{message:?}");
    let (frame, _) = page.next_of("error").await;
    assert_eq!(frame["kind"], "schema", "{frame}");
    assert!(frame.to_string().contains("ferrobase migrate generate --app"), "{frame}");
    assert!(frame.to_string().contains("pinned"), "{frame}");
    // The page gets the frame of the module change of this batch too.
    let (reload, _) = page.next_of("reload").await;
    assert_eq!(reload["build"], build, "{reload}");
    // The running backend stays: a write and a read work.
    assert_eq!(client.write("w1", note("n1", "one")).await["ok"], true);
    assert_eq!(titles(&h).await.len(), 1);
    let outcome = ferrobase::migrate::generate(&generate_args(&h, "notes", "add_pinned")).await.unwrap();
    assert_eq!(outcome.code, 0, "{}", outcome.stderr);
    h.send_one(FileChange { path: h.path("packages/notes/migrations/0006_add_pinned.sql"), kind: ChangeKind::Create });
    assert_eq!(backend(&mut h).await.0, BackendState::Restarted);
    let (frame, _) = page.next_of("reload").await;
    assert_eq!(frame["reason"], "schema version", "{frame}");
}

/// The extra fields of `users`: a new `<app>/users.ts` (that no bundle read before) makes the backend pending with the
/// command of the app's migration; the new file `<app>/migrations/0001_nickname.sql` restarts it with the merged schema,
/// so a client writes its own `nickname` and another client reads it.
#[tokio::test]
async fn a_new_users_ts_and_its_app_migration_restart_the_backend() {
    let mut h = start().await;
    let users = "import { and, eq, extendUsers, text, user } from '@ferrobase/client/schema'\n\
                 export default extendUsers({ fields: { nickname: text() }, fieldRules: { nickname: { read: () => and(), write: (row) => eq(row.id, user.id) } } })\n";
    let change = h.write("users.ts", users);
    types(&h).await;
    h.send_one(change);
    let (state, _, message) = backend(&mut h).await;
    assert_eq!(state, BackendState::Pending, "{message:?}");
    assert!(message.as_deref().is_some_and(|m| m.contains("--package app") && m.contains("nickname")), "{message:?}");
    let outcome = ferrobase::migrate::generate(&generate_args(&h, "app", "nickname")).await.unwrap();
    assert_eq!(outcome.code, 0, "{}", outcome.stderr);
    h.send_one(FileChange { path: h.path("migrations/0001_nickname.sql"), kind: ChangeKind::Create });
    assert_eq!(backend(&mut h).await.0, BackendState::Restarted);

    let (mut alice, _) = alice(&h).await;
    let (mut bob, _) = Client::connect_with_token(h.port, &token(&h, "bob").await).await;
    bob.send(json!({"t": "sub", "id": "s1", "collection": "users", "where": null})).await;
    while bob.next().await["t"] != "snapshot" {}
    let alice_id = test_id("alice");
    let set = json!([{"op": "update", "collection": "users", "id": alice_id, "set": {"nickname": "Al"}}]);
    let written = alice.write("w1", set).await;
    assert_eq!(written["ok"], true, "{written}");
    let change = loop {
        let message = bob.next().await;
        if message["t"] == "change" && message["row"]["id"] == alice_id {
            break message;
        }
    };
    assert_eq!(change["row"]["nickname"], "Al", "{change}");
}

#[tokio::test]
async fn an_applied_migration_that_changed_fails_and_the_old_backend_runs() {
    let mut h = start().await;
    let first = "packages/notes/migrations/0001_init.sql";
    h.send_one(h.write(first, &format!("{}\n", h.read(first))));
    let (state, _, message) = backend(&mut h).await;
    assert_eq!(state, BackendState::Failed);
    assert!(message.as_deref().is_some_and(|m| m.contains("0001_init.sql")), "{message:?}");
    let (mut client, _) = alice(&h).await;
    assert_eq!(client.write("w1", note("n1", "one")).await["ok"], true);
}

#[tokio::test]
async fn equal_inputs_are_unchanged_and_no_socket_closes() {
    let mut h = start().await;
    let (mut client, _) = alice(&h).await;
    h.send_one(FileChange { path: h.path(SERVER), kind: ChangeKind::Update });
    assert_eq!(backend(&mut h).await.0, BackendState::Unchanged);
    let result = client.write("w1", note("n1", "one")).await;
    assert_eq!(result["ok"], true, "the socket stayed open: {result}");
}

/// Plan 4f, final review I1: an edit of only `capabilities` in a manifest changes the grant in force at once in `dev`: the
/// backend restarts when a capability is added and when it is removed.
#[tokio::test]
async fn a_capabilities_only_edit_restarts_the_backend() {
    const MANIFEST: &str = "packages/notes/manifest.ts";
    // The example asks for its listener already (plan 3c-2, Task 8): the edit adds `sql` to that one `capabilities`.
    const SERVER_LINE: &str = "capabilities: { listen: ['hello'] },";
    const WITH: &str = "capabilities: { listen: ['hello'], sql: true },";
    let mut h = start().await;
    h.send_one(replace(&h, MANIFEST, SERVER_LINE, WITH));
    assert_eq!(backend(&mut h).await.0, BackendState::Restarted, "a capability added");
    h.send_one(replace(&h, MANIFEST, WITH, SERVER_LINE));
    assert_eq!(backend(&mut h).await.0, BackendState::Restarted, "a capability removed");
}

#[tokio::test]
async fn after_a_shape_failure_the_sync_path_is_503_and_the_next_batch_recovers() {
    let mut h = start().await;
    let mut page = page(&mut h).await;
    let migration = h.write(
        "packages/notes/migrations/0006_tag.sql",
        "-- ferrobase migration, format 1\n-- up\nALTER TABLE \"notes_notes\" ADD COLUMN \"tag\" TEXT;\n-- down\nALTER TABLE \"notes_notes\" DROP COLUMN \"tag\";\n",
    );
    h.send_one(migration);
    let (state, _, message) = backend(&mut h).await;
    assert_eq!(state, BackendState::Failed, "{message:?}");
    let (frame, _) = page.next_of("error").await;
    assert_eq!(frame["kind"], "backend", "{frame}");
    assert_eq!(ws_refusal(&h).await, Some(503));
    // An applied migration cannot go back: the schema declares the column.
    let change = replace(&h, SCHEMA, PRIVATE, &format!("{PRIVATE}\n            tag: text(),"));
    types(&h).await;
    h.send_one(change);
    let (state, _, message) = backend(&mut h).await;
    assert_eq!(state, BackendState::Restarted, "{message:?}");
    let (_client, ready) = alice(&h).await;
    assert_eq!(ready["t"], "ready", "{ready}");
}

#[tokio::test]
async fn a_package_directory_that_is_added_restarts_and_reloads() {
    let mut h = start().await;
    let mut page = page(&mut h).await;
    common::manifest::write_manifest(&h.app, "tags", &[]);
    let schema = h.write(
        "packages/tags/schema.ts",
        "import { and, collection, defineSchema, text } from '@ferrobase/client/schema'\n\nexport default defineSchema({\n    tags: collection({\n        fields: { name: text({ required: true }) },\n        rules: { read: () => and(), create: () => and(), update: () => and(), delete: () => and() },\n    }),\n})\n",
    );
    std::fs::create_dir_all(h.path("packages/tags/migrations")).unwrap();
    let outcome = ferrobase::migrate::generate(&generate_args(&h, "tags", "init")).await.unwrap();
    assert_eq!(outcome.code, 0, "{}", outcome.stderr);
    let migration = FileChange { path: h.path("packages/tags/migrations/0001_init.sql"), kind: ChangeKind::Create };
    // A new package changes the field module that the server code imports.
    types(&h).await;
    // The watcher names the files of a new directory, not the directory.
    h.send(vec![vec![schema, migration]]);
    let build = built(&mut h).await.0;
    let (state, _, message) = backend(&mut h).await;
    assert_eq!(state, BackendState::Restarted, "{message:?}");
    let (frame, _) = page.next_of("reload").await;
    assert_eq!(frame["build"], build, "{frame}");
}

/// A package that gets its first migration: the new schema is `pending` once. The empty `migrations/` directory that
/// comes before the file runs no backend procedure, so the next backend event is the restart of the file.
#[tokio::test]
async fn a_first_migration_gives_one_pending() {
    let mut h = start().await;
    let _page = page(&mut h).await;
    common::manifest::write_manifest(&h.app, "tags", &[]);
    let schema = h.write(
        "packages/tags/schema.ts",
        "import { and, collection, defineSchema, text } from '@ferrobase/client/schema'\n\nexport default defineSchema({\n    tags: collection({\n        fields: { name: text({ required: true }) },\n        rules: { read: () => and(), create: () => and(), update: () => and(), delete: () => and() },\n    }),\n})\n",
    );
    types(&h).await;
    h.send_one(schema);
    let (state, _, message) = backend(&mut h).await;
    assert_eq!(state, BackendState::Pending, "{message:?}");
    std::fs::create_dir_all(h.path("packages/tags/migrations")).unwrap();
    h.send_one(FileChange { path: h.path("packages/tags/migrations"), kind: ChangeKind::Create });
    // The session takes the batches in order: the `built` of a later module change tells that it classified the
    // directory, which is still empty. No backend event comes before it.
    h.send_one(replace(&h, "app/index.tsx", "users[0]?.role === 'admin'", "users[0]?.role === 'admins'"));
    loop {
        match h.event().await {
            Event::Built { changed, .. } if changed.iter().any(|path| path == "app/index.tsx") => break,
            Event::Backend { state, message, .. } => panic!("the empty directory gave a backend event: {state:?} {message:?}"),
            _ => {}
        }
    }
    let outcome = ferrobase::migrate::generate(&generate_args(&h, "tags", "init")).await.unwrap();
    assert_eq!(outcome.code, 0, "{}", outcome.stderr);
    h.send_one(FileChange { path: h.path("packages/tags/migrations/0001_init.sql"), kind: ChangeKind::Create });
    let (state, _, message) = backend(&mut h).await;
    assert_eq!(state, BackendState::Restarted, "{message:?}");
}

/// A manifest of `crm` that declares the int setting `syncDays` (no schema: the package has settings only).
fn crm_with_setting(h: &Harness) -> FileChange {
    h.write(
        "packages/crm/manifest.ts",
        "export default { name: 'crm', version: '1.0.0', description: 'Test package crm', peerVersions: { ferrobase: '*' }, config: { syncDays: { type: 'int', default: 30, description: 'Days' } } }\n",
    )
}

/// The settings of a package are resolved again at each backend start: a package that the session adds has its layers
/// checked against its declared keys (review of Task 5, finding 1). The value was given at the start, when no package
/// declared the key.
#[tokio::test]
async fn a_package_added_in_a_session_gets_its_settings_checked() {
    let mut h = Harness::start(&example(), &[], |options| {
        options.settings.auth.set.push(("pkg.crm.syncDays".to_string(), "abc".to_string()));
    })
    .await;
    h.send_one(crm_with_setting(&h));
    let (state, _, message) = backend(&mut h).await;
    assert_eq!(state, BackendState::Failed, "{message:?}");
    let text = message.unwrap_or_default();
    assert!(text.contains("package_setting_invalid") && text.contains("pkg.crm.syncDays") && !text.contains("abc"), "{text}");
}

/// Task 13 of plan 4c (spec 18): `dev` has no `--allow-uninstall`; a package that the session recorded and then lost
/// stops the dev backend with `package_removed` and the hint to delete the dev data.
#[tokio::test]
async fn a_lost_package_stops_the_dev_backend_with_the_dev_hint() {
    let mut h = start().await;
    h.send_one(h.write(
        "packages/crm/manifest.ts",
        "export default { name: 'crm', version: '1.0.0', description: 'Test package crm', peerVersions: { ferrobase: '*' } }\n",
    ));
    let (state, _, message) = backend(&mut h).await;
    assert_eq!(state, BackendState::Restarted, "{message:?}");
    let manifest = h.path("packages/crm/manifest.ts");
    std::fs::remove_dir_all(h.path("packages/crm")).unwrap();
    h.send_one(FileChange { path: manifest, kind: ChangeKind::Delete });
    let (state, _, message) = backend(&mut h).await;
    assert_eq!(state, BackendState::Failed, "{message:?}");
    let text = message.unwrap_or_default();
    assert!(text.contains("package_removed") && text.contains("crm") && text.contains("delete the dev data directory"), "{text}");
}

/// M3 of the review of Task 13 (spec 18): `dev` has no `--allow-downgrade`; a package that the session recorded at a newer
/// version than the app now has stops the dev backend with `package_ahead` and the hint to delete the dev data.
#[tokio::test]
async fn an_older_package_stops_the_dev_backend_with_the_dev_hint() {
    let mut h = start().await;
    let manifest = |version: &str| {
        format!(
            "export default {{ name: 'crm', version: '{version}', description: 'Test package crm', peerVersions: {{ ferrobase: '*' }} }}\n"
        )
    };
    h.send_one(h.write("packages/crm/manifest.ts", &manifest("1.0.1")));
    let (state, _, message) = backend(&mut h).await;
    assert_eq!(state, BackendState::Restarted, "{message:?}");
    // A version alone changes no input of the backend: a change of the server code makes it start again.
    let older = h.write("packages/crm/manifest.ts", &manifest("1.0.0"));
    h.send(vec![vec![older, replace(&h, SERVER, HOOK_RETURN, HOOK_NEW)]]);
    let (state, _, message) = backend(&mut h).await;
    assert_eq!(state, BackendState::Failed, "{message:?}");
    let text = message.unwrap_or_default();
    assert!(text.contains("package_ahead") && text.contains("crm") && text.contains("delete the dev data directory"), "{text}");
}

/// The twin: a value of the right type restarts the backend, since the settings of the pool changed.
#[tokio::test]
async fn a_package_added_in_a_session_with_a_good_value_restarts_the_backend() {
    let mut h = Harness::start(&example(), &[], |options| {
        options.settings.auth.set.push(("pkg.crm.syncDays".to_string(), "9".to_string()));
    })
    .await;
    h.send_one(crm_with_setting(&h));
    let (state, _, message) = backend(&mut h).await;
    assert_eq!(state, BackendState::Restarted, "{message:?}");
}

/// Review of Task 19: a failed load, then a batch with only the Create of the file that it did not find.
async fn a_missing_file_then_its_create(import: &str, tsconfig_alias: bool, missing: &str) {
    let mut h = start().await;
    let mut changes = Vec::new();
    if tsconfig_alias {
        changes.push(replace(
            &h,
            "tsconfig.json",
            "\"~/*\": [\"./*\"],",
            "\"~/*\": [\"./*\"], \"@h/*\": [\"./packages/notes/server/h/*\"],",
        ));
    }
    let server = h.read(SERVER);
    changes.push(h.write(
        SERVER,
        &format!("import {{ prefix }} from '{import}'\n{}", server.replace(HOOK_RETURN, "record.title = prefix + record.title.trim()")),
    ));
    h.send(vec![changes]);
    let (state, _, message) = backend(&mut h).await;
    assert_eq!(state, BackendState::Failed, "{message:?}");
    let create = h.write(missing, "export const prefix = 'H:'\n");
    let layout = h.hooks.layout();
    assert!(classify(&layout, &create).server, "the Create of {missing} is no Server path: {layout:#?}");
    if tsconfig_alias {
        assert!(layout.backend_failed && !layout.server_read.contains(&create.path), "{layout:#?}");
    } else {
        assert!(layout.server_read.contains(&create.path), "{layout:#?}");
    }
    h.send_one(create);
    let (state, _, message) = backend(&mut h).await;
    assert_eq!(state, BackendState::Restarted, "{message:?}");
    assert!(!h.hooks.layout().backend_failed);
}

#[tokio::test]
async fn a_failed_load_then_a_create_of_the_missing_file_restarts() {
    a_missing_file_then_its_create("./helpers", false, "packages/notes/server/helpers.ts").await;
}

#[tokio::test]
async fn a_failed_load_then_a_create_of_the_file_of_an_alias_restarts() {
    a_missing_file_then_its_create("@h/a", true, "packages/notes/server/h/a.ts").await;
}

/// Review of Task 19: the files of a package that a failed load did not reach stay in the Server list.
#[tokio::test]
async fn a_failed_load_keeps_the_files_of_the_last_good_load() {
    let mut h = start().await;
    let before = h.hooks.layout().server_read;
    assert!(before.contains(&h.path(SERVER)), "{before:#?}");
    h.send_one(h.write(SCHEMA, "export default (\n"));
    assert_eq!(backend(&mut h).await.0, BackendState::Failed);
    let after = h.hooks.layout().server_read;
    let lost: Vec<&PathBuf> = before.difference(&after).collect();
    assert!(lost.is_empty(), "a failed load dropped {lost:#?}");
}

/// Ruling of the review of Task 13 (M7): with no backend running (a failed load), a path below `/api/notes` is `503
/// server_busy` with `Retry-After` (the backend is on its way), and not `404`. A path below `/api/auth` is the router of
/// auth, which has no backend either: a plain 503.
#[tokio::test]
async fn with_no_backend_a_route_path_is_503_server_busy_with_retry_after() {
    let mut h = start().await;
    let mut page = page(&mut h).await;
    a_shape_failure(&mut h, &mut page).await;
    assert_eq!(ws_refusal(&h).await, Some(503), "no backend runs");
    for path in ["/api/notes/hello", "/api/notes"] {
        let (status, body) = h.get(path).await;
        assert_eq!(status, 503, "{path}: {body}");
        let body: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(body["error"]["code"], "server_busy", "{path}: {body}");
        let (status, headers) = h.raw(&format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{}", h.port)).await;
        assert_eq!(status, 503, "{path}");
        assert!(headers.contains(&("retry-after".to_string(), "1".to_string())), "{path}: {headers:?}");
    }
    // A path below `/api/auth` is the router of auth (1c), which a failed load takes out: a plain 503.
    assert_eq!(h.get("/api/auth/nothing").await.0, 503);
}

/// Required by the review of Task 20: a stop that fails is `failed` with its message, and the session opens no backend
/// on the data directory again: each later Server batch gives the same failure. The test holds a write of the running
/// database and fires the limit of the stop.
#[tokio::test]
async fn a_stop_that_fails_is_failed_and_opens_nothing_again() {
    let mut h = start().await;
    let mut page = page(&mut h).await;
    let (mut client, _) = alice(&h).await;
    // The stop ends only when the test fires its limit: no clock ends it.
    h.hooks.take_stop_limit();
    let held = h.hooks.hold_write();
    // A new migration file: the procedure goes to the stop (step 3, a read on the writer, is for no new file).
    h.send_one(h.write("packages/notes/migrations/0006_x.sql", "SELECT 1;\n"));
    // The stop closed the sync socket and waits for the held write. An upgrade waits for the new backend (the gap of a
    // restart), at most to the limit of the stop: when the test fires the limit, it gets 503.
    assert_eq!(client.read_close().await.map(|(code, _)| code), Some(1012));
    let upgrade = ferrobase_log::spawn(Client::try_connect_raw(h.port, None));
    tokio::time::timeout(HANG_GUARD, h.hooks.until_upgrade_waits()).await.expect("the upgrade did not reach the gap");
    h.hooks.fire_stop_limit();
    let answer = tokio::time::timeout(HANG_GUARD, upgrade).await.expect("hang guard: the upgrade of /ws got no answer").unwrap();
    assert_eq!(answer.err(), Some(503));
    let (state, _, message) = backend(&mut h).await;
    assert_eq!(state, BackendState::Failed);
    let message = message.unwrap();
    assert!(message.contains("did not stop"), "{message}");
    let (frame, _) = page.next_of("error").await;
    assert_eq!(frame["kind"], "backend", "{frame}");
    assert_eq!(ws_refusal(&h).await, Some(503));
    drop(held);
    h.send_one(replace(&h, SERVER, HOOK_RETURN, HOOK_NEW));
    let (state, _, again) = backend(&mut h).await;
    assert_eq!((state, again.as_deref()), (BackendState::Failed, Some(message.as_str())));
    assert_eq!(ws_refusal(&h).await, Some(503));
}

/// A new migration file that adds a column that `schema.ts` does not declare: step 6 fails, and no backend runs.
async fn a_shape_failure(h: &mut Harness, page: &mut DevSocket) {
    let migration = h.write(
        "packages/notes/migrations/0006_tag.sql",
        "-- ferrobase migration, format 1\n-- up\nALTER TABLE \"notes_notes\" ADD COLUMN \"tag\" TEXT;\n-- down\nALTER TABLE \"notes_notes\" DROP COLUMN \"tag\";\n",
    );
    h.send_one(migration);
    let (state, _, message) = backend(h).await;
    assert_eq!(state, BackendState::Failed, "{message:?}");
    let (frame, _) = page.next_of("error").await;
    assert_eq!(frame["kind"], "backend", "{frame}");
}

/// Review of Task 24, item 1 (probe p4): after a step-6 failure no backend runs, and the start that fixes it compares
/// its schema version with the version of the last backend that ran. A new version is rule 3 of spec 10: the page's
/// `reload` says "schema version".
#[tokio::test]
async fn the_fix_of_a_shape_failure_reloads_for_the_schema_version() {
    let mut h = start().await;
    let mut page = page(&mut h).await;
    let (_client, ready) = alice(&h).await;
    a_shape_failure(&mut h, &mut page).await;
    let change = replace(&h, SCHEMA, PRIVATE, &format!("{PRIVATE}\n            tag: text(),"));
    types(&h).await;
    h.send_one(change);
    let (build, _) = built(&mut h).await;
    let (state, version, message) = backend(&mut h).await;
    assert_eq!(state, BackendState::Restarted, "{message:?}");
    assert_ne!(version, ready["schemaVersion"].as_str().unwrap());
    let (frame, _) = page.next_of("reload").await;
    assert_eq!(frame["build"], build, "{frame}");
    assert_eq!(frame["reason"], "schema version", "{frame}");
}

/// Review of Task 24, item 3: when the new inputs do not start (before their migrations) and the last inputs do not
/// start again either, the `failed` message has both errors, and no backend runs (`/ws` is 503). The next Server batch
/// starts a backend (the steps 2 and 3 are skipped with no running backend).
#[tokio::test]
async fn a_restart_whose_last_backend_does_not_start_again_reports_both_errors() {
    let mut h = start().await;
    h.hooks.fail_start();
    h.hooks.fail_start();
    h.send_one(replace(&h, SERVER, HOOK_RETURN, HOOK_NEW));
    let (state, _, message) = backend(&mut h).await;
    assert_eq!(state, BackendState::Failed, "{message:?}");
    let message = message.unwrap();
    assert!(message.contains("test hook: start 1 failed") && message.contains("test hook: start 2 failed"), "{message}");
    assert_eq!(ws_refusal(&h).await, Some(503));
    h.send_one(replace(&h, SERVER, "'NEW:'", "'NEWER:'"));
    let (state, _, message) = backend(&mut h).await;
    assert_eq!(state, BackendState::Restarted, "{message:?}");
    assert_eq!(ws_refusal(&h).await, None);
}

/// Review of Task 24, item 3: a start whose thread panicked is `failed` with the panic's message. Its database can be in
/// any state, so it is not taken as "unchanged": the last inputs do not start again, and `/ws` is 503.
#[tokio::test]
async fn a_start_that_panics_is_failed_with_its_message() {
    let mut h = start().await;
    h.hooks.panic_start();
    h.send_one(replace(&h, SERVER, HOOK_RETURN, HOOK_NEW));
    let (state, _, message) = backend(&mut h).await;
    assert_eq!(state, BackendState::Failed, "{message:?}");
    assert!(message.as_deref().is_some_and(|m| m.contains("test hook: the start panicked")), "{message:?}");
    assert_eq!(ws_refusal(&h).await, Some(503));
}

/// Ruling (Task 26): a start whose thread panicked can leave its database open in the process, as a stop that failed
/// does. So the session opens no backend on the data directory again: each later Server batch gives the same failure.
#[tokio::test]
async fn a_start_that_panics_opens_nothing_again() {
    let mut h = start().await;
    h.hooks.panic_start();
    h.send_one(replace(&h, SERVER, HOOK_RETURN, HOOK_NEW));
    let (state, _, message) = backend(&mut h).await;
    assert_eq!(state, BackendState::Failed, "{message:?}");
    let message = message.unwrap();
    h.send_one(replace(&h, SERVER, "'NEW:'", "'NEWER:'"));
    let (state, _, again) = backend(&mut h).await;
    assert_eq!((state, again.as_deref()), (BackendState::Failed, Some(message.as_str())));
    assert_eq!(ws_refusal(&h).await, Some(503));
}

/// Review 27: the first signal during a restart cancels the turn, but not the start on its thread. The loop keeps the
/// lock of the data directory and waits for that start before it ends: its migration commits, and its database stops,
/// before the caller can exit. The test holds the start (a test hook) before its migration, not a timed signal.
#[tokio::test]
async fn a_signal_during_a_restart_waits_for_the_start_with_the_lock_held() {
    let mut h = start().await;
    let (entered, release) = h.hooks.hold_start();
    let migration = "-- ferrobase migration, format 1\n-- up\nUPDATE \"notes_notes\" SET \"title\" = \"title\";\n-- down\nSELECT 1;\n";
    h.send_one(h.write("packages/notes/migrations/0006_probe.sql", migration));
    tokio::time::timeout(HANG_GUARD, entered).await.expect("the start did not run").unwrap();
    let mut run = h.signal();
    h.until_listener_closed().await;
    let hooks = h.hooks.clone();
    let waits = async {
        tokio::select! {
            biased;
            ended = &mut run => panic!("the loop ended while the cancelled start still ran: {ended:?}"),
            () = hooks.until_cancelled_awaited() => {}
        }
    };
    tokio::time::timeout(HANG_GUARD, waits).await.expect("the loop did not wait for the cancelled start");
    let lock = std::fs::OpenOptions::new().write(true).open(h.data.join("lock")).unwrap();
    assert!(matches!(lock.try_lock(), Err(std::fs::TryLockError::WouldBlock)), "the lock of the data directory is free");
    drop(release);
    tokio::time::timeout(HANG_GUARD, run).await.expect("the loop did not end within the hang guard").unwrap().unwrap();
    // The start ran to its end: its migration is committed, and its database stopped (the lock is free).
    // The test counts the holders of the lock in this process.
    assert_eq!(h.hooks.lock_holders(), 0, "the process holds the lock of the data directory after the loop");
    let db =
        ferrobase_data::connection::open_with_flags(h.data.join("db/data.sqlite"), rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let applied: i64 = db.query_row("SELECT count(*) FROM _migrations WHERE name LIKE '0006_probe%'", [], |row| row.get(0)).unwrap();
    assert_eq!(applied, 1, "the migration of the cancelled start is committed");
}

/// An upgrade of `/ws` in the gap of a restart (the old backend stopped, the new one is held before its start) waits
/// for the new backend and gets a working socket, not 503: a page that reconnects in the gap writes no console error.
#[tokio::test]
async fn an_upgrade_in_the_gap_of_a_restart_gets_the_socket_of_the_new_backend() {
    let mut h = start().await;
    let token = token(&h, "alice").await;
    let (entered, release) = h.hooks.hold_start();
    h.send_one(replace(&h, SERVER, HOOK_RETURN, HOOK_NEW));
    tokio::time::timeout(HANG_GUARD, entered).await.expect("the start did not run").unwrap();
    let upgrade = ferrobase_log::spawn(Client::try_connect_raw(h.port, None));
    tokio::time::timeout(HANG_GUARD, h.hooks.until_upgrade_waits()).await.expect("the upgrade did not reach the gap");
    drop(release);
    let answer = tokio::time::timeout(HANG_GUARD, upgrade).await.expect("hang guard: the upgrade of /ws got no answer").unwrap();
    let mut client = match answer {
        Ok(client) => client,
        Err(status) => panic!("the upgrade in the gap was refused with {status}"),
    };
    client.send(json!({"t": "hello", "protocol": ferrobase_sync::protocol::PROTOCOL_VERSION, "token": token})).await;
    let ready = client.next().await;
    assert_eq!(ready["t"], "ready", "{ready}");
    assert_eq!(backend(&mut h).await.0, BackendState::Restarted);
}

/// The twin: an upgrade in the gap of a restart whose new backend does not come gets 503 at the bound (the limit of a
/// stop, which the test fires).
#[tokio::test]
async fn an_upgrade_in_the_gap_of_a_restart_gets_503_at_the_bound() {
    let mut h = start().await;
    h.hooks.take_stop_limit();
    let (entered, release) = h.hooks.hold_start();
    h.send_one(replace(&h, SERVER, HOOK_RETURN, HOOK_NEW));
    tokio::time::timeout(HANG_GUARD, entered).await.expect("the start did not run").unwrap();
    let upgrade = ferrobase_log::spawn(Client::try_connect_raw(h.port, None));
    tokio::time::timeout(HANG_GUARD, h.hooks.until_upgrade_waits()).await.expect("the upgrade did not reach the gap");
    h.hooks.fire_stop_limit();
    let answer = tokio::time::timeout(HANG_GUARD, upgrade).await.expect("hang guard: the upgrade of /ws got no answer").unwrap();
    assert_eq!(answer.err(), Some(503));
    drop(release);
    assert_eq!(backend(&mut h).await.0, BackendState::Restarted);
}

/// The lock of the data directory of `data`, and whether another holder has it.
fn lock_is_held(data: &std::path::Path) -> (std::fs::File, bool) {
    let lock = std::fs::OpenOptions::new().write(true).open(data.join("lock")).unwrap();
    let held = matches!(lock.try_lock(), Err(std::fs::TryLockError::WouldBlock));
    (lock, held)
}

/// Ruling 1 (after Task 29): a stop during the first start of the backend (`dev` drops the future of
/// `DevSession::start` at the first signal) is waited for as a cancelled restart is: the start's thread runs on, and the
/// lock of the data directory is held until `BackendThreads::end` waited for it. The test holds the start (a test hook).
#[tokio::test]
async fn a_stop_during_the_first_start_waits_for_it_with_the_lock_held() {
    let (_dir, app, data) = dev::copy_app(&example(), &[]);
    let threads = BackendThreads::default();
    let (entered, release) = threads.hold_start();
    let mut options = Harness::options(&app, &data, NO_LISTENER_PORT);
    options.threads = threads.clone();
    let (_sender, source) = ChannelSource::new();
    let start = ferrobase_log::spawn(DevSession::start(options, Box::new(source)));
    tokio::time::timeout(HANG_GUARD, entered).await.expect("the start did not run").unwrap();
    start.abort();
    assert!(start.await.err().is_some_and(|error| error.is_cancelled()), "the start was not cancelled");
    assert!(lock_is_held(&data).1, "the lock of the data directory is free while the start runs");
    let mut end = ferrobase_log::spawn({
        let threads = threads.clone();
        async move { threads.end().await }
    });
    let waits = async {
        tokio::select! {
            biased;
            ended = &mut end => panic!("the end did not wait for the cancelled start: {ended:?}"),
            () = threads.until_cancelled_awaited() => {}
        }
    };
    tokio::time::timeout(HANG_GUARD, waits).await.expect("the end did not wait for the cancelled start");
    assert!(lock_is_held(&data).1, "the lock of the data directory is free while the end waits");
    drop(release);
    tokio::time::timeout(HANG_GUARD, end).await.expect("the end did not end within the hang guard").unwrap().unwrap();
    assert_eq!(threads.lock_holders(), 0, "the process holds the lock of the data directory after the end");
    let db = ferrobase_data::connection::open_with_flags(data.join("db/data.sqlite"), rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let applied: i64 = db.query_row("SELECT count(*) FROM _migrations", [], |row| row.get(0)).unwrap();
    assert!(applied > 0, "the migrations of the cancelled start are committed");
}

/// Concern 3 of Task 30 (ruling): a stop during the first web build, after the backend started, gives the backend its
/// orderly stop: the end waits for it with the lock of the data directory held. The test holds the session before its
/// first web build (a test hook).
#[tokio::test]
async fn a_stop_during_the_first_build_stops_the_backend_in_order() {
    let (_dir, app, data) = dev::copy_app(&example(), &[]);
    let threads = BackendThreads::default();
    let (entered, release) = threads.hold_first_build();
    let mut options = Harness::options(&app, &data, NO_LISTENER_PORT);
    options.threads = threads.clone();
    let (_sender, source) = ChannelSource::new();
    let start = ferrobase_log::spawn(DevSession::start(options, Box::new(source)));
    tokio::time::timeout(HANG_GUARD, entered).await.expect("the first build was not reached").unwrap();
    start.abort();
    assert!(start.await.err().is_some_and(|error| error.is_cancelled()), "the start was not cancelled");
    drop(release);
    assert!(lock_is_held(&data).1, "the lock of the data directory is free while the backend stops");
    tokio::time::timeout(HANG_GUARD, threads.end()).await.expect("the end did not end within the hang guard").unwrap();
    // The end took the stop of the backend (the count is kept; the wait ends at once when it is above 0).
    tokio::time::timeout(HANG_GUARD, threads.until_cancelled_awaited()).await.expect("the end did not wait for the stop of the backend");
    assert_eq!(threads.lock_holders(), 0, "the process holds the lock of the data directory after the end");
}

/// Review 29, item 5: the last close of a second signal also closes the database of a start that still runs (the
/// start is held after its database opened). The start then fails, and the end waits for it.
#[tokio::test]
async fn the_last_close_closes_the_database_of_a_start_that_runs() {
    let (_dir, app, data) = dev::copy_app(&example(), &[]);
    let threads = BackendThreads::default();
    let (entered, release) = threads.hold_start_after_open();
    let mut options = Harness::options(&app, &data, NO_LISTENER_PORT);
    options.threads = threads.clone();
    let (_sender, source) = ChannelSource::new();
    let start = ferrobase_log::spawn(DevSession::start(options, Box::new(source)));
    tokio::time::timeout(HANG_GUARD, entered).await.expect("the start did not open its database").unwrap();
    start.abort();
    assert!(start.await.err().is_some_and(|error| error.is_cancelled()), "the start was not cancelled");
    let closed = threads.close_starting_within(HANG_GUARD).await;
    assert_eq!(closed, 1, "the last close did not close the database of the start");
    drop(release);
    tokio::time::timeout(HANG_GUARD, threads.end()).await.expect("the end did not end within the hang guard").unwrap();
    assert_eq!(threads.lock_holders(), 0, "the process holds the lock of the data directory after the end");
}

/// Ruling 2 (after Task 29): a signal during the stop of the old backend in a restart cancels the turn, but not the
/// stop: the loop waits for it, with the lock of the data directory held. The test holds a write, so the stop waits for
/// the writer.
#[tokio::test]
async fn a_signal_during_the_stop_of_a_restart_waits_for_the_stop_with_the_lock_held() {
    let mut h = start().await;
    h.hooks.take_stop_limit();
    let held = h.hooks.hold_write();
    let migration = "-- ferrobase migration, format 1\n-- up\nUPDATE \"notes_notes\" SET \"title\" = \"title\";\n-- down\nSELECT 1;\n";
    h.send_one(h.write("packages/notes/migrations/0006_probe.sql", migration));
    tokio::time::timeout(HANG_GUARD, h.hooks.until_stop_started()).await.expect("the stop of the restart did not start");
    let mut run = h.signal();
    h.until_listener_closed().await;
    let hooks = h.hooks.clone();
    let waits = async {
        tokio::select! {
            biased;
            ended = &mut run => panic!("the loop ended while the cancelled stop still ran: {ended:?}"),
            () = hooks.until_cancelled_awaited() => {}
        }
    };
    tokio::time::timeout(HANG_GUARD, waits).await.expect("the loop did not wait for the cancelled stop");
    assert!(lock_is_held(&h.data).1, "the lock of the data directory is free while the stop runs");
    drop(held);
    tokio::time::timeout(HANG_GUARD, run).await.expect("the loop did not end within the hang guard").unwrap().unwrap();
    assert_eq!(h.hooks.lock_holders(), 0, "the process holds the lock of the data directory after the loop");
}

/// Review of Task 24, item 4: the check of the tables (step 3) waits for the writer, and it does not hold the loop: while
/// it waits for a held write, a lazy request gets its answer. When the write ends, the procedure goes on.
#[tokio::test]
async fn the_check_of_the_tables_does_not_hold_the_loop() {
    let mut h = start().await;
    let socket = page(&mut h).await;
    h.hooks.take_stop_limit();
    let held = h.hooks.hold_write();
    // A server file only: no new migration file, so step 3 reads the running database.
    h.send_one(replace(&h, SERVER, HOOK_RETURN, HOOK_NEW));
    tokio::time::timeout(ferrobase_sync::test_support::HANG_GUARD, h.hooks.until_check_started())
        .await
        .expect("the check of the tables did not start");
    let lazy = tokio::time::timeout(ferrobase_sync::test_support::HANG_GUARD, h.lazy("app/index.tsx?rolldown-lazy=1", &socket.client))
        .await
        .expect("the lazy request got no answer while the check of the tables waited");
    assert_eq!(lazy.0, 200, "{}", lazy.1);
    drop(held);
    let (state, _, message) = backend(&mut h).await;
    assert_eq!(state, BackendState::Restarted, "{message:?}");
}

// The backend procedure for phones (`docs/specs/2026-12-10-native-dev-5e-design.md`, section 18; Task 17 of 5e).

/// The files of the notes package of `e2e/fixture-dev` (its schema, its migrations and its server code), as paths below
/// the app and their text.
fn notes_package() -> Vec<(String, String)> {
    ["packages/notes"]
        .into_iter()
        .flat_map(|directory| {
            let root = repo().join("e2e/fixture-dev").join(directory);
            walkdir::WalkDir::new(&root)
                .into_iter()
                .map(Result::unwrap)
                .filter(|entry| entry.file_type().is_file())
                .map(|entry| {
                    let relative = entry.path().strip_prefix(&root).unwrap().to_string_lossy().replace('\\', "/");
                    (format!("{directory}/{relative}"), std::fs::read_to_string(entry.path()).unwrap())
                })
                .collect::<Vec<_>>()
        })
        .collect()
}

/// A session with the Android engine on a copy of the native fixture with the notes package of `e2e/fixture-dev`, and
/// the users alice and bob (`token`, which makes them through the control socket).
async fn android_with_notes() -> Harness {
    let files = notes_package();
    let added: Vec<(&str, &str)> = files.iter().map(|(path, text)| (path.as_str(), text.as_str())).collect();
    Harness::start_native(&[ferrobase_build::Platform::Android], &added, |_| {}).await
}

/// An upgrade of `/ws` on the loopback listener with the `Host` `host` and the `Origin` `origin`: `Ok` for 101, else
/// the HTTP status. A wait for the answer is a hang, which the guard ends.
async fn sync_upgrade(port: u16, host: &str, origin: &str) -> Result<(), u16> {
    use tokio_tungstenite::tungstenite::{Error, client::IntoClientRequest, http::HeaderValue};
    let mut request = format!("ws://127.0.0.1:{port}/ws").into_client_request().unwrap();
    request.headers_mut().insert("host", HeaderValue::from_str(host).unwrap());
    request.headers_mut().insert("origin", HeaderValue::from_str(origin).unwrap());
    let answer = tokio::time::timeout(HANG_GUARD, tokio_tungstenite::connect_async(request))
        .await
        .expect("hang guard: the upgrade of /ws got no answer");
    match answer {
        Ok(_) => Ok(()),
        Err(Error::Http(response)) => Err(response.status().as_u16()),
        Err(other) => panic!("{other}"),
    }
}

/// An upgrade of `/ws` as the Android emulator sends it: `Host` and `Origin` of `10.0.2.2` with the port.
async fn emulator_upgrade(port: u16) -> Result<(), u16> {
    sync_upgrade(port, &format!("10.0.2.2:{port}"), &format!("http://10.0.2.2:{port}")).await
}

#[tokio::test]
async fn a_sync_upgrade_with_the_emulator_origin_is_accepted_with_native_android() {
    let h = android_with_notes().await;
    assert_eq!(emulator_upgrade(h.port).await, Ok(()));
    h.stop().await;
}

#[tokio::test]
async fn a_sync_upgrade_with_the_emulator_origin_is_refused_with_no_native_android() {
    let h = start().await;
    assert_eq!(emulator_upgrade(h.port).await, Err(403));
    h.stop().await;
}

/// A phone's sync client sends no `Origin` (fact P7): a change of server code closes it with 1012, and it resumes.
#[tokio::test]
async fn a_phone_client_resumes_after_a_server_change() {
    let mut h = android_with_notes().await;
    let (mut client, ready) = alice(&h).await;
    h.send_one(replace(&h, SERVER, HOOK_RETURN, HOOK_NEW));
    let (state, _, message) = backend(&mut h).await;
    assert_eq!(state, BackendState::Restarted, "{message:?}");
    assert_eq!(client.read_close().await.map(|(code, _)| code), Some(1012));
    let (mut again, resumed) = Client::connect_with_token_resuming(h.port, &token(&h, "alice").await, ready["session"].as_str()).await;
    assert_eq!(resumed["resumed"], true, "{resumed}");
    let result = again.write("w1", note("n1", "one")).await;
    assert_eq!(result["ok"], true, "{result}");
    assert_eq!(titles(&h).await, [(test_id("n1"), "NEW:one".to_string())]);
    h.stop().await;
}

#[tokio::test]
async fn a_schema_version_change_sends_reload_to_a_native_client() {
    let mut h = android_with_notes().await;
    let (mut phone, _, first) = h.phone("android").await;
    assert_eq!(first["t"], "ready", "{first}");
    let (_client, ready) = alice(&h).await;
    h.send_one(replace(&h, SCHEMA, "eq(user.role, 'admin')", "eq(user.role, 'owner')"));
    let (state, version, message) = backend(&mut h).await;
    assert_eq!(state, BackendState::Restarted, "{message:?}");
    assert_ne!(version, ready["schemaVersion"].as_str().unwrap(), "a rule is part of the schema version");
    let (frame, _) = phone.next_of("reload").await;
    assert_eq!(frame["reason"], "schema version", "{frame}");
    h.stop().await;
}

/// The hub that the backend procedure makes after a restart gets the origins of the listener again: the emulator's
/// origin is let in, and an origin of another port is not.
#[tokio::test]
async fn the_hub_of_a_restarted_backend_keeps_the_origin_list() {
    let mut h = android_with_notes().await;
    h.send_one(replace(&h, SERVER, HOOK_RETURN, HOOK_NEW));
    let (state, _, message) = backend(&mut h).await;
    assert_eq!(state, BackendState::Restarted, "{message:?}");
    assert_eq!(emulator_upgrade(h.port).await, Ok(()));
    let other = h.port.wrapping_add(1);
    assert_eq!(sync_upgrade(h.port, &format!("10.0.2.2:{}", h.port), &format!("http://10.0.2.2:{other}")).await, Err(403));
    h.stop().await;
}

/// A start of the backend, also each restart of `dev`, runs the sweep of the references and of the blobs: a stray file
/// (a replace mark that no commit settled, and a row of the trash of no blob) is gone after the restart.
#[tokio::test]
async fn a_restart_sweeps_the_files() {
    let mut h = start().await;
    h.hooks.leave_a_stray_file();
    assert_eq!(h.hooks.file_table_counts(), (1, 1, 1), "the stray file was not written");
    h.send_one(replace(&h, SERVER, HOOK_RETURN, HOOK_NEW));
    let (state, _, message) = backend(&mut h).await;
    assert_eq!(state, BackendState::Restarted, "{message:?}");
    assert_eq!(h.hooks.file_table_counts(), (0, 0, 0), "the restart did not sweep the stray file");
    h.stop().await;
}

/// A stop ends the trim task of the backend, at once and with no wait on its hour; a restart ends the trim of the old
/// backend and starts one for the new.
#[tokio::test]
async fn a_stop_ends_the_trim_task() {
    let mut h = start().await;
    assert_eq!(h.hooks.trims(), (1, 0), "the first backend has one running trim");
    h.send_one(replace(&h, SERVER, HOOK_RETURN, HOOK_NEW));
    let (state, _, message) = backend(&mut h).await;
    assert_eq!(state, BackendState::Restarted, "{message:?}");
    assert_eq!(h.hooks.trims(), (2, 1), "the restart did not end the trim of the old backend");
    let hooks = h.hooks.clone();
    h.stop().await;
    assert_eq!(hooks.trims(), (2, 2), "the stop did not end the trim of the running backend");
}

/// W3: the session serves the files routes, also after a restart of its backend (the router reads the files service of
/// the backend that runs).
#[tokio::test]
async fn dev_serves_the_files_routes() {
    let mut h = start().await;
    let upload = || axum::http::Request::post("/api/files").body(axum::body::Body::from("hello")).unwrap();
    let answer = h.request(upload()).await;
    let status = answer.status().as_u16();
    let body: Value = serde_json::from_str(&dev::body(answer).await).unwrap_or(Value::Null);
    assert_eq!((status, body["error"]["code"].as_str()), (401, Some("invalid_token")), "{body}");

    h.send_one(replace(&h, SERVER, HOOK_RETURN, HOOK_NEW));
    let (state, _, message) = backend(&mut h).await;
    assert_eq!(state, BackendState::Restarted, "{message:?}");
    let answer = h.request(upload()).await;
    let status = answer.status().as_u16();
    let body: Value = serde_json::from_str(&dev::body(answer).await).unwrap_or(Value::Null);
    assert_eq!((status, body["error"]["code"].as_str()), (401, Some("invalid_token")), "after the restart: {body}");
    h.stop().await;
}

/// G117: a file download of the type `text/html` from another site passes the layer of the dev router with the headers
/// of `serve`: its own policy `sandbox; default-src 'none'`, no frame header and no `Cross-Origin-Resource-Policy`.
#[tokio::test]
async fn an_html_download_keeps_its_policy_through_the_dev_layer() {
    let h = start().await;
    let bearer = format!("Bearer {}", token(&h, "alice").await);
    let upload = axum::http::Request::post("/api/files")
        .header("authorization", bearer.as_str())
        .header("content-type", "text/html")
        .header("x-file-name", "page.html")
        .body(axum::body::Body::from("<p>PAGE</p>"))
        .unwrap();
    let answer = h.request(upload).await;
    let status = answer.status().as_u16();
    let body: Value = serde_json::from_str(&dev::body(answer).await).unwrap_or(Value::Null);
    assert_eq!((status, body["type"].as_str()), (200, Some("text/html")), "{body}");
    let id = body["id"].as_str().expect("an id");
    let download = axum::http::Request::get(format!("/api/files/{id}"))
        .header("authorization", bearer.as_str())
        .header("sec-fetch-site", "cross-site")
        .body(axum::body::Body::empty())
        .unwrap();
    let answer = h.request(download).await;
    let headers = answer.headers().clone();
    assert_eq!(answer.status().as_u16(), 200, "{headers:?}");
    let policies: Vec<_> = headers.get_all("content-security-policy").iter().collect();
    assert_eq!(policies, ["sandbox; default-src 'none'"], "{headers:?}");
    assert!(headers.get("x-frame-options").is_none(), "{headers:?}");
    assert!(headers.get("cross-origin-resource-policy").is_none(), "{headers:?}");
    assert_eq!(headers.get("x-content-type-options").map(axum::http::HeaderValue::as_bytes), Some(&b"nosniff"[..]), "{headers:?}");
    h.stop().await;
}

/// The rule of plain HTTP of `/api/auth` holds for the push routes in `dev` (as W5 for the file routes): a bearer over
/// plain HTTP from a peer that the session does not list is 403 `insecure_transport` for each method, before the token is
/// read. The twin is `dev_serves_the_push_routes`, whose loopback requests pass.
#[tokio::test]
async fn push_routes_follow_the_plain_http_rule_of_dev() {
    use tower::ServiceExt as _;
    let h = start().await;
    let ask = |method: &str, path: &str, peer: &str| {
        let mut request = axum::http::Request::builder()
            .method(method)
            .uri(path)
            .header("authorization", "Bearer not-read")
            .header("host", format!("127.0.0.1:{}", h.port))
            .body(axum::body::Body::empty())
            .unwrap();
        request.extensions_mut().insert(axum::extract::ConnectInfo(peer.parse::<std::net::SocketAddr>().unwrap()));
        let router = h.plain_peers.clone();
        async move {
            let response = tokio::time::timeout(HANG_GUARD, router.oneshot(request)).await.expect("the request ends").unwrap();
            let status = response.status().as_u16();
            let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await.unwrap();
            let body: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
            (status, body["error"]["code"].as_str().unwrap_or_default().to_string())
        }
    };
    let id = "01ARZ3NDEKTSV4RRFFQ69G5FAV";
    for (method, path) in
        [("POST", "/api/push/devices".to_string()), ("GET", "/api/push/devices".to_string()), ("DELETE", format!("/api/push/devices/{id}"))]
    {
        assert_eq!(ask(method, &path, "10.9.9.8:50000").await, (403, "insecure_transport".to_string()), "{method}");
    }
    h.stop().await;
}

/// The push device routes in a dev session (part 1e-7, Task 8): they read the auth service of the backend that runs, also
/// after a restart of the backend. The twin of the answers is the `401` with no bearer.
#[tokio::test]
async fn dev_serves_the_push_routes() {
    let mut h = start().await;
    let bearer = format!("Bearer {}", token(&h, "alice").await);
    let register = |token: &str| {
        let body = serde_json::json!({ "platform": "android", "token": token, "bundle": "org.example.app", "environment": "production" });
        axum::http::Request::post("/api/push/devices")
            .header("authorization", bearer.as_str())
            .header("content-type", "application/json")
            .body(axum::body::Body::from(body.to_string()))
            .unwrap()
    };
    let list =
        || axum::http::Request::get("/api/push/devices").header("authorization", bearer.as_str()).body(axum::body::Body::empty()).unwrap();
    let answer = h.request(register("tok-dev-1")).await;
    let status = answer.status().as_u16();
    let body: Value = serde_json::from_str(&dev::body(answer).await).unwrap_or(Value::Null);
    assert_eq!(status, 200, "{body}");
    assert!(!body.to_string().contains("tok-dev-1"), "no token in the answer: {body}");

    h.send_one(replace(&h, SERVER, HOOK_RETURN, HOOK_NEW));
    let (state, _, message) = backend(&mut h).await;
    assert_eq!(state, BackendState::Restarted, "{message:?}");
    let answer = h.request(list()).await;
    let status = answer.status().as_u16();
    let body: Value = serde_json::from_str(&dev::body(answer).await).unwrap_or(Value::Null);
    assert_eq!((status, body["devices"].as_array().map(Vec::len)), (200, Some(1)), "after the restart: {body}");

    let none = axum::http::Request::get("/api/push/devices").body(axum::body::Body::empty()).unwrap();
    let answer = h.request(none).await;
    let status = answer.status().as_u16();
    let body: Value = serde_json::from_str(&dev::body(answer).await).unwrap_or(Value::Null);
    assert_eq!((status, body["error"]["code"].as_str()), (401, Some("invalid_token")), "{body}");
    h.stop().await;
}

/// The wiring of `dev`: the operator routes read the auth service of the backend that runs now (plan G16 PR 2).
#[tokio::test]
async fn dev_serves_the_operator_routes() {
    let h = start().await;
    let bearer = format!("Bearer {}", token(&h, "alice").await);
    let me = |bearer: Option<&str>| {
        let request = axum::http::Request::get("/api/ferrobase/v1/operator/me");
        let request = match bearer {
            Some(bearer) => request.header("authorization", bearer),
            None => request,
        };
        request.body(axum::body::Body::empty()).unwrap()
    };
    let answer = h.request(me(Some(&bearer))).await;
    let status = answer.status().as_u16();
    let body: Value = serde_json::from_str(&dev::body(answer).await).unwrap_or(Value::Null);
    assert_eq!((status, &body["user"]["id"]), (200, &json!(test_id("alice"))), "{body}");
    let answer = h.request(me(None)).await;
    assert_eq!(answer.status().as_u16(), 401, "the twin: no bearer");
    h.stop().await;
}

/// V6: a mail of auth in a dev session goes to `<data>/captured-mail.jsonl`, also when the settings of the session ask
/// for SMTP: `dev` always captures (plan 1e-3, ruling 10). The test cannot set `FERROBASE_MAIL_TRANSPORT` in its own
/// process (no `unsafe`), so it gives the same value in the settings of the session, which is the one place where a
/// mail value could reach `dev`. The wait is on the mail queue, not on a time.
#[tokio::test]
async fn dev_captures_its_mail() {
    use ferrobase::mail_settings::{MailSettings, MailTransport};
    let h = Harness::start(&example(), &[], |options| {
        options.settings.mail = MailSettings {
            transport: MailTransport::Smtp,
            from: Some("noreply@a.example".to_string()),
            host: Some("127.0.0.1".to_string()),
            ..MailSettings::default()
        };
    })
    .await;
    token(&h, "alice").await;
    let (data, id) = (h.data.clone(), test_id("alice"));
    let answer = ferrobase_log::spawn_blocking(move || common::auth_json(&data, &["reset-mfa", "--user", &id], "")).await.unwrap();
    assert_eq!(answer["ok"], true, "{answer}");
    h.hooks.mails_settled().await;
    let captured = std::fs::read_to_string(h.data.join("captured-mail.jsonl")).expect("the capture file");
    let lines: Vec<Value> = captured.lines().map(|line| serde_json::from_str(line).expect("a JSON line")).collect();
    assert_eq!(lines.len(), 1, "{captured}");
    assert_eq!((lines[0]["kind"].as_str(), lines[0]["to"].as_str()), (Some("mfa_reset"), Some("alice@example.test")), "{captured}");
    h.stop().await;
}

/// Plan 1e-3, fact B9: a new template, a changed one and a removed one each start the backend again, so that the next
/// mail uses the new text; a template that the rules refuse is a failed backend that names the file, and its fix starts
/// the backend again. The twin of the first step is the `Unchanged` of a batch that changes nothing the backend reads.
#[tokio::test]
async fn a_template_change_restarts_the_backend() {
    let mut h = start().await;
    let good = "Subject: Hi\n\nHello";
    h.send_one(h.write("mail/welcome.txt", good));
    let (state, _, message) = backend(&mut h).await;
    assert_eq!(state, BackendState::Restarted, "a new template: {message:?}");
    h.send_one(h.write("mail/welcome.txt", "Subject: Hi again\n\nHello"));
    let (state, _, message) = backend(&mut h).await;
    assert_eq!(state, BackendState::Restarted, "a changed template: {message:?}");
    h.send_one(h.write("mail/welcome.txt", "Hello"));
    let (state, _, message) = backend(&mut h).await;
    let message = message.unwrap_or_default();
    assert_eq!(state, BackendState::Failed, "{message}");
    assert!(message.contains("mail/welcome.txt"), "{message}");
    h.send_one(h.write("mail/welcome.txt", good));
    let (state, _, message) = backend(&mut h).await;
    assert_eq!(state, BackendState::Restarted, "the fix: {message:?}");
    h.send_one(h.remove("mail/welcome.txt"));
    let (state, _, message) = backend(&mut h).await;
    assert_eq!(state, BackendState::Restarted, "a removed template: {message:?}");
    h.stop().await;
}

/// A session on the example app with `fbtest` (inactive: no token) and a JS package `crm` with the peer `fbtest`, whose
/// labels are `/fbalias` (a good claim) and `/api` (a claim that is refused as a core path).
async fn claims_session() -> Harness {
    let mut package: Value = serde_json::from_str(&std::fs::read_to_string(example().join("package.json")).unwrap()).unwrap();
    package["ferrobase"]["packages"] = json!(["fbtest"]);
    let package = package.to_string();
    let manifest = "export default { name: 'crm', version: '1.0.0', description: 'Test package crm', peerVersions: { ferrobase: '*', fbtest: '*' }, server: 'server/index.ts' }\n";
    let server = "import { registries } from 'ferrobase:server'\nregistries.provide('fbtest.labels', '/fbalias')\nregistries.provide('fbtest.labels', '/api')\n";
    let added = [("package.json", package.as_str()), ("packages/crm/manifest.ts", manifest), ("packages/crm/server/index.ts", server)];
    Harness::start(&example(), &added, |_| {}).await
}

/// The answer of `router` to `method` of `path` from loopback, with `authorization` when given: the status and the JSON
/// body (`Null` for a body that is not JSON).
async fn ask(router: &axum::Router, port: u16, method: &str, path: &str, authorization: Option<&str>) -> (u16, Value) {
    ask_from(router, [127, 0, 0, 1], port, method, path, authorization).await
}

/// [`ask`] from the peer `peer`.
async fn ask_from(router: &axum::Router, peer: [u8; 4], port: u16, method: &str, path: &str, authorization: Option<&str>) -> (u16, Value) {
    use tower::ServiceExt as _;
    let mut request = axum::http::Request::builder().method(method).uri(path).header("host", format!("localhost:{port}"));
    if let Some(value) = authorization {
        request = request.header("authorization", value);
    }
    let mut request = request.body(axum::body::Body::empty()).unwrap();
    request.extensions_mut().insert(axum::extract::ConnectInfo(std::net::SocketAddr::from((peer, 50_000))));
    let response = tokio::time::timeout(HANG_GUARD, router.clone().oneshot(request)).await.expect("the request ends").unwrap();
    let status = response.status().as_u16();
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

/// Plan dav-1c, ruling 7: the listeners of one session share one claim cache, so a refused claim is one
/// `path_claim_refused` line for a generation, whichever listener its requests come to. A request that the claim admits
/// reaches the inactive package (503 `package_inactive`) on each listener.
#[tokio::test]
async fn the_listeners_of_a_session_share_the_claims() {
    let h = claims_session().await;
    let (log, answers) = ferrobase_testlog::capture_async(async {
        let mut answers = Vec::new();
        // The TLS router and the plain router of the peer lists take the peers 10.9.9.8 and 10.9.9.9 (`Harness`).
        let listed = [10, 9, 9, 8];
        for (router, peer) in [
            (&h.router, [127, 0, 0, 1]),
            (&h.tls_router, listed),
            (&h.plain_peers, listed),
            (&h.router, [127, 0, 0, 1]),
            (&h.tls_router, listed),
        ] {
            answers.push(ask_from(router, peer, h.port, "PROPFIND", "/fbalias/x", None).await);
        }
        answers
    })
    .await;
    assert_eq!(answers.len(), 5);
    for (status, body) in &answers {
        assert_eq!((*status, body["error"]["code"].as_str()), (503, Some("package_inactive")), "{body}");
    }
    let refused: Vec<(Option<&str>, Option<&str>)> =
        log.events_named("path_claim_refused").iter().map(|event| (event.field("path"), event.field("reason"))).collect();
    assert_eq!(refused, [(Some("/api"), Some("core_path"))], "one line for the generation of the session");
    h.stop().await;
}

/// In `dev` the native paths come before the claims: a bundle path below a claimed path is the native client's, also
/// when the claim admits the request. The twin: the same request to a path that is not a bundle reaches the package.
#[tokio::test]
async fn a_bundle_path_below_a_claim_is_the_native_clients() {
    let h = claims_session().await;
    let (status, body) = ask(&h.router, h.port, "GET", "/fbalias/x", Some("Basic dTpw")).await;
    assert_eq!((status, body["error"]["code"].as_str()), (503, Some("package_inactive")), "the claim admits a GET with Basic: {body}");
    let (status, body) = ask(&h.router, h.port, "GET", "/fbalias/index.bundle?platform=ios", Some("Basic dTpw")).await;
    assert_ne!(status, 503, "{body}");
    assert_ne!(body["error"]["code"].as_str(), Some("package_inactive"), "the package got a bundle path: {body}");
    h.stop().await;
}

/// The module of the start of the resolution tests (Task 10a of plan package-imports): the `index` file of a directory.
const FROM_DIRECTORY: &str = "export const resolutionValue = 'FROM_DIRECTORY'\n";

/// Server code that answers the public route `path` with the value of the module `import`.
fn resolution_route(import: &str, path: &str) -> String {
    format!(
        "import {{ resolutionValue }} from '{import}'\nimport {{ routes as resolutionRoutes }} from 'ferrobase:server'\nresolutionRoutes.get('{path}', async () => new Response(resolutionValue), {{ public: true }})\n"
    )
}

/// The text of the file `relative` of the example app with `tail` after it.
fn example_with(relative: &str, tail: &str) -> String {
    format!("{}\n{tail}", std::fs::read_to_string(example().join(relative)).unwrap())
}

/// Task 10a of plan package-imports: a session on the example app with `added`, whose route `route` answers with the
/// module of a directory. A Create of `created`, a file that the resolver finds before that `index` file, is a Server
/// path while the last load passed: the backend starts again and the route answers with the new module. Each path of
/// `controls` is a Create that changes no resolution of the server build, and so no Server path.
async fn a_create_that_changes_a_server_resolution(added: &[(&str, &str)], route: &str, created: &str, controls: &[&str]) {
    let mut h = Harness::start(&example(), added, |_| {}).await;
    assert_eq!(h.get(route).await, (200, "FROM_DIRECTORY".to_string()));
    let layout = h.hooks.layout();
    assert!(!layout.backend_failed, "the start loaded");
    for control in controls {
        let change = FileChange { path: h.path(control), kind: ChangeKind::Create };
        assert!(!classify(&layout, &change).server, "the Create of {control} is a Server path");
    }
    let create = h.write(created, "export const resolutionValue = 'FROM_FILE'\n");
    assert!(classify(&layout, &create).server, "the Create of {created} is no Server path: {:#?}", layout.server_read);
    h.send_one(create);
    let (state, _, message) = backend(&mut h).await;
    assert_eq!(state, BackendState::Restarted, "{message:?}");
    assert_eq!(h.get(route).await, (200, "FROM_FILE".to_string()));
    h.stop().await;
}

/// A file of the package's own: `lib/norm.ts` beside `lib/norm/index.ts`, which the server code imports as
/// `../lib/norm`. The controls: a Markdown file beside it, another file in the imported directory, and a file in a
/// directory that nothing imports.
#[tokio::test]
async fn a_new_file_beside_an_imported_directory_restarts_the_backend() {
    let server = example_with(SERVER, &resolution_route("../lib/norm", "/resolution"));
    let added = [("packages/notes/lib/norm/index.ts", FROM_DIRECTORY), (SERVER, server.as_str())];
    let controls = ["packages/notes/lib/norm.md", "packages/notes/lib/norm/other.ts", "packages/notes/docs/x.ts"];
    a_create_that_changes_a_server_resolution(&added, "/api/notes/resolution", "packages/notes/lib/norm.ts", &controls).await;
}

/// A pure module of a peer with client parts, which the server code of `drive` imports by npm name through a target with
/// no extension (`./shared/*`): `shared/x.ts` comes beside `shared/x/index.ts`.
#[tokio::test]
async fn a_new_file_of_a_peer_export_restarts_the_backend() {
    let mut package: Value =
        serde_json::from_str(&std::fs::read_to_string(example().join("packages/notes/package.json")).unwrap()).unwrap();
    package["exports"]["./shared/*"] = json!("./shared/*");
    let package = package.to_string();
    let server = example_with("packages/drive/server/index.ts", &resolution_route("@ferrobase-example/notes/shared/x", "/resolution"));
    let added = [
        ("packages/notes/package.json", package.as_str()),
        ("packages/notes/shared/x/index.ts", FROM_DIRECTORY),
        ("packages/drive/server/index.ts", server.as_str()),
    ];
    a_create_that_changes_a_server_resolution(&added, "/api/drive/resolution", "packages/notes/shared/x.ts", &[]).await;
}

/// The same for a peer with no client part (a server and `exports` only): the session knows no export target of it.
#[tokio::test]
async fn a_new_file_of_the_export_of_a_peer_with_no_client_part_restarts_the_backend() {
    let pure_server =
        "import { routes } from 'ferrobase:server'\nroutes.get('/ping', async () => new Response('pong'), { public: true })\n";
    let uses_server = resolution_route("@t/pure/shared/y", "/resolution");
    let added = [
        (
            "packages/pure/manifest.ts",
            "export default { name: 'pure', version: '1.0.0', description: 'Test package pure', peerVersions: { ferrobase: '*' } }\n",
        ),
        ("packages/pure/package.json", r#"{"name": "@t/pure", "exports": {"./shared/*": "./shared/*"}}"#),
        ("packages/pure/server/index.ts", pure_server),
        ("packages/pure/shared/y/index.ts", FROM_DIRECTORY),
        (
            "packages/uses/manifest.ts",
            "export default { name: 'uses', version: '1.0.0', description: 'Test package uses', peerVersions: { ferrobase: '*', pure: '*' } }\n",
        ),
        ("packages/uses/server/index.ts", uses_server.as_str()),
    ];
    a_create_that_changes_a_server_resolution(&added, "/api/uses/resolution", "packages/pure/shared/y.ts", &[]).await;
}

/// Final review M1: an `exports` array whose first target is absent (`["./shared/a.ts", "./shared/b.ts"]`, only `b.ts`
/// exists). A Create of `a.ts` changes the file of the import, as the build tries each target in turn. The control: a new
/// file in the same directory that no target names.
#[tokio::test]
async fn a_new_first_target_of_an_exports_array_restarts_the_backend() {
    let pure_server =
        "import { routes } from 'ferrobase:server'\nroutes.get('/ping', async () => new Response('pong'), { public: true })\n";
    let uses_server = resolution_route("@t/pure/shared/y", "/resolution");
    let added = [
        (
            "packages/pure/manifest.ts",
            "export default { name: 'pure', version: '1.0.0', description: 'Test package pure', peerVersions: { ferrobase: '*' } }\n",
        ),
        ("packages/pure/package.json", r#"{"name": "@t/pure", "exports": {"./shared/y": ["./shared/a.ts", "./shared/b.ts"]}}"#),
        ("packages/pure/server/index.ts", pure_server),
        ("packages/pure/shared/b.ts", FROM_DIRECTORY),
        (
            "packages/uses/manifest.ts",
            "export default { name: 'uses', version: '1.0.0', description: 'Test package uses', peerVersions: { ferrobase: '*', pure: '*' } }\n",
        ),
        ("packages/uses/server/index.ts", uses_server.as_str()),
    ];
    let controls = ["packages/pure/shared/c.ts"];
    a_create_that_changes_a_server_resolution(&added, "/api/uses/resolution", "packages/pure/shared/a.ts", &controls).await;
}

/// The same for a tsconfig `paths` array of the app whose first target is absent.
#[tokio::test]
async fn a_new_first_target_of_a_tsconfig_paths_array_restarts_the_backend() {
    let tsconfig = std::fs::read_to_string(example().join("tsconfig.json")).unwrap().replace(
        "\"~/*\": [\"./*\"],",
        "\"~/*\": [\"./*\"], \"@res\": [\"./packages/notes/lib/res-a.ts\", \"./packages/notes/lib/res-b.ts\"],",
    );
    let server = example_with(SERVER, &resolution_route("@res", "/resolution"));
    let added = [("tsconfig.json", tsconfig.as_str()), ("packages/notes/lib/res-b.ts", FROM_DIRECTORY), (SERVER, server.as_str())];
    let controls = ["packages/notes/lib/res-c.ts"];
    a_create_that_changes_a_server_resolution(&added, "/api/notes/resolution", "packages/notes/lib/res-a.ts", &controls).await;
}
