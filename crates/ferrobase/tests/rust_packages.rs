//! A Rust package in the app (plan 4b, Task 5): the test package `fbtest` is installed by name or by a peer, its records,
//! migrations and schema are in the database, its private tables are closed to server code, and its settings are
//! checked. The servers are `ferrobase-test serve` (it has the hidden flag `--test-without-rust-package`).
//!
//! Test rules: no sleep, no poll, no time bound, no random input. A test waits on the ready line and on the exit of the
//! process; the log is read after the process ended.
use crate::common;

use std::{io::Read as _, os::unix::fs::PermissionsExt as _, path::Path, process::Stdio, thread::JoinHandle};

use common::{PUBLIC_URL, Server, example_copy, exit_output, ferrobase, ferrobase_test, start_command};
use serde_json::{Value, json};

/// The app of the example, with `ferrobase.packages` of its `package.json` set to `names`.
fn app_naming(names: &[&str]) -> tempfile::TempDir {
    let app = example_copy();
    name_packages(app.path(), names);
    app
}

fn name_packages(app: &Path, names: &[&str]) {
    let file = app.join("package.json");
    let mut package: Value = match std::fs::read_to_string(&file) {
        Ok(text) => serde_json::from_str(&text).unwrap(),
        Err(_) => json!({}),
    };
    package["ferrobase"]["packages"] = json!(names);
    std::fs::write(file, package.to_string()).unwrap();
}

/// The manifest of a JS package with server code, with the peers `peers` and the extra manifest text `extra`.
fn write_package(app: &Path, name: &str, peers: &[&str], extra: &str, code: &str) {
    let dir = app.join("packages").join(name);
    std::fs::create_dir_all(dir.join("server")).unwrap();
    let mut versions = vec!["ferrobase: '*'".to_string()];
    versions.extend(peers.iter().map(|peer| format!("{peer}: '*'")));
    let text = format!(
        "export default {{ name: '{name}', version: '1.0.0', description: 'Test package {name}', peerVersions: {{ {} }}, server: 'server/index.ts'{extra} }}\n",
        versions.join(", ")
    );
    std::fs::write(dir.join("manifest.ts"), text).unwrap();
    std::fs::write(dir.join("server/index.ts"), code).unwrap();
}

/// A server of `ferrobase-test serve`, and its log (stderr) that a thread drains.
struct Logged {
    server: Server,
    log: JoinHandle<String>,
}

impl Logged {
    /// Stops the server in order, and gives its whole log.
    fn stop(self) -> String {
        drop(self.server);
        self.log.join().unwrap()
    }
}

fn serve_args(app: &Path, data: &Path) -> Vec<String> {
    ["serve", "--app", app.to_str().unwrap(), "--data", data.to_str().unwrap(), "--port", "0", "--public-url", PUBLIC_URL]
        .map(String::from)
        .to_vec()
}

fn serve_command(app: &Path, data: &Path, env: &[(&str, &str)], more: &[&str]) -> std::process::Command {
    let args = serve_args(app, data);
    let mut command = ferrobase_test(&args.iter().map(String::as_str).collect::<Vec<_>>());
    command.args(more).env("RUST_LOG", "ferrobase=info");
    for (name, value) in env {
        command.env(name, value);
    }
    command
}

/// Starts the server and waits for its ready line.
fn start(app: &Path, data: &Path, env: &[(&str, &str)], more: &[&str]) -> Logged {
    let mut command = serve_command(app, data, env, more);
    let mut server = start_command(command.stderr(Stdio::piped()));
    let mut stderr = server.child.stderr.take().unwrap();
    let log = ferrobase_log::spawn_thread(move || {
        let mut text = String::new();
        stderr.read_to_string(&mut text).unwrap();
        text
    });
    Logged { server, log }
}

/// A start that must stop: its exit code and its stderr.
fn refused(app: &Path, data: &Path, env: &[(&str, &str)], more: &[&str]) -> (Option<i32>, String) {
    let output = exit_output(&mut serve_command(app, data, env, more));
    (output.status.code(), String::from_utf8_lossy(&output.stderr).into_owned())
}

fn database(data: &Path) -> rusqlite::Connection {
    ferrobase_data::connection::open_with_flags(data.join("db/data.sqlite"), rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap()
}

fn rows(data: &Path, sql: &str) -> Vec<Vec<String>> {
    let db = database(data);
    let mut statement = db.prepare(sql).unwrap();
    let columns = statement.column_count();
    statement
        .query_map([], |row| (0..columns).map(|index| row.get::<_, String>(index)).collect::<Result<Vec<_>, _>>())
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

fn has_table(data: &Path, name: &str) -> bool {
    let count: i64 = database(data)
        .query_row("SELECT count(*) FROM sqlite_schema WHERE type = 'table' AND name = ?1", [name], |row| row.get(0))
        .unwrap();
    count == 1
}

/// Runs `sql` (a static text) on the database of `data` with write access, after the server stopped.
fn write_database(data: &Path, sql: &str) {
    let db = ferrobase_data::connection::open_with_flags(data.join("db/data.sqlite"), rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE).unwrap();
    db.execute_batch(sql).unwrap();
}

fn ledger(data: &Path) -> Vec<Vec<String>> {
    rows(data, "SELECT package, name, checksum FROM _migrations ORDER BY package, name")
}

fn get(server: &Server, path: &str) -> (u16, String) {
    match ureq::get(&format!("{}{path}", server.url)).call() {
        Ok(response) => (response.status(), response.into_string().unwrap()),
        Err(ureq::Error::Status(code, response)) => (code, response.into_string().unwrap()),
        Err(error) => panic!("{path}: {error}"),
    }
}

fn post(server: &Server, path: &str, body: &[u8]) -> (u16, String) {
    match ureq::post(&format!("{}{path}", server.url)).send_bytes(body) {
        Ok(response) => (response.status(), response.into_string().unwrap()),
        Err(ureq::Error::Status(code, response)) => (code, response.into_string().unwrap()),
        Err(error) => panic!("{path}: {error}"),
    }
}

fn hello_docx() -> Vec<u8> {
    use omnidoc_docx::{Block, Document, ParaChild, Paragraph, Run, RunContent};
    let run = Run { props: Default::default(), content: RunContent::Text("Hello".to_string()), kept: None };
    let paragraph = Paragraph { props: Default::default(), content: vec![ParaChild::Run(run)], kept: None };
    let document = Document { body: vec![Block::Paragraph(paragraph)], ..Document::default() };
    document.to_bytes().expect("the document is written")
}

/// R1: the context of a Rust package in a served app has the convert service (`PackageContext::convert` is `Some`): the
/// package converts a docx to text through the one `Convert` of the app. The twin: bytes that are no docx are refused by
/// the same service (`convert_failed`), so the answer above came from a conversion.
#[test]
fn a_rust_package_gets_the_convert_service() {
    let app = app_naming(&["fbtest"]);
    let data = ferrobase_testlog::private_tempdir();
    let logged = start(app.path(), data.path(), &[("FERROBASE_PKG_FBTEST_TOKEN", "t1")], &[]);
    let (status, text) = post(&logged.server, "/api/fbtest/convert-text", &hello_docx());
    assert_eq!(status, 200, "{text}");
    assert!(text.contains("Hello"), "text: {text:?}");
    let (status, text) = post(&logged.server, "/api/fbtest/convert-text", b"not a docx");
    assert_eq!(status, 502, "{text}");
    assert!(text.contains("convert_failed"), "{text}");
    drop(logged.stop());
}

/// P1: a package named in `package.json` is installed: its row, its migrations and its tables. The twin names none.
#[test]
fn a_named_rust_package_is_installed() {
    let app = app_naming(&["fbtest"]);
    let data = ferrobase_testlog::private_tempdir();
    // The ready line is asserted by `start_command`.
    let logged = start(app.path(), data.path(), &[("FERROBASE_PKG_FBTEST_TOKEN", "t1")], &[]);
    drop(logged.stop());

    let packages = rows(data.path(), "SELECT name, kind, origin, source, version FROM _packages WHERE name = 'fbtest'");
    assert_eq!(
        packages,
        [["fbtest", "rust", "app", r#"{"builtin":"ferrobase-pkg-fbtest"}"#, env!("CARGO_PKG_VERSION")].map(String::from).to_vec()]
    );
    assert_eq!(
        rows(data.path(), "SELECT package, name FROM _migrations WHERE package = 'fbtest' ORDER BY name"),
        [
            ["fbtest", "0001_items.sql"],
            ["fbtest", "0002_tokens.sql"],
            ["fbtest", "0003_shared.sql"],
            ["fbtest", "0004_sealed.sql"],
            ["fbtest", "0005_docs.sql"],
            ["fbtest", "0006_runs.sql"],
        ]
        .map(|row| row.map(String::from).to_vec())
    );
    assert!(has_table(data.path(), "fbtest_items") && has_table(data.path(), "_fbtest_tokens") && has_table(data.path(), "fbtest_shared"));
    assert!(has_table(data.path(), "_fbtest_sealed"), "the wrapped table of fbtest (plan mail-1b, ruling 17)");

    let twin = app_naming(&[]);
    let twin_data = ferrobase_testlog::private_tempdir();
    drop(start(twin.path(), twin_data.path(), &[], &[]).stop());
    assert!(rows(twin_data.path(), "SELECT name FROM _packages WHERE name = 'fbtest'").is_empty());
    assert!(!has_table(twin_data.path(), "_fbtest_tokens") && !has_table(twin_data.path(), "fbtest_items"));
}

/// P2: a binary that lacks an installed Rust package stops before any migration. The stored row of an app that does not
/// name the package is judged by the row alone.
#[test]
fn an_installed_rust_package_that_the_binary_lacks_stops() {
    let app = app_naming(&["fbtest"]);
    let data = ferrobase_testlog::private_tempdir();
    drop(start(app.path(), data.path(), &[], &[]).stop());
    let before = ledger(data.path());
    assert!(before.iter().any(|row| row[0] == "fbtest"), "{before:?}");

    // The name is in `package.json`: the base set refuses it first.
    let (code, stderr) = refused(app.path(), data.path(), &[], &["--test-without-rust-package", "fbtest"]);
    assert_eq!(code, Some(1), "{stderr}");
    assert!(stderr.contains("package_unavailable") && stderr.contains("fbtest"), "{stderr}");
    assert_eq!(ledger(data.path()), before);

    // The app does not name it: the stored row of kind `rust` is the only witness. A new migration would show a run.
    let bare = app_naming(&[]);
    std::fs::write(
        bare.path().join("packages/notes/migrations/0006_probe.sql"),
        "-- ferrobase migration, format 1\n-- up\nUPDATE \"notes_notes\" SET \"title\" = \"title\";\n-- down\nSELECT 1;\n",
    )
    .unwrap();
    let (code, stderr) = refused(bare.path(), data.path(), &[], &["--test-without-rust-package", "fbtest"]);
    assert_eq!(code, Some(1), "{stderr}");
    assert!(stderr.contains("package_unavailable") && stderr.contains("fbtest"), "{stderr}");
    assert!(!stderr.contains("package_removed"), "{stderr}");
    assert_eq!(ledger(data.path()), before, "no migration ran");

    // The twin with the package in the binary: the row is a Rust package that the app no longer installs.
    let (code, stderr) = refused(bare.path(), data.path(), &[], &[]);
    assert_eq!(code, Some(1), "{stderr}");
    assert!(stderr.contains("package_removed") && stderr.contains("fbtest"), "{stderr}");
    assert!(!stderr.contains("packages/fbtest"), "a Rust package has no directory: {stderr}");
    assert_eq!(ledger(data.path()), before, "no migration ran");

    // The twin start with the package named passes.
    drop(start(app.path(), data.path(), &[], &[]).stop());
}

/// The failures of `ferrobase package check --app <dir> --json`: (code, package).
fn check_failures(app: &Path) -> (Option<i32>, Value) {
    let output = ferrobase(&["package", "check", "--app", app.to_str().unwrap(), "--json"]).output().unwrap();
    let value: Value = serde_json::from_slice(&output.stdout).unwrap_or_else(|_| panic!("{}", String::from_utf8_lossy(&output.stderr)));
    (output.status.code(), value)
}

fn codes(value: &Value) -> Vec<String> {
    value["failures"].as_array().unwrap().iter().map(|failure| failure["code"].as_str().unwrap().to_string()).collect()
}

/// P3: the names of the binary are not directory names; a bare name that the binary lacks, and a name of a source that
/// is not built, are refused with their codes.
#[test]
fn names_of_the_binary() {
    let app = ferrobase_testlog::private_tempdir();
    let manifest = |name: &str| {
        let dir = app.path().join("packages").join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("manifest.ts"),
            format!("export default {{ name: '{name}', version: '1.0.0', description: 'Test package {name}', peerVersions: {{ ferrobase: '*' }} }}\n"),
        )
        .unwrap();
    };
    for reserved in ["fbtest", "mailproto"] {
        manifest(reserved);
        let (code, value) = check_failures(app.path());
        assert_eq!(code, Some(1), "{value}");
        assert_eq!(codes(&value), ["package_name_reserved_by_binary"], "{value}");
        assert_eq!(value["failures"][0]["package"], reserved);
        std::fs::remove_dir_all(app.path().join("packages").join(reserved)).unwrap();
    }

    name_packages(app.path(), &["nosuch"]);
    let (code, value) = check_failures(app.path());
    assert_eq!((code, codes(&value)), (Some(1), vec!["package_unavailable".to_string()]), "{value}");
    name_packages(app.path(), &["@acme/x"]);
    let (code, value) = check_failures(app.path());
    // An npm name that `node_modules` lacks (plan 4g, ruling 20).
    assert_eq!((code, codes(&value)), (Some(1), vec!["npm_package_missing".to_string()]), "{value}");

    // The twin: the name of a package of the binary passes, and it is in the order.
    name_packages(app.path(), &["fbtest"]);
    let (code, value) = check_failures(app.path());
    assert_eq!(code, Some(0), "{value}");
    assert_eq!(value["order"], json!(["fbtest"]));
}

/// D6 (ruling 60, security T2): an app that names the Rust package `mailproto` and has its own JS package `mail` passes
/// `package check`: the two names do not meet. The twin is `names_of_the_binary`: a directory `mailproto` is refused.
#[test]
fn an_app_package_mail_beside_mailproto() {
    let app = ferrobase_testlog::private_tempdir();
    let dir = app.path().join("packages/mail");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("manifest.ts"),
        "export default { name: 'mail', version: '1.0.0', description: 'The mail screens of the app', peerVersions: { ferrobase: '*' } }\n",
    )
    .unwrap();
    name_packages(app.path(), &["mailproto"]);
    let (code, value) = check_failures(app.path());
    assert_eq!(code, Some(0), "{value}");
    assert_eq!(value["status"], "ok", "{value}");
    assert!(value.get("failures").is_none(), "{value}");
    let order: Vec<&str> = value["order"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
    assert!(order.contains(&"mail") && order.contains(&"mailproto"), "{value}");
}

const PEER_ROUTE: &str = "import { registries, routes } from 'ferrobase:server'
registries.provide('fbtest.labels', 'from-crm')
routes.get('/peer', async (request, ctx) => new Response(String((await ctx.admin.db.find('fbtest/items', {})).length)), { public: true })
";

/// A route that runs `db.find` of the collection of `fbtest` and answers its error code.
const FIND_ROUTE: &str = "import { routes } from 'ferrobase:server'
routes.get('/peer', async (request, ctx) => {
    try { return new Response(String((await ctx.admin.db.find('fbtest/items', {})).length)) }
    catch (error) { return Response.json({ error: error.code }) }
}, { public: true })
";

/// P4: a JS package that needs `fbtest` as a peer gets it installed, with one `info` line, and its code reaches the
/// registry and the collection. A package with no peer reaches neither.
#[test]
fn a_peer_reaches_a_rust_package() {
    let app = app_naming(&[]);
    write_package(app.path(), "crm", &["fbtest"], "", PEER_ROUTE);
    let data = ferrobase_testlog::private_tempdir();
    let logged = start(app.path(), data.path(), &[], &[]);
    assert_eq!(get(&logged.server, "/api/crm/peer"), (200, "0".to_string()));
    let log = logged.stop();
    // The example's own `calendar`, `contacts` and `drive` need the Rust package `dav`, which gives the other line.
    let added: Vec<&str> = log.lines().filter(|line| line.contains("rust_package_added_as_peer")).collect();
    assert_eq!(added.len(), 2, "{log}");
    let fbtest: Vec<&&str> = added.iter().filter(|line| line.contains("the package fbtest is installed")).collect();
    assert_eq!(fbtest.len(), 1, "{log}");
    assert!(fbtest[0].contains("the package crm needs it"), "{}", fbtest[0]);
    assert!(added.iter().any(|line| dav_added_for_the_example(line)), "{log}");
    assert_eq!(rows(data.path(), "SELECT kind, origin FROM _packages WHERE name = 'fbtest'"), [["rust", "app"].map(String::from).to_vec()]);

    // The twins: `fbtest` is named, and `solo` has no peer.
    let solo = app_naming(&["fbtest"]);
    write_package(
        solo.path(),
        "solo",
        &[],
        "",
        "import { registries } from 'ferrobase:server'\nregistries.provide('fbtest.labels', 'x')\n",
    );
    let (code, stderr) = refused(solo.path(), ferrobase_testlog::private_tempdir().path(), &[], &[]);
    assert_eq!(code, Some(1), "{stderr}");
    // The load error has the text of the refusal `registry_not_a_peer`, not its code.
    assert!(stderr.contains("fbtest.labels") && stderr.contains("is not a peer of solo"), "{stderr}");

    let solo2 = app_naming(&["fbtest"]);
    write_package(solo2.path(), "solo2", &[], "", FIND_ROUTE);
    write_package(solo2.path(), "crm", &["fbtest"], "", FIND_ROUTE);
    let solo2_data = ferrobase_testlog::private_tempdir();
    let logged = start(solo2.path(), solo2_data.path(), &[], &[]);
    assert_eq!(get(&logged.server, "/api/solo2/peer"), (200, r#"{"error":"collection_not_a_peer"}"#.to_string()));
    assert_eq!(get(&logged.server, "/api/crm/peer"), (200, "0".to_string()));
    let log = logged.stop();
    // `dav` is not named, so the example's `calendar`, `contacts` and `drive` still add it.
    let added: Vec<&str> = log.lines().filter(|line| line.contains("rust_package_added_as_peer")).collect();
    assert!(!added.iter().any(|line| line.contains("fbtest")), "a named package is not added as a peer: {log}");
    assert_eq!(added.len(), 1, "{log}");
    assert!(dav_added_for_the_example(added[0]), "{log}");
}

/// True when `line` says that `dav` is installed because `calendar` needs it. `contacts` and `drive` need `dav` too; the
/// line names the first of the three, and the install reads the packages in the order of their names.
fn dav_added_for_the_example(line: &str) -> bool {
    line.contains("the package dav is installed because the package calendar needs it")
}

/// P5: server code cannot read or write a private table; the collection table of a peer is open.
#[test]
fn server_code_cannot_reach_a_private_table() {
    let app = app_naming(&[]);
    let code = "import { routes } from 'ferrobase:server'
const answer = (run: (db: any) => Promise<unknown>) => async (request: unknown, ctx: any) => {
    try { return Response.json({ rows: await run(ctx.admin.db) }) } catch (error: any) { return Response.json({ error: error.code }) }
}
routes.get('/read', answer((db) => db.sql`SELECT count(*) AS n FROM _fbtest_tokens`), { public: true })
routes.get('/delete', answer((db) => db.sql`DELETE FROM _fbtest_tokens`), { public: true })
routes.get('/items', answer((db) => db.sql`SELECT count(*) AS n FROM fbtest_items`), { public: true })
";
    // The routes call `db.sql`, so the package asks for it (ruling 10 of plan 4f).
    write_package(app.path(), "crm", &["fbtest"], ", capabilities: { sql: true }", code);
    let data = ferrobase_testlog::private_tempdir();
    let logged = start(app.path(), data.path(), &[], &[]);
    for path in ["/api/crm/read", "/api/crm/delete"] {
        assert_eq!(get(&logged.server, path), (200, r#"{"error":"forbidden_sql"}"#.to_string()), "{path}");
    }
    let (status, body) = get(&logged.server, "/api/crm/items");
    assert_eq!((status, serde_json::from_str::<Value>(&body).unwrap()), (200, json!({ "rows": [{ "n": 0 }] })));
    drop(logged.stop());
}

const CRM_SETTINGS: &str = ", config: { syncDays: { type: 'int', default: 30, description: 'Days' } }";

fn settings_app() -> tempfile::TempDir {
    let app = app_naming(&["fbtest"]);
    write_package(app.path(), "crm", &[], CRM_SETTINGS, "export {}\n");
    app
}

fn config_file(data: &Path, text: &str) {
    let file = data.join("ferrobase.toml");
    std::fs::write(&file, text).unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
}

/// P6: the keys of both kinds are known: a file with a key of each package gives no warning.
#[test]
fn settings_of_both_kinds() {
    let app = settings_app();
    let data = ferrobase_testlog::private_tempdir();
    config_file(data.path(), "[pkg.crm]\nsyncDays = 7\n[pkg.fbtest]\ngreeting = \"hi\"\n");
    let log = start(app.path(), data.path(), &[], &[]).stop();
    assert!(!log.contains("unknown_package_setting"), "{log}");
}

/// P7: a typo in the env, a value of the wrong type, and a package that is not installed.
#[test]
fn bad_package_settings() {
    let app = settings_app();
    let (code, stderr) = refused(app.path(), ferrobase_testlog::private_tempdir().path(), &[("FERROBASE_PKG_FBTEST_GREETNG", "x")], &[]);
    assert_eq!(code, Some(1), "{stderr}");
    assert!(stderr.contains("FERROBASE_PKG_FBTEST_GREETNG"), "{stderr}");

    let (code, stderr) = refused(app.path(), ferrobase_testlog::private_tempdir().path(), &[("FERROBASE_PKG_CRM_SYNC_DAYS", "seven")], &[]);
    assert_eq!(code, Some(1), "{stderr}");
    assert!(stderr.contains("package_setting_invalid") && stderr.contains("pkg.crm.syncDays"), "{stderr}");
    assert!(!stderr.contains("seven"), "the text has no value: {stderr}");

    // The twin: a good value starts.
    drop(start(app.path(), ferrobase_testlog::private_tempdir().path(), &[("FERROBASE_PKG_CRM_SYNC_DAYS", "7")], &[]).stop());

    // A package that is not installed is a warning only.
    let data = ferrobase_testlog::private_tempdir();
    config_file(data.path(), "[pkg.nosuch]\nx = 1\n");
    let log = start(app.path(), data.path(), &[], &[]).stop();
    let warned: Vec<&str> = log.lines().filter(|line| line.contains("unknown_package_setting")).collect();
    assert_eq!(warned.len(), 1, "{log}");
    assert!(warned[0].contains("WARN") && warned[0].contains("pkg.nosuch.x"), "{}", warned[0]);
}

/// The shape check skips the triggers on the declared private tables of a Rust package (`private_tables_of`): a trigger
/// that a package migration made on `_fbtest_tokens` is no difference. The twin: the same trigger on a table of a
/// schema, which no migration of the package made, stops the start.
#[test]
fn a_trigger_on_a_private_table_is_not_a_shape_difference() {
    let app = app_naming(&["fbtest"]);
    let data = ferrobase_testlog::private_tempdir();
    drop(start(app.path(), data.path(), &[], &[]).stop());
    write_database(data.path(), "CREATE TRIGGER fbtest_tokens_note AFTER INSERT ON _fbtest_tokens BEGIN SELECT 1; END");
    let log = start(app.path(), data.path(), &[], &[]).stop();
    assert!(!log.contains("ERROR"), "{log}");

    let twin = ferrobase_testlog::private_tempdir();
    drop(start(app.path(), twin.path(), &[], &[]).stop());
    write_database(twin.path(), "CREATE TRIGGER fbtest_items_note AFTER INSERT ON fbtest_items BEGIN SELECT 1; END");
    let (code, stderr) = refused(app.path(), twin.path(), &[], &[]);
    assert_eq!(code, Some(1), "{stderr}");
    assert!(stderr.contains("fbtest_items_note"), "{stderr}");
}

/// A package that needs a Rust package which the binary lacks is refused with `peer_missing`, which names the Rust
/// package. The twin: with the package in the binary, the same app starts.
#[test]
fn a_required_rust_peer_that_the_binary_lacks_is_peer_missing() {
    let app = app_naming(&[]);
    write_package(app.path(), "crm", &["fbtest"], "", PEER_ROUTE);
    let (code, stderr) = refused(app.path(), ferrobase_testlog::private_tempdir().path(), &[], &["--test-without-rust-package", "fbtest"]);
    assert_eq!(code, Some(1), "{stderr}");
    assert!(stderr.contains("peer_missing") && stderr.contains("fbtest") && stderr.contains("crm"), "{stderr}");
    drop(start(app.path(), ferrobase_testlog::private_tempdir().path(), &[], &[]).stop());
}

const CRM_READS: &str = "import { routes, config, secrets } from 'ferrobase:server'
routes.get('/read', async () => Response.json({ days: config.get('syncDays'), key: await secrets.get('apiKey') }), { public: true })
routes.get('/token', async () => {
    try { await secrets.get('token') } catch (error) { return Response.json({ error: error.code }) }
    return Response.json({ error: null })
}, { public: true })
";

/// `ferrobase-test config secret set pkg.crm.apiKey --value-stdin` against the running server of `data`.
fn set_api_key(app: &Path, data: &Path, value: &str) {
    use std::io::Write as _;
    let mut command = ferrobase_test(&["config", "secret", "set", "pkg.crm.apiKey", "--value-stdin", "--json"]);
    command.args(["--data", data.to_str().unwrap(), "--public-url", PUBLIC_URL, "--app", app.to_str().unwrap()]);
    let mut child = command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    child.stdin.take().unwrap().write_all(format!("{value}\n").as_bytes()).unwrap();
    let output = child.wait_with_output().unwrap();
    assert_eq!(output.status.code(), Some(0), "{}", String::from_utf8_lossy(&output.stdout));
}

/// S6: a package reads the settings and the secrets that it declares, and no key of another package, of either kind.
/// A secret that the command stores on the running server is read by the next call with no restart. (An env value hides
/// a stored one, so the second server has no env value for the key.)
#[test]
fn both_kinds_read_their_own() {
    let app = app_naming(&["fbtest"]);
    write_package(
        app.path(),
        "crm",
        &[],
        ", config: { syncDays: { type: 'int', default: 30, description: 'Days' } }, secrets: { apiKey: { description: 'The key' } }",
        CRM_READS,
    );
    let data = ferrobase_testlog::private_tempdir();
    config_file(data.path(), "[pkg.crm]\nsyncDays = 7\n");
    let env = [("FERROBASE_PKG_FBTEST_TOKEN", "fb-token-one"), ("FERROBASE_PKG_CRM_API_KEY", "fb-key-one")];
    let logged = start(app.path(), data.path(), &env, &[]);
    assert_eq!(get(&logged.server, "/api/crm/read"), (200, r#"{"days":7,"key":"fb-key-one"}"#.to_string()));
    assert_eq!(get(&logged.server, "/api/crm/token"), (200, r#"{"error":"secret_unknown_key"}"#.to_string()));
    let log = logged.stop();
    assert!(!log.contains("fb-key-one") && !log.contains("fb-token-one"), "{log}");

    let logged = start(app.path(), data.path(), &env[..1], &[]);
    assert_eq!(get(&logged.server, "/api/crm/read"), (200, r#"{"days":7,"key":null}"#.to_string()));
    set_api_key(app.path(), data.path(), "fb-key-two");
    assert_eq!(get(&logged.server, "/api/crm/read"), (200, r#"{"days":7,"key":"fb-key-two"}"#.to_string()));
    set_api_key(app.path(), data.path(), "fb-key-three");
    assert_eq!(get(&logged.server, "/api/crm/read"), (200, r#"{"days":7,"key":"fb-key-three"}"#.to_string()));
    let log = logged.stop();
    assert!(!log.contains("fb-key-two") && !log.contains("fb-key-three"), "{log}");
}

const OFFBOARD_PASSWORD: &str = "a long password of an offboard user";

/// `ferrobase auth create-user` of `email` against the running server of `data`; the id of the new user.
fn create_user(data: &Path, email: &str, superuser: bool) -> String {
    use std::io::Write as _;
    let mut command = ferrobase(&["auth", "create-user", "--email", email, "--role", "member", "--password-stdin", "--json"]);
    command.args(["--data", data.to_str().unwrap(), "--public-url", PUBLIC_URL]);
    if superuser {
        command.arg("--superuser");
    }
    let mut child = command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    child.stdin.take().unwrap().write_all(format!("{OFFBOARD_PASSWORD}\n").as_bytes()).unwrap();
    let output = child.wait_with_output().unwrap();
    assert_eq!(output.status.code(), Some(0), "{}", String::from_utf8_lossy(&output.stderr));
    let answer: Value = serde_json::from_slice(&output.stdout).unwrap();
    answer["result"]["user"]["id"].as_str().unwrap().to_string()
}

/// R44 of a new member by a superuser who signed in just now, with the option that makes the steps of fbtest count:
/// the status and the body.
fn delete_a_member(server: &Server, data: &Path) -> (u16, Value) {
    create_user(data, "root@example.test", true);
    let leaver = create_user(data, "leaver@example.test", false);
    let sign_in = json!({"name": "root@example.test", "password": OFFBOARD_PASSWORD}).to_string();
    let signed = ureq::post(&format!("{}/api/auth/sign-in", server.url))
        .set("Content-Type", "application/json")
        .send_string(&sign_in)
        .unwrap()
        .into_string()
        .unwrap();
    let signed: Value = serde_json::from_str(&signed).unwrap();
    let token = signed["accessToken"].as_str().unwrap();
    // A Rust step that called back to the writer would hold the delete forever.
    let agent = ureq::AgentBuilder::new().timeout(ferrobase_sync::test_support::HANG_GUARD).build();
    let answer = agent
        .request("DELETE", &format!("{}/api/auth/admin/users/{leaver}", server.url))
        .set("Authorization", &format!("Bearer {token}"))
        .set("Content-Type", "application/json")
        .send_string(&json!({"options": {"fbtestCounts": true}}).to_string());
    let response = match answer {
        Ok(response) => response,
        Err(ureq::Error::Status(_, response)) => response,
        Err(error) => panic!("the delete: {error}"),
    };
    let status = response.status();
    (status, serde_json::from_str(&response.into_string().unwrap()).unwrap())
}

/// Plan offboard, Task 4 (F6, F11): the server sets the offboard source of its auth service with the steps of the
/// started Rust packages. An R44 delete runs both steps of the active fbtest, whose counts reach the answer. The twin:
/// with no token fbtest is inactive and did not start, so the delete runs no step of it.
#[test]
fn the_server_sets_the_offboard_source() {
    let cases = [("active", Some("t1"), json!({"fbtest": {"before": 1, "main": 1}})), ("inactive", None, json!({}))];
    for (what, token, packages) in cases {
        let app = app_naming(&["fbtest"]);
        let data = ferrobase_testlog::private_tempdir();
        let env: Vec<(&str, &str)> = token.map(|token| ("FERROBASE_PKG_FBTEST_TOKEN", token)).into_iter().collect();
        let logged = start(app.path(), data.path(), &env, &[]);
        let (status, body) = delete_a_member(&logged.server, data.path());
        assert_eq!(status, 200, "{what}: {body}");
        assert_eq!(body, json!({"reassigned": {}, "packages": packages, "dryRun": false}), "{what}");
        drop(logged.stop());
    }
}
