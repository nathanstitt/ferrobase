//! The mail package `mailproto` in a server (plan mail-2, Tasks 2 and 9): with no `hostname` it is inactive (its routes
//! answer 503 `package_inactive` and it binds no listener); a bad value stops the start and names the key; an active
//! package serves each bound listener with a placeholder that writes its close text and closes; the reconcile route is
//! for managers; a declared top-level path hides only itself. The servers are `ferrobase-test serve` of a minimal app
//! that names `mailproto` (the Task 9 tests use the harness `MailServer`).
//!
//! Test rules: no sleep, no poll, no time bound, no random input. A test waits on the ready line, on a socket read and
//! on the exit of the process. Each bind uses port 0.
use crate::common;

use std::{
    collections::BTreeSet,
    io::{BufRead as _, BufReader, Read as _},
    net::TcpStream,
    path::Path,
    process::Stdio,
    thread::JoinHandle,
};

use crate::mailproto_server::{self, MailServer, MailServerOptions};
use common::{EXAMPLE, PUBLIC_URL, Server, exit_output, ferrobase_test};
use ferrobase_sync::test_support::HANG_GUARD;
use serde_json::{Value, json};

const HOSTNAME_ENV: (&str, &str) = ("FERROBASE_PKG_MAILPROTO_HOSTNAME", "mx.example.test");
const OUTBOUND_ENV: (&str, &str) = ("FERROBASE_PKG_MAILPROTO_OUTBOUND", "direct");
const BIND_IMAPS: &str = "mailproto.imaps=127.0.0.1:0/plain";

/// A minimal app: a `package.json` that names `mailproto`, and the dependencies of the example.
fn mail_app() -> tempfile::TempDir {
    let app = ferrobase_testlog::private_tempdir();
    std::fs::write(app.path().join("package.json"), json!({"ferrobase": {"packages": ["mailproto"]}}).to_string()).unwrap();
    std::os::unix::fs::symlink(Path::new(EXAMPLE).join("node_modules").canonicalize().unwrap(), app.path().join("node_modules")).unwrap();
    app
}

/// `ferrobase-test serve` of `app` with one `--set listeners.bind=<bind>` for each of `binds`, and `env`.
fn serve_command(app: &Path, data: &Path, binds: &[&str], env: &[(&str, &str)]) -> std::process::Command {
    let mut command = ferrobase_test(&[
        "serve",
        "--app",
        app.to_str().unwrap(),
        "--data",
        data.to_str().unwrap(),
        "--port",
        "0",
        "--public-url",
        PUBLIC_URL,
    ]);
    for bind in binds {
        command.args(["--set", &format!("listeners.bind={bind}")]);
    }
    command.env("RUST_LOG", "ferrobase=info");
    for (name, value) in env {
        command.env(name, value);
    }
    command
}

/// A server, its ready line and its log (stderr) that a thread drains.
struct Logged {
    server: Server,
    ready: Value,
    log: JoinHandle<String>,
}

impl Logged {
    /// Stops the server in order, and gives its whole log.
    fn stop(self) -> String {
        drop(self.server);
        self.log.join().unwrap()
    }
}

/// Starts the server and waits for its ready line.
fn start(app: &Path, data: &Path, binds: &[&str], env: &[(&str, &str)]) -> Logged {
    let mut child = serve_command(app, data, binds, env).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    let mut stderr = child.stderr.take().unwrap();
    let log = ferrobase_log::spawn_thread(move || {
        let mut text = String::new();
        stderr.read_to_string(&mut text).unwrap();
        text
    });
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
    let Ok(ready) = serde_json::from_str::<Value>(&line) else {
        drop(child.kill());
        panic!("no ready line: {line:?}\nstderr of the server:\n{}", log.join().unwrap());
    };
    assert_eq!(ready["event"], "ready", "{ready}");
    let url = ready["url"].as_str().unwrap().to_owned();
    Logged { server: Server { child, url }, ready, log }
}

fn get_json(server: &Server, path: &str) -> (u16, Value) {
    let (status, body) = match ureq::get(&format!("{}{path}", server.url)).call() {
        Ok(response) => (response.status(), response.into_string().unwrap()),
        Err(ureq::Error::Status(code, response)) => (code, response.into_string().unwrap()),
        Err(error) => panic!("{path}: {error}"),
    };
    (status, serde_json::from_str(&body).unwrap_or_else(|error| panic!("{path}: {error}: {body}")))
}

/// D4 (security T2): with no `hostname`, and with no `outbound`, the package is inactive: a route answers 503
/// `package_inactive`, and the bind of `mailproto.imaps` binds nothing. The twin is D5, where both keys have a value.
#[test]
fn the_package_is_inactive_without_its_two_keys() {
    for (missing, env) in [("hostname", OUTBOUND_ENV), ("outbound", HOSTNAME_ENV)] {
        let app = mail_app();
        let data = ferrobase_testlog::private_tempdir();
        let logged = start(app.path(), data.path(), &[BIND_IMAPS], &[env]);
        let (status, body) = get_json(&logged.server, "/api/mailproto/anything");
        assert_eq!(status, 503, "no {missing}: {body}");
        assert_eq!(body["error"]["code"], "package_inactive", "no {missing}: {body}");
        let listeners = logged.ready.get("listeners");
        assert!(listeners.and_then(|listeners| listeners.get("mailproto.imaps")).is_none(), "no {missing}: {}", logged.ready);
        let log = logged.stop();
        assert!(log.lines().any(|line| line.contains("listener_not_bound") && line.contains("mailproto.imaps")), "no {missing}: {log}");
    }
}

/// D3b (security T2): a bad value stops the start; the error names the key and holds no value. The twin is D5.
#[test]
fn a_bad_value_stops_the_start() {
    let app = mail_app();
    let data = ferrobase_testlog::private_tempdir();
    let mut command =
        serve_command(app.path(), data.path(), &[], &[HOSTNAME_ENV, OUTBOUND_ENV, ("FERROBASE_PKG_MAILPROTO_DNSBL_ACTION", "drop")]);
    let output = exit_output(&mut command);
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("mail_setting_invalid") && stderr.contains("pkg.mailproto.dnsbl.action"), "{stderr}");
    assert!(!stderr.contains("drop"), "the error holds no value: {stderr}");
}

/// D5 (security T2): with both keys, `mailproto.imaps` bound in the `/plain` form serves the placeholder: a connection
/// reads `* BYE not yet served` and then the end of the stream. It reads no command and starts no TLS.
#[test]
fn a_placeholder_listener_closes() {
    let app = mail_app();
    let data = ferrobase_testlog::private_tempdir();
    let logged = start(app.path(), data.path(), &[BIND_IMAPS], &[HOSTNAME_ENV, OUTBOUND_ENV]);
    let port = logged.ready["listeners"]["mailproto.imaps"].as_u64().unwrap_or_else(|| panic!("no listener in {}", logged.ready));
    let mut stream = TcpStream::connect(("127.0.0.1", u16::try_from(port).unwrap())).unwrap();
    // A failure path only: a listener that nobody serves holds the connection open with no byte.
    stream.set_read_timeout(Some(HANG_GUARD)).unwrap();
    let mut text = String::new();
    stream.read_to_string(&mut text).unwrap();
    assert_eq!(text, "* BYE not yet served\r\n");
    let log = logged.stop();
    assert!(log.lines().any(|line| line.contains("listener_bound") && line.contains("mailproto.imaps")), "{log}");
}

const RECONCILE: &str = "/api/mailproto/reconcile";

/// The status and the error code of `POST /api/mailproto/reconcile` with `authorization` (none for `None`).
fn reconcile_refusal(server: &MailServer, authorization: Option<&str>) -> (u16, Value) {
    let headers: Vec<(&str, &str)> = authorization.map(|value| ("Authorization", value)).into_iter().collect();
    let answer = server.call("POST", RECONCILE, &headers, "");
    (answer.status, answer.json()["error"]["code"].clone())
}

/// C6 (security T9, ruling 48): `POST /api/mailproto/reconcile` checks the bearer, then the manager role. A manager gets
/// 200 with the counts of its run, and after it the two users have their profiles and personal mailboxes; a member gets 403
/// `forbidden`; no bearer is 401 `unauthenticated`; an API token of the manager with `read` only is 403
/// `insufficient_scope` (the route writes), and so is one with `write` only (the answer has data, fix H); the twin with
/// `read` and `write` gets 200.
#[test]
fn the_route_is_for_managers() {
    let server = MailServer::start(MailServerOptions::default());
    let manager = server.make_user("mgr", "admin");
    let member = server.make_user("mem", "member");
    let manager_session = server.sign_in(&manager);
    let answer = server.call("POST", RECONCILE, &[("Authorization", &manager_session.bearer())], "");
    assert_eq!(answer.status, 200, "{}", answer.body);
    let keys: BTreeSet<String> = answer.json().as_object().expect("an object").keys().cloned().collect();
    let expected_keys = BTreeSet::from(["profiles", "mailboxes", "added", "removed", "moved", "counters"].map(String::from));
    assert_eq!(keys, expected_keys, "the route answer has exactly these keys");
    // A new user also starts a run of the follower (G203), which can make the rows before the route's run: the counts
    // of the route are those that its own run made. The route answers after the runs before it, so the rows exist now.
    let made = answer.json();
    assert_eq!(made["profiles"], made["mailboxes"], "a profile and a personal mailbox for each new user: {made}");
    assert!(made["profiles"].as_u64().is_some_and(|count| count <= 2), "{made}");
    assert_eq!((&made["added"], &made["removed"], &made["moved"], &made["counters"]), (&json!(0), &json!(0), &json!(0), &json!(0)));
    let profile_users: BTreeSet<String> =
        server.rows(&manager_session, "mailproto/profiles").iter().map(|row| row["user"].as_str().expect("a user").to_string()).collect();
    assert_eq!(profile_users, BTreeSet::from([manager.clone(), member.clone()]), "the two users have their profiles");

    let member_session = server.sign_in(&member);
    for (user, session) in [(&manager, &manager_session), (&member, &member_session)] {
        let personal = server.rows(session, "mailproto/mailboxes");
        let owned = personal.iter().filter(|row| row["kind"] == "personal" && row["owner"] == json!(user)).count();
        assert_eq!(owned, 1, "the personal mailbox of {user}: {personal:?}");
    }
    assert_eq!(reconcile_refusal(&server, Some(&member_session.bearer())), (403, json!("forbidden")));
    assert_eq!(reconcile_refusal(&server, None), (401, json!("unauthenticated")));
    assert_eq!(reconcile_refusal(&server, Some("Bearer x")), (401, json!("invalid_token")));
    let read = server.api_token(&manager_session, &["read"]);
    assert_eq!(reconcile_refusal(&server, Some(&read.bearer())), (403, json!("insufficient_scope")));
    let write = server.api_token(&manager_session, &["write"]);
    assert_eq!(reconcile_refusal(&server, Some(&write.bearer())), (403, json!("insufficient_scope")), "the answer has data");
    let both = server.api_token(&manager_session, &["read", "write"]);
    let answer = server.call("POST", RECONCILE, &[("Authorization", &both.bearer())], "");
    assert_eq!(answer.status, 200, "{}", answer.body);
    let zeros = json!({"profiles": 0, "mailboxes": 0, "added": 0, "removed": 0, "moved": 0, "counters": 0});
    assert_eq!(answer.json(), zeros, "the profiles and mailboxes exist already, so the second run changes nothing");
    drop(server.stop());
}

/// The answer of `GET path` as a browser asks for a page.
fn page(server: &MailServer, path: &str) -> mailproto_server::Answer {
    server.call("GET", path, &[("Accept", "text/html")], "")
}

/// C8 (ruling 62, security T9): an app that names `mailproto` and has its own JS package `mail` with screens below
/// `/mail/`: `GET /mail/config-v1.1.xml` gives the JSON `mailproto_not_served` of the package (also each declared path),
/// `GET /mail/inbox` gives the app (its HTML). The twin: without `mailproto` named, `/mail/config-v1.1.xml` gives the app.
#[test]
fn an_exact_path_hides_only_itself() {
    let server = MailServer::start(MailServerOptions { app_mail_package: true, ..MailServerOptions::default() });
    for path in [
        "/mail/config-v1.1.xml",
        "/.well-known/autoconfig/mail/config-v1.1.xml",
        "/.well-known/mta-sts.txt",
        "/autodiscover/autodiscover.xml",
        "/Autodiscover/Autodiscover.xml",
    ] {
        let answer = page(&server, path);
        let code = serde_json::from_str::<Value>(&answer.body).ok().map(|body| body["error"]["code"].clone());
        assert_eq!((answer.status, code), (404, Some(json!("mailproto_not_served"))), "{path}: {answer:?}");
    }
    let inbox = page(&server, "/mail/inbox");
    assert_eq!(inbox.status, 200, "{}", inbox.body);
    assert!(inbox.content_type.starts_with("text/html"), "{}", inbox.content_type);
    let near = page(&server, "/mail/config-v1.1.xmlx");
    assert!(!near.body.contains("mailproto_not_served"), "a longer name is not the path: {}", near.body);
    let below = page(&server, "/mail/config-v1.1.xml/x");
    assert!(!below.body.contains("mailproto_not_served"), "a path below the exact path goes to the app: {below:?}");
    let below_page = page(&server, "/mail/config-v1.1.xml/inbox");
    assert!(below_page.status == 200 && below_page.content_type.starts_with("text/html"), "the app's page: {below_page:?}");
    drop(server.stop());

    let server = MailServer::start(MailServerOptions { name_mailproto: false, app_mail_package: true, ..MailServerOptions::default() });
    let answer = page(&server, "/mail/config-v1.1.xml");
    assert!(!answer.body.contains("mailproto_not_served"), "{}", answer.body);
    assert_eq!(answer.status, page(&server, "/mail/other.xml").status, "the app answers the path as another file of it");
    let inbox = page(&server, "/mail/inbox");
    assert!(inbox.status == 200 && inbox.content_type.starts_with("text/html"), "{inbox:?}");
    drop(server.stop());
}
