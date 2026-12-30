//! The whole-part tests of part 1c (plan Task 36; spec 10, 12, 23, 25, 26.2, 28, 29a): the tables of the code equal the
//! tables of the spec, each route and each row of the revocation table has its test, a scripted run of each flow writes
//! each event of spec 23 and leaks no secret, and the master key rotates beside a running server. No test waits on real
//! time: the server's clock is a `TestClock`, and each wait is on an event.
use std::{
    collections::BTreeSet,
    io::Write as _,
    os::unix::fs::OpenOptionsExt as _,
    path::{Path, PathBuf},
    time::Duration,
};

use data_encoding::BASE32_NOPAD;
use ferrobase_auth::{
    control::OPS,
    events::EVENTS,
    http::{ROUTES, StepUp},
    mail::{MAIL_QUEUE, MAIL_WORKERS, MailKind},
    manage::ACTS_BY_ROUTE,
    operator::OPERATOR_EVENTS,
    ops,
    secrets::WRAPPED,
    test_provider::{Browser, TEST_OAUTH_RETURN, TestEcKey, TestProvider, fragment, pkce},
    test_support::{HttpClient, Reply, SettingsPatch, Signed, TestAuth},
    totp,
};
use ferrobase_data::{Clock as _, CollectionName, Op, Row, Value as DataValue, WriteError, test_id};
use ferrobase_sync::test_support::Client;
use serde_json::{Value, json};

use crate::log_lines::test_log;

const MINUTE: Duration = Duration::from_secs(60);
const DAY: Duration = Duration::from_secs(24 * 60 * 60);

/// The directory of this crate's tests.
fn tests_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests")
}

/// The text of the spec.
fn spec() -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/specs/2026-12-10-auth-1c-design.md");
    std::fs::read_to_string(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

/// The lines of the spec from the heading that starts with `from` to the next heading that starts with `to`.
fn section(spec: &str, from: &str, to: &str) -> Vec<String> {
    let lines: Vec<&str> = spec.lines().collect();
    let start = lines.iter().position(|line| line.starts_with(from)).unwrap_or_else(|| panic!("no heading {from}"));
    let end = lines[start + 1..].iter().position(|line| line.starts_with(to)).map_or(lines.len(), |at| start + 1 + at);
    lines[start..end].iter().map(ToString::to_string).collect()
}

/// The cells of a table row `| a | b |`.
fn cells(row: &str) -> Vec<String> {
    let inner = row.trim().trim_start_matches('|').trim_end_matches('|');
    inner.split('|').map(|cell| cell.trim().to_string()).collect()
}

/// Each text in backticks in `cell`.
fn quoted(cell: &str) -> Vec<String> {
    cell.split('`').skip(1).step_by(2).map(ToString::to_string).collect()
}

/// The routes of spec 12: the number, the method and the path (`:id` as `{id}`, with no query). Only the lines of
/// section 12 count, because other tables of the spec start a row with a route number too (the actor table of 6c).
/// Each number is in one row only, and the count of rows is the count of the line "There are N routes".
fn spec_routes() -> BTreeSet<(String, String, String)> {
    let spec = spec();
    let lines = section(&spec, "## 12.", "## 13.");
    let rows: Vec<(String, String, String)> = lines
        .iter()
        .filter_map(|line| {
            let cells = cells(line);
            let id = cells.first()?;
            if !(line.starts_with("| R") && id.len() > 1 && id[1..].chars().all(|c| c.is_ascii_digit())) {
                return None;
            }
            let method = cells.get(1)?.split_whitespace().next()?.to_string();
            let path = quoted(cells.get(1)?).into_iter().next()?;
            let path = path.split('?').next()?.replace(":id", "{id}");
            Some((id.clone(), method, path))
        })
        .collect();
    let ids: BTreeSet<&str> = rows.iter().map(|(id, _, _)| id.as_str()).collect();
    assert_eq!(ids.len(), rows.len(), "each route of spec 12 has one row: {rows:?}");
    let stated: Vec<usize> =
        lines.iter().filter_map(|line| line.strip_prefix("There are ")?.split_once(" routes")?.0.parse().ok()).collect();
    assert_eq!(stated, [rows.len()], "the line \"There are N routes\" of spec 12 and its rows: {ids:?}");
    rows.into_iter().collect()
}

/// The numbers of the routes of spec 12: R1 to R53 of part 1c and the self-delete R57 (plan offboard, ruling C6).
fn spec_route_ids() -> BTreeSet<String> {
    (1..=53).chain([57]).map(|n| format!("R{n}")).collect()
}

/// The routes that later specs add to spec 12 (spec 12 is of part 1c). They are routes of a later spec, not routes
/// that are built later: the create of an app password (the spec of the DAV package, section 8.1; plan dav-1a,
/// ruling 12), and the describe and the revoke of the calling API token (the remote CLI spec, section 2b; plan
/// remote-cli-1, rulings 15 to 17). The self-delete R57 is a row of spec 12 (plan offboard, ruling C6).
const LATER_ROUTES: [(&str, &str, &str); 3] =
    [("R54", "POST", "/app-passwords"), ("R55", "GET", "/tokens/current"), ("R56", "DELETE", "/tokens/current")];

/// The events that later specs add to the names of spec 23 (the spec of the DAV package, section 8.1; the G114 refresh
/// design). They are events of a spec after part 1c, not events that are built later.
const LATER_EVENTS: [&str; 5] = ["app_password.created", "app_password.revoked", "basic_signin", "session.reissue", "session.late_refresh"];

/// The control ops that later specs add to the 22 of spec 26.2 (plan dav-1a, ruling 13; the remote CLI spec, the
/// command `ferrobase auth api-token`; plan 9-2, ruling 30 and owner answer Q1; the package-sessions plan, Task 5).
const LATER_OPS: [&str; 7] = [
    "app_password.list",
    "app_password.revoke",
    "api_token.create",
    "api_token.list",
    "api_token.revoke",
    "user.password_reset_link",
    "user.set_demo",
];

/// Spec 12 and plan Task 36 `routes_table_is_the_spec`: `ROUTES` has 57 rows, R1 to R57: the method and the path of
/// spec 12 for R1 to R53 and R57, and of [`LATER_ROUTES`] for R54 to R56.
#[test]
fn routes_table_is_the_spec() {
    let mut spec = spec_routes();
    let ids: BTreeSet<String> = spec.iter().map(|(id, _, _)| id.clone()).collect();
    assert_eq!(ids, spec_route_ids(), "the routes of spec 12: {spec:?}");
    spec.extend(LATER_ROUTES.iter().map(|(id, method, path)| ((*id).to_string(), (*method).to_string(), (*path).to_string())));
    let code: BTreeSet<(String, String, String)> =
        ROUTES.iter().map(|route| (route.id.to_string(), route.method.as_str().to_string(), route.path.to_string())).collect();
    assert_eq!(ROUTES.len(), 57, "one row for each route");
    let expected: BTreeSet<String> = (1..=57).map(|n| format!("R{n}")).collect();
    let ids: BTreeSet<String> = code.iter().map(|(id, _, _)| id.clone()).collect();
    assert_eq!(ids, expected, "R1 to R57");
    let missing: Vec<_> = spec.difference(&code).collect();
    let extra: Vec<_> = code.difference(&spec).collect();
    assert!(missing.is_empty() && extra.is_empty(), "missing in ROUTES: {missing:?}; not in spec 12: {extra:?}");
}

/// The messages of the router's own 404 answers: no route has the path, or the path has no such method.
const NO_ROUTE: [&str; 2] = ["no route has this path", "no route has this method and path"];

/// Review 36, item 6: the router that the server serves has each route of spec 12 and of [`LATER_ROUTES`], with its
/// method and path; `ROUTES`
/// alone could name a route that no handler serves. Each request has no bearer and an empty JSON body: an answer of the
/// route itself (an error of its own) shows that the router took it. The positive control: a path of no route gets the
/// router's own answer.
#[tokio::test]
async fn the_router_serves_each_route_of_the_spec() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let mut routes = spec_routes();
    let ids: BTreeSet<String> = routes.iter().map(|(id, _, _)| id.clone()).collect();
    assert_eq!(ids, spec_route_ids(), "the routes of spec 12");
    routes.extend(LATER_ROUTES.iter().map(|(id, method, path)| ((*id).to_string(), (*method).to_string(), (*path).to_string())));
    let message = |reply: &Reply| serde_json::from_slice::<Value>(&reply.body).unwrap_or(Value::Null)["error"]["message"].clone();
    let mut unserved = Vec::new();
    for (id, method, path) in &routes {
        let path = format!("/api/auth{}", path.replace("{id}", "x"));
        let reply = auth.http().send(method, &path, Some("application/json"), b"{}".to_vec()).await;
        if NO_ROUTE.iter().any(|text| message(&reply) == *text) {
            unserved.push(format!("{id} {method} {path}"));
        }
    }
    assert!(unserved.is_empty(), "routes of spec 12 that the router does not serve: {unserved:?}");
    let control = auth.http().send("GET", "/api/auth/no/such/route", Some("application/json"), b"{}".to_vec()).await;
    assert_eq!(message(&control), NO_ROUTE[0], "the positive control: {control:?}");
    let control = auth.http().send("DELETE", "/api/auth/config", Some("application/json"), b"{}".to_vec()).await;
    assert_eq!(message(&control), NO_ROUTE[1], "the positive control of a method: {control:?}");
}

/// The text of the test file `name` of this crate.
fn test_file(name: &str) -> String {
    let path = tests_dir().join(name);
    std::fs::read_to_string(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

/// Plan Task 36 `each_route_is_in_the_tables`: each row of `ROUTES` has a row of `odd_inputs_get_a_code` (a case
/// whose label starts with its id); each step route has its request in `step_up_each_route`; each of R40 to R47 is in
/// `ACTS_BY_ROUTE`.
#[test]
fn each_route_is_in_the_tables() {
    assert!(!ROUTES.is_empty());
    let odd = test_file("http_layer.rs");
    assert!(odd.contains("async fn odd_inputs_get_a_code()"));
    let missing: Vec<&str> = ROUTES.iter().map(|route| route.id).filter(|id| !odd.contains(&format!("\"{id}: "))).collect();
    assert!(missing.is_empty(), "routes with no row in odd_inputs_get_a_code: {missing:?}");

    let step = test_file("stepup.rs");
    let body = step.split("async fn call(").nth(1).and_then(|rest| rest.split("\n}\n").next()).expect("the requests of step_up_each_route");
    let steps: Vec<&str> = ROUTES.iter().filter(|route| route.step_up != StepUp::No).map(|route| route.id).collect();
    assert!(!steps.is_empty());
    let missing: Vec<&&str> = steps.iter().filter(|id| !body.contains(&format!("\"{id}\" =>"))).collect();
    assert!(missing.is_empty(), "step routes with no request in step_up_each_route: {missing:?}");

    let acts: Vec<&str> = ACTS_BY_ROUTE.iter().map(|(route, _)| *route).collect();
    for n in 40..=47 {
        let id = format!("R{n}");
        assert!(acts.contains(&id.as_str()), "{id} is not in ACTS_BY_ROUTE: {acts:?}");
        assert!(ROUTES.iter().any(|route| route.id == id), "{id} is a route");
    }
}

/// The event names of spec 23.
fn spec_events() -> BTreeSet<String> {
    let spec = spec();
    section(&spec, "## 23.", "## 24.").iter().filter(|line| line.starts_with("| `")).flat_map(|line| quoted(&cells(line)[0])).collect()
}

/// Spec 26.2 and plan Task 36 `ops_table_is_the_spec`: `OPS` equals the 22 ops of spec 26.2 and [`LATER_OPS`].
#[test]
fn ops_table_is_the_spec() {
    let spec = spec();
    let rows = section(&spec, "### 26.2", "### 26.3");
    let mut names: BTreeSet<String> = rows.iter().filter(|line| line.starts_with("| `")).flat_map(|line| quoted(&cells(line)[0])).collect();
    assert_eq!(names.len(), 22, "spec 26.2 has 22 ops: {names:?}");
    names.extend(LATER_OPS.iter().map(ToString::to_string));
    let code: BTreeSet<String> = OPS.iter().map(ToString::to_string).collect();
    assert_eq!(OPS.len(), code.len(), "no op two times");
    assert_eq!(code, names, "OPS and spec 26.2");
}

/// Each row of spec 29a, by the text of its first cell, and the tests that cover it: (the test file, the function).
const REVOCATION: &[(&str, &[(&str, &str)])] = &[
    ("Sign-out (R4)", &[("revoke.rs", "revoke_sign_out")]),
    ("The user ends a session (R10)", &[("revoke.rs", "revoke_session_ended_by_user")]),
    ("Sign-out everywhere (R5); a manager's R47", &[("revoke.rs", "revoke_sign_out_all"), ("revoke.rs", "revoke_manager_sign_out")]),
    ("Password change (R12)", &[("revoke.rs", "revoke_password_change")]),
    ("Password reset (R14)", &[("mail_flows.rs", "reset_effects")]),
    ("Refresh-token reuse", &[("revoke.rs", "revoke_refresh_reuse"), ("sessions.rs", "refresh_reuse_ends_session")]),
    ("The idle or absolute limit", &[("revoke.rs", "revoke_limits"), ("sessions.rs", "session_limits")]),
    (
        "User disabled (R43, the control socket, the CLI)",
        &[("revoke.rs", "users_commit_closes_sockets"), ("api_tokens.rs", "a_disable_revokes_api_tokens")],
    ),
    (
        "User deleted (R44, R57, the control socket, the CLI, server code)",
        &[
            ("revoke.rs", "revoke_delete"),
            ("revoke.rs", "revoke_self_delete"),
            ("revoke.rs", "revoke_server_delete"),
            ("revoke.rs", "revoke_server_self_delete"),
        ],
    ),
    ("Role change (R43, the control socket, the CLI)", &[("revoke.rs", "control_role_change_reconnects")]),
    ("`superuser` removed", &[("impersonation.rs", "impersonation_ends_with_the_superuser_flag")]),
    ("MFA reset by a manager (R46) or the CLI", &[("revoke.rs", "revoke_mfa_reset"), ("mfa.rs", "mfa_reset_of_a_superuser")]),
    (
        "MFA enabled by the user (R26), or proved again in a session (R8 with the second factor)",
        &[("revoke.rs", "revoke_mfa_enabled"), ("revoke.rs", "revoke_step_up_with_the_second_factor")],
    ),
    ("MFA disabled by the user (R27)", &[("revoke.rs", "revoke_mfa_disabled"), ("revoke.rs", "revoke_mfa_disabled_in_each_session")]),
    ("API token revoked or expired", &[("api_tokens.rs", "api_token_revoke"), ("api_tokens.rs", "revoke_api_token_at_expiry")]),
    ("Signing key rotated", &[("secrets.rs", "rotate_key")]),
    ("`reset-secrets`", &[("rotate_master.rs", "reset_secrets_offline")]),
    (
        "A package is removed (section 22b)",
        &[
            ("package_sessions.rs", "a_start_needs_an_installed_package"),
            ("package_sessions.rs", "the_installed_packages_end_the_sessions_of_the_others"),
        ],
    ),
    ("The demo marker of a user is cleared or changed (section 22b)", &[("package_sessions.rs", "a_marker_clear_ends_demo_sessions")]),
    ("A package start at the cap `auth.packageSessions.maxPerUser`", &[("package_sessions.rs", "the_cap_ends_the_oldest")]),
    (
        "A route that started a session fails, or its answer does not carry the session",
        // The route calls are in the server crate: the auth crate has no JavaScript engine.
        &[
            ("../../ferrobase/tests/package_sessions.rs", "a_route_that_throws_after_start_ends_the_session"),
            ("../../ferrobase/tests/package_sessions.rs", "a_start_that_finishes_after_the_answer_is_ended"),
        ],
    ),
];

/// Spec 29a and plan Task 36 `revocation_table_is_covered`: each row of spec 29a has a row of `REVOCATION`, and each
/// test that it names is a test function of `crates/ferrobase-auth/tests/`.
#[test]
fn revocation_table_is_covered() {
    assert!(!REVOCATION.is_empty());
    let spec = spec();
    let rows: Vec<String> = section(&spec, "## 29a.", "## 29b.")
        .iter()
        .filter(|line| line.starts_with("| ") && !line.starts_with("| Event") && !line.starts_with("|---"))
        .map(|line| cells(line)[0].clone())
        .collect();
    assert!(!rows.is_empty());
    let named: Vec<&str> = REVOCATION.iter().map(|(row, _)| *row).collect();
    assert_eq!(rows, named, "the rows of spec 29a, in order");
    for (row, tests) in REVOCATION {
        assert!(!tests.is_empty(), "{row}");
        for (file, function) in *tests {
            let text = test_file(file);
            let at = text.find(&format!("async fn {function}()")).or_else(|| text.find(&format!("\nfn {function}()")));
            let at = at.unwrap_or_else(|| panic!("{row}: no test {function} in {file}"));
            let before = &text[..at];
            let attribute = before.rfind("#[").map_or_default(|start| &before[start..]);
            assert!(attribute.starts_with("#[tokio::test]") || attribute.starts_with("#[test]"), "{row}: {function} is not a test");
        }
    }
}

/// The marked values of the scripted run: each holds `MARK`, so a search finds it.
const ROOT_PASSWORD: &str = "MARKpw-root-6a5b4c3d2e1f";
const MEMBER_PASSWORD: &str = "MARKpw-member-0f1e2d3c4b5a";
const CHANGED_PASSWORD: &str = "MARKpw-changed-9a8b7c6d5e4f";
const RESET_PASSWORD: &str = "MARKpw-reset-1b2c3d4e5f6a";
const CLI_PASSWORD: &str = "MARKpw-cli-7e6d5c4b3a2f";
const WRONG_PASSWORD: &str = "MARKpw-wrong-5f4e3d2c1b0a";
const CLIENT_SECRET: &str = "MARKclient-secret-3c2b1a0f9e8d";
const UNKNOWN_NAME: &str = "markunknown-4d3c2b@example.test";

/// What the scripted run saw: the bodies of the error answers, the answers of the control socket, and each secret that
/// the server gave out or took in.
#[derive(Default)]
struct Seen {
    errors: Vec<String>,
    control: Vec<String>,
    secrets: Vec<String>,
}

impl Seen {
    fn keep(&mut self, reply: &Reply) {
        if reply.status >= 400 {
            self.errors.push(String::from_utf8_lossy(&reply.body).into_owned());
        }
    }

    fn secret(&mut self, value: &str) {
        assert!(!value.is_empty());
        self.secrets.push(value.to_string());
    }

    async fn post(&mut self, client: &HttpClient, path: &str, body: Value) -> Reply {
        let reply = client.post(path, &body).await;
        self.keep(&reply);
        reply
    }

    async fn send(&mut self, client: &HttpClient, method: &str, path: &str, body: Value) -> Reply {
        let bytes = if body.is_null() { Vec::new() } else { serde_json::to_vec(&body).expect("JSON") };
        let reply = client.send(method, path, Some("application/json"), bytes).await;
        self.keep(&reply);
        reply
    }

    async fn control(&mut self, auth: &TestAuth, op: &str, args: Value) -> Value {
        let answer = auth.control(&json!({"v": 1, "op": op, "args": args})).await;
        self.control.push(answer.to_string());
        assert_eq!(answer["ok"], true, "{op}: {answer}");
        answer["result"].clone()
    }

    /// R2 that gives a session: its access token, after it is kept as a secret.
    async fn sign_in(&mut self, auth: &TestAuth, name: &str, password: &str) -> Value {
        let reply = self.post(&auth.http(), "/api/auth/sign-in", json!({"name": name, "password": password})).await;
        assert_eq!(reply.status, 200, "{name}: {reply:?}");
        let body = reply.json();
        self.session(&body);
        body
    }

    /// Keeps the master key `bytes` in each text form that a log line could take: hex, base64 and base32.
    fn key(&mut self, bytes: &[u8]) {
        assert_eq!(bytes.len(), 32, "a master key of 32 bytes");
        for text in [
            data_encoding::HEXLOWER.encode(bytes),
            data_encoding::HEXUPPER.encode(bytes),
            data_encoding::BASE64.encode(bytes),
            data_encoding::BASE64URL_NOPAD.encode(bytes),
            BASE32_NOPAD.encode(bytes),
            format!("{bytes:?}"),
        ] {
            self.secret(&text);
        }
    }

    /// Keeps the tokens of a session answer.
    fn session(&mut self, body: &Value) {
        for field in ["accessToken", "refreshToken"] {
            if let Some(token) = body[field].as_str() {
                self.secret(token);
            }
        }
    }
}

/// A `link` flow of `provider` for the user of `bearer`: R34, the browser to R36, then R37. The client verifier and the
/// provider code are kept as secrets. The answer of R37.
async fn provider_flow(seen: &mut Seen, auth: &TestAuth, bearer: &HttpClient, provider: &str) -> Reply {
    let (verifier, challenge) = pkce();
    seen.secret(&verifier);
    let started =
        seen.post(bearer, "/api/auth/oauth/start", json!({"provider": provider, "purpose": "link", "clientChallenge": challenge})).await;
    assert_eq!(started.status, 200, "R34: {started:?}");
    let go = started.json()["url"].as_str().expect("the URL of R35").to_string();
    let back = Browser::new().follow(auth, &go).await;
    let code = back.get("code").unwrap_or_else(|| panic!("R36 gives a code: {back:?}")).clone();
    seen.secret(&code);
    seen.post(bearer, "/api/auth/oauth/exchange", json!({"code": code, "clientVerifier": verifier})).await
}

fn access(body: &Value) -> String {
    body["accessToken"].as_str().unwrap_or_else(|| panic!("no access token: {body}")).to_string()
}

/// The token with `prefix` in the last mail of `kind` to `to`.
async fn mailed(auth: &TestAuth, to: &str, kind: MailKind, prefix: &str) -> String {
    auth.auth().mails_settled().await;
    let mails: Vec<_> = auth.mails().await.into_iter().filter(|mail| mail.to == to && mail.kind == kind).collect();
    let mail = mails.last().unwrap_or_else(|| panic!("no {kind:?} mail to {to}"));
    let start = mail.text.find(prefix).unwrap_or_else(|| panic!("no {prefix} token in {:?}", mail.text));
    mail.text[start..].chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-').collect()
}

/// The 6 digits of the last OTP mail to `to`.
async fn mailed_code(auth: &TestAuth, to: &str) -> String {
    auth.auth().mails_settled().await;
    let mails: Vec<_> = auth.mails().await.into_iter().filter(|mail| mail.to == to && mail.kind == MailKind::Otp).collect();
    let mail = mails.last().unwrap_or_else(|| panic!("no OTP mail to {to}"));
    let digits: Vec<&str> = mail.text.split(|c: char| !c.is_ascii_digit()).filter(|run| run.len() == 6).collect();
    assert_eq!(digits.len(), 1, "{:?}", mail.text);
    digits[0].to_string()
}

/// The code of the TOTP `secret` at the server's time.
fn code_now(auth: &TestAuth, secret: &[u8]) -> String {
    let step = u64::try_from(auth.clock().now_ms().div_euclid(30_000)).expect("a step");
    format!("{:06}", totp::code_at(secret, step))
}

/// The settings of the scripted run: TinyCld's roles, OTP on, and the return URL of the provider flows.
fn script_settings() -> SettingsPatch {
    SettingsPatch::default()
        .set("auth.roles", "owner,admin,member,guest")
        .set("auth.managerRoles", "owner,admin")
        .set("auth.firstRole", "owner")
        .set("auth.otp.enabled", "true")
        .set("auth.urls.oauthReturn", TEST_OAUTH_RETURN)
}

/// Writes `bytes` to `path` with mode 0600, in place of what is there.
fn write_key(path: &Path, bytes: &[u8]) {
    let _ = std::fs::remove_file(path);
    let mut file = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(path).expect("the key file");
    file.write_all(bytes).expect("the key");
}

/// A scripted run of each flow of part 1c on one server, with marked values: setup, invites, sign-in and its failures,
/// refresh and reuse, the account routes, the mail flows, TOTP and recovery codes, OTP, the org setting, the CLI ops,
/// the admin routes, API tokens, impersonation, a provider with a link, the key rotations, the mail failures, sign-out,
/// the trim, and `reset-secrets` (which needs a stopped server). The server after the run, and what the run saw.
async fn scripted_run() -> (TestAuth, Seen) {
    let mut seen = Seen::default();
    for marked in
        [ROOT_PASSWORD, MEMBER_PASSWORD, CHANGED_PASSWORD, RESET_PASSWORD, CLI_PASSWORD, WRONG_PASSWORD, CLIENT_SECRET, UNKNOWN_NAME]
    {
        seen.secret(marked);
    }
    let auth = TestAuth::start(script_settings()).await;
    let http = auth.http();

    // First-run setup: 5 wrong tokens lock it (setup.locked); after the lock, the right token (setup.completed).
    let setup_token = auth.setup_token().expect("a setup token");
    seen.secret(&setup_token);
    let root_id = test_id("whole root");
    let setup_body =
        |token: &str| json!({"token": token, "id": root_id, "email": "root@example.test", "name": "Root", "password": ROOT_PASSWORD});
    for wrong in 0..5 {
        let reply = seen.post(&http, "/api/auth/setup", setup_body(&format!("fb_setup_wrong{wrong}"))).await;
        assert_eq!(reply.status, 400, "{reply:?}");
    }
    auth.clock().advance(11 * MINUTE);
    let reply = seen.post(&http, "/api/auth/setup", setup_body(&setup_token)).await;
    assert_eq!(reply.status, 200, "{reply:?}");
    seen.session(&reply.json());
    let root_email = "root@example.test";

    // A fresh proof of the root for each admin step.
    let root = seen.sign_in(&auth, root_email, ROOT_PASSWORD).await;
    let root = http.clone().with_bearer(&access(&root));

    // Invites: one accepted (invite.created, invite.accepted), one sent again and revoked (invite.revoked).
    let member_id = test_id("whole member");
    let invited = seen
        .post(&root, "/api/auth/admin/users", json!({"id": member_id, "email": "member@example.test", "name": "Member", "role": "member"}))
        .await;
    assert_eq!(invited.status, 200, "{invited:?}");
    let invite = invited.json()["invite"]["token"].as_str().expect("an invite token").to_string();
    seen.secret(&invite);
    let inspected = seen.post(&http, "/api/auth/invite/inspect", json!({"token": invite})).await;
    assert_eq!(inspected.status, 200, "{inspected:?}");
    let accepted =
        seen.post(&http, "/api/auth/invite/accept", json!({"token": invite, "name": "Member", "password": MEMBER_PASSWORD})).await;
    assert_eq!(accepted.status, 200, "{accepted:?}");
    seen.session(&accepted.json());
    let other_id = test_id("whole other");
    let other = seen.post(&root, "/api/auth/admin/users", json!({"id": other_id, "email": "other@example.test", "role": "member"})).await;
    assert_eq!(other.status, 200, "{other:?}");
    seen.secret(other.json()["invite"]["token"].as_str().expect("a token"));
    let again = seen.post(&root, &format!("/api/auth/admin/users/{other_id}/invite"), json!({})).await;
    assert_eq!(again.status, 200, "{again:?}");
    seen.secret(again.json()["invite"]["token"].as_str().expect("a token"));
    let revoked = seen.send(&root, "DELETE", &format!("/api/auth/admin/users/{other_id}/invite"), Value::Null).await;
    assert_eq!(revoked.status, 204, "{revoked:?}");

    // Failed sign-ins: of a known user (sign_in.failed), of an unknown name (a log line), and past the bound of a
    // window (sign_in.failed_suppressed). A success in between clears the throttle, not the bound.
    let mut email = "member@example.test".to_string();
    let failed = seen.post(&http, "/api/auth/sign-in", json!({"name": email, "password": WRONG_PASSWORD})).await;
    assert_eq!(failed.status, 401, "{failed:?}");
    let unknown = seen.post(&http, "/api/auth/sign-in", json!({"name": UNKNOWN_NAME, "password": WRONG_PASSWORD})).await;
    assert_eq!(unknown.status, 401, "{unknown:?}");
    let target = auth.make_user("member").await;
    for _ in 0..9 {
        seen.post(&http, "/api/auth/sign-in", json!({"name": target.email, "password": WRONG_PASSWORD})).await;
    }
    seen.sign_in(&auth, &target.email, &target.password).await;
    for _ in 0..2 {
        seen.post(&http, "/api/auth/sign-in", json!({"name": target.email, "password": WRONG_PASSWORD})).await;
    }

    // A refresh, then the reuse of the first token after the grace time (session.reuse).
    let first = seen.sign_in(&auth, &email, MEMBER_PASSWORD).await;
    let first_refresh = first["refreshToken"].as_str().expect("a refresh token").to_string();
    let rotated = seen.post(&http, "/api/auth/refresh", json!({"refreshToken": first_refresh})).await;
    assert_eq!(rotated.status, 200, "{rotated:?}");
    seen.session(&rotated.json());
    // session.reissue: the anchor after its window. session.late_refresh: the anchor after the use of B.
    auth.clock().advance(Duration::from_secs(61));
    let again = seen.post(&http, "/api/auth/refresh", json!({"refreshToken": first_refresh})).await;
    assert_eq!(again.status, 200, "{again:?}");
    seen.session(&again.json());
    let held = rotated.json()["refreshToken"].clone();
    let confirmed = seen.post(&http, "/api/auth/refresh", json!({"refreshToken": held})).await;
    assert_eq!(confirmed.status, 200, "{confirmed:?}");
    seen.session(&confirmed.json());
    let late = seen.post(&http, "/api/auth/refresh", json!({"refreshToken": first_refresh})).await;
    assert_eq!(late.status, 409, "{late:?}");
    auth.clock().advance(Duration::from_secs(61));
    let reuse = seen.post(&http, "/api/auth/refresh", json!({"refreshToken": first_refresh})).await;
    assert_eq!(reuse.status, 401, "{reuse:?}");

    // The account routes, and the mail flows of a fresh session: user.renamed, email.verified,
    // email.change_requested, email.changed, password.changed.
    let member = seen.sign_in(&auth, &email, MEMBER_PASSWORD).await;
    let bearer = http.clone().with_bearer(&access(&member));
    for (method, path) in [("GET", "/api/auth/me"), ("GET", "/api/auth/sessions"), ("GET", "/api/auth/events")] {
        assert_eq!(seen.send(&bearer, method, path, Value::Null).await.status, 200, "{path}");
    }
    assert_eq!(seen.send(&bearer, "PATCH", "/api/auth/me", json!({"name": "Marked Member"})).await.status, 200);
    assert_eq!(seen.post(&bearer, "/api/auth/email/verify/request", json!({})).await.status, 202);
    let verify = mailed(&auth, &email, MailKind::Verify, "fb_verify_").await;
    seen.secret(&verify);
    assert_eq!(seen.post(&http, "/api/auth/email/verify/confirm", json!({"token": verify})).await.status, 204);
    let moved = "moved.member@example.test".to_string();
    assert_eq!(seen.post(&bearer, "/api/auth/email/change/request", json!({"email": moved})).await.status, 202);
    let change = mailed(&auth, &moved, MailKind::EmailChange, "fb_email_").await;
    seen.secret(&change);
    assert_eq!(seen.post(&http, "/api/auth/email/change/confirm", json!({"token": change})).await.status, 204);
    email = moved;
    let member = seen.sign_in(&auth, &email, MEMBER_PASSWORD).await;
    let bearer = http.clone().with_bearer(&access(&member));
    let wrong_reauth = seen.post(&bearer, "/api/auth/reauth", json!({"password": WRONG_PASSWORD})).await;
    assert_eq!(wrong_reauth.status, 401, "{wrong_reauth:?}");
    assert_eq!(seen.post(&bearer, "/api/auth/reauth", json!({"password": MEMBER_PASSWORD})).await.status, 200);
    let weak = seen.post(&bearer, "/api/auth/password/change", json!({"password": "MARKshort"})).await;
    assert_eq!(weak.status, 422, "{weak:?}");
    seen.secret("MARKshort");
    assert_eq!(seen.post(&bearer, "/api/auth/password/change", json!({"password": CHANGED_PASSWORD})).await.status, 204);

    // The reset (password.reset_link, password.reset).
    assert_eq!(seen.post(&http, "/api/auth/password/reset/request", json!({"email": email})).await.status, 202);
    let reset = mailed(&auth, &email, MailKind::Reset, "fb_reset_").await;
    seen.secret(&reset);
    let confirmed = seen.post(&http, "/api/auth/password/reset/confirm", json!({"token": reset, "password": RESET_PASSWORD})).await;
    assert_eq!(confirmed.status, 204, "{confirmed:?}");

    // TOTP (mfa.enabled), a recovery code at the second step (mfa.recovery_used), a new set
    // (mfa.recovery_regenerated), and the disable (mfa.disabled).
    let member = seen.sign_in(&auth, &email, RESET_PASSWORD).await;
    let bearer = http.clone().with_bearer(&access(&member));
    let started = seen.post(&bearer, "/api/auth/mfa/enrol/start", json!({})).await;
    assert_eq!(started.status, 200, "{started:?}");
    let secret_text = started.json()["secret"].as_str().expect("a secret").to_string();
    seen.secret(&secret_text);
    let secret = BASE32_NOPAD.decode(secret_text.as_bytes()).expect("base32");
    let code = code_now(&auth, &secret);
    seen.secret(&code);
    let enrolled = seen.post(&bearer, "/api/auth/mfa/enrol/confirm", json!({"code": code})).await;
    assert_eq!(enrolled.status, 200, "{enrolled:?}");
    let codes: Vec<String> =
        enrolled.json()["recoveryCodes"].as_array().expect("codes").iter().map(|code| code.as_str().expect("a code").to_string()).collect();
    for code in &codes {
        seen.secret(code);
    }
    let pending = seen.post(&http, "/api/auth/sign-in", json!({"name": email, "password": RESET_PASSWORD})).await;
    let pending = pending.json()["pending"]["token"].as_str().unwrap_or_else(|| panic!("a pending step: {pending:?}")).to_string();
    seen.secret(&pending);
    let wrong_code = seen.post(&http, "/api/auth/mfa/verify", json!({"pending": pending, "recoveryCode": "0-AAAAA-AAAAA"})).await;
    assert_eq!(wrong_code.status, 401, "{wrong_code:?}");
    let verified = seen.post(&http, "/api/auth/mfa/verify", json!({"pending": pending, "recoveryCode": codes[0]})).await;
    assert_eq!(verified.status, 200, "{verified:?}");
    seen.session(&verified.json());
    let bearer = http.clone().with_bearer(&access(&verified.json()));
    let renewed = seen.post(&bearer, "/api/auth/mfa/recovery-codes", json!({})).await;
    assert_eq!(renewed.status, 200, "{renewed:?}");
    for code in renewed.json()["recoveryCodes"].as_array().expect("codes") {
        seen.secret(code.as_str().expect("a code"));
    }
    assert_eq!(seen.post(&bearer, "/api/auth/mfa/disable", json!({})).await.status, 204);

    // OTP sign-in (a code of a mail), in a new window of the mail limit of the address.
    auth.clock().advance(61 * MINUTE);
    let requested = seen.post(&http, "/api/auth/otp/request", json!({"email": email})).await;
    assert_eq!(requested.status, 200, "{requested:?}");
    let otp_id = requested.json()["otpId"].as_str().expect("an otpId").to_string();
    let otp = mailed_code(&auth, &email).await;
    seen.secret(&otp);
    let by_otp = seen.post(&http, "/api/auth/otp/verify", json!({"otpId": otp_id, "code": otp})).await;
    assert_eq!(by_otp.status, 200, "{by_otp:?}");
    seen.session(&by_otp.json());

    // The control socket: mfa.reset, mfa.required_changed, password.set, token.cli.
    auth.enrol_totp(&member_id).await;
    seen.control(&auth, "user.reset_mfa", json!({"user": member_id})).await;
    seen.control(&auth, "settings.set", json!({"key": "requireMfa", "value": true})).await;
    seen.control(&auth, "settings.set", json!({"key": "requireMfa", "value": false})).await;
    seen.control(&auth, "user.set_password", json!({"user": member_id, "password": CLI_PASSWORD})).await;
    let token = seen.control(&auth, "session.token", json!({"user": member_id, "refresh": true})).await;
    seen.session(&token);

    // The admin routes: user.role_changed, user.disabled, user.enabled, user.superuser_changed (R43), with a fresh proof.
    let root = seen.sign_in(&auth, root_email, ROOT_PASSWORD).await;
    let root = http.clone().with_bearer(&access(&root));
    let user_path = format!("/api/auth/admin/users/{member_id}");
    for patch in [json!({"role": "admin"}), json!({"role": "member"}), json!({"disabled": true}), json!({"disabled": false})] {
        assert_eq!(seen.send(&root, "PATCH", &user_path, patch.clone()).await.status, 200, "{patch}");
    }
    for patch in [json!({"superuser": true}), json!({"superuser": false})] {
        assert_eq!(seen.send(&root, "PATCH", &user_path, patch.clone()).await.status, 200, "{patch}");
    }
    assert_eq!(seen.send(&root, "GET", "/api/auth/admin/users", Value::Null).await.status, 200);
    assert_eq!(seen.send(&root, "GET", "/api/auth/admin/events", Value::Null).await.status, 200);
    let link = seen.post(&root, &format!("{user_path}/password-reset"), json!({})).await;
    assert_eq!(link.status, 200, "{link:?}");
    seen.secret(link.json()["reset"]["token"].as_str().expect("a token"));

    // API tokens (api_token.created, api_token.revoked) of a fresh session.
    let member = seen.sign_in(&auth, &email, CLI_PASSWORD).await;
    let bearer = http.clone().with_bearer(&access(&member));
    let made = seen.post(&bearer, "/api/auth/tokens", json!({"name": "marked script", "scopes": ["read"], "expiresInDays": 30})).await;
    assert_eq!(made.status, 200, "{made:?}");
    let api_token = made.json()["token"].as_str().expect("a token").to_string();
    seen.secret(&api_token);
    assert_eq!(seen.send(&http.clone().with_bearer(&api_token), "GET", "/api/auth/me", Value::Null).await.status, 200);
    let token_id = made.json()["id"].as_str().expect("an id").to_string();
    assert_eq!(seen.send(&bearer, "DELETE", &format!("/api/auth/tokens/{token_id}"), Value::Null).await.status, 204);

    // An app password (app_password.created; plan dav-1a) of the same fresh session. Its text and the normal form are
    // secrets.
    let app = seen.post(&bearer, "/api/auth/app-passwords", json!({"name": "marked phone"})).await;
    assert_eq!(app.status, 200, "{app:?}");
    let app_password = app.json()["password"].as_str().expect("a password").to_string();
    seen.secret(&app_password);
    seen.secret(ferrobase_auth::app_passwords::normal_text(&app_password).expect("the normal form").as_str());
    // A Basic sign-in with it (basic_signin; plan dav-1a, Task 4).
    let verified = auth
        .auth()
        .verify_basic(&email, &app_password, ferrobase_auth::app_passwords::BasicProtocol::Dav, std::net::IpAddr::from([198, 51, 100, 7]))
        .await;
    assert!(verified.is_ok(), "the app password passes: {verified:?}");
    // The delete of its row (app_password.revoked; plan dav-1a, ruling 11): a record write of server code, then the
    // change worker writes the event.
    let app_id = app.json()["id"].as_str().expect("an id").to_string();
    let delete = Op::Delete { collection: CollectionName::parse("app_passwords").expect("name"), id: app_id.into() };
    let database = auth.database().clone();
    ferrobase_spawn::spawn_blocking(move || database.system_write(vec![delete], |_| Ok::<(), WriteError>(())))
        .await
        .expect("the write ends")
        .expect("the delete of the app password");
    auth.user_changes_settled().await;

    // Impersonation (impersonation.start, impersonation.stop).
    let started = seen.post(&root, "/api/auth/impersonate", json!({"user": member_id})).await;
    assert_eq!(started.status, 200, "{started:?}");
    let impersonation = access(&started.json());
    seen.secret(&impersonation);
    assert_eq!(seen.post(&http.clone().with_bearer(&impersonation), "/api/auth/sign-out", json!({})).await.status, 204);

    // A session from the route of a package (session.package_start), started by the test helper of the grant; its
    // tokens are secrets. R4 ends it (sign_out).
    let package_user = auth.make_user("member").await;
    let package = auth.package_session(&package_user, "demo", "a visit", ferrobase_auth::package_sessions::Proof::Email).await;
    let package = serde_json::to_value(&package).expect("the answer as JSON");
    seen.session(&package);
    assert_eq!(seen.post(&http.clone().with_bearer(&access(&package)), "/api/auth/sign-out", json!({})).await.status, 204);
    // The demo marker of the package (user.demo_set, user.demo_cleared), set and cleared with the CLI op.
    seen.control(&auth, "user.set_demo", json!({"user": package_user.id, "package": "demo"})).await;
    seen.control(&auth, "user.set_demo", json!({"user": package_user.id, "package": null})).await;
    // A user that the route of a package makes for a proved email (user.created).
    let service = auth.auth().clone();
    let ensured = ferrobase_spawn::spawn_blocking(move || {
        let package = ferrobase_data::PackageName::parse("demo").expect("a package name");
        let proof = Some(ferrobase_auth::package_sessions::ProvedEmail { package: &package, email: "made@example.test" });
        let ip = std::net::IpAddr::from([127, 0, 0, 1]);
        service.package_ensure(ferrobase_auth::package_sessions::EnsureArgs {
            package: &package,
            proof,
            email: "made@example.test",
            role: "member",
            name: None,
            ip,
            user_agent: "a browser",
        })
    })
    .await
    .expect("the call ends");
    assert!(ensured.is_ok_and(|ensured| ensured.created), "a user made by a package");

    // A provider with a stored client secret (provider.changed), a link (identity.linked), its removal
    // (identity.unlinked), and the removal of the provider (provider.removed).
    let provider = TestProvider::start().await;
    auth.use_test_provider(&provider);
    let args = json!({"id": "test", "kind": "oidc", "name": "Test", "issuer": provider.issuer(), "clientId": "client-test", "clientSecret": CLIENT_SECRET});
    seen.control(&auth, "provider.set", args).await;
    provider.set_person("marked-subject", json!({}));
    let member = seen.sign_in(&auth, &email, CLI_PASSWORD).await;
    let bearer = http.clone().with_bearer(&access(&member));
    // The flow by hand (review 36, item 7): the provider code of R36 and the client verifier are secrets too.
    let linked = provider_flow(&mut seen, &auth, &bearer, "test").await;
    assert_eq!(linked.status, 200, "{linked:?}");
    let me = seen.send(&bearer, "GET", "/api/auth/me", Value::Null).await.json();
    let identity = me["identities"][0]["id"].as_str().unwrap_or_else(|| panic!("a link: {me}")).to_string();
    assert_eq!(seen.send(&bearer, "DELETE", &format!("/api/auth/identities/{identity}"), Value::Null).await.status, 204);
    seen.control(&auth, "provider.remove", json!({"id": "test"})).await;

    // An Apple provider (review 36, item 7): its stored secret is the team's `.p8` key, and the client secret of each
    // token request is a JWT that the server signs with it. Each line of the key's PEM body and each JWT is a secret.
    let key = TestEcKey::new();
    for line in key.pem().lines().filter(|line| !line.starts_with("-----")) {
        seen.secret(line);
    }
    let apple = json!({
        "id": "apple", "kind": "oidc", "name": "Apple", "issuer": provider.issuer(), "clientId": "com.example.marked",
        "clientSecret": key.pem().as_str(), "apple": {"teamId": "TEAM123456", "keyId": "KEY7654321"},
    });
    seen.control(&auth, "provider.set", apple).await;
    let linked = provider_flow(&mut seen, &auth, &bearer, "apple").await;
    assert_eq!(linked.status, 200, "{linked:?}");
    seen.control(&auth, "provider.remove", json!({"id": "apple"})).await;
    let (id_tokens, client_secrets) = (provider.id_tokens(), provider.token_secrets());
    assert_eq!((id_tokens.len(), client_secrets.len()), (2, 2), "two token requests");
    assert!(client_secrets.iter().any(|secret| secret.matches('.').count() == 2), "the Apple client secret is a JWT");
    for secret in id_tokens.iter().chain(&client_secrets) {
        seen.secret(secret);
    }

    // The key rotations (key.rotated, key.master_rotated). The master key before and after is a secret (review 36, item
    // 7), in each text form that a log could take.
    seen.control(&auth, "key.rotate", json!({})).await;
    let key_file = auth.data_dir().join("secret.key");
    seen.key(&std::fs::read(&key_file).expect("the master key"));
    seen.control(&auth, "key.rotate_master", json!({})).await;
    seen.key(&std::fs::read(&key_file).expect("the new master key"));

    // The mailer refuses a mail (mail.failed); a full queue drops one (mail.dropped).
    auth.fail_mails(true);
    auth.auth().send_test_mail("refused@example.test");
    auth.auth().mails_settled().await;
    auth.fail_mails(false);
    let hold = auth.hold_mails();
    for n in 0..MAIL_WORKERS {
        auth.auth().send_test_mail(&format!("worker{n}@example.test"));
    }
    let reached = hold.reached;
    let reached = ferrobase_spawn::spawn_blocking(move || {
        for _ in 0..MAIL_WORKERS {
            reached.recv().expect("a worker reached the mailer");
        }
        reached
    })
    .await
    .expect("the wait ends");
    for n in 0..=MAIL_QUEUE {
        auth.auth().send_test_mail(&format!("queued{n}@example.test"));
    }
    auth.mail_events_settled().await;
    drop(hold.release);
    drop(reached);
    auth.mails().await;

    // A delete (user.deleted), a sign-out (sign_out), a sign-out everywhere (sign_out.all), and a session that the trim
    // ends at its idle limit (session.expired).
    let root = seen.sign_in(&auth, root_email, ROOT_PASSWORD).await;
    let root = http.clone().with_bearer(&access(&root));
    assert_eq!(seen.send(&root, "DELETE", &format!("/api/auth/admin/users/{other_id}"), Value::Null).await.status, 200);
    let member = seen.sign_in(&auth, &email, CLI_PASSWORD).await;
    assert_eq!(seen.post(&http.clone().with_bearer(&access(&member)), "/api/auth/sign-out", json!({})).await.status, 204);
    let member = seen.sign_in(&auth, &email, CLI_PASSWORD).await;
    assert_eq!(seen.post(&http.clone().with_bearer(&access(&member)), "/api/auth/sign-out-all", json!({})).await.status, 204);
    seen.sign_in(&auth, &email, CLI_PASSWORD).await;
    auth.clock().advance(30 * DAY);
    auth.auth().trim().expect("the trim");

    // A stored configuration secret (secret.set, secret.removed), and one that `reset-secrets` then deletes.
    let cli = ferrobase_auth::Actor::Cli { uid: ferrobase_auth::control::own_uid() };
    let secrets = auth.auth().secrets();
    let stored = |text: &str| zeroize::Zeroizing::new(text.to_string());
    secrets.set(auth.auth(), &cli, "probe.secret", stored("fb-scripted-secret-value-7c29")).expect("a stored secret");
    assert!(secrets.remove(auth.auth(), &cli, "probe.secret").expect("a remove"));
    secrets.set(auth.auth(), &cli, "probe.secret", stored("fb-scripted-secret-value-7c2a")).expect("a stored secret");

    // `reset-secrets` needs a stopped server and a lost key (secrets.reset).
    let stopped = auth.stop().await;
    write_key(&stopped.data_dir().join("secret.key"), &[3_u8; 32]);
    {
        let (db, clock) = stopped.open_database();
        ops::reset_secrets(stopped.data_dir(), &db, &clock, &[]).expect("the reset");
    }
    let auth = stopped.start().await.unwrap_or_else(|(message, _)| panic!("a start after the reset: {message}"));
    (auth, seen)
}

/// Spec 23 and plan Task 36 `events_table_is_the_spec`: a scripted run of each flow writes each event of `EVENTS`, and
/// no other; `EVENTS` equals the names of spec 23, [`LATER_EVENTS`] and the kinds of `OPERATOR_EVENTS`.
///
/// The run does not write the operator kinds. Their writer and its rules have their own tests
/// (`tests/operator_grants.rs`). Plan G16 PR 3 adds the first writer of `operator.grant.used`.
#[tokio::test]
async fn events_table_is_the_spec() {
    let mut names = spec_events();
    assert!(names.len() > 40, "{names:?}");
    names.extend(LATER_EVENTS.iter().map(ToString::to_string));
    let operator: BTreeSet<String> = OPERATOR_EVENTS.iter().map(|(kind, _)| (*kind).to_string()).collect();
    names.extend(operator.iter().cloned());
    let code: BTreeSet<String> = EVENTS.iter().map(ToString::to_string).collect();
    assert_eq!(EVENTS.len(), code.len(), "no event two times");
    assert_eq!(code, names, "EVENTS, spec 23 and the operator kinds");
    let (auth, _) = scripted_run().await;
    let written: BTreeSet<String> = auth.events().into_iter().map(|event| event.event).collect();
    let code: BTreeSet<String> = code.difference(&operator).cloned().collect();
    let missing: Vec<&String> = code.difference(&written).collect();
    let extra: Vec<&String> = written.difference(&code).collect();
    assert!(missing.is_empty() && extra.is_empty(), "not written by the run: {missing:?}; not in EVENTS: {extra:?}");
}

/// True when `text` holds `secret`. A code of digits only (TOTP, OTP) counts only as a whole run of digits, so that a
/// longer number (a time, a sequence number) that holds the same 6 digits is no leak.
fn holds(text: &str, secret: &str) -> bool {
    if secret.bytes().all(|b| b.is_ascii_digit()) {
        return text.split(|c: char| !c.is_ascii_digit()).any(|run| run == secret);
    }
    text.contains(secret)
}

/// Spec 28 `no_secret_in_logs` (the whole version): the scripted run with marked values. No log line, no event row, no
/// error body and no answer of the control socket holds a marked value, a token, a code or a secret that the run gave
/// in or got out.
#[tokio::test]
async fn no_secret_in_logs() {
    let lines = test_log("whole::no_secret_in_logs");
    let (auth, seen) = scripted_run().await;
    let events: Vec<String> = auth.events().iter().map(|event| format!("{event:?}")).collect();
    let logged = lines.text();
    let all = lines.all_text();
    assert!(!events.is_empty() && !seen.errors.is_empty() && !seen.control.is_empty() && !logged.is_empty());
    // The positive controls of the search: a marked value that is no secret is found where it belongs.
    assert!(events.iter().any(|row| row.contains("Marked Member")), "the new name is in user.renamed");
    assert!(logged.contains("an unknown name"), "the unknown name is a log line with a hash");
    // A control answer may hold the tokens that the op made (`session.token`); it never holds a value that the
    // request gave in.
    let given = [CLI_PASSWORD, CLIENT_SECRET];
    for secret in &seen.secrets {
        for row in &events {
            assert!(!holds(row, secret), "a secret in an event row: {row}");
        }
        assert!(!holds(&all, secret), "a secret in the log: {secret}");
        for body in &seen.errors {
            assert!(!holds(body, secret), "a secret in an error body: {body}");
        }
    }
    for value in given {
        for answer in &seen.control {
            assert!(!answer.contains(value), "a given secret in a control answer: {answer}");
        }
    }
    assert!(!all.contains("MARK"), "a marked value in the log");
    assert!(!events.iter().any(|row| row.contains("MARK")), "a marked value in an event row");
}

/// Opens a socket with `access`, subscribes it to `users`, and waits for the snapshot.
async fn hold(auth: &TestAuth, access: &str) -> Client {
    let (mut client, ready) = auth.socket(access).await;
    assert_eq!(ready["t"], "ready", "{ready}");
    client.send(json!({"t": "sub", "id": "s1", "collection": "users", "where": null})).await;
    let snapshot = client.next().await;
    assert_eq!(snapshot["t"], "snapshot", "{snapshot}");
    client
}

/// A write that makes a commit: a new `name` of `user`. Returns its number.
async fn marker(auth: &TestAuth, user: &str) -> u64 {
    let users = CollectionName::parse("users").expect("users");
    let set: Row = [("name".to_string(), DataValue::Text("marker".to_string()))].into_iter().collect();
    let op = Op::Update { collection: users, id: user.to_string().into(), set };
    let database = auth.database().clone();
    let (seq, ()) = ferrobase_spawn::spawn_blocking(move || database.system_write(vec![op], |_| Ok::<(), WriteError>(())))
        .await
        .expect("the write ends")
        .expect("the marker");
    seq
}

/// Reads the socket until the `commit` frame of `seq` or later.
async fn gets_commit(client: &mut Client, seq: u64) {
    loop {
        let message = client.next().await;
        assert_ne!(message["t"], "error", "{message}");
        if message["t"] == "commit" && message["seq"].as_u64().is_some_and(|got| got >= seq) {
            return;
        }
    }
}

/// The status of `GET /api/auth/me` with `token`.
async fn me(auth: &TestAuth, token: &str) -> u16 {
    auth.http().with_bearer(token).get("/api/auth/me").await.status
}

/// Spec 10 and 28 `rotate_master_key_online` (whole): one server holds a signed-in user with an open socket, a user
/// with TOTP, the test provider with a stored client secret and a linked identity, an open provider flow, and an API
/// token. `key.rotate_master` (the op that `ferrobase auth rotate-master-key` sends through the control socket) runs
/// beside it. Then, on the same process: the socket gets the next commit; the old access token and a refresh work; a
/// TOTP sign-in, a provider sign-in, the open flow and the API token work; `WRAPPED` has its rows (each sealed value
/// was opened with the new key); `secret.key` holds a new key; a restart with the new key works, and a start with the
/// old key fails.
#[tokio::test]
async fn rotate_master_key_online() {
    let auth = TestAuth::start(SettingsPatch::default().set("auth.urls.oauthReturn", TEST_OAUTH_RETURN)).await;
    let provider = TestProvider::start().await;
    auth.use_test_provider(&provider);
    auth.oidc_provider(&provider, "test").await;
    let user = auth.make_user("member").await;
    let signed: Signed = auth.sign_in(&user).await;
    let mut socket = hold(&auth, &signed.access_token).await;
    let enrolled = auth.make_user("member").await;
    let secret = auth.enrol_totp(&enrolled.id).await;
    // The link of `user`, for the provider sign-in after the rotation.
    provider.set_person("online-subject", json!({}));
    let linked = auth.oauth_run("test", "link", Some(&signed.access_token), json!({}), json!({})).await;
    assert_eq!(linked.status, 200, "{linked:?}");
    let made = auth
        .http()
        .with_bearer(&auth.sign_in(&user).await.access_token)
        .post("/api/auth/tokens", &json!({"name": "a script", "scopes": ["read"], "expiresInDays": 30}))
        .await;
    assert_eq!(made.status, 200, "{made:?}");
    let api_token = made.json()["token"].as_str().expect("a token").to_string();
    // An open flow that passed R35.
    let (verifier, challenge) = pkce();
    let started =
        auth.http().post("/api/auth/oauth/start", &json!({"provider": "test", "purpose": "sign_in", "clientChallenge": challenge})).await;
    assert_eq!(started.status, 200, "{started:?}");
    let mut browser = Browser::new();
    let at_go = browser.server(&auth, started.json()["url"].as_str().expect("the URL")).await;
    assert_eq!(at_go.status, 302, "{at_go:?}");
    let old_key = std::fs::read(auth.data_dir().join("secret.key")).expect("the key file");
    // A stored configuration secret, sealed as `ferrobase config secret set` seals it.
    let value = auth
        .auth()
        .master()
        .wrap_key(ferrobase_auth::secrets::WrapLabel::ConfigSecret)
        .seal("_secrets", b"probe.secret", b"fb-marker-whole-secret-4410")
        .expect("sealed");
    auth.database()
        .system_write(Vec::new(), move |tx| {
            tx.execute("INSERT INTO _secrets (key, value, updated_at, updated_by) VALUES ('probe.secret', ?1, 1, 'cli')", [value])?;
            Ok::<(), ferrobase_data::WriteError>(())
        })
        .expect("a stored secret");
    // One stored certificate and one ACME account, sealed by the functions that the server uses.
    ferrobase_auth::tls_store::save_cert(
        auth.auth(),
        "whole.example",
        "https://acme.example/directory",
        "chain",
        b"fb-marker-whole-tls-key",
        1,
    )
    .expect("a certificate");
    ferrobase_auth::tls_store::save_account(auth.auth(), "https://acme.example/directory", "{}").expect("an account");
    // The sealed values of each row of WRAPPED. Each row but `_pending.secret` (no enrolment step is open) has one.
    const COUNTS: [(&str, &str, &str); 9] = [
        ("_signing_keys", "secret", "SELECT count(*) FROM _signing_keys WHERE secret IS NOT NULL"),
        ("_sessions", "family_key", "SELECT count(*) FROM _sessions WHERE family_key IS NOT NULL"),
        ("_totp", "secret", "SELECT count(*) FROM _totp WHERE secret IS NOT NULL"),
        ("_pending", "secret", "SELECT count(*) FROM _pending WHERE secret IS NOT NULL"),
        ("_oauth_providers", "client_secret", "SELECT count(*) FROM _oauth_providers WHERE client_secret IS NOT NULL"),
        ("_oauth_flows", "verifier", "SELECT count(*) FROM _oauth_flows WHERE verifier IS NOT NULL"),
        ("_secrets", "value", "SELECT count(*) FROM _secrets WHERE value IS NOT NULL"),
        ("_tls_certs", "key", "SELECT count(*) FROM _tls_certs WHERE key IS NOT NULL"),
        ("_acme_accounts", "credentials", "SELECT count(*) FROM _acme_accounts WHERE credentials IS NOT NULL"),
    ];
    let sealed: Vec<(&str, i64)> = COUNTS
        .iter()
        .map(|&(table, _, sql)| {
            let count = auth.database().auth_read(move |conn| conn.query_row(sql, [], |row| row.get(0))).expect("a count");
            (table, count)
        })
        .collect();
    let wrapped: Vec<(&str, &str)> = WRAPPED.iter().map(|wrapped| (wrapped.table, wrapped.value_column)).collect();
    let counted: Vec<(&str, &str)> = COUNTS.iter().map(|(table, column, _)| (*table, *column)).collect();
    assert_eq!(wrapped, counted, "the wrapped values of spec 10");
    for (table, count) in &sealed {
        assert!(*table == "_pending" || *count >= 1, "{table} holds no sealed value: {sealed:?}");
    }

    let rotated = auth.control(&json!({"v": 1, "op": "key.rotate_master"})).await;
    assert_eq!(rotated["ok"], true, "{rotated}");
    let total: i64 = sealed.iter().map(|(_, count)| count).sum();
    assert_eq!(rotated["result"]["rewrapped"], total, "each sealed value: {sealed:?} {rotated}");

    // The socket gets the next commit.
    let seq = marker(&auth, &enrolled.id).await;
    gets_commit(&mut socket, seq).await;
    // The old access token and a refresh.
    assert_eq!(me(&auth, &signed.access_token).await, 200, "the old access token");
    let refreshed = auth.http().post("/api/auth/refresh", &json!({"refreshToken": signed.refresh_token})).await;
    assert_eq!(refreshed.status, 200, "{refreshed:?}");
    assert_eq!(me(&auth, refreshed.json()["accessToken"].as_str().expect("a token")).await, 200, "a new access token");
    // A TOTP sign-in.
    let pending = auth.http().post("/api/auth/sign-in", &json!({"name": enrolled.email, "password": enrolled.password})).await;
    let pending = pending.json()["pending"]["token"].as_str().unwrap_or_else(|| panic!("a pending step: {pending:?}")).to_string();
    auth.clock().advance(Duration::from_secs(30));
    let verified = auth.http().post("/api/auth/mfa/verify", &json!({"pending": pending, "code": code_now(&auth, secret.as_slice())})).await;
    assert_eq!(verified.status, 200, "a TOTP sign-in: {verified:?}");
    // The open flow ends with a session.
    let (_, back) = browser.provider(at_go.header("location").expect("to the provider")).await;
    let at_callback = browser.server(&auth, &back.expect("back")).await;
    let code = fragment(at_callback.header("location").expect("a redirect"))["code"].clone();
    let session = auth.http().post("/api/auth/oauth/exchange", &json!({"code": code, "clientVerifier": verifier})).await;
    assert_eq!(session.status, 200, "the open flow: {session:?}");
    assert_eq!(session.json()["user"]["id"], user.id.as_str());
    // A new provider sign-in.
    let again = auth.oauth_run("test", "sign_in", None, json!({}), json!({})).await;
    assert_eq!(again.status, 200, "a provider sign-in: {again:?}");
    // The API token.
    assert_eq!(me(&auth, &api_token).await, 200, "the API token");
    // The key file.
    let new_key = std::fs::read(auth.data_dir().join("secret.key")).expect("the key file");
    assert_eq!(new_key.len(), 32);
    assert_ne!(new_key, old_key);
    assert!(!auth.data_dir().join("secret.key.new").exists(), "one key file");
    // A restart with the new key; a start with the old key fails.
    let auth = auth.restart().await;
    auth.use_test_provider(&provider);
    assert_eq!(me(&auth, &auth.sign_in(&user).await.access_token).await, 200, "a restart with the new key");
    assert_eq!(auth.oauth_run("test", "sign_in", None, json!({}), json!({})).await.status, 200, "the provider secret after a restart");
    let stopped = auth.stop().await;
    write_key(&stopped.data_dir().join("secret.key"), &old_key);
    let Err((refused, _)) = stopped.start().await else { panic!("a start with the old key must fail") };
    assert!(refused.contains("reset-secrets"), "{refused}");
}
