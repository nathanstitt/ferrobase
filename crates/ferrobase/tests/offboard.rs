//! The user delete of an app in the binary (plan offboard, Task 5): the fixture `tests/fixtures/offboard` has the package
//! `crew`, with the reassign field `crew/tasks.owner` and a `hooks.offboard` that refuses a guest as the new owner
//! (`guest_heir`) and else logs one row of `crew/log`. Its routes call `auth.admin.remove` and `auth.removeSelf`. The
//! server is `ferrobase-test serve`, whose `/api/auth/_test/clock` moves the auth clock. No test sleeps or bounds a time:
//! each wait is on an answer or on the end of a process.
#![cfg(unix)]
use crate::common;

use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

use common::{PUBLIC_URL, Server, ferrobase, guarded_output, seed::write_private, start_test_server};
use serde_json::{Value, json};

const FIXTURE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/offboard");
const PASSWORD: &str = "a long password of a test user";

/// A copy of the fixture with a link to the example's `node_modules`.
fn fixture_app() -> tempfile::TempDir {
    let app = ferrobase_testlog::private_tempdir();
    common::copy_dir(Path::new(FIXTURE), app.path());
    let modules = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../example/node_modules").canonicalize().unwrap();
    std::os::unix::fs::symlink(modules, app.path().join("node_modules")).unwrap();
    app
}

/// A data directory whose configuration gives the roles `admin`, `member` and `guest`, `admin` as the manager role, a
/// step-up proof of one minute and an access token of one hour: a test makes a proof stale with a clock move of two
/// minutes while its token stays good.
fn data_dir() -> tempfile::TempDir {
    let data = ferrobase_testlog::private_tempdir();
    let config =
        "[auth]\nroles = [\"admin\", \"member\", \"guest\"]\nmanagerRoles = [\"admin\"]\nstepUpMinutes = 1\naccessTokenSeconds = 3600\n";
    write_private(&data.path().join("ferrobase.toml"), config);
    data
}

/// The served fixture, and the ids of its users by name: `boss` (admin, a manager), `max` (member), `lee` (member, the
/// leaver), `hal` (member, the heir), `gil` (guest) and `root` (admin, a superuser, who can impersonate).
struct Scene {
    _app: tempfile::TempDir,
    data: tempfile::TempDir,
    server: Server,
    ids: BTreeMap<&'static str, String>,
}

impl Scene {
    fn start() -> Scene {
        let app = fixture_app();
        let data = data_dir();
        let server = start_test_server(app.path(), data.path());
        let mut scene = Scene { _app: app, data, server, ids: BTreeMap::new() };
        for (name, role) in
            [("boss", "admin"), ("max", "member"), ("lee", "member"), ("hal", "member"), ("gil", "guest"), ("root", "admin")]
        {
            let id = scene.create_user(name, role);
            scene.ids.insert(name, id);
        }
        scene
    }

    /// `ferrobase auth create-user` through the socket of the server, with a password; the id of the new user.
    fn create_user(&self, name: &str, role: &str) -> String {
        let dir = ferrobase_testlog::private_tempdir();
        let password = dir.path().join("password");
        write_private(&password, &format!("{PASSWORD}\n"));
        let email = format!("{name}@example.test");
        let mut command = ferrobase(&["auth", "create-user", "--email", &email, "--role", role, "--password-stdin", "--json"]);
        if name == "root" {
            command.arg("--superuser");
        }
        command.args(["--data", self.data.path().to_str().unwrap(), "--public-url", PUBLIC_URL]);
        let output = guarded_output(command.stdin(std::fs::File::open(&password).unwrap()));
        let answer: Value = serde_json::from_slice(&output.stdout)
            .unwrap_or_else(|_| panic!("create-user {name}: {}", String::from_utf8_lossy(&output.stderr)));
        assert_eq!(answer["ok"], true, "{answer}");
        answer["result"]["user"]["id"].as_str().unwrap_or_else(|| panic!("no id: {answer}")).to_string()
    }

    /// The id of the user `name`. A delete clears the email, so the id is kept from the create.
    fn id(&self, name: &str) -> String {
        self.ids.get(name).unwrap_or_else(|| panic!("no user {name}")).clone()
    }

    /// The status and the JSON body of a request.
    fn call(&self, method: &str, path: &str, token: Option<&str>, body: &Value) -> (u16, Value) {
        let mut request = ureq::request(method, &format!("{}{path}", self.server.url)).set("Content-Type", "application/json");
        if let Some(token) = token {
            request = request.set("Authorization", &format!("Bearer {token}"));
        }
        let (status, text) = match request.send_string(&body.to_string()) {
            Ok(answer) => (answer.status(), answer.into_string().unwrap()),
            Err(ureq::Error::Status(status, answer)) => (status, answer.into_string().unwrap()),
            Err(error) => panic!("no answer to {method} {path}: {error}"),
        };
        (status, serde_json::from_str(&text).unwrap_or(Value::Null))
    }

    /// An access token of a sign-in of `name` just now: its step-up proof is fresh.
    fn sign_in(&self, name: &str) -> String {
        let (status, body) =
            self.call("POST", "/api/auth/sign-in", None, &json!({"name": format!("{name}@example.test"), "password": PASSWORD}));
        assert_eq!(status, 200, "{body}");
        body["accessToken"].as_str().unwrap().to_string()
    }

    /// A task of `owner`, made by server code.
    fn task(&self, owner: &str) -> String {
        let (status, body) = self.call("POST", "/api/crew/task", None, &json!({"title": "a task", "owner": self.id(owner)}));
        assert_eq!(status, 200, "{body}");
        body["id"].as_str().unwrap().to_string()
    }

    /// A read-only connection to the database.
    fn conn(&self) -> rusqlite::Connection {
        let path = common::seed::db_of(self.data.path());
        ferrobase_data::connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap()
    }

    /// Each user as (id, email, role, deleted). The statement is static.
    fn users(&self) -> Vec<(String, Option<String>, String, i64)> {
        let conn = self.conn();
        let mut statement = conn.prepare("SELECT id, email, role, deleted FROM users ORDER BY id").unwrap();
        let rows = statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))).unwrap();
        rows.map(Result::unwrap).collect()
    }

    /// True when the user `name` is deleted.
    fn deleted(&self, name: &str) -> bool {
        let id = self.id(name);
        self.users().into_iter().find(|row| row.0 == id).is_some_and(|row| row.3 == 1)
    }

    /// The owner of each task, by task id. The statement is static.
    fn owners(&self) -> Vec<(String, Option<String>)> {
        let conn = self.conn();
        let mut statement = conn.prepare("SELECT id, owner FROM crew_tasks ORDER BY id").unwrap();
        let rows = statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?))).unwrap();
        rows.map(Result::unwrap).collect()
    }

    /// The entries of `crew/log`. The statement is static.
    fn log(&self) -> BTreeSet<String> {
        let conn = self.conn();
        let mut statement = conn.prepare("SELECT entry FROM crew_log").unwrap();
        let rows = statement.query_map([], |row| row.get(0)).unwrap();
        rows.map(Result::unwrap).collect()
    }

    /// The (actor, detail) of each `user.deleted` event of the user `name`. The statement is static.
    fn deleted_events(&self, name: &str) -> Vec<(Option<String>, Value)> {
        let conn = self.conn();
        let mut statement = conn.prepare("SELECT actor, detail FROM _auth_events WHERE event = 'user.deleted' AND user = ?1").unwrap();
        let rows = statement.query_map([self.id(name)], |row| Ok((row.get::<_, Option<String>>(0)?, row.get::<_, String>(1)?))).unwrap();
        rows.map(Result::unwrap).map(|(actor, detail)| (actor, serde_json::from_str(&detail).unwrap())).collect()
    }

    /// All the rows that a delete changes, as text.
    fn state(&self) -> String {
        format!("{:?} {:?} {:?}", self.users(), self.owners(), self.log())
    }
}

/// R44 with a transfer: the core rewrites the task to the heir, the hook logs its row, both commit with the delete, and
/// the answer has the counts.
#[test]
fn r44_with_a_target_reassigns_and_runs_the_hook() {
    let scene = Scene::start();
    let task = scene.task("lee");
    let token = scene.sign_in("boss");
    let path = format!("/api/auth/admin/users/{}?transferTo={}", scene.id("lee"), scene.id("hal"));
    let (status, body) = scene.call("DELETE", &path, Some(&token), &json!({}));
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["reassigned"], json!({"crew/tasks.owner": 1}), "{body}");
    assert_eq!(body["packages"], json!({"crew": {"logged": 1}}), "{body}");
    assert_eq!(body["dryRun"], false);
    assert!(scene.deleted("lee"));
    assert_eq!(scene.owners(), [(task, Some(scene.id("hal")))]);
    assert_eq!(scene.log(), BTreeSet::from([format!("{}>{}", scene.id("lee"), scene.id("hal"))]));
}

/// R44 with a guest as the new owner: the hook refuses, the answer is 409 `offboard_refused` with the package and the
/// reason, and nothing changes.
#[test]
fn r44_with_a_guest_target_is_offboard_refused() {
    let scene = Scene::start();
    scene.task("lee");
    let token = scene.sign_in("boss");
    let before = scene.state();
    let path = format!("/api/auth/admin/users/{}?transferTo={}", scene.id("lee"), scene.id("gil"));
    let (status, body) = scene.call("DELETE", &path, Some(&token), &json!({}));
    assert_eq!(status, 409, "{body}");
    assert_eq!(body["error"]["code"], "offboard_refused", "{body}");
    assert_eq!(body["error"]["detail"]["package"], "crew", "{body}");
    assert_eq!(body["error"]["detail"]["reason"], "guest_heir", "{body}");
    assert_eq!(scene.state(), before, "a refused delete changes nothing");
}

/// `auth.admin.remove` of a route deletes as the user of the call: with no user, and as a user at the target's role, it
/// is `not_allowed` and changes nothing; a manager above the target deletes, and the event names the manager and the
/// package (`via`). A refusal of the hook reaches the route with its reason.
#[test]
fn auth_admin_remove_from_a_route_is_as_caller() {
    let scene = Scene::start();
    let task = scene.task("lee");
    let lee = scene.id("lee");
    let before = scene.state();
    let refused = json!({"code": "not_allowed", "reason": null});
    assert_eq!(scene.call("POST", "/api/crew/remove-open", None, &json!({"id": lee})), (200, refused.clone()));
    let max = scene.sign_in("max");
    assert_eq!(scene.call("POST", "/api/crew/remove", Some(&max), &json!({"id": lee})), (200, refused));
    assert_eq!(scene.state(), before, "a refused delete changes nothing");

    let boss = scene.sign_in("boss");
    let guest = json!({"id": lee, "transferTo": scene.id("gil")});
    let answer = scene.call("POST", "/api/crew/remove", Some(&boss), &guest);
    assert_eq!(answer, (200, json!({"code": "offboard_refused", "reason": "guest_heir"})));
    assert_eq!(scene.state(), before);

    let heir = json!({"id": lee, "transferTo": scene.id("hal")});
    let (status, body) = scene.call("POST", "/api/crew/remove", Some(&boss), &heir);
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["answer"], json!({"reassigned": {"crew/tasks.owner": 1}, "packages": {"crew": {"logged": 1}}, "dryRun": false}));
    assert!(scene.deleted("lee"));
    assert_eq!(scene.owners(), [(task, Some(scene.id("hal")))]);
    let events = scene.deleted_events("lee");
    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!((events[0].0.as_deref(), &events[0].1["via"]), (Some(scene.id("boss").as_str()), &json!("crew")), "{events:?}");
}

/// `auth.removeSelf` needs a fresh step-up proof of the session of the call: after the proof is stale it is
/// `reauth_required` and changes nothing; after a new sign-in it deletes the own account (Keep mode: the task stays).
#[test]
fn auth_remove_self_needs_a_fresh_step_up() {
    let scene = Scene::start();
    let task = scene.task("lee");
    let stale = scene.sign_in("lee");
    let (status, moved) = scene.call("POST", "/api/auth/_test/clock", None, &json!({"advanceMs": 120_000}));
    assert_eq!(status, 200, "{moved}");
    let before = scene.state();
    let (status, body) = scene.call("POST", "/api/crew/leave", Some(&stale), &json!({}));
    assert_eq!((status, &body["code"]), (200, &json!("reauth_required")), "{body}");
    assert_eq!(scene.state(), before);

    let fresh = scene.sign_in("lee");
    let (status, body) = scene.call("POST", "/api/crew/leave", Some(&fresh), &json!({}));
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["answer"], json!({"reassigned": {}, "packages": {"crew": {"logged": 1}}, "dryRun": false}), "{body}");
    assert!(scene.deleted("lee"));
    assert_eq!(scene.owners(), [(task, Some(scene.id("lee")))], "Keep mode keeps the rows");
    assert_eq!(scene.log(), BTreeSet::from([format!("{}>kept", scene.id("lee"))]));
    let events = scene.deleted_events("lee");
    assert_eq!((&events[0].1["self"], &events[0].1["via"]), (&json!(true), &json!("crew")), "{events:?}");
}

/// A dry run from server code (`auth.admin.remove` and `auth.removeSelf` with `dryRun: true` and `options`) runs the hook,
/// which sees the flag and the options, and gives the counts, but it rolls all of it back: the user stays live, and no
/// `user.deleted` event, no row of `crew/log` and no audit row is written. If the flag got lost on its way to Rust, the
/// delete would be real.
#[test]
fn a_dry_run_from_server_code_changes_nothing() {
    let scene = Scene::start();
    let task = scene.task("lee");
    let before = scene.state();
    let audit = || -> i64 { scene.conn().query_row("SELECT count(*) FROM audit", [], |row| row.get(0)).unwrap() };
    let audit_before = audit();
    let expect =
        |reassigned: Value| json!({"reassigned": reassigned, "packages": {"crew": {"logged": 1, "dryRun": 1, "echo": 7}}, "dryRun": true});

    let boss = scene.sign_in("boss");
    let remove = json!({"id": scene.id("lee"), "transferTo": scene.id("hal"), "dryRun": true, "options": {"echo": 7}});
    let (status, body) = scene.call("POST", "/api/crew/remove", Some(&boss), &remove);
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["answer"], expect(json!({"crew/tasks.owner": 1})), "{body}");

    let lee = scene.sign_in("lee");
    let (status, body) = scene.call("POST", "/api/crew/leave", Some(&lee), &json!({"dryRun": true, "options": {"echo": 7}}));
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["answer"], expect(json!({})), "{body}");

    assert!(!scene.deleted("lee"), "a dry run keeps the user live");
    assert_eq!(scene.owners(), [(task, Some(scene.id("lee")))]);
    assert_eq!(scene.state(), before, "a dry run changes nothing");
    let events = scene.deleted_events("lee");
    assert!(events.is_empty(), "a dry run writes no event: {events:?}");
    assert_eq!(audit(), audit_before, "a dry run writes no audit row");
}

/// An API token and an impersonation session cannot delete through server code, as they cannot through R44 and R57:
/// `auth.admin.remove` and `auth.removeSelf` are `not_allowed` for each, and nothing changes. Each token has a fresh
/// proof, so only the kind of its caller refuses it.
#[test]
fn auth_delete_from_a_route_refuses_an_api_token_and_impersonation() {
    let scene = Scene::start();
    scene.task("lee");
    let before = scene.state();
    let api_token = |name: &str| {
        let session = scene.sign_in(name);
        let body = json!({"name": "a script", "scopes": ["read", "write"], "expiresInDays": 30});
        let (status, answer) = scene.call("POST", "/api/auth/tokens", Some(&session), &body);
        assert_eq!(status, 200, "{answer}");
        answer["token"].as_str().unwrap().to_string()
    };
    let impersonation = |name: &str| {
        let root = scene.sign_in("root");
        let (status, answer) = scene.call("POST", "/api/auth/impersonate", Some(&root), &json!({"user": scene.id(name)}));
        assert_eq!(status, 200, "{answer}");
        answer["accessToken"].as_str().unwrap().to_string()
    };
    let refused = json!({"code": "not_allowed", "reason": null});
    let remove = json!({"id": scene.id("lee"), "transferTo": scene.id("hal")});
    for (what, token) in [("an API token of boss", api_token("boss")), ("an impersonation of boss", impersonation("boss"))] {
        assert_eq!(scene.call("POST", "/api/crew/remove", Some(&token), &remove), (200, refused.clone()), "{what}");
    }
    for (what, token) in [("an API token of lee", api_token("lee")), ("an impersonation of lee", impersonation("lee"))] {
        assert_eq!(scene.call("POST", "/api/crew/leave", Some(&token), &json!({})), (200, refused.clone()), "{what}");
    }
    assert_eq!(scene.state(), before, "a refused delete changes nothing");
}
