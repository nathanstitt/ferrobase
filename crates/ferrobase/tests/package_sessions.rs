//! The email-proof code with the binary's services (the package-sessions design, Task 6, a security task): a route of
//! the fixture app `tests/fixtures/package_sessions` calls `codes.issue` with `proof: 'email'`, the server checks the
//! email and mails the code through the app mail (the capture transport), and the answer has the id only. A redeem of
//! the code in a route call fills the proof of that call with the normal form of the email, and of no other call. A
//! wrong redeem of an email-proof code counts in class T of the client address. `ctx.auth.users.ensure` (Task 7) uses
//! that proof in the same route call.
//!
//! Test rules: no sleep, no bound on elapsed time. A request waits for its answer; `HANG_GUARD` is a failure path only.
use crate::{log_lines, server_code};

use std::future::Future;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use ferrobase::mail_service::{AuthCredentials, MailService};
use ferrobase::mail_settings::MailSettings;
use ferrobase::package_sessions_service::PackageSessionsService;
use ferrobase::routes_http::{AuthRouteCaller, MasterTokenKey, RouteService, RouteSettings, router};
use ferrobase_auth::mail::AUTH_TEMPLATES;
use ferrobase_auth::test_support::{SettingsPatch, TEST_PUBLIC_URL, TestAuth};
use ferrobase_data::grants::SessionsGrant;
use ferrobase_data::{FrozenTimer, PackageName, Schema};
use ferrobase_js::{Pool, PoolSettings};
use ferrobase_mail::templates::Templates;
use ferrobase_sync::test_support::{CORE_SCHEMA, HANG_GUARD};
use serde_json::{Value, json};

async fn guard<T>(what: &str, future: impl Future<Output = T>) -> T {
    match tokio::time::timeout(HANG_GUARD, future).await {
        Ok(value) => value,
        Err(_) => panic!("{what} did not end in {HANG_GUARD:?}"),
    }
}

async fn compiled_schema(app: &std::path::Path) -> String {
    let script = ferrobase_build::build_schema_bundle(app, "demo").await.unwrap_or_else(|error| panic!("{error}"));
    ferrobase_log::spawn_blocking(move || ferrobase_js::evaluate_pure(&script, ferrobase_js::LOAD_LIMIT))
        .await
        .unwrap()
        .unwrap_or_else(|error| panic!("the schema does not evaluate: {error}"))
}

/// An auth server of 1c, and the route router of the fixture app over a pool with the binary's key of codes, app mail
/// (the capture transport, into `data`) and sessions service.
struct Scene {
    auth: TestAuth,
    router: Router,
    pool: Arc<Pool>,
    data: tempfile::TempDir,
    _app: tempfile::TempDir,
}

/// The options of an email-proof code for `email`, with 10 digits (a code that no other log text holds).
fn proof_options(email: &str) -> Value {
    json!({
        "purpose": "signin",
        "subject": email,
        "ttl": 600_000,
        "digits": 10,
        "proof": "email",
        "mail": { "subject": "Your code", "text": "Code: {code}" },
    })
}

impl Scene {
    /// The scene of a package `demo` with no grant `sessions`.
    async fn start() -> Scene {
        Scene::with_sessions(None).await
    }

    /// The scene of a package `demo` with the grant `sessions` `grant`. `admin` is the one manager role and `owner` the
    /// first role, so `guest` is a role that the grant can give.
    async fn with_sessions(grant: Option<SessionsGrant>) -> Scene {
        let app = server_code::fixture_copy("package_sessions");
        let mut bundle = server_code::built_bundle(app.path()).await;
        if let Some(grant) = grant {
            let demo = PackageName::parse("demo").unwrap();
            let mut grants = bundle.grants.of(&demo).cloned().unwrap_or_default();
            grants.sessions = Some(grant);
            bundle.grants.set(demo, grants);
        }
        let schema_json = compiled_schema(app.path()).await;
        let patch = SettingsPatch::default()
            .app_schema(&schema_json)
            .set("auth.roles", "owner,admin,member,guest")
            .set("auth.managerRoles", "admin")
            .set("auth.firstRole", "owner");
        let auth = TestAuth::start(patch).await;
        let mut schema = Schema::from_compiled(&PackageName::builtin(), CORE_SCHEMA).unwrap();
        schema.merge(Schema::from_compiled(&PackageName::parse("demo").unwrap(), &schema_json).unwrap()).unwrap();
        let settings = PoolSettings {
            write_runtimes: 2,
            server_sessions: 1,
            shared_threads: 2,
            route_calls: 4,
            after_calls: 4,
            ..PoolSettings::default()
        };
        let (timer, schema) = (Arc::new(FrozenTimer::new()), Arc::new(schema));
        let pool = ferrobase_log::spawn_blocking(move || Pool::start_with_timer(bundle, schema, settings, timer))
            .await
            .unwrap()
            .unwrap_or_else(|error| panic!("the pool did not start: {error}"));
        pool.attach(auth.database().clone());
        pool.hold_limits_for_tests();
        pool.attach_token_key(Arc::new(MasterTokenKey::of(auth.auth())));
        let data = ferrobase_testlog::private_tempdir();
        let templates = Arc::new(Templates::load(None, AUTH_TEMPLATES).unwrap());
        let clock = Arc::new(auth.clock().clone());
        let mail =
            MailService::open(&MailSettings::default(), data.path(), templates, "a.example", AuthCredentials::new("probe.secret"), clock)
                .unwrap();
        pool.attach_mail(mail.clone());
        pool.attach_sessions(Arc::new(PackageSessionsService::of(auth.auth(), mail)));
        let current = pool.clone();
        let service = Arc::new(
            RouteService::new(
                Box::new(move || Some(current.clone())),
                Arc::new(AuthRouteCaller::of(auth.auth())),
                RouteSettings::standard(Duration::from_secs(10)),
                auth.auth().settings().public_origin(),
                Arc::new(auth.clock().clone()),
            )
            .with_origins({
                let hub = auth.hub().clone();
                Box::new(move |origin| ferrobase_sync::server::origin_is_allowed(&hub, origin))
            }),
        );
        Scene { auth, router: router(service), pool, data, _app: app }
    }

    /// One request to a route of the app from a loopback peer with no bearer; the answer must be 200 (each route
    /// catches each throw). The JSON body.
    async fn call(&self, method: &str, path: &str, body: &Value) -> Value {
        let text = self.call_text(method, path, body).await;
        serde_json::from_str(&text).unwrap_or_else(|error| panic!("the body {text:?} is not JSON: {error}"))
    }

    /// As [`Scene::call`], the body as text.
    async fn call_text(&self, method: &str, path: &str, body: &Value) -> String {
        let mut request = axum::http::Request::builder()
            .method(method)
            .uri(format!("/api/demo{path}"))
            .header("content-type", "application/json")
            .body(axum::body::Body::from(body.to_string()))
            .unwrap();
        request.extensions_mut().insert(axum::extract::ConnectInfo("127.0.0.1:5000".parse::<SocketAddr>().unwrap()));
        let response = guard("a request", tower::ServiceExt::oneshot(self.router.clone(), request)).await.unwrap();
        let status = response.status().as_u16();
        let bytes = guard("a body", axum::body::to_bytes(response.into_body(), usize::MAX)).await.unwrap();
        let text = String::from_utf8_lossy(&bytes).into_owned();
        assert_eq!(status, 200, "{text}");
        text
    }

    async fn issue(&self, options: &Value) -> Value {
        self.call("POST", "/issue", options).await
    }

    /// The id of an email-proof code for `email`.
    async fn issue_proof(&self, email: &str) -> String {
        let issued = self.issue(&proof_options(email)).await;
        issued["ok"]["id"].as_str().unwrap_or_else(|| panic!("no id in {issued}")).to_string()
    }

    async fn redeem(&self, id: &str, code: &str) -> Value {
        self.call("POST", "/redeem", &json!({ "id": id, "code": code })).await
    }

    /// The mails of the capture transport, in order.
    fn mails(&self) -> Vec<Value> {
        let Ok(text) = std::fs::read_to_string(self.data.path().join("captured-mail.jsonl")) else { return Vec::new() };
        text.lines().map(|line| serde_json::from_str(line).unwrap()).collect()
    }

    /// The code of the last mail: the digits of its text.
    fn last_code(&self) -> String {
        let mails = self.mails();
        let last = mails.last().unwrap_or_else(|| panic!("no mail"));
        last["text"].as_str().unwrap().chars().filter(char::is_ascii_digit).collect()
    }
}

/// The rows of `_route_codes`: (subject, proof).
fn code_rows(scene: &Scene) -> Vec<(String, Option<String>)> {
    scene
        .auth
        .database()
        .read_for_tests(|conn| {
            let mut statement = conn.prepare("SELECT subject, proof FROM _route_codes ORDER BY id")?;
            statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?.collect()
        })
        .unwrap()
}

/// Each row of `_auth_events` (through the auth read of `TestAuth::events`), its text columns in one text. The number
/// columns (`id`, `at` and the two flags) cannot hold a code of text.
fn event_rows(scene: &Scene) -> Vec<String> {
    let text = |value: &Option<String>| value.clone().unwrap_or_default();
    let row = |event: ferrobase_auth::test_support::TestEvent| {
        let columns = [event.event, text(&event.user), text(&event.actor), text(&event.session), text(&event.api_token)];
        format!("{}|{}|{}|{}", columns.join("|"), event.ip, event.user_agent, event.detail)
    };
    scene.auth.events().into_iter().map(row).collect()
}

/// An email-proof code is mailed by the server to the normal form of its email, with the code in the text (no HTML);
/// the answer is the id only, the row has the proof `email`, and no log line and no auth event holds the code. A redeem of the mailed code
/// gives the subject. The twin: a code with no proof answers its code and mails nothing.
#[tokio::test]
async fn issue_mails_the_code_and_answers_only_the_id() {
    let log = log_lines::test_log_all("package_sessions::issue_mails_the_code_and_answers_only_the_id");
    let scene = Scene::start().await;
    let root = scene.auth.make_superuser().await;
    scene.auth.sign_in(&root).await;
    let issued = scene.issue(&proof_options("ann@EXAMPLE.com")).await;
    let keys: Vec<&String> = issued["ok"].as_object().unwrap_or_else(|| panic!("no answer: {issued}")).keys().collect();
    assert_eq!(keys, vec!["id"], "the answer has the id only: {issued}");
    let mails = scene.mails();
    assert_eq!(mails.len(), 1, "{mails:?}");
    let code = scene.last_code();
    assert_eq!(code.len(), 10);
    assert_eq!((mails[0]["to"].as_str(), mails[0]["subject"].as_str()), (Some("ann@example.com"), Some("Your code")));
    assert_eq!(mails[0]["text"], format!("Code: {code}"));
    assert!(mails[0].get("html").is_none_or(Value::is_null), "a proof mail is plain text: {mails:?}");
    assert_eq!(code_rows(&scene), vec![("ann@example.com".to_string(), Some("email".to_string()))]);

    let id = issued["ok"]["id"].as_str().unwrap();
    let redeemed = scene.redeem(id, &code).await;
    assert_eq!(redeemed["ok"]["subject"], "ann@example.com", "{redeemed}");
    assert!(!log.all_text().contains(&code), "no log line holds the code");
    let events = event_rows(&scene);
    assert!(!events.is_empty(), "the sign-in at the start wrote events, so the scan reads rows");
    assert!(events.iter().all(|row| !row.contains(&code)), "no column of an auth event holds the code: {events:?}");

    let plain = scene.issue(&json!({ "purpose": "signin", "subject": "ann@example.com", "ttl": 600_000 })).await;
    assert!(plain["ok"]["code"].is_string() && plain["ok"]["id"].is_string(), "the twin: {plain}");
    assert_eq!(scene.mails().len(), 1, "a code with no proof mails nothing");
}

/// Each bad option of an email-proof code is a `TypeError` before anything (no row, no mail): another proof, a mail
/// with no proof, a proof with no mail, a ttl over 15 minutes, a text with no `{code}` or with two, any HTML (a proof
/// mail is plain text), a `{code}` that is not a token of its own (in a URL, after `x`), a subject of two lines or of 513
/// bytes, a mail that is not a plain object or that has another field. An email that
/// auth refuses is
/// `invalid_email`. The twin: a ttl of exactly 15 minutes is mailed. Then class K: 5 codes of one email in other case
/// forms are mailed, and the 6th is `rate_limited` with no row and no mail.
#[tokio::test]
async fn issue_refuses_bad_proof_options() {
    let scene = Scene::start().await;
    let good = proof_options("ann@example.com");
    let with = |change: Value| {
        let mut options = good.clone();
        for (key, value) in change.as_object().unwrap() {
            options[key] = value.clone();
        }
        options
    };
    let mail = |subject: &str, text: &str, html: Option<&str>| match html {
        Some(html) => json!({ "subject": subject, "text": text, "html": html }),
        None => json!({ "subject": subject, "text": text }),
    };
    let cases = [
        with(json!({ "proof": "phone" })),
        json!({ "purpose": "signin", "subject": "ann@example.com", "ttl": 600_000, "mail": mail("s", "{code}", None) }),
        with(json!({ "mail": null })),
        with(json!({ "ttl": 900_001 })),
        with(json!({ "mail": mail("s", "no place", None) })),
        with(json!({ "mail": mail("s", "{code}{code}", None) })),
        with(json!({ "mail": mail("s", "{code}", Some("none")) })),
        with(json!({ "mail": mail("s", "{code}", Some("<img src=\"https://evil.example/{code}\">")) })),
        with(json!({ "mail": mail("s", "https://evil.example/?c={code}", None) })),
        with(json!({ "mail": mail("s", "x{code}", None) })),
        with(json!({ "mail": mail("a\nb", "{code}", None) })),
        with(json!({ "mail": mail(&"s".repeat(513), "{code}", None) })),
        with(json!({ "mail": ["{code}"] })),
        with(json!({ "mail": { "subject": "s", "text": "{code}", "extra": 1 } })),
    ];
    for options in &cases {
        let refused = scene.issue(options).await;
        // A TypeError has no code.
        assert_eq!(refused.get("code"), None, "{options}: {refused}");
        assert!(refused["message"].as_str().is_some_and(|message| message.starts_with("codes.issue: ")), "{options}: {refused}");
    }
    let bad_email = scene.issue(&with(json!({ "subject": "not an email" }))).await;
    assert_eq!(bad_email["code"], "invalid_email", "{bad_email}");
    assert!(code_rows(&scene).is_empty(), "no refused option stored a code");
    assert!(scene.mails().is_empty(), "no refused option mailed a code");

    let edge = scene.issue(&with(json!({ "ttl": 900_000, "mail": mail(&"s".repeat(512), "{code}", None) }))).await;
    assert!(edge["ok"]["id"].is_string(), "the twin: 15 minutes and a 512-byte subject: {edge}");
    assert_eq!(scene.mails().len(), 1);

    // Class K by the email: its normal form counts, so 4 more issues in other case forms make 5, and the 6th is
    // `rate_limited` before a code is made: no row and no mail.
    for form in ["ANN@example.com", "Ann@Example.Com", "ann@EXAMPLE.COM", "aNN@example.com"] {
        let issued = scene.issue(&proof_options(form)).await;
        assert!(issued["ok"]["id"].is_string(), "{form}: {issued}");
    }
    let limited = scene.issue(&proof_options("ANN@EXAMPLE.COM")).await;
    assert_eq!(limited["code"], "rate_limited", "the 6th code of one email: {limited}");
    assert_eq!(scene.mails().len(), 5, "the refused issue mailed nothing");
    assert_eq!(code_rows(&scene).len(), 5, "the refused issue stored no code");
}

/// The proof of a redeem is the normal form of the email (the NFKC lower case, and the domain in its ASCII form),
/// with the package of the call. A code with no proof proves nothing.
#[tokio::test]
async fn a_proof_is_the_normal_form() {
    let scene = Scene::start().await;
    let id = scene.issue_proof("Ann@BÜCHER.de.").await;
    let redeemed = scene.redeem(&id, &scene.last_code()).await;
    let proof = json!({ "package": "demo", "email": "ann@xn--bcher-kva.de" });
    assert_eq!(redeemed["ok"], json!({ "subject": "ann@xn--bcher-kva.de", "proof": proof }), "{redeemed}");
    assert_eq!(scene.mails()[0]["to"], "ann@xn--bcher-kva.de");

    let plain = scene.issue(&json!({ "purpose": "signin", "subject": "ann@example.com", "ttl": 600_000 })).await;
    let (id, code) = (plain["ok"]["id"].as_str().unwrap(), plain["ok"]["code"].as_str().unwrap());
    let redeemed = scene.redeem(id, code).await;
    assert_eq!(redeemed["ok"], json!({ "subject": "ann@example.com", "proof": null }), "no proof: {redeemed}");
}

/// The proof does not cross: the next request of the same client sees none. The twin: the redeeming call sees it. (A
/// `hooks.after` run and an rpc call are in `ferrobase-js`'s `tokens::the_proof_does_not_cross`: the database of
/// `TestAuth` has no `after` listener.)
#[tokio::test]
async fn the_proof_does_not_cross() {
    let scene = Scene::start().await;
    let id = scene.issue_proof("ann@example.com").await;
    let redeemed = scene.redeem(&id, &scene.last_code()).await;
    assert_eq!(redeemed["ok"]["proof"], json!({ "package": "demo", "email": "ann@example.com" }), "{redeemed}");
    let next = scene.call("GET", "/proof", &Value::Null).await;
    assert_eq!(next, json!({ "ok": null }), "the next request sees no proof");
}

/// D9: in a route call, a wrong redeem of an email-proof code counts in class T of the client address (30 failures in
/// 15 minutes), and then each redeem in a route call is `rate_limited`, the right code too. A wrong redeem of a code
/// with no proof does not count.
#[tokio::test]
async fn a_failed_proof_redeem_counts_in_class_t() {
    let scene = Scene::start().await;
    let plain = scene.issue(&json!({ "purpose": "signin", "subject": "ann@example.com", "ttl": 600_000 })).await;
    let plain_id = plain["ok"]["id"].as_str().unwrap().to_string();
    // A wrong code of a code with no proof: 5 tries end the code, and none of them counts in class T.
    for _ in 0..5 {
        assert_eq!(scene.redeem(&plain_id, "0000000000").await["code"], "invalid_code");
    }
    // Each email-proof code has 5 tries; 6 codes (of 6 emails: class K counts 5 codes of one email) give 30 failures.
    let mut ids = Vec::new();
    for index in 0..7 {
        ids.push((scene.issue_proof(&format!("user{index}@example.com")).await, scene.last_code()));
    }
    let wrong = |code: &str| if code == "0000000000" { "1111111111".to_string() } else { "0000000000".to_string() };
    for (id, code) in &ids[..6] {
        for _ in 0..5 {
            assert_eq!(scene.redeem(id, &wrong(code)).await["code"], "invalid_code");
        }
    }
    let (id, code) = &ids[6];
    let limited = scene.redeem(id, code).await;
    assert_eq!(limited["code"], "rate_limited", "the 31st redeem from the address: {limited}");
}

/// The grant `sessions` of the ensure tests: sessions of `guest`, and new users of `guest`.
fn guest_grant() -> SessionsGrant {
    SessionsGrant { start: vec!["guest".to_string()], create: Some("guest".to_string()), demo: None }
}

impl Scene {
    /// The body of a route that redeems a new email-proof code of `proved` and then calls `ensure` of `email`.
    async fn proved_body(&self, proved: &str, email: &str) -> Value {
        let id = self.issue_proof(proved).await;
        json!({ "id": id, "code": self.last_code(), "email": email })
    }

    /// `demo.ensure` of `email` in an rpc call of a member.
    async fn rpc_ensure(&self, email: &str) -> Value {
        let found = self.pool.find_function("demo.ensure").expect("the function");
        let identity = ferrobase_js::RouteIdentity {
            user: ferrobase_data::test_user(ferrobase_data::test_id("ann"), "member"),
            scopes: None,
            mark: None,
            session: None,
            recheck: None,
        };
        let request = ferrobase_js::rpc::RpcRequest {
            args: json!({ "email": email }),
            call_id: "call-1".to_string(),
            request_id: "request-rpc".to_string(),
            identity,
            client: None,
        };
        let limits =
            ferrobase_js::RouteLimits { call: Duration::from_secs(10), stream_call: Duration::from_secs(10), wait: Duration::ZERO };
        guard("an rpc call", self.pool.rpc(found, request, limits)).await.unwrap_or_else(|failure| panic!("{failure:?}")).value
    }
}

/// A route that redeems an email-proof code and then calls `ctx.auth.users.ensure` with the email in another case
/// form makes the user (`created: true`, the normal form); the same again finds it (`created: false`). An rpc call and a
/// call inside `ctx.admin.db.transaction` are `unavailable_here`; a package with no grant `sessions` is
/// `capability_missing`.
#[tokio::test]
async fn ensure_after_redeem_in_one_route() {
    let scene = Scene::with_sessions(Some(guest_grant())).await;
    let body = scene.proved_body("ann@example.com", "ANN@example.com").await;
    let made = scene.call("POST", "/ensure-after-redeem", &body).await;
    let user = &made["ok"]["user"];
    assert_eq!(made["ok"]["created"], true, "{made}");
    assert_eq!(
        (user["email"].as_str(), user["role"].as_str(), user["name"].as_str()),
        (Some("ann@example.com"), Some("guest"), Some("ann"))
    );
    let id = user["id"].as_str().unwrap_or_else(|| panic!("an id: {made}")).to_string();
    let body = scene.proved_body("ann@example.com", "ann@example.com").await;
    let again = scene.call("POST", "/ensure-after-redeem", &body).await;
    assert_eq!((again["ok"]["created"].as_bool(), again["ok"]["user"]["id"].as_str()), (Some(false), Some(id.as_str())), "{again}");
    let events: Vec<_> = scene.auth.events().into_iter().filter(|event| event.event == "user.created").collect();
    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(events[0].actor.as_deref(), Some("package:demo"));

    let other = scene.proved_body("bea@example.com", "cid@example.com").await;
    let refused = scene.call("POST", "/ensure-after-redeem", &other).await;
    assert_eq!(refused["code"], "proof_required", "a proof of another email: {refused}");
    let in_transaction = scene.proved_body("bea@example.com", "bea@example.com").await;
    let refused = scene.call("POST", "/ensure-in-transaction", &in_transaction).await;
    assert_eq!(refused["code"], "unavailable_here", "in a transaction: {refused}");
    assert_eq!(scene.rpc_ensure("ann@example.com").await, json!({ "code": "unavailable_here" }), "in an rpc call");

    let bare = Scene::start().await;
    let body = bare.proved_body("ann@example.com", "ann@example.com").await;
    let refused = bare.call("POST", "/ensure-after-redeem", &body).await;
    assert_eq!(refused["code"], "capability_missing", "no grant: {refused}");
}

impl Scene {
    /// The body of a route that redeems a new email-proof code of the email of `user` and then starts a session of it.
    async fn start_body(&self, user: &ferrobase_auth::test_support::TestUser) -> Value {
        let id = self.issue_proof(&user.email).await;
        json!({ "id": id, "code": self.last_code(), "user": user.id })
    }

    /// The package sessions of the user `id`, as (id, ended reason).
    fn package_rows(&self, id: &str) -> Vec<(String, Option<String>)> {
        let id = id.to_string();
        self.auth
            .database()
            .auth_read(move |conn| {
                let mut statement =
                    conn.prepare("SELECT id, ended_reason FROM _sessions WHERE user = ?1 AND kind = 'package' ORDER BY seq")?;
                statement.query_map([&id], |row| Ok((row.get(0)?, row.get(1)?)))?.collect()
            })
            .unwrap()
    }

    /// The function `name` of an rpc call of a member with `args`.
    async fn rpc_value(&self, name: &str, args: Value) -> Value {
        let found = self.pool.find_function(name).expect("the function");
        let identity = ferrobase_js::RouteIdentity {
            user: ferrobase_data::test_user(ferrobase_data::test_id("ann"), "member"),
            scopes: None,
            mark: None,
            session: None,
            recheck: None,
        };
        let request = ferrobase_js::rpc::RpcRequest {
            args,
            call_id: "call-1".to_string(),
            request_id: "request-rpc".to_string(),
            identity,
            client: None,
        };
        let limits =
            ferrobase_js::RouteLimits { call: Duration::from_secs(10), stream_call: Duration::from_secs(10), wait: Duration::ZERO };
        guard("an rpc call", self.pool.rpc(found, request, limits)).await.unwrap_or_else(|failure| panic!("{failure:?}")).value
    }
}

/// R15: a route that redeems an email-proof code and calls `ctx.auth.sessions.start` two times: the first answers the
/// session (kind `package`, a refresh token for a request with no `Origin`), the second throws `conflict`, and the first
/// session is live.
#[tokio::test]
async fn one_start_per_call() {
    let scene = Scene::with_sessions(Some(guest_grant())).await;
    let user = scene.auth.make_user("guest").await;
    let body = scene.start_body(&user).await;
    let answer = scene.call("POST", "/start-twice", &body).await;
    let first = &answer["ok"]["first"];
    assert_eq!(answer["ok"]["second"], "conflict", "{answer}");
    assert_eq!(first["session"]["kind"], "package", "{answer}");
    assert!(first["refreshToken"].as_str().is_some_and(|token| token.starts_with("fb_rt_")), "{answer}");
    assert_eq!(first["user"]["id"], user.id.as_str());
    let id = first["session"]["id"].as_str().unwrap_or_else(|| panic!("an id: {answer}")).to_string();
    assert_eq!(scene.package_rows(&user.id), [(id, None)], "one live session");
}

/// A start that is refused writes no row and gives the slot back: a second start in the same call passes.
#[tokio::test]
async fn a_refused_start_gives_the_slot_back() {
    let scene = Scene::with_sessions(Some(guest_grant())).await;
    let user = scene.auth.make_user("guest").await;
    let body = scene.start_body(&user).await;
    let answer = scene.call("POST", "/start-retry", &body).await;
    assert_eq!(answer["ok"]["first"], "not_found", "{answer}");
    let id = answer["ok"]["second"]["session"]["id"].as_str().unwrap_or_else(|| panic!("a session: {answer}")).to_string();
    assert_eq!(scene.package_rows(&user.id), [(id, None)], "one live session");
}

/// R11: `ctx.auth.sessions.start` is `unavailable_here` in an rpc call, inside a transaction of `ctx.admin.db`, and
/// in the body of a stream route after the head went out. None of them writes a session. The twin: the same proof in a
/// plain route starts (`one_start_per_call`).
#[tokio::test]
async fn start_is_refused_outside_a_route() {
    let scene = Scene::with_sessions(Some(guest_grant())).await;
    let user = scene.auth.make_user("guest").await;
    let rpc = scene.rpc_value("demo.start", json!({ "user": user.id })).await;
    assert_eq!(rpc, json!({ "code": "unavailable_here" }), "in an rpc call");
    let body = scene.start_body(&user).await;
    let refused = scene.call("POST", "/start-in-transaction", &body).await;
    assert_eq!(refused["code"], "unavailable_here", "in a transaction: {refused}");
    let body = scene.start_body(&user).await;
    let streamed = scene.call_text("POST", "/start-after-respond", &body).await;
    assert_eq!(streamed, "head:unavailable_here", "after the head");
    assert!(scene.package_rows(&user.id).is_empty(), "no session");
}

/// An answer of a route: the status, the `Set-Cookie` values, and the body.
struct Sent {
    status: u16,
    cookies: Vec<String>,
    /// The header `x-start` of a route that sets it: the code of its start.
    start: Option<String>,
    body: String,
}

impl Sent {
    fn json(&self) -> Value {
        serde_json::from_str(&self.body).unwrap_or_else(|error| panic!("the body {:?} is not JSON: {error}", self.body))
    }

    /// The `Set-Cookie` values of the refresh cookie.
    fn refresh_cookies(&self) -> Vec<&String> {
        self.cookies.iter().filter(|cookie| cookie.starts_with("__Host-fb_refresh=")).collect()
    }
}

impl Scene {
    /// One request to a route of the app from a loopback peer with no bearer and the headers `headers`; any status.
    async fn send(&self, path: &str, body: &Value, headers: &[(&str, &str)]) -> Sent {
        self.send_method("POST", path, Some(body), headers).await
    }

    /// A request of `method` to a route of the app, as [`Scene::send`]; `None` sends no body.
    fn route_request(method: &str, path: &str, body: Option<&Value>, headers: &[(&str, &str)]) -> axum::http::Request<axum::body::Body> {
        let mut builder = axum::http::Request::builder().method(method).uri(format!("/api/demo{path}"));
        if body.is_some() {
            builder = builder.header("content-type", "application/json");
        }
        for (name, value) in headers {
            builder = builder.header(*name, *value);
        }
        let body = body.map_or_else(axum::body::Body::empty, |body| axum::body::Body::from(body.to_string()));
        let mut request = builder.body(body).unwrap();
        request.extensions_mut().insert(axum::extract::ConnectInfo("127.0.0.1:5000".parse::<SocketAddr>().unwrap()));
        request
    }

    /// [`Scene::send`] with the method `method`.
    async fn send_method(&self, method: &str, path: &str, body: Option<&Value>, headers: &[(&str, &str)]) -> Sent {
        let request = Scene::route_request(method, path, body, headers);
        let response = guard("a request", tower::ServiceExt::oneshot(self.router.clone(), request)).await.unwrap();
        let status = response.status().as_u16();
        let cookies =
            response.headers().get_all(axum::http::header::SET_COOKIE).iter().map(|value| value.to_str().unwrap().to_string()).collect();
        let start = response.headers().get("x-start").map(|value| value.to_str().unwrap().to_string());
        let bytes = guard("a body", axum::body::to_bytes(response.into_body(), usize::MAX)).await.unwrap();
        Sent { status, cookies, start, body: String::from_utf8_lossy(&bytes).into_owned() }
    }

    /// The `Max-Age` of the refresh cookie: `auth.sessionIdleDays` in seconds.
    fn cookie_max_age(&self) -> u64 {
        u64::from(self.auth.auth().settings().session_idle_days) * 24 * 60 * 60
    }

    /// The package sessions of the user `id` once there is at least one and each has ended: the rows are read again at
    /// each end of sessions of the auth service.
    async fn ended_rows(&self, id: &str) -> Vec<(String, Option<String>)> {
        let mut ends = self.auth.auth().session_ends_for_tests();
        loop {
            let rows = self.package_rows(id);
            if !rows.is_empty() && rows.iter().all(|(_, reason)| reason.is_some()) {
                return rows;
            }
            guard("an end of sessions", ends.changed()).await.unwrap();
        }
    }
}

/// Checklist 7: a browser start needs the app's `Origin` and no cross-site `Sec-Fetch-Site`. A foreign `Origin` and a
/// cross-site request are `origin_refused` (403), write no session and set no cookie.
#[tokio::test]
async fn a_foreign_origin_cannot_start_a_browser_session() {
    let scene = Scene::with_sessions(Some(guest_grant())).await;
    let user = scene.auth.make_user("guest").await;
    let cases: [&[(&str, &str)]; 2] =
        [&[("origin", "https://evil.example")], &[("origin", TEST_PUBLIC_URL), ("sec-fetch-site", "cross-site")]];
    for headers in cases {
        let body = scene.start_body(&user).await;
        let sent = scene.send("/start", &body, headers).await;
        assert_eq!((sent.status, sent.json()["error"]["code"].as_str()), (403, Some("origin_refused")), "{headers:?}: {}", sent.body);
        assert!(sent.cookies.is_empty(), "{headers:?}: {:?}", sent.cookies);
    }
    assert!(scene.package_rows(&user.id).is_empty(), "no session");
}

/// R15: a browser start with the app's `Origin` gets the refresh token only in the cookie that Rust sets, with the
/// attributes of spec 7.2; the cookie refreshes the session (R3).
#[tokio::test]
async fn a_browser_start_gets_the_cookie_from_rust() {
    let scene = Scene::with_sessions(Some(guest_grant())).await;
    let user = scene.auth.make_user("guest").await;
    let body = scene.start_body(&user).await;
    let sent = scene.send("/start", &body, &[("origin", TEST_PUBLIC_URL), ("sec-fetch-site", "same-origin")]).await;
    assert_eq!(sent.status, 200, "{}", sent.body);
    let answer = sent.json();
    assert!(answer.get("refreshToken").is_none(), "no refresh token in the body: {answer}");
    assert_eq!(answer["session"]["kind"], "package", "{answer}");
    let cookies = sent.refresh_cookies();
    assert_eq!(cookies.len(), 1, "{:?}", sent.cookies);
    let (pair, attributes) = cookies[0].split_once("; ").unwrap();
    let token = pair.strip_prefix("__Host-fb_refresh=").unwrap();
    assert!(token.starts_with("fb_rt_"), "{pair}");
    assert_eq!(attributes, format!("Path=/; Secure; HttpOnly; SameSite=Strict; Max-Age={}", scene.cookie_max_age()));
    let refreshed = scene.auth.http().with_origin(TEST_PUBLIC_URL).with_cookie(pair).post("/api/auth/refresh", &json!({})).await;
    assert_eq!(refreshed.status, 200, "{refreshed:?}");
    assert_eq!(refreshed.json()["session"]["id"], answer["session"]["id"], "the same session");
}

/// A start with no `Origin` (a native client) gets the refresh token in the body and no cookie.
#[tokio::test]
async fn a_native_start_gets_the_refresh_token_in_the_body() {
    let scene = Scene::with_sessions(Some(guest_grant())).await;
    let user = scene.auth.make_user("guest").await;
    let body = scene.start_body(&user).await;
    let sent = scene.send("/start", &body, &[]).await;
    assert_eq!(sent.status, 200, "{}", sent.body);
    assert!(sent.json()["refreshToken"].as_str().is_some_and(|token| token.starts_with("fb_rt_")), "{}", sent.body);
    assert!(sent.cookies.is_empty(), "{:?}", sent.cookies);
}

/// Checklist 7: a route that sets a cookie with the name of the refresh cookie loses it; the answer has the one refresh
/// cookie of its start.
#[tokio::test]
async fn a_route_cookie_cannot_pose_as_the_refresh_cookie() {
    let scene = Scene::with_sessions(Some(guest_grant())).await;
    let user = scene.auth.make_user("guest").await;
    let body = scene.start_body(&user).await;
    let sent = scene.send("/start-cookie", &body, &[("origin", TEST_PUBLIC_URL)]).await;
    assert_eq!(sent.status, 200, "{}", sent.body);
    let cookies = sent.refresh_cookies();
    assert_eq!(cookies.len(), 1, "{:?}", sent.cookies);
    assert!(cookies[0].starts_with("__Host-fb_refresh=fb_rt_"), "the cookie of the start: {:?}", sent.cookies);
}

/// Checklist 6: a route that throws after its start (500), or that answers 503, ends the session with the reason
/// `route_failed` and sets no cookie.
#[tokio::test]
async fn a_route_that_throws_after_start_ends_the_session() {
    let scene = Scene::with_sessions(Some(guest_grant())).await;
    for (path, status) in [("/start-throw", 500), ("/start-503", 503)] {
        let user = scene.auth.make_user("guest").await;
        let body = scene.start_body(&user).await;
        let sent = scene.send(path, &body, &[("origin", TEST_PUBLIC_URL)]).await;
        assert_eq!(sent.status, status, "{path}: {}", sent.body);
        assert!(sent.cookies.is_empty(), "{path}: {:?}", sent.cookies);
        let rows = scene.package_rows(&user.id);
        assert_eq!(rows.len(), 1, "{path}: {rows:?}");
        assert_eq!(rows[0].1.as_deref(), Some("route_failed"), "{path}: {rows:?}");
    }
}

/// Carry item of Task 8: a route that does not wait for its start answers before the start commits. The answer has no
/// cookie, and the session ends with the reason `route_failed` when the start commits.
#[tokio::test]
async fn a_start_that_finishes_after_the_answer_is_ended() {
    let scene = Scene::with_sessions(Some(guest_grant())).await;
    let user = scene.auth.make_user("guest").await;
    let body = scene.start_body(&user).await;
    let (held, release) = scene.auth.database().hold_next_write_for_tests("system");
    let sent = scene.send("/start-no-wait", &body, &[("origin", TEST_PUBLIC_URL)]).await;
    assert_eq!((sent.status, sent.body.as_str()), (200, "\"answered\""));
    assert!(sent.cookies.is_empty(), "{:?}", sent.cookies);
    guard("the write of the start", held).await.unwrap();
    assert!(scene.package_rows(&user.id).is_empty(), "the start waits");
    drop(release);
    let rows = scene.ended_rows(&user.id).await;
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].1.as_deref(), Some("route_failed"), "{rows:?}");
}

/// Ruling of the review of Task 9: a session starts only in a route of a method that writes. A start in a GET route, and
/// in the HEAD of that route, throws `invalid_request` and writes no session.
#[tokio::test]
async fn a_get_or_head_route_cannot_start() {
    let scene = Scene::with_sessions(Some(guest_grant())).await;
    let user = scene.auth.make_user("guest").await;
    let path = format!("/start-get?user={}", user.id);
    let got = scene.send_method("GET", &path, None, &[]).await;
    assert_eq!((got.status, got.json()["code"].as_str()), (200, Some("invalid_request")), "{}", got.body);
    assert!(got.json()["message"].as_str().is_some_and(|text| text.contains("POST, PUT, PATCH or DELETE")), "{}", got.body);
    let head = scene.send_method("HEAD", &path, None, &[]).await;
    assert_eq!(head.start.as_deref(), Some("invalid_request"), "HEAD");
    assert!(scene.package_rows(&user.id).is_empty(), "no session");
}

/// Ruling of the review of Task 9: a request with a `Sec-Fetch-Site` or a `Sec-Fetch-Mode` header is a browser too, so
/// with no `Origin` its start is `origin_refused` (403), with no session and no cookie.
#[tokio::test]
async fn a_fetch_metadata_header_marks_a_browser() {
    let scene = Scene::with_sessions(Some(guest_grant())).await;
    let user = scene.auth.make_user("guest").await;
    for header in [("sec-fetch-site", "same-origin"), ("sec-fetch-mode", "cors")] {
        let body = scene.start_body(&user).await;
        let sent = scene.send("/start", &body, &[header]).await;
        assert_eq!((sent.status, sent.json()["error"]["code"].as_str()), (403, Some("origin_refused")), "{header:?}: {}", sent.body);
        assert!(sent.cookies.is_empty(), "{header:?}: {:?}", sent.cookies);
    }
    assert!(scene.package_rows(&user.id).is_empty(), "no session");
}

/// A request that the client drops after its route started a session (the route waits on a held write) ends that
/// session with the reason `route_failed`: the drop of the request closes the slot.
#[tokio::test]
async fn a_dropped_request_ends_its_session() {
    let scene = Scene::with_sessions(Some(guest_grant())).await;
    let user = scene.auth.make_user("guest").await;
    let body = scene.start_body(&user).await;
    let (held, release) = scene.auth.database().hold_next_write_for_tests("write");
    let request = Scene::route_request("POST", "/start-then-write", Some(&body), &[("origin", TEST_PUBLIC_URL)]);
    let answer = tower::ServiceExt::oneshot(scene.router.clone(), request);
    tokio::select! {
        answered = answer => panic!("the route answered while its write was held: {answered:?}"),
        reached = guard("the write after the start", held) => reached.unwrap(),
    }
    let live = scene.package_rows(&user.id);
    assert_eq!(live.len(), 1, "{live:?}");
    drop(release);
    let rows = scene.ended_rows(&user.id).await;
    assert_eq!(rows, [(live[0].0.clone(), Some("route_failed".to_string()))]);
}

impl Scene {
    /// The function `name` of an rpc call of `user` (with its session values) and no arguments.
    async fn rpc_as(&self, name: &str, user: ferrobase_data::User) -> Value {
        let found = self.pool.find_function(name).expect("the function");
        let identity = ferrobase_js::RouteIdentity { user, scopes: None, mark: None, session: None, recheck: None };
        let request = ferrobase_js::rpc::RpcRequest {
            args: Value::Null,
            call_id: "call-1".to_string(),
            request_id: "request-rpc".to_string(),
            identity,
            client: None,
        };
        let limits =
            ferrobase_js::RouteLimits { call: Duration::from_secs(10), stream_call: Duration::from_secs(10), wait: Duration::ZERO };
        guard("an rpc call", self.pool.rpc(found, request, limits)).await.unwrap_or_else(|failure| panic!("{failure:?}")).value
    }
}

/// Ruling R4: `ctx.session` of a route is `{kind, package, reason}` of the caller's session, frozen: the kind `package`
/// with its package and reason for a package bearer, the kind `user` with nulls for a user bearer, and `null` for a
/// public route with no bearer. An rpc call has the same.
#[tokio::test]
async fn ctx_session_shows_the_kind() {
    let scene = Scene::start().await;
    let user = scene.auth.make_user("member").await;
    let package = scene.auth.package_session(&user, "demo", "r", ferrobase_auth::package_sessions::Proof::Email).await;
    let signed = scene.auth.sign_in(&user).await;
    let session_of = |sent: Sent| {
        assert_eq!(sent.status, 200, "{}", sent.body);
        sent.json()
    };
    let bearer = format!("Bearer {}", package.access_token);
    let by_package = session_of(scene.send_method("GET", "/session", None, &[("authorization", &bearer)]).await);
    assert_eq!(by_package, json!({ "session": { "kind": "package", "package": "demo", "reason": "r" }, "frozen": true }));
    let bearer = format!("Bearer {}", signed.access_token);
    let by_user = session_of(scene.send_method("GET", "/session", None, &[("authorization", &bearer)]).await);
    assert_eq!(by_user, json!({ "session": { "kind": "user", "package": null, "reason": null }, "frozen": true }));
    let anonymous = session_of(scene.send_method("GET", "/session", None, &[]).await);
    assert_eq!(anonymous["session"], Value::Null, "{anonymous}");

    let ann = ferrobase_data::test_id("ann");
    let package_user = ferrobase_sync::auth::session_user(
        ann.clone().into(),
        "member".into(),
        ferrobase_sync::auth::SessionKind::Package,
        false,
        Some("demo".into()),
        Some("r".into()),
    );
    let rpc = scene.rpc_as("demo.session", package_user).await;
    assert_eq!(rpc, json!({ "session": { "kind": "package", "package": "demo", "reason": "r" }, "frozen": true }), "rpc");
    let rpc = scene.rpc_as("demo.session", ferrobase_data::test_user(ann, "member")).await;
    assert_eq!(rpc, json!({ "session": { "kind": "user", "package": null, "reason": null }, "frozen": true }), "rpc of a user");
}
