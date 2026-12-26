//! `hooks.build` (G67): a package function that runs one time at the first start of a new build, before the server binds
//! its socket, and after a `SIGHUP` reload of a new build. Its work and its done-mark (`_package_builds`) commit together.
//!
//! Test rules: no sleep, no poll with a deadline, no bound on elapsed time. A test waits on the ready line, a log event
//! or the exit of a process; `HANG_GUARD` is a failure path only.
#![cfg(unix)]
use std::collections::BTreeSet;
use std::path::Path;
use std::sync::mpsc::Receiver;

use crate::common::{Server, exit_output, ferrobase};
use crate::reload::{next_event, serve, set_server_code, sighup};
use crate::server_code;
use serde_json::{Value, json};

/// The server code of the package `notes`: a build hook that writes one result with the build, the previous build, the
/// package and `version`, then runs `after`; the routes read the results and write the note `go`.
fn code(version: &str, after: &str) -> String {
    format!(
        "import {{ hooks, routes }} from 'ferrobase:server'\n\n\
         hooks.build(async ({{ db, buildId, previousBuildId, package: name }}) => {{\n\
         \x20   await db.create('notes/results', {{ name: buildId, tag: `{version}:${{name}}:${{previousBuildId ?? 'none'}}` }})\n\
         \x20   {after}\n\
         }})\n\n\
         routes.get('/results', async (_request, ctx) => Response.json(await ctx.admin.db.find('notes/results')), {{ public: true }})\n\
         routes.post('/go', async (_request, ctx) => Response.json(await ctx.admin.db.create('notes/notes', {{ title: 'go' }})), {{ public: true }})\n"
    )
}

/// Throws until the note `go` exists.
const WANTS_GO: &str = "if (!(await db.find('notes/notes')).some((note) => note.title === 'go')) throw new Error('no go yet')";

/// The (name, tag) of each result, from the route of the running server.
fn results(server: &Server) -> BTreeSet<(String, String)> {
    let body = ureq::get(&format!("{}/api/notes/results", server.url)).call().unwrap().into_string().unwrap();
    pairs(&serde_json::from_str::<Vec<Value>>(&body).unwrap())
}

fn pairs(rows: &[Value]) -> BTreeSet<(String, String)> {
    rows.iter().map(|row| (row["name"].as_str().unwrap().to_string(), row["tag"].as_str().unwrap().to_string())).collect()
}

fn set_of(rows: &[(&str, &str)]) -> BTreeSet<(String, String)> {
    rows.iter().map(|(name, tag)| ((*name).to_string(), (*tag).to_string())).collect()
}

/// The (package, build id) of each row of `_package_builds`.
fn marks(data: &Path) -> Vec<(String, String)> {
    let conn = ferrobase_data::connection::open(data.join("db/data.sqlite")).unwrap();
    let mut statement = conn.prepare("SELECT package, build_id FROM _package_builds ORDER BY package").unwrap();
    statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?))).unwrap().collect::<Result<_, _>>().unwrap()
}

/// Stops the server, and gives each line of its log that names the span or an event of a build hook.
fn stop(server: Server, lines: Receiver<Value>) -> Vec<String> {
    drop(server);
    lines.iter().map(|line| line.to_string()).filter(|line| line.contains("build_hook")).collect()
}

fn app_of(code: &str) -> tempfile::TempDir {
    let app = server_code::fixture_copy("faults");
    set_server_code(app.path(), code);
    // The fixture has no migration files; `serve` refuses a database with no tables of its schema.
    let path = app.path().to_str().unwrap();
    let generated = exit_output(&mut ferrobase(&["migrate", "generate", "--app", path, "--package", "notes", "--name", "init"]));
    assert_eq!(generated.status.code(), Some(0), "{}", String::from_utf8_lossy(&generated.stderr));
    app
}

#[test]
fn a_build_hook_runs_once_before_the_first_request() {
    let app = app_of(&code("one", ""));
    let data = ferrobase_testlog::private_tempdir();
    let (server, lines, build) = serve(app.path(), data.path(), &[]);
    let expected = set_of(&[(&build, "one:notes:none")]);
    assert_eq!(results(&server), expected);
    let first = stop(server, lines);
    assert!(first.iter().any(|line| line.contains("ferrobase.build_hook")), "{first:?}");
    assert_eq!(marks(data.path()), [("notes".to_string(), build.clone())]);

    let (server, lines, again) = serve(app.path(), data.path(), &[]);
    assert_eq!(again, build, "the same app gives the same build");
    assert_eq!(results(&server), expected);
    assert_eq!(stop(server, lines), Vec::<String>::new(), "no second run");
}

/// A hook with no work to do writes no row, so its transaction has only the done-mark: the mark must still commit.
#[test]
fn a_hook_that_writes_nothing_leaves_its_mark() {
    let app = app_of("import { hooks } from 'ferrobase:server'\n\nhooks.build(() => {})\n");
    let data = ferrobase_testlog::private_tempdir();
    let (server, lines, build) = serve(app.path(), data.path(), &[]);
    let first = stop(server, lines);
    assert!(first.iter().any(|line| line.contains("ferrobase.build_hook")), "{first:?}");
    assert_eq!(marks(data.path()), [("notes".to_string(), build)]);

    let (server, lines, _) = serve(app.path(), data.path(), &[]);
    assert_eq!(stop(server, lines), Vec::<String>::new(), "no second run");
}

#[test]
fn a_new_build_runs_it_again_with_the_previous_id() {
    let app = app_of(&code("one", ""));
    let data = ferrobase_testlog::private_tempdir();
    let (server, lines, old) = serve(app.path(), data.path(), &[]);
    stop(server, lines);

    set_server_code(app.path(), &code("two", ""));
    let (server, lines, new) = serve(app.path(), data.path(), &[]);
    assert_ne!(new, old);
    assert_eq!(results(&server), set_of(&[(&old, "one:notes:none"), (&new, &format!("two:notes:{old}"))]));
    stop(server, lines);
    assert_eq!(marks(data.path()), [("notes".to_string(), new)]);
}

#[test]
fn a_failed_hook_rolls_back_leaves_no_mark_and_runs_at_the_next_start() {
    let app = app_of(&code("one", WANTS_GO));
    let data = ferrobase_testlog::private_tempdir();
    // Two starts: a failure stops no start, and the next start runs the hook again.
    for _ in 0..2 {
        let (server, lines, _) = serve(app.path(), data.path(), &[]);
        assert_eq!(results(&server), BTreeSet::new(), "the write of the failed hook is rolled back");
        let log = stop(server, lines);
        assert!(log.iter().any(|line| line.contains("build_hook_failed") && line.contains("no go yet")), "{log:?}");
        assert_eq!(marks(data.path()), []);
    }
    let (server, lines, build) = serve(app.path(), data.path(), &[]);
    ureq::post(&format!("{}/api/notes/go", server.url)).send_string("").unwrap();
    stop(server, lines);
    let (server, lines, _) = serve(app.path(), data.path(), &[]);
    assert_eq!(results(&server), set_of(&[(&build, "one:notes:none")]));
    stop(server, lines);
    assert_eq!(marks(data.path()), [("notes".to_string(), build)]);
}

#[test]
fn a_sighup_reload_runs_the_hook_of_the_new_build() {
    let app = app_of(&code("one", ""));
    let data = ferrobase_testlog::private_tempdir();
    let (server, lines, old) = serve(app.path(), data.path(), &[]);
    set_server_code(app.path(), &code("two", ""));
    sighup(&server);
    let event = next_event(&lines, &["reloaded", "reload_failed"]);
    assert_eq!(event["fields"]["event"], json!("reloaded"), "{event}");
    let new = event["fields"]["build_id"].as_str().unwrap().to_string();
    assert_eq!(results(&server), set_of(&[(&old, "one:notes:none"), (&new, &format!("two:notes:{old}"))]));
    stop(server, lines);
    assert_eq!(marks(data.path()), [("notes".to_string(), new)]);
}
