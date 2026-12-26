//! The dev session (`docs/specs/2026-12-07-build-5d-web-dev-design.md`, sections 6, 10, 12 to 14 and 17): one loop
//! from a change batch to the events and the frames of the pages. Each test drives a `ChannelSource` and waits on the
//! events of the session, the frames of a dev socket and HTTP answers, never on time.
//!
//! The app is a copy of `e2e/fixture-dev` with these files added in the copy (the fixture itself does not change):
//! - `global.css`: Tailwind and one rule, imported by `app/_layout.tsx` (which the copy writes again with the import);
//! - `public/hello.txt`: a public file;
//! - `app/about.tsx`: a second route;
//! - `lib/env.ts`: a public env value, imported by `app/index.tsx` (which the copy writes again with the import).
use crate::common;
use crate::dev;

use std::path::{Path, PathBuf};

use dev::{DevSocket, Harness, repo};
use ferrobase::dev::events::{BackendState, BuildState, Event};
use ferrobase::dev::frames::ClientPlatform;
use ferrobase::dev::rules::Action;
use ferrobase::dev::session::Turn;
use ferrobase_sync::test_support::HANG_GUARD;
use serde_json::{Value, json};

const GLOBAL_CSS: &str = "@import 'tailwindcss';\n\n.dev-rule {\n    margin: 7px;\n}\n";
const LAYOUT: &str = "import { Slot } from 'one'\nimport '../global.css'\n\nexport default function Layout() {\n    return <Slot />\n}\n";
const INDEX: &str = "import { Counter } from './Counter'\nimport { envValue } from '../lib/env'\n\nexport default function Home() {\n    return (\n        <div data-env={envValue}>\n            <Counter />\n        </div>\n    )\n}\n";
const ABOUT: &str = "export default function About() {\n    return <p>ABOUT_PAGE</p>\n}\n";
const ENV: &str = "export const envValue = process.env.FERROBASE_PUBLIC_X ?? 'none'\n";

/// The files that the tests add to the copy of the fixture.
const ADDED: [(&str, &str); 6] = [
    ("global.css", GLOBAL_CSS),
    ("app/_layout.tsx", LAYOUT),
    ("public/hello.txt", "HELLO_ONE\n"),
    ("app/about.tsx", ABOUT),
    ("lib/env.ts", ENV),
    ("app/index.tsx", INDEX),
];

fn fixture() -> PathBuf {
    repo().join("e2e/fixture-dev")
}

/// A session whose `event` skips the `backend` events: these tests are of the web steps (`tests/dev_backend.rs` has the
/// backend procedure), and a config file is a Server path too.
fn web_only(mut h: Harness) -> Harness {
    h.web_only = true;
    h
}

/// A session with Fast Refresh (stage 2, Task 30).
async fn start() -> Harness {
    web_only(Harness::start(&fixture(), &ADDED, |options| options.fast_refresh = true).await)
}

/// A session as `--no-fast-refresh` gives it.
async fn start_with_no_fast_refresh() -> Harness {
    web_only(Harness::start(&fixture(), &ADDED, |options| options.fast_refresh = false).await)
}

/// The URL of the `js` part of an `update` frame, and the name of its file: the payload path of the engine `engine`
/// (the correction after the review of Task 21: `/__ferrobase/dev/payload/<engine>/<file>`).
fn patch_url(frame: &Value, engine: u64) -> (String, String) {
    let url = frame["js"]["url"].as_str().unwrap_or_else(|| panic!("no js part: {frame}")).to_string();
    let file = url.strip_prefix(&format!("/__ferrobase/dev/payload/{engine}/")).unwrap_or_else(|| panic!("{frame}")).to_string();
    (url, file)
}

/// The `built` event, or a panic with the event that came.
fn built(event: Event) -> (u64, Vec<String>, Action, Value) {
    match event {
        Event::Built { build, changed, action, react_compiler, .. } => {
            (build, changed, action, serde_json::to_value(react_compiler).unwrap())
        }
        other => panic!("not built: {other:?}"),
    }
}

/// The `failed` event's errors as JSON, or a panic.
fn failed(event: Event) -> Vec<Value> {
    match event {
        Event::Failed { errors, .. } => errors.iter().map(|e| serde_json::to_value(e).unwrap()).collect(),
        other => panic!("not failed: {other:?}"),
    }
}

/// `Counter.tsx` of the fixture with `marker` in place of `count:`.
fn counter(_h: &Harness, marker: &str) -> String {
    std::fs::read_to_string(fixture().join("app/Counter.tsx")).unwrap().replace("count:", marker)
}

/// A socket that opened the home page.
async fn page_on_home(h: &mut Harness) -> DevSocket {
    let (mut socket, ready) = h.socket().await;
    assert_eq!(ready["t"], "ready", "{ready}");
    h.visit(&mut socket, "app/index.tsx").await;
    socket
}

/// The server code of the session of H11: one public route, which answers with `version`.
fn hello_server(version: &str) -> String {
    format!(
        "import {{ routes }} from 'ferrobase:server'\nroutes.get('/hello', async () => new Response('{version}'), {{ public: true }})\n"
    )
}

/// The next `backend` event's state; the events before it are skipped.
async fn backend_state(h: &mut Harness) -> BackendState {
    loop {
        if let Event::Backend { state, .. } = h.event().await {
            return state;
        }
    }
}

/// The package `notes` of the fixture with server code (any package may start sessions: no capability).
const SESSIONS_MANIFEST: &str = "export default { name: 'notes', version: '1.0.0', description: 'Test package notes', peerVersions: { ferrobase: '*' }, server: 'server/index.ts' }\n";

/// The routes of the sessions test of `dev`: `/issue` makes an email-proof code; `/start` redeems it and starts a
/// session of `user` (a throw answers its code).
const SESSIONS_SERVER: &str = "import { codes, routes } from 'ferrobase:server'
routes.post('/issue', async (request) => {
    const { email } = await request.json()
    const mail = { subject: 'Your code', text: 'Code: {code}' }
    return Response.json(await codes.issue({ purpose: 'signin', subject: email, ttl: 600000, digits: 10, proof: 'email', mail }))
}, { public: true })
routes.post('/start', async (request, ctx) => {
    const { id, code, user } = await request.json()
    await codes.redeem({ id, code, purpose: 'signin' })
    return Response.json(await ctx.auth.sessions.start(user, { reason: 'r' }))
}, { public: true })
";

/// A POST of `body` to `path` with the `Origin` of the listener; the status, the `Set-Cookie` values and the JSON body.
async fn post_with_origin(h: &Harness, path: &str, body: &Value) -> (u16, Vec<String>, Value) {
    let request = axum::http::Request::builder()
        .method("POST")
        .uri(path)
        .header("content-type", "application/json")
        .header("origin", format!("http://127.0.0.1:{}", h.port))
        .body(axum::body::Body::from(body.to_string()))
        .unwrap();
    let response = h.request(request).await;
    let status = response.status().as_u16();
    let cookies = response.headers().get_all("set-cookie").iter().map(|value| value.to_str().unwrap().to_string()).collect();
    let text = dev::body(response).await;
    (status, cookies, serde_json::from_str(&text).unwrap_or_else(|error| panic!("{text:?}: {error}")))
}

/// Checklist 7 in `dev`: a browser start of a route with the `Origin` of the listener (`http://127.0.0.1:<port>`) starts
/// the session, and the refresh token is only in the cookie that Rust sets.
#[tokio::test]
async fn a_dev_browser_start_with_the_app_origin_starts() {
    let added: Vec<(&str, &str)> = ADDED
        .iter()
        .copied()
        .chain([("packages/notes/manifest.ts", SESSIONS_MANIFEST), ("packages/notes/server/index.ts", SESSIONS_SERVER)])
        .collect();
    let h = Harness::start(&fixture(), &added, |options| {
        for (key, value) in [("auth.roles", "admin,member,guest"), ("auth.managerRoles", "admin"), ("auth.firstRole", "admin")] {
            options.settings.auth.set.push((key.to_string(), value.to_string()));
        }
    })
    .await;
    let (data, id) = (h.data.clone(), ferrobase_data::test_id("gina"));
    let made = ferrobase_log::spawn_blocking(move || {
        let args = ["create-user", "--id", &id, "--email", "gina@example.test", "--role", "guest", "--password-stdin"];
        common::auth_json(&data, &args, "a long password of a test user\n")
    })
    .await
    .unwrap();
    assert_eq!(made["ok"], true, "{made}");
    let (status, _, issued) = post_with_origin(&h, "/api/notes/issue", &json!({ "email": "gina@example.test" })).await;
    assert_eq!(status, 200, "{issued}");
    h.hooks.mails_settled().await;
    let captured = std::fs::read_to_string(h.data.join("captured-mail.jsonl")).expect("the capture file");
    let last: Value = serde_json::from_str(captured.lines().last().expect("a mail")).unwrap();
    let code: String = last["text"].as_str().unwrap().chars().filter(char::is_ascii_digit).collect();
    let body = json!({ "id": issued["id"], "code": code, "user": ferrobase_data::test_id("gina") });
    let (status, cookies, answer) = post_with_origin(&h, "/api/notes/start", &body).await;
    assert_eq!(status, 200, "{answer}");
    assert!(answer.get("refreshToken").is_none(), "{answer}");
    let refresh: Vec<&String> = cookies.iter().filter(|cookie| cookie.starts_with("__Host-fb_refresh=fb_rt_")).collect();
    assert_eq!(refresh.len(), 1, "{cookies:?}");
    h.stop().await;
}

/// H11: the route router of the session reads the backend that runs now: a change of `server/index.ts` changes the
/// answer of a route when the backend has restarted, and no route is lost or kept from the old backend.
#[tokio::test]
async fn a_route_of_dev_follows_the_backend_after_a_rebuild() {
    let v1 = hello_server("v1");
    let added: Vec<(&str, &str)> = ADDED.iter().copied().chain([("packages/notes/server/index.ts", v1.as_str())]).collect();
    let mut h = Harness::start(&fixture(), &added, |_| {}).await;
    let (status, body) = h.get("/api/notes/hello").await;
    assert_eq!((status, body.as_str()), (200, "v1"));
    let (status, body) = h.get("/api/nothing").await;
    assert_eq!(status, 404);
    assert!(body.contains("not_found"), "{body}");

    h.send_one(h.write("packages/notes/server/index.ts", &hello_server("v2")));
    assert_eq!(backend_state(&mut h).await, BackendState::Restarted);
    let (status, body) = h.get("/api/notes/hello").await;
    assert_eq!((status, body.as_str()), (200, "v2"));

    // A server module with no route: the new backend has none, and the answer is 404, not the answer of the old one.
    h.send_one(h.write(
        "packages/notes/server/index.ts",
        "import { hooks } from 'ferrobase:server'\nhooks.before('notes/notes', 'create', () => {})\n",
    ));
    assert_eq!(backend_state(&mut h).await, BackendState::Restarted);
    assert_eq!(h.get("/api/notes/hello").await.0, 404);
}

/// The blocker fix of Task 30 (spec 22): with Fast Refresh the page runs the refresh script before the entry, and the
/// site serves it (through the same request checks as each path); with no Fast Refresh there is neither. A new engine
/// keeps it.
#[tokio::test]
async fn the_page_runs_the_refresh_script_before_the_entry() {
    let script = r#"<script type="module" src="/__ferrobase/dev/refresh.js"></script>"#;
    let mut h = start().await;
    let (_, html) = h.get("/").await;
    let refresh = html.find(script).unwrap_or_else(|| panic!("no refresh script: {html}"));
    let entry = html.find(r#"<script type="module" src="/assets/entry.js"></script>"#).unwrap();
    assert!(refresh < entry, "{html}");
    let (status, code) = h.get("/__ferrobase/dev/refresh.js").await;
    assert_eq!(status, 200, "{code}");
    assert!(code.contains("RefreshRuntime.injectIntoGlobalHook(globalThis);"), "{code}");
    let (status, _) = h.raw(&format!("GET /__ferrobase/dev/refresh.js HTTP/1.1\r\nHost: evil.com:{}", h.port)).await;
    assert_eq!(status, 403);
    h.send_one(h.write("pnpm-lock.yaml", "lockfileVersion: '9.0'\n"));
    assert_eq!(built(h.event().await).2, Action::Reload);
    assert!(h.get("/").await.1.contains(script), "the page of a new engine has the refresh script");
    assert_eq!(h.get("/__ferrobase/dev/refresh.js").await.0, 200);
    let h = start_with_no_fast_refresh().await;
    assert!(!h.get("/").await.1.contains("refresh.js"));
    assert_eq!(h.get("/__ferrobase/dev/refresh.js").await.0, 404);
}

#[tokio::test]
async fn the_first_build_is_served() {
    let h = start().await;
    match &h.ready {
        Event::Ready { mode, build, state, url, session, .. } => {
            assert_eq!((*mode, *build, *state), ("dev", 1, BuildState::Ok));
            assert_eq!(url, &format!("http://127.0.0.1:{}", h.port));
            let (status, html) = h.get("/").await;
            assert_eq!(status, 200);
            assert!(html.contains("/assets/entry.js"), "{html}");
            assert!(html.contains(session.as_str()), "{html}");
        }
        other => panic!("not ready: {other:?}"),
    }
    let (status, shell) = h.get("/__ferrobase/dev/client.js").await;
    assert_eq!(status, 200);
    assert_eq!(shell, ferrobase::dev::clients::DEV_SHELL);
}

#[tokio::test]
async fn a_component_change_gives_refresh_and_an_update_with_a_patch() {
    let mut h = start().await;
    let mut socket = page_on_home(&mut h).await;
    let change = h.write("app/Counter.tsx", &counter(&h, "SESSION_CHANGED:"));
    h.send_one(change);
    let (build, changed, action, compiler) = built(h.event().await);
    assert_eq!((build, changed.as_slice(), action), (2, &["app/Counter.tsx".to_string()][..], Action::Refresh));
    assert_eq!(compiler["compiledFiles"], 1, "{compiler}");
    let frame = socket.next().await;
    let (url, file) = patch_url(&frame, 1);
    assert_eq!(frame, json!({"t": "update", "build": 2, "js": {"url": url, "seq": 1, "changedIds": ["app/Counter.tsx"]}}));
    let (status, code) = h.get(&url).await;
    assert_eq!(status, 200, "{code}");
    assert!(code.contains("SESSION_CHANGED:"), "{code}");
    let lines: Vec<&str> = code.lines().filter(|line| !line.is_empty()).collect();
    let [.., statement, comment] = lines.as_slice() else { panic!("{code}") };
    assert_eq!(*statement, format!("__rolldown_runtime__.payloadDelivered(\"{file}\");"), "{code}");
    assert_eq!(*comment, format!("//# sourceMappingURL={file}.map"), "{code}");
    let (status, map) = h.get(&format!("{url}.map")).await;
    assert_eq!(status, 200, "{map}");
    let map: Value = serde_json::from_str(&map).unwrap();
    let sources = map["sources"].as_array().unwrap_or_else(|| panic!("{map}"));
    assert!(sources.iter().any(|source| source.as_str().is_some_and(|s| s.ends_with("app/Counter.tsx"))), "{sources:?}");
}

#[tokio::test]
async fn no_fast_refresh_gives_reload_for_a_component_change_and_css_for_a_style_change() {
    let mut h = start_with_no_fast_refresh().await;
    let mut socket = page_with_stylesheet(&mut h).await;
    h.send_one(h.write("app/Counter.tsx", &h.read("app/Counter.tsx").replace("<div>", "<div className=\"mt-[13px]\">")));
    let (build, changed, action, _) = built(h.event().await);
    assert_eq!((changed.as_slice(), action), (&["app/Counter.tsx".to_string()][..], Action::Reload));
    assert_eq!(socket.next().await, json!({"t": "reload", "build": build, "reason": "no fast refresh"}));
    // A page that loads now gets the new code and a stylesheet with the new class.
    let (other, _) = h.socket().await;
    let (status, code) = h.lazy("app/index.tsx?rolldown-lazy=1", &other.client).await;
    assert_eq!(status, 200);
    assert!(code.contains("mt-[13px]"), "{code}");
    let (_, html) = h.get("/").await;
    let at = html.find("/assets/app-").expect("the page links a stylesheet");
    let href = &html[at..at + html[at..].find('"').unwrap()];
    let (_, css) = h.get(href).await;
    assert!(css.contains("13px"), "{css}");
    // The page reloads, as a page does after `reload`: a new page opens the layout and the home page.
    socket.close().await;
    other.close().await;
    let (mut socket, _) = h.socket().await;
    h.visit(&mut socket, "app/_layout.tsx").await;
    h.visit(&mut socket, "app/index.tsx").await;
    h.send_one(h.write("global.css", &GLOBAL_CSS.replace("7px", "9px")));
    let (_, changed, action, _) = built(h.event().await);
    let frame = socket.next().await;
    assert_eq!((changed.as_slice(), action), (&["global.css".to_string()][..], Action::Css), "{frame}");
    assert_eq!(frame["t"], "update", "{frame}");
    assert!(frame.get("js").is_none(), "{frame}");
    assert!(frame["css"]["href"].as_str().is_some_and(|href| href.starts_with("/assets/app-")), "{frame}");
}

#[tokio::test]
async fn two_pages_get_their_own_seq() {
    let mut h = start().await;
    let mut first = page_on_home(&mut h).await;
    h.send_one(h.write("app/Counter.tsx", &counter(&h, "SESSION_SEQ_ONE:")));
    assert_eq!(built(h.event().await).2, Action::Refresh);
    assert_eq!(first.next().await["js"]["seq"], 1);
    let mut second = page_on_home(&mut h).await;
    h.send_one(h.write("app/Counter.tsx", &counter(&h, "SESSION_SEQ_TWO:")));
    assert_eq!(built(h.event().await).2, Action::Refresh);
    let (one, two) = (first.next().await, second.next().await);
    assert_eq!(one["js"]["seq"], 2, "{one}");
    assert_eq!(two["js"]["seq"], 1, "{two}");
}

/// The engine keeps what each page ran (U5, the correction after the group 3 fixes): a page that reported the first
/// patch as run does not get its unchanged modules again; a page that did not report it gets them in the next patch.
#[tokio::test]
async fn a_delivered_frame_reaches_the_engine() {
    let mut h = start().await;
    let mut told = page_on_home(&mut h).await;
    let mut silent = page_on_home(&mut h).await;
    let counter_change = h.write("app/Counter.tsx", &counter(&h, "SESSION_DELIVERED_ONE:"));
    let label = h.write("lib/label.ts", "export const label = () => ['LABEL_ONE'][0]\n");
    h.send(vec![vec![counter_change, label]]);
    assert_eq!(built(h.event().await).2, Action::Refresh);
    let frame = told.next().await;
    let (url, file) = patch_url(&frame, 1);
    let (_, code) = h.get(&url).await;
    assert!(code.contains("LABEL_ONE") && code.contains("SESSION_DELIVERED_ONE:"), "the first patch carries both: {code}");
    silent.next_of("update").await;
    told.send(json!({"t": "delivered", "file": file})).await;
    told.send(json!({"t": "applied", "build": told.build, "result": "refresh"})).await;
    // The `applied` of the page comes after its `delivered` in the loop: the engine has it now.
    loop {
        if let Event::Applied { client, .. } = h.event().await
            && client == told.client
        {
            break;
        }
    }
    h.send_one(h.write("app/Counter.tsx", &counter(&h, "SESSION_DELIVERED_TWO:")));
    assert_eq!(built(h.event().await).2, Action::Refresh);
    let (url, _) = patch_url(&told.next().await, 1);
    let (_, code) = h.get(&url).await;
    assert!(code.contains("SESSION_DELIVERED_TWO:"), "{code}");
    assert!(!code.contains("LABEL_ONE"), "the page ran lib/label.ts already: {code}");
    let (url, _) = patch_url(&silent.next().await, 1);
    let (_, code) = h.get(&url).await;
    assert!(code.contains("LABEL_ONE"), "the page that did not report the first patch gets lib/label.ts again: {code}");
}

#[tokio::test]
async fn applied_from_a_page_is_an_event() {
    let mut h = start().await;
    let (mut socket, _) = h.socket().await;
    socket.send(json!({"t": "applied", "build": 1, "result": "refresh"})).await;
    let event = h.event().await;
    assert_eq!(event, Event::Applied { client: socket.client.clone(), platform: ClientPlatform::Web, build: 1, result: Action::Refresh });
}

#[tokio::test]
async fn the_same_bytes_give_none_and_no_frame() {
    let mut h = start().await;
    let socket = page_on_home(&mut h).await;
    let text = counter(&h, "SESSION_SAME:");
    h.send_one(h.write("app/Counter.tsx", &text));
    assert_eq!(built(h.event().await).0, 2);
    // The page reloads, as a page does: a new page opens the home page again.
    socket.close().await;
    let mut socket = page_on_home(&mut h).await;
    h.send_one(h.write("app/Counter.tsx", &text));
    let (build, _, action, _) = built(h.event().await);
    assert_eq!((build, action), (2, Action::None));
    h.send_one(h.write("app/Counter.tsx", &counter(&h, "SESSION_LATER:")));
    assert_eq!(built(h.event().await).0, 3);
    assert_eq!(socket.next().await["build"], 3, "the first frame is that of the later change");
}

/// The fix of a failed batch is a patch that follows the patch before the error (rule 1 of spec 10, and fact R4).
#[tokio::test]
async fn after_a_failed_batch_the_fix_gives_an_update_not_a_reload() {
    let mut h = start().await;
    let mut socket = page_on_home(&mut h).await;
    h.send_one(h.write("app/Counter.tsx", &counter(&h, "SESSION_BEFORE_ERROR:")));
    assert_eq!(built(h.event().await).2, Action::Refresh);
    assert_eq!(socket.next().await["js"]["seq"], 1);
    let good = h.read("app/Counter.tsx");
    h.send_one(h.write("app/Counter.tsx", "export function Counter( {\n"));
    failed(h.event().await);
    let frame = socket.next().await;
    assert_eq!((frame["t"].as_str(), frame["kind"].as_str()), (Some("error"), Some("build")), "{frame}");
    h.send_one(h.write("app/Counter.tsx", &good.replace("SESSION_BEFORE_ERROR:", "SESSION_AFTER_ERROR:")));
    let (build, _, action, _) = built(h.event().await);
    assert_eq!((build, action), (3, Action::Refresh));
    assert_eq!(socket.next().await, json!({"t": "clear", "kind": "build"}));
    let frame = socket.next().await;
    let (url, _) = patch_url(&frame, 1);
    assert_eq!(frame, json!({"t": "update", "build": 3, "js": {"url": url, "seq": 2, "changedIds": ["app/Counter.tsx"]}}));
}

#[tokio::test]
async fn a_syntax_error_gives_failed_and_the_fix_gives_built() {
    let mut h = start_with_no_fast_refresh().await;
    let mut socket = page_on_home(&mut h).await;
    let good = h.read("app/Counter.tsx");
    h.send_one(h.write("app/Counter.tsx", "export function Counter( {\n"));
    let errors = failed(h.event().await);
    let error = &errors[0];
    assert_eq!(error["file"], "app/Counter.tsx", "{errors:#?}");
    assert!(error["line"].is_u64() && error["column"].is_u64(), "{errors:#?}");
    let frame = socket.next().await;
    assert_eq!((frame["t"].as_str(), frame["kind"].as_str()), (Some("error"), Some("build")), "{frame}");
    // The site keeps the last good build, and a new page's `ready` has the error.
    assert_eq!(h.page_meta().await.1, 1);
    let (_, ready) = h.socket().await;
    assert_eq!(ready["error"]["kind"], "build", "{ready}");
    h.send_one(h.write("app/Counter.tsx", &good.replace("count:", "SESSION_FIXED:")));
    let (build, _, action, _) = built(h.event().await);
    assert_eq!((build, action), (2, Action::Reload));
    assert_eq!(socket.next().await, json!({"t": "clear", "kind": "build"}));
    assert_eq!(socket.next().await["t"], "reload");
}

/// A page that opened the layout (which imports `global.css`) and the home page; the stylesheet that the visit of the
/// layout made is taken.
async fn page_with_stylesheet(h: &mut Harness) -> DevSocket {
    let (mut socket, _) = h.socket().await;
    let (_, events) = h.visit(&mut socket, "app/_layout.tsx").await;
    let [event] = events.as_slice() else { panic!("one event for the first stylesheet: {events:#?}") };
    assert_eq!(built(event.clone()).2, Action::Css);
    let (frame, _) = socket.next_of("update").await;
    assert!(frame["css"]["href"].as_str().is_some_and(|href| href.starts_with("/assets/app-")), "{frame}");
    h.visit(&mut socket, "app/index.tsx").await;
    socket
}

/// Review 26, item 5: a `built` event with no task of the engine (the first stylesheet of a lazy compile, a change of a
/// CSS file) has a documented state of React Compiler (README: `on` or `off (…)`), the state of the engine, and no
/// counts.
#[tokio::test]
async fn a_built_event_with_no_task_has_the_state_of_the_compiler() {
    let mut h = start().await;
    let (mut socket, _) = h.socket().await;
    let (_, events) = h.visit(&mut socket, "app/_layout.tsx").await;
    let [event] = events.as_slice() else { panic!("one event for the first stylesheet: {events:#?}") };
    let (_, changed, first_action, compiler) = built(event.clone());
    assert_eq!(changed, Vec::<String>::new());
    // Final review, item 5 (README, the `built` row): the first visit that adds CSS is `css` for the pages.
    assert_eq!(first_action, Action::Css);
    assert_eq!(compiler["state"], "on", "{compiler}");
    assert_eq!(compiler["compiledFiles"], 0, "{compiler}");
    h.send_one(h.write("global.css", &GLOBAL_CSS.replace("7px", "8px")));
    let (_, _, action, compiler) = built(h.event().await);
    assert_eq!(action, Action::Css);
    assert_eq!(compiler["state"], "on", "{compiler}");
}

#[tokio::test]
async fn a_css_change_gives_css_with_a_new_url() {
    let mut h = start().await;
    let mut socket = page_with_stylesheet(&mut h).await;
    h.send_one(h.write("global.css", &GLOBAL_CSS.replace("7px", "9px")));
    let (_, changed, action, _) = built(h.event().await);
    assert_eq!((changed.as_slice(), action), (&["global.css".to_string()][..], Action::Css));
    let frame = socket.next().await;
    assert_eq!(frame["t"], "update", "{frame}");
    assert!(frame.get("js").is_none(), "{frame}");
    let href = frame["css"]["href"].as_str().unwrap();
    assert!(href.starts_with("/assets/app-"), "{frame}");
    let (status, css) = h.get(href).await;
    assert_eq!(status, 200);
    assert!(css.contains("9px"), "{css}");
}

/// Spec 10, rule 6: a new class in a component is one `update` with both parts (the page loads the stylesheet first).
#[tokio::test]
async fn a_new_tailwind_class_gives_an_update_with_both_parts() {
    let mut h = start().await;
    let mut socket = page_with_stylesheet(&mut h).await;
    h.send_one(h.write("app/Counter.tsx", &h.read("app/Counter.tsx").replace("<div>", "<div className=\"mt-[13px]\">")));
    let (build, _, action, _) = built(h.event().await);
    assert_eq!(action, Action::Refresh);
    let frame = socket.next().await;
    assert_eq!((frame["t"].as_str(), frame["build"].as_u64()), (Some("update"), Some(build)), "{frame}");
    let (url, _) = patch_url(&frame, 1);
    assert_eq!(frame["js"]["changedIds"], json!(["app/Counter.tsx"]), "{frame}");
    let (_, code) = h.get(&url).await;
    assert!(code.contains("mt-[13px]"), "{code}");
    let href = frame["css"]["href"].as_str().unwrap_or_else(|| panic!("no css part: {frame}"));
    let (_, css) = h.get(href).await;
    assert!(css.contains("13px"), "{css}");
}

#[tokio::test]
async fn a_new_route_file_gives_reload_and_the_entry_has_it() {
    let mut h = start().await;
    let mut socket = page_on_home(&mut h).await;
    h.send_one(h.write("app/extra.tsx", ABOUT));
    let (_, _, action, _) = built(h.event().await);
    assert_eq!(action, Action::Reload);
    assert_eq!(socket.next().await["reason"], "config, routes or public");
    let (_, entry) = h.get("/assets/entry.js").await;
    assert!(entry.contains("\"/app/extra.tsx\""));
}

#[tokio::test]
async fn a_deleted_route_file_gives_reload_and_the_entry_does_not_have_it() {
    let mut h = start().await;
    let (_, entry) = h.get("/assets/entry.js").await;
    assert!(entry.contains("\"/app/about.tsx\""));
    h.send_one(h.remove("app/about.tsx"));
    assert_eq!(built(h.event().await).2, Action::Reload);
    let (_, entry) = h.get("/assets/entry.js").await;
    assert!(!entry.contains("\"/app/about.tsx\""));
}

/// Each path under `/assets/` that `text` names.
fn asset_paths(text: &str) -> Vec<String> {
    text.match_indices("/assets/")
        .filter_map(|(at, _)| {
            let rest = &text[at..];
            let end = rest.find(['"', '\'', ')', ' ', '\n'])?;
            Some(rest[..end].to_string())
        })
        .collect()
}

#[tokio::test]
async fn a_change_of_env_development_gives_a_new_engine() {
    let mut h = start().await;
    let _socket = page_on_home(&mut h).await;
    h.send_one(h.write(".env.development", "FERROBASE_PUBLIC_X=two\nSECRET=abc123xyz\n"));
    assert_eq!(built(h.event().await).2, Action::Reload);
    let (other, _) = h.socket().await;
    let (_, chunk) = h.lazy("app/index.tsx?rolldown-lazy=1", &other.client).await;
    assert!(chunk.contains("\"two\""), "{chunk}");
    assert!(!chunk.contains("abc123xyz"));
    let (_, html) = h.get("/").await;
    let (_, entry) = h.get("/assets/entry.js").await;
    let mut paths = asset_paths(&html);
    paths.extend(asset_paths(&entry));
    paths.push("/assets/entry.js.map".into());
    for path in paths {
        let (_, text) = h.get(&path).await;
        assert!(!text.contains("abc123xyz"), "{path} holds the secret");
    }
}

#[tokio::test]
async fn the_lock_file_gives_a_new_engine_and_a_reload() {
    let mut h = start().await;
    let mut socket = page_on_home(&mut h).await;
    h.send_one(h.write("pnpm-lock.yaml", "lockfileVersion: '9.0'\n"));
    assert_eq!(built(h.event().await).2, Action::Reload);
    assert_eq!(socket.next().await["reason"], "config, routes or public");
    socket.close().await;
    // The new engine has the number 2: its patches are under its own path.
    let mut socket = page_on_home(&mut h).await;
    h.send_one(h.write("app/Counter.tsx", &counter(&h, "SESSION_ENGINE_TWO:")));
    assert_eq!(built(h.event().await).2, Action::Refresh);
    let frame = socket.next().await;
    assert!(frame["js"]["url"].as_str().is_some_and(|url| url.starts_with("/__ferrobase/dev/payload/2/")), "{frame}");
}

#[tokio::test]
async fn the_react_compiler_key_is_read_again_by_the_new_engine() {
    let mut h = start().await;
    let package =
        h.read("package.json").replace("\"type\": \"module\"", "\"type\": \"module\", \"ferrobase\": { \"reactCompiler\": false }");
    h.send_one(h.write("package.json", &package));
    let (_, _, action, compiler) = built(h.event().await);
    assert_eq!(action, Action::Reload);
    assert_eq!(compiler["state"], "off (package.json)", "{compiler}");
}

#[tokio::test]
async fn a_config_file_that_is_broken_then_fixed_gives_a_new_engine() {
    let mut h = start().await;
    let good = h.read("package.json");
    h.send_one(h.write("package.json", "{"));
    let errors = failed(h.event().await);
    assert_eq!(errors[0]["code"], "react_compiler_config", "{errors:#?}");
    h.send_one(h.write("app/Counter.tsx", &counter(&h, "SESSION_NO_ENGINE:")));
    assert_eq!(failed(h.event().await), errors);
    h.send_one(h.write("package.json", &good));
    assert_eq!(built(h.event().await).2, Action::Reload);
}

#[tokio::test]
async fn a_public_file_change_gives_reload_and_the_new_bytes() {
    let mut h = start().await;
    assert_eq!(h.get("/hello.txt").await, (200, "HELLO_ONE\n".to_string()));
    h.send_one(h.write("public/hello.txt", "HELLO_TWO\n"));
    assert_eq!(built(h.event().await).2, Action::Reload);
    assert_eq!(h.get("/hello.txt").await, (200, "HELLO_TWO\n".to_string()));
}

#[tokio::test]
async fn a_path_in_no_class_gives_no_event() {
    let mut h = start().await;
    h.send_one(h.write(".x.swp", "swap"));
    h.send_one(h.write("app/Counter.tsx", &counter(&h, "SESSION_AFTER_SWAP:")));
    assert_eq!(built(h.event().await).1, ["app/Counter.tsx"]);
}

#[tokio::test]
async fn two_batches_that_wait_are_one_build() {
    let mut h = start().await;
    let counter_change = h.write("app/Counter.tsx", &counter(&h, "SESSION_TWO:"));
    let label = h.write("lib/label.ts", "export const label = () => 'LABEL_TWO'\n");
    h.send(vec![vec![counter_change], vec![label]]);
    assert_eq!(built(h.event().await).1, ["app/Counter.tsx", "lib/label.ts"]);
    h.send_one(h.write("app/Counter.tsx", &counter(&h, "SESSION_THREE:")));
    assert_eq!(built(h.event().await).1, ["app/Counter.tsx"]);
}

#[tokio::test]
async fn fifty_batches_that_wait_are_one_build_and_one_frame() {
    let mut h = start().await;
    let mut socket = page_on_home(&mut h).await;
    let mut waiting = Vec::new();
    for n in 0..49 {
        waiting.push(vec![h.write("app/Counter.tsx", &counter(&h, &format!("SESSION_FIFTY_{n}:")))]);
    }
    waiting.push(vec![h.write("lib/new.ts", "export const fresh = 1\n")]);
    h.send(waiting);
    let (build, changed, _, _) = built(h.event().await);
    assert_eq!(changed, ["app/Counter.tsx", "lib/new.ts"]);
    assert_eq!(socket.next().await["build"], build);
    h.send_one(h.write("app/Counter.tsx", &counter(&h, "SESSION_FIFTY_LATER:")));
    let (later, _, _, _) = built(h.event().await);
    assert_eq!(socket.next().await["build"], later, "exactly one frame came for the 50 batches");
}

#[tokio::test]
async fn a_module_deleted_while_a_build_runs_fails_and_its_restore_builds() {
    let mut h = start().await;
    let _socket = page_on_home(&mut h).await;
    let label = h.read("lib/label.ts");
    let index = h.write("app/index.tsx", &h.read("app/index.tsx"));
    let deleted = h.remove("lib/label.ts");
    h.send(vec![vec![index], vec![deleted]]);
    let errors = failed(h.event().await);
    assert!(errors.iter().any(|e| e["code"] == "unresolved_import"), "{errors:#?}");
    h.send_one(h.write("lib/label.ts", &label));
    built(h.event().await);
}

/// The correction after Task 15: the merge knows the modules of the engine, so the one `Delete` of a directory (as the
/// watcher gives it for `rm -rf lib`) is a `Delete` of each module below it; a directory with no known file below it
/// stays one `Delete`, and the session goes on.
#[tokio::test]
async fn a_deleted_directory_deletes_its_modules_and_an_unknown_one_is_one_delete() {
    let mut h = start().await;
    let _socket = page_on_home(&mut h).await;
    std::fs::create_dir_all(h.path("lib/gen")).unwrap();
    h.send_one(h.remove("lib/gen"));
    built(h.event().await);
    let label = h.read("lib/label.ts");
    let env = h.read("lib/env.ts");
    h.send_one(h.remove("lib"));
    let errors = failed(h.event().await);
    assert!(errors.iter().any(|e| e["code"] == "unresolved_import"), "{errors:#?}");
    let restored = [h.write("lib/label.ts", &label), h.write("lib/env.ts", &env)];
    h.send(vec![restored.to_vec()]);
    built(h.event().await);
}

#[tokio::test]
async fn a_page_that_joins_gets_nothing_and_loads_the_current_output() {
    let mut h = start().await;
    h.send_one(h.write("app/Counter.tsx", &counter(&h, "SESSION_BEFORE_JOIN:")));
    let (build, ..) = built(h.event().await);
    let (mut socket, ready) = h.socket().await;
    assert_eq!(ready, json!({"t": "ready", "build": build}));
    let (code, _) = h.visit(&mut socket, "app/index.tsx").await;
    assert!(code.contains("SESSION_BEFORE_JOIN:"), "{code}");
    h.send_one(h.write("app/Counter.tsx", &counter(&h, "SESSION_AFTER_JOIN:")));
    let (later, ..) = built(h.event().await);
    assert_eq!(socket.next().await["build"], later, "the first frame is that of the later change");
}

#[tokio::test]
async fn a_lazy_route_is_served_for_a_registered_client_and_an_unknown_id_is_404() {
    let h = start().await;
    let (_, entry) = h.get("/assets/entry.js").await;
    assert!(entry.contains("\"app/index.tsx?rolldown-lazy=1\""));
    let (socket, _) = h.socket().await;
    let (status, code) = h.lazy("app/index.tsx?rolldown-lazy=1", &socket.client).await;
    assert_eq!(status, 200);
    assert!(code.contains("registerFactory("));
    assert_eq!(h.lazy("/etc/passwd?rolldown-lazy=1", &socket.client).await.0, 404);
    // A client that is no page: its request waits for a `hello` that does not come, and gets 404 at the limit.
    let unknown = h.new_client();
    let answer = h.lazy("app/index.tsx?rolldown-lazy=1", &unknown);
    tokio::pin!(answer);
    dev::held_first(&h.clients, 1, answer.as_mut()).await;
    h.clients.fire_lazy_hold_limit();
    assert_eq!(answer.await.0, 404, "a client that is no page");
    assert_eq!(h.lazy("app/index.tsx?rolldown-lazy=1", "c1").await.0, 400, "a client id that is no UUID");
}

/// NB-3: a reloaded page asks for its first route before its socket says `hello`. The request waits for the `hello`
/// and gets the chunk.
#[tokio::test]
async fn a_lazy_request_before_the_hello_gets_the_chunk() {
    let h = start().await;
    let client = h.new_client();
    let answer = h.lazy("app/index.tsx?rolldown-lazy=1", &client);
    tokio::pin!(answer);
    dev::held_first(&h.clients, 1, answer.as_mut()).await;
    let (_page, ready) = h.socket_as(&client).await;
    assert_eq!(ready["t"], "ready", "{ready}");
    let (status, code) = tokio::time::timeout(HANG_GUARD, answer).await.expect("no answer within the hang guard");
    assert_eq!(status, 200, "{code}");
    assert!(code.contains("registerFactory("), "{code}");
}

/// NB-3: a request of a client id whose `hello` never comes gets 404 at the limit (the test fires the limit).
#[tokio::test]
async fn a_lazy_request_of_a_page_that_never_says_hello_is_404_at_the_limit() {
    let h = start().await;
    let client = h.new_client();
    let answer = h.lazy("app/index.tsx?rolldown-lazy=1", &client);
    tokio::pin!(answer);
    dev::held_first(&h.clients, 1, answer.as_mut()).await;
    h.clients.fire_lazy_hold_limit();
    let (status, code) = tokio::time::timeout(HANG_GUARD, answer).await.expect("no answer within the hang guard");
    assert_eq!(status, 404, "{code}");
}

/// NB-3: the guard runs before the hold. A cross-site request of a client id with no page is 403 at once, and does not
/// wait for a `hello` (no limit is fired).
#[tokio::test]
async fn a_lazy_request_before_a_cross_site_check_is_403_and_not_held() {
    let h = start().await;
    let host = format!("Host: 127.0.0.1:{}", h.port);
    let path = format!("/__ferrobase/dev/lazy?id=x&client={}", h.new_client());
    let (status, headers) = h.raw(&format!("GET {path} HTTP/1.1\r\n{host}\r\nSec-Fetch-Site: cross-site")).await;
    assert_eq!(status, 403, "{headers:?}");
}

/// The name of the lazy chunk `code`: the file that its delivery statement names.
fn chunk_name(code: &str) -> String {
    let at = code.rfind("payloadDelivered(\"").expect("the chunk reports its delivery") + "payloadDelivered(\"".len();
    code[at..at + code[at..].find('"').unwrap()].to_string()
}

/// A page on the home page (it ran the route's chunk); the name of the chunk goes into `names`.
async fn page_on_home_with_name(h: &mut dev::Harness, names: &mut std::collections::BTreeSet<String>) -> DevSocket {
    let (mut socket, ready) = h.socket().await;
    assert_eq!(ready["t"], "ready", "{ready}");
    let (code, _) = h.visit(&mut socket, "app/index.tsx").await;
    names.insert(chunk_name(&code));
    socket
}

/// Final review, item 1: 200 loads of `/` with no edit, each page unloaded (its socket closes with 1001) before the next
/// loads, give one chunk name; the engine drops each page that left, and the site serves one chunk at most.
#[tokio::test]
async fn two_hundred_loads_with_no_edit_share_one_chunk_and_the_site_stays_bounded() {
    let mut h = start().await;
    let mut names = std::collections::BTreeSet::new();
    let mut most = (0, 0);
    for _ in 0..200 {
        let socket = page_on_home_with_name(&mut h, &mut names).await;
        most = (most.0.max(h.kept.lazy_chunks()), most.1.max(h.kept.pages()));
        socket.leave().await;
        // The `Gone` of the page is in the queue of the loop before its socket ends.
        h.clients.until_sockets(0).await;
    }
    // One more page: its `applied` comes after each `Gone` in the queue of the loop.
    page_on_home_with_name(&mut h, &mut names).await;
    assert_eq!(names.len(), 1, "{names:?}");
    assert_eq!(most, (1, 1), "the most chunks of the site and pages of the engine during the loads");
    assert_eq!((h.kept.lazy_chunks(), h.kept.pages()), (1, 1));
}

/// Re-review item 3: a page that left (1001) is no page that is away. When its id connects again, after a build, the
/// engine registers it with an empty record (it opens its route again), and it gets no reload.
#[tokio::test]
async fn a_page_that_left_and_connects_again_after_a_build_gets_no_reload() {
    let mut h = start().await;
    let left = page_on_home(&mut h).await;
    let client = left.client.clone();
    left.leave().await;
    h.clients.until_sockets(0).await;
    // Another page: its `applied` comes after the `Gone` of the page that left in the queue of the loop.
    let mut other = page_on_home(&mut h).await;
    h.send_one(h.write("app/Counter.tsx", &counter(&h, "SESSION_LEFT:")));
    built(h.event().await);
    other.next_of("update").await;
    let (mut again, ready) = h.socket_as(&client).await;
    assert_eq!(ready["t"], "ready", "{ready}");
    // The `Joined` of the page goes before its lazy request in the loop: a page that must reload gets no chunk.
    h.visit(&mut again, "app/index.tsx").await;
    h.send_one(h.write("app/Counter.tsx", &counter(&h, "SESSION_BACK:")));
    built(h.event().await);
    let (frame, before) = again.next_of("update").await;
    assert!(before.iter().all(|frame| frame["t"] != "reload"), "{before:?}");
    assert!(frame["js"].is_object(), "{frame}");
}

/// The answer of the lazy path for a route that did not compile (Task 26): 200 with a module that waits for ever and
/// registers nothing. A failed status, or a module that throws, is a console error of the page (the browser's failed
/// load and the router's "Error loading route"), and a build error is not a console error; the `error` frame gives the
/// overlay, and the page reloads after the fix.
fn assert_failed_route(status: u16, code: &str) {
    assert_eq!(status, 200, "{code}");
    assert!(code.contains("await new Promise(() => {})") && !code.contains("registerFactory("), "{code}");
}

/// Required by the review of Task 2: a page holds the home page, a change breaks it, another page asks for another
/// route: its `error` frame names the file of the other route and says so.
#[tokio::test]
async fn a_route_that_cannot_open_while_another_route_is_broken_says_so() {
    let mut h = start().await;
    let _holder = page_on_home(&mut h).await;
    h.send_one(h.write("app/index.tsx", "export default function Home( {\n"));
    failed(h.event().await);
    let (mut other, _) = h.socket().await;
    let (status, code) = h.lazy("app/about.tsx?rolldown-lazy=1", &other.client).await;
    assert_failed_route(status, &code);
    let (frame, _) = other.next_of("error").await;
    let first = &frame["errors"][0];
    assert_eq!(first["file"], "app/index.tsx", "{frame}");
    assert!(first["message"].as_str().is_some_and(|m| m.contains("app/about.tsx") && m.contains("another route")), "{frame}");
}

/// The review of Task 22 (spec D34): a page whose socket closed and connected again with its id, with no build in the
/// gap, keeps its state in the engine; after a build in the gap, its `hello` gets `reload`.
#[tokio::test]
async fn a_page_that_connects_again_keeps_its_state_until_a_build() {
    let mut h = start().await;
    let socket = page_on_home(&mut h).await;
    let client = socket.client.clone();
    socket.close().await;
    tokio::time::timeout(ferrobase_sync::test_support::HANG_GUARD, h.clients.until_sockets(0)).await.expect("the socket stayed open");
    let (mut again, ready) = h.socket_as(&client).await;
    assert_eq!(ready["t"], "ready", "{ready}");
    h.send_one(h.write("app/Counter.tsx", &counter(&h, "SESSION_AGAIN:")));
    assert_eq!(built(h.event().await).2, Action::Refresh);
    assert_eq!(again.next().await["js"]["seq"], 1, "the engine kept the page's modules");
    again.close().await;
    tokio::time::timeout(ferrobase_sync::test_support::HANG_GUARD, h.clients.until_sockets(0)).await.expect("the socket stayed open");
    // A build while the page is away: the page reloads when it connects again.
    h.send_one(h.write("app/Counter.tsx", &counter(&h, "SESSION_AWAY:")));
    built(h.event().await);
    let (session, _) = h.page_meta().await;
    let (_, first) = h.socket_hello(&client, &session, 2).await;
    assert_eq!(first["t"], "reload", "{first}");
}

/// Each answer of the dev server, a refusal too, has the headers of spec 17 rule 5.
fn protected(headers: &[(String, String)]) -> bool {
    let has = |name: &str, value: &str| headers.iter().any(|(n, v)| n == name && v.eq_ignore_ascii_case(value));
    has("cross-origin-resource-policy", "same-origin") && has("x-content-type-options", "nosniff")
}

const UPGRADE: &str =
    "Upgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==";

/// The paths of the dev server, with the headers that a request of each needs.
fn each_path(client: &str) -> Vec<(String, &'static str)> {
    vec![
        ("/".into(), ""),
        ("/assets/entry.js".into(), ""),
        ("/__ferrobase/dev/client.js".into(), ""),
        (format!("/__ferrobase/dev/lazy?id={}&client={client}", dev::encode("app/index.tsx?rolldown-lazy=1")), ""),
        ("/ws".into(), UPGRADE),
        ("/__ferrobase/dev/ws".into(), UPGRADE),
    ]
}

#[tokio::test]
async fn a_request_with_another_host_is_403_for_each_path() {
    let h = start().await;
    let (socket, _) = h.socket().await;
    for (path, extra) in each_path(&socket.client) {
        for host in ["evil.com".to_string(), format!("localhost:{}", h.port + 1), format!("127.0.0.1.nip.io:{}", h.port)] {
            let extra = if extra.is_empty() { String::new() } else { format!("\r\n{extra}") };
            let (status, headers) = h.raw(&format!("GET {path} HTTP/1.1\r\nHost: {host}{extra}")).await;
            assert_eq!(status, 403, "{path} with Host {host}");
            assert!(protected(&headers), "{path}: {headers:?}");
        }
    }
}

/// The twin of `a_cross_site_request_for_a_public_file_or_a_file_download_passes`: a source module, a chunk, a dev
/// path and data keep both checks (G117).
#[tokio::test]
async fn a_cross_site_request_is_403() {
    let h = start().await;
    let (socket, _) = h.socket().await;
    let host = format!("Host: 127.0.0.1:{}", h.port);
    let mut paths: Vec<String> = each_path(&socket.client).into_iter().map(|(path, _)| path).collect();
    // Data: a record of the v1 data API, the limits of the file routes (a GET of the shape of a download path).
    paths.extend(["/api/ferrobase/v1/records/users/x".to_string(), "/api/files/limits".to_string()]);
    for path in paths {
        for header in ["Sec-Fetch-Site: cross-site", "Sec-Fetch-Site: same-site", "Origin: http://evil.com"] {
            let (status, headers) = h.raw(&format!("GET {path} HTTP/1.1\r\n{host}\r\n{header}")).await;
            assert_eq!(status, 403, "{path} with {header}");
            assert!(protected(&headers), "{path}: {headers:?}");
        }
    }
}

/// G117: a file of `public/` and a download or a thumbnail of `/api/files/` answer as `serve` does: another site may
/// load them, with no `Cross-Origin-Resource-Policy`. A foreign `Origin` is still refused.
#[tokio::test]
async fn a_cross_site_request_for_a_public_file_or_a_file_download_passes() {
    let h = start().await;
    let host = format!("Host: 127.0.0.1:{}", h.port);
    let corp = |headers: &[(String, String)]| headers.iter().any(|(name, _)| name == "cross-origin-resource-policy");
    let nosniff = |headers: &[(String, String)]| headers.iter().any(|(n, v)| n == "x-content-type-options" && v == "nosniff");
    for header in ["Sec-Fetch-Site: cross-site", "Sec-Fetch-Site: same-site"] {
        let head = format!("GET /hello.txt HTTP/1.1\r\n{host}\r\n{header}");
        let (status, headers) = h.raw(&head).await;
        assert_eq!(status, 200, "/hello.txt with {header}: {headers:?}");
        assert!(!corp(&headers) && nosniff(&headers), "/hello.txt with {header}: {headers:?}");
        let (status, text) = h.raw_text(&head).await;
        assert_eq!(status, 200, "{text}");
        assert!(text.ends_with("\r\n\r\nHELLO_ONE\n"), "{text:?}");
    }
    let id = ferrobase_data::test_id("nofile");
    for path in [format!("/api/files/{id}"), format!("/api/files/{id}/thumb/100x100")] {
        let (status, headers) = h.raw(&format!("GET {path} HTTP/1.1\r\n{host}\r\nSec-Fetch-Site: cross-site")).await;
        assert_ne!(status, 403, "{path}: {headers:?}");
        assert!(!corp(&headers) && nosniff(&headers), "{path}: {headers:?}");
    }
    let (status, headers) = h.raw(&format!("GET /hello.txt HTTP/1.1\r\n{host}\r\nOrigin: http://evil.com")).await;
    assert_eq!(status, 403, "/hello.txt with a foreign Origin: {headers:?}");
    assert!(protected(&headers), "{headers:?}");
}

/// G117, fix round 1: an HTML file of `public/` that another site loads has the frame headers of `serve`, so a page of
/// another site cannot frame it. A file of `public/` at a path of a route of the dev router (`/message`) gives the file
/// to another site, as `serve` (which has no such route) does: the route never gets a request of another site.
#[tokio::test]
async fn a_public_file_of_another_site_has_the_frame_headers_and_never_reaches_a_route() {
    let added: Vec<(&str, &str)> =
        ADDED.iter().copied().chain([("public/frame.html", "<p>FRAME</p>\n"), ("public/message", "MESSAGE_FILE\n")]).collect();
    let h = web_only(Harness::start(&fixture(), &added, |options| options.fast_refresh = true).await);
    let host = format!("Host: 127.0.0.1:{}", h.port);
    let has = |headers: &[(String, String)], name: &str, value: &str| headers.iter().any(|(n, v)| n == name && v == value);
    let frame = "Sec-Fetch-Site: cross-site\r\nSec-Fetch-Mode: navigate\r\nSec-Fetch-Dest: iframe";
    let (status, headers) = h.raw(&format!("GET /frame.html HTTP/1.1\r\n{host}\r\n{frame}")).await;
    assert_eq!(status, 200, "{headers:?}");
    assert!(has(&headers, "x-frame-options", "DENY"), "{headers:?}");
    assert!(has(&headers, "content-security-policy", "frame-ancestors 'none'"), "{headers:?}");
    assert!(!headers.iter().any(|(name, _)| name == "cross-origin-resource-policy"), "{headers:?}");
    // A text file has no frame headers, as from `serve`.
    let (_, headers) = h.raw(&format!("GET /hello.txt HTTP/1.1\r\n{host}\r\nSec-Fetch-Site: cross-site")).await;
    assert!(!headers.iter().any(|(name, _)| name == "x-frame-options"), "{headers:?}");
    let head = format!("GET /message HTTP/1.1\r\n{host}\r\nSec-Fetch-Site: cross-site\r\n{UPGRADE}");
    let (status, headers) = h.raw(&head).await;
    assert_eq!(status, 200, "the route of /message got a request of another site: {headers:?}");
    let (_, text) = h.raw_text(&head).await;
    assert!(text.ends_with("\r\n\r\nMESSAGE_FILE\n"), "{text:?}");
    h.stop().await;
}

/// G117, fix round 1: a file of `public/` at a top-level path of a package answers as `serve` answers it: the package
/// answers, also for another site. Its path is a path of the package, so it keeps both checks: another site gets 403.
#[tokio::test]
async fn a_public_file_at_a_package_path_answers_as_serve() {
    use std::os::unix::fs::PermissionsExt as _;

    let dir = ferrobase_testlog::private_tempdir();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let env_file = dir.path().join("token.env");
    std::fs::write(&env_file, "FERROBASE_PKG_FBTEST_TOKEN=t1\n").unwrap();
    std::fs::set_permissions(&env_file, std::fs::Permissions::from_mode(0o600)).unwrap();
    let added = [("package.json", FBTEST_PACKAGE_JSON), ("public/.well-known/fbtest", "PUBLIC_FBTEST\n")];
    let h = Harness::start(&fixture(), &added, |options| options.settings.auth.env_file = Some(env_file.clone())).await;
    let host = format!("Host: 127.0.0.1:{}", h.port);
    assert_eq!(h.get("/.well-known/fbtest").await, (200, "fbtest".to_string()), "the package answers first, as in serve");
    let (status, headers) = h.raw(&format!("GET /.well-known/fbtest HTTP/1.1\r\n{host}\r\nSec-Fetch-Site: cross-site")).await;
    assert_eq!(status, 403, "{headers:?}");
    assert!(protected(&headers), "{headers:?}");
    h.stop().await;
}

/// The review of Task 20: the router's layer gives each answer the headers of spec 17 rule 5, also the answers that are
/// no file (a refused upgrade, a 404 of the lazy path).
#[tokio::test]
async fn each_answer_has_corp_and_nosniff() {
    let h = start().await;
    let (socket, _) = h.socket().await;
    let host = format!("Host: 127.0.0.1:{}", h.port);
    for (path, _) in each_path(&socket.client) {
        // A GET of `/ws` or of the dev socket with no upgrade is refused by the handler.
        let (status, headers) = h.raw(&format!("GET {path} HTTP/1.1\r\n{host}")).await;
        assert!(protected(&headers), "{path} ({status}): {headers:?}");
    }
    // A lazy request of a client id with no page waits for its `hello`, and gets 404 at the limit.
    let path = format!("/__ferrobase/dev/lazy?id=x&client={}", h.new_client());
    let head = format!("GET {path} HTTP/1.1\r\n{host}");
    let answer = h.raw(&head);
    tokio::pin!(answer);
    dev::held_first(&h.clients, 1, answer.as_mut()).await;
    h.clients.fire_lazy_hold_limit();
    let (status, headers) = answer.await;
    assert_eq!(status, 404, "{headers:?}");
    assert!(protected(&headers), "{path}: {headers:?}");
}

#[tokio::test]
async fn react_compiler_has_cache_hits_in_a_second_session_on_the_same_data() {
    let mut h = start().await;
    let _socket = page_on_home(&mut h).await;
    let app = h.app.clone();
    let data = h.data.clone();
    let dirs = h.stop().await;
    let cache = data.join("cache/react-compiler");
    let count = |dir: &Path| walkdir::WalkDir::new(dir).into_iter().filter_map(Result::ok).filter(|e| e.file_type().is_file()).count();
    let before = count(&cache);
    assert!(before > 0, "the first session wrote no cache entry");
    let mut second = web_only(Harness::start_on(&app, &data, dirs, |_| {}).await);
    let _socket = page_on_home(&mut second).await;
    assert_eq!(count(&cache), before, "each file of the second session was a hit");
}

// Review of Task 23.

/// The next `built` event whose changed paths are `changed`; the events before it (a lazy compile can give a `built`
/// with no path, when it adds a CSS file) are skipped.
async fn built_for(h: &mut Harness, changed: &[&str]) -> (u64, Action) {
    loop {
        if let Event::Built { build, changed: paths, action, .. } = h.event().await
            && paths == changed
        {
            return (build, action);
        }
    }
}

/// Item 1: lazy requests do not hold off the batches. Eight threads ask for a lazy route with no pause. A batch that
/// waits runs at the latest in the turn after the turn that runs when it comes. The loop's turn log (a test hook; no
/// time) says when it came: each record says whether a batch waited.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_batch_that_waits_goes_next_while_lazy_requests_come() {
    let mut h = start().await;
    let (page, _) = h.socket().await;
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (answered, mut answers) = tokio::sync::mpsc::unbounded_channel();
    let url = format!(
        "http://127.0.0.1:{}/__ferrobase/dev/lazy?id={}&client={}",
        h.port,
        dev::encode("app/index.tsx?rolldown-lazy=1"),
        page.client
    );
    let workers: Vec<_> = (0..8)
        .map(|_| {
            let (url, stop, answered) = (url.clone(), stop.clone(), answered.clone());
            ferrobase_log::spawn_thread(move || {
                while !stop.load(std::sync::atomic::Ordering::SeqCst) {
                    let _ = ureq::get(&url).call();
                    let _ = answered.send(());
                }
            })
        })
        .collect();
    for _ in 0..16 {
        answers.recv().await.unwrap();
    }
    // A held step: more lazy turns end before the batch comes. A turn that ended before the drain can still give one
    // message after it (one for each worker), so 16 messages are at least 8 turns that end after the drain.
    while answers.try_recv().is_ok() {}
    for _ in 0..16 {
        answers.recv().await.unwrap();
    }
    h.send_one(h.write("app/Counter.tsx", &counter(&h, "SESSION_FLOOD:")));
    built_for(&mut h, &["app/Counter.tsx"]).await;
    stop.store(true, std::sync::atomic::Ordering::SeqCst);
    let turns = h.turns.lock().unwrap().clone();
    for worker in workers {
        worker.join().unwrap();
    }
    // The batch came in the first turn whose record saw it wait (or between two turns: then it is the next turn).
    let batch = turns.iter().position(|record| record.turn == Turn::Batch).expect("the batch is in the turn log");
    let came = turns[..batch].iter().position(|record| record.batch_waits).unwrap_or(batch);
    let at = batch - came;
    assert!(at <= 1, "the batch ran {at} turns after it came: {:?}", &turns[came..=batch]);
}

/// Item 3 (probe p2): a new engine that does not start keeps the pages that are connected. Such a page whose socket
/// closes and connects again, with no build in the gap, is no stale page: it gets no reload then, and the engine of
/// the fix registers it.
#[tokio::test]
async fn a_failed_engine_start_keeps_a_connected_page() {
    let mut h = start().await;
    let page = page_on_home(&mut h).await;
    let (client, build) = (page.client.clone(), page.build);
    let good = h.read("package.json");
    h.send_one(h.write("package.json", "{"));
    failed(h.event().await);
    page.close().await;
    tokio::time::timeout(ferrobase_sync::test_support::HANG_GUARD, h.clients.until_sockets(0)).await.expect("the socket stayed open");
    let (session, _) = h.page_meta().await;
    let (mut again, ready) = h.socket_hello(&client, &session, build).await;
    assert_eq!(ready["t"], "ready", "{ready}");
    h.send_one(h.write("package.json", &good));
    let (fixed, action) = built_for(&mut h, &["package.json"]).await;
    assert_eq!(action, Action::Reload);
    let frame = again.next_of("reload").await.0;
    assert_ne!(frame["reason"], "a build happened while the page was away", "{frame}");
    assert_eq!(frame["build"], fixed, "{frame}");
    let (status, _) = h.lazy("app/index.tsx?rolldown-lazy=1", &client).await;
    assert_eq!(status, 200, "the new engine registered the page");
}

/// Item 4 (spec D34): a page that is away while a new engine does not start comes back to a reload, with the reason.
#[tokio::test]
async fn a_page_away_during_a_failed_engine_start_reloads_when_it_comes_back() {
    let mut h = start().await;
    let page = page_on_home(&mut h).await;
    let (client, build) = (page.client.clone(), page.build);
    page.close().await;
    tokio::time::timeout(ferrobase_sync::test_support::HANG_GUARD, h.clients.until_sockets(0)).await.expect("the socket stayed open");
    h.send_one(h.write("package.json", "{"));
    failed(h.event().await);
    let (session, current) = h.page_meta().await;
    assert_eq!(current, build, "a failed batch gives no new build number");
    let (mut again, ready) = h.socket_hello(&client, &session, build).await;
    assert_eq!(ready["t"], "ready", "{ready}");
    let frame = again.next_of("reload").await.0;
    assert_eq!(frame["reason"], "a build happened while the page was away", "{frame}");
}

/// Item 7: a batch whose web task built but whose styles step failed keeps the site of the last good batch: the entry
/// does not list the new route until the stylesheet is fixed.
#[tokio::test]
async fn a_batch_whose_styles_fail_keeps_the_last_good_output() {
    let mut h = start().await;
    // The stylesheet is built once a page opened the layout, which imports `global.css`.
    let _socket = page_with_stylesheet(&mut h).await;
    let route = h.write("app/later.tsx", "export default function Later() {\n    return <p>LATER</p>\n}\n");
    let css = h.write("global.css", "@import 'tailwindcss';\n\n.dev-rule {\n    @apply no-such-utility;\n}\n");
    h.send(vec![vec![route, css]]);
    failed(h.event().await);
    let entry = h.get("/assets/entry.js").await.1;
    assert!(!entry.contains("app/later.tsx?rolldown-lazy=1"), "the site has the output of the failed batch");
    h.send_one(h.write("global.css", GLOBAL_CSS));
    built(h.event().await);
    let entry = h.get("/assets/entry.js").await.1;
    assert!(entry.contains("app/later.tsx?rolldown-lazy=1"), "the good batch publishes the new route");
}

/// Item 8: a page whose route did not open reloads after the next good batch with a new build number, also when the
/// batch gives no page anything (else the shell's guard, once for each build, could refuse the reload).
#[tokio::test]
async fn a_page_whose_route_failed_reloads_with_a_new_build_number() {
    let mut added = ADDED;
    added[3] = ("app/about.tsx", "export default function About( {\n");
    let mut h = web_only(Harness::start(&fixture(), &added, |_| {}).await);
    let (mut page, ready) = h.socket().await;
    let (status, code) = h.lazy("app/about.tsx?rolldown-lazy=1", &page.client).await;
    assert_failed_route(status, &code);
    page.next_of("error").await;
    h.send_one(h.write("lib/unused.ts", "export const unused = 1\n"));
    let (build, _) = built_for(&mut h, &["lib/unused.ts"]).await;
    let frame = page.next_of("reload").await.0;
    assert_eq!(frame["reason"], "a route of the page did not open", "{frame}");
    assert!(frame["build"].as_u64() > ready["build"].as_u64(), "{frame} after {ready}");
    assert_eq!(frame["build"], build, "{frame}");
}

/// Review 26, item 1 (the reviewer's probe): a page whose route did not open, whose socket closes and connects again
/// with its id (D34), still shows the error of its route (`ready` carries it), and the fix of the route reloads it. The
/// error of the route stays with the page across the reconnect, as the rest of its state does.
#[tokio::test]
async fn a_page_whose_route_failed_keeps_the_error_across_a_reconnect_and_reloads_after_the_fix() {
    let mut added = ADDED;
    added[3] = ("app/about.tsx", "export default function About( {\n");
    let mut h = web_only(Harness::start(&fixture(), &added, |_| {}).await);
    let (mut page, _ready) = h.socket().await;
    let client = page.client.clone();
    let (status, code) = h.lazy("app/about.tsx?rolldown-lazy=1", &client).await;
    assert_failed_route(status, &code);
    let shown = page.next_of("error").await.0;
    page.close().await;
    tokio::time::timeout(ferrobase_sync::test_support::HANG_GUARD, h.clients.until_sockets(0)).await.expect("the socket stayed open");
    let (mut again, ready) = h.socket_as(&client).await;
    assert_eq!(ready["t"], "ready", "{ready}");
    let shown = json!({"kind": shown["kind"], "errors": shown["errors"]});
    assert_eq!(ready["error"], shown, "ready must carry the error of the route: {ready}");
    h.send_one(h.write("app/about.tsx", "export default function About() { return null }\n"));
    let (build, _) = built_for(&mut h, &["app/about.tsx"]).await;
    let frame = again.next_of("reload").await.0;
    assert_eq!(frame["reason"], "a route of the page did not open", "{frame}");
    assert_eq!(frame["build"], build, "{frame}");
}

/// Review 26, item 2: a route that does not compile is a build error for the tools too: the `failed` event, with no
/// changed path and the error of the route (README, "Develop"; spec 1). The page still gets the module that waits.
#[tokio::test]
async fn a_route_that_does_not_compile_gives_the_failed_event() {
    let mut added = ADDED;
    added[3] = ("app/about.tsx", "export default function About( {\n");
    let mut h = web_only(Harness::start(&fixture(), &added, |_| {}).await);
    let (page, _ready) = h.socket().await;
    let client = page.client.clone();
    let (status, code) = h.lazy("app/about.tsx?rolldown-lazy=1", &client).await;
    assert_failed_route(status, &code);
    let errors = loop {
        if let Event::Failed { changed, errors, .. } = h.event().await {
            assert_eq!(changed, Vec::<String>::new());
            break errors;
        }
    };
    assert_eq!(errors.first().and_then(|e| e.file.as_deref()), Some("app/about.tsx"), "{errors:#?}");
    assert_eq!(errors[0].code, "syntax_error", "{errors:#?}");
}

/// Review 26, item 1: a page whose route did not open and whose socket is closed during the good build that follows
/// comes back to a reload, not to the old error.
#[tokio::test]
async fn a_page_whose_route_failed_and_that_is_away_during_the_fix_reloads_when_it_comes_back() {
    let mut added = ADDED;
    added[3] = ("app/about.tsx", "export default function About( {\n");
    let mut h = web_only(Harness::start(&fixture(), &added, |_| {}).await);
    let (mut page, first) = h.socket().await;
    let client = page.client.clone();
    let (status, code) = h.lazy("app/about.tsx?rolldown-lazy=1", &client).await;
    assert_failed_route(status, &code);
    page.next_of("error").await;
    page.close().await;
    tokio::time::timeout(ferrobase_sync::test_support::HANG_GUARD, h.clients.until_sockets(0)).await.expect("the socket stayed open");
    h.send_one(h.write("app/about.tsx", "export default function About() { return null }\n"));
    built_for(&mut h, &["app/about.tsx"]).await;
    let (session, _) = h.page_meta().await;
    let (mut again, ready) = h.socket_hello(&client, &session, first["build"].as_u64().unwrap()).await;
    if ready["t"] == "ready" {
        assert_eq!(ready["error"], Value::Null, "the page must not show the old error: {ready}");
        again.next_of("reload").await;
    } else {
        assert_eq!(ready["t"], "reload", "{ready}");
    }
}

/// Item 8: the end of the loop closes the dev sockets.
#[tokio::test]
async fn the_end_of_the_loop_closes_the_dev_sockets() {
    let mut h = start().await;
    let mut page = page_on_home(&mut h).await;
    let _dirs = h.stop().await;
    page.closed().await;
}

/// Item 8: the stale ids are those of one engine: a new engine forgets the older ones.
#[tokio::test]
async fn a_new_engine_forgets_the_pages_that_were_stale() {
    let mut h = start().await;
    let page = page_on_home(&mut h).await;
    let client = page.client.clone();
    page.close().await;
    tokio::time::timeout(ferrobase_sync::test_support::HANG_GUARD, h.clients.until_sockets(0)).await.expect("the socket stayed open");
    h.send_one(h.write("app/Counter.tsx", &counter(&h, "SESSION_STALE:")));
    built(h.event().await);
    // A new engine; then the page of the old engine comes back with the current build: it is a new page.
    h.send_one(h.write("package.json", &h.read("package.json")));
    let (build, _) = built_for(&mut h, &["package.json"]).await;
    let (session, _) = h.page_meta().await;
    let (mut again, ready) = h.socket_hello(&client, &session, build).await;
    assert_eq!(ready["t"], "ready", "{ready}");
    h.visit(&mut again, "app/index.tsx").await;
}

/// Re-review item 2 (counters, no RSS): a page that stays open through edits holds one chunk of an older source. The
/// engine and the site keep that one chunk, and no more after more edits; a reload replaces it with one chunk of the
/// current source.
#[tokio::test]
async fn edits_and_reloads_keep_one_chunk_in_the_engine_and_in_the_site() {
    let mut h = start().await;
    let mut page = page_on_home(&mut h).await;
    let mut bytes = std::collections::BTreeSet::new();
    for round in 0..3 {
        for edit in 0..5 {
            h.send_one(h.write("app/Counter.tsx", &counter(&h, &format!("SESSION_KEPT_{round}_{edit}:"))));
            built(h.event().await);
            page.next_of("update").await;
            let engine = h.kept.engine().expect("an engine runs");
            assert_eq!((engine.lazy_chunks, engine.old_lazy_chunks, h.kept.lazy_chunks()), (1, 1, 1), "round {round}, edit {edit}");
            assert_eq!(engine.lazy_chunk_bytes, h.kept.lazy_chunk_bytes());
            bytes.insert(engine.lazy_chunk_bytes);
        }
        page.leave().await;
        h.clients.until_sockets(0).await;
        page = page_on_home(&mut h).await;
        let engine = h.kept.engine().expect("an engine runs");
        assert_eq!((engine.lazy_chunks, engine.old_lazy_chunks, h.kept.lazy_chunks()), (1, 0, 1), "reload {round}");
    }
    // The edits change one line of a module of the chunk: the chunk keeps its size within a few bytes.
    assert!(bytes.last().unwrap() - bytes.first().unwrap() < 100, "{bytes:?}");
}

/// Review 16 of 5e, item 7: a file of a native platform (`*.native.*`, `*.ios.*`, `*.android.*`) that no web module
/// imports is nothing for the web engine, as in the production web build: its create, a delete below it, and a broken
/// import in it give a good web build.
#[tokio::test]
async fn a_native_only_file_does_not_fail_the_web_build() {
    let mut h = start().await;
    let extra = h.write("lib/extra/a.native.ts", "export const extra = 'EXTRA'\n");
    let platform = h.write("lib/platform.native.ts", "import { extra } from './extra/a.native'\nexport const name = 'native' + extra\n");
    let ios = h.write("lib/platform.ios.tsx", "import { gone } from './nothing-here'\nexport const name = gone\n");
    let android = h.write("lib/platform.android.js", "import { gone } from './nothing-here'\nexport const name = gone\n");
    h.send(vec![vec![extra, platform, ios, android]]);
    built(h.event().await);
    h.send_one(h.remove("lib/extra"));
    built(h.event().await);
    h.send_one(h.write("lib/platform.native.ts", "import { extra } from './nothing-here'\nexport const name = 'native' + extra\n"));
    built(h.event().await);
    h.stop().await;
}

/// The `package.json` of the fixture with `fbtest` named in `ferrobase.packages`.
const FBTEST_PACKAGE_JSON: &str =
    r#"{ "name": "fixture-dev", "private": true, "version": "0.0.0", "type": "module", "ferrobase": { "packages": ["fbtest"] } }"#;

/// R6: `ferrobase dev` of an app that names `fbtest` serves its route through the dev router when the secret has a value
/// (here from an env file, with mode 0600). The twin: with no value the package is inactive, and the same route is 503.
#[tokio::test]
async fn dev_serves_a_rust_package() {
    use std::os::unix::fs::PermissionsExt as _;

    let dir = ferrobase_testlog::private_tempdir();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let env_file = dir.path().join("token.env");
    std::fs::write(&env_file, "FERROBASE_PKG_FBTEST_TOKEN=t1\n").unwrap();
    std::fs::set_permissions(&env_file, std::fs::Permissions::from_mode(0o600)).unwrap();

    let added = [("package.json", FBTEST_PACKAGE_JSON)];
    let active = Harness::start(&fixture(), &added, |options| options.settings.auth.env_file = Some(env_file.clone())).await;
    let (status, body) = active.get("/api/fbtest/state").await;
    assert_eq!((status, serde_json::from_str::<Value>(&body).ok()), (200, Some(json!({"greeting": "hello", "tokens": 0}))), "{body}");
    active.stop().await;

    let inactive = Harness::start(&fixture(), &added, |_| {}).await;
    let (status, body) = inactive.get("/api/fbtest/state").await;
    assert_eq!(status, 503, "{body}");
    assert!(body.contains("package_inactive") && body.contains("pkg.fbtest.token"), "{body}");
    inactive.stop().await;
}

/// The row of `fbtest` that `package list` gives for the data directory `data`.
async fn fbtest_row(data: &std::path::Path) -> Value {
    let outcome = ferrobase::package_command::list(data, true).await.unwrap();
    let list: Value = serde_json::from_str(&outcome.stdout).unwrap();
    list["packages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["name"] == "fbtest")
        .cloned()
        .unwrap_or_else(|| panic!("no fbtest in {list}"))
}

/// `package list` on a running `dev` server gives the states that the server decided, with the dev env file (here the
/// only source of the secret), not the offline ones. Each session here is its own start of the backend.
#[tokio::test]
async fn package_list_on_dev_gives_the_live_states() {
    use std::os::unix::fs::PermissionsExt as _;

    let dir = ferrobase_testlog::private_tempdir();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let env_file = dir.path().join("token.env");
    std::fs::write(&env_file, "FERROBASE_PKG_FBTEST_TOKEN=t1\n").unwrap();
    std::fs::set_permissions(&env_file, std::fs::Permissions::from_mode(0o600)).unwrap();

    let added = [("package.json", FBTEST_PACKAGE_JSON)];
    let active = Harness::start(&fixture(), &added, |options| options.settings.auth.env_file = Some(env_file.clone())).await;
    let row = fbtest_row(&active.data).await;
    assert_eq!((row["stateSource"].as_str(), row["state"].as_str()), (Some("server"), Some("active")), "{row}");
    active.stop().await;

    let inactive = Harness::start(&fixture(), &added, |_| {}).await;
    let row = fbtest_row(&inactive.data).await;
    assert_eq!((row["stateSource"].as_str(), row["state"].as_str()), (Some("server"), Some("inactive")), "{row}");
    assert_eq!(row["missing"], json!(["pkg.fbtest.token"]), "{row}");
    inactive.stop().await;
}

/// What a client of the listener on `port` reads until the end of the stream.
async fn greeting_on(port: u16) -> String {
    use tokio::io::AsyncReadExt as _;

    let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    let mut text = String::new();
    stream.read_to_string(&mut text).await.unwrap();
    text
}

/// The port of `fbtest.greet` that the session holds, or `None`.
fn greet_port(h: &Harness) -> Option<u16> {
    h.listeners.lock().unwrap().ports().get("fbtest.greet").copied()
}

/// A `dev` session with a token in an env file (mode 0600) and `listeners.bind` for `fbtest.greet` on a free port.
async fn dev_with_greet_bind(added: &[(&str, &str)], dir: &std::path::Path) -> Harness {
    use std::os::unix::fs::PermissionsExt as _;

    let env_file = dir.join("token.env");
    std::fs::write(&env_file, "FERROBASE_PKG_FBTEST_TOKEN=t1\n").unwrap();
    std::fs::set_permissions(&env_file, std::fs::Permissions::from_mode(0o600)).unwrap();
    Harness::start(&fixture(), added, |options| {
        options.settings.auth.env_file = Some(env_file.clone());
        options.settings.auth.set.push(("listeners.bind".to_string(), "fbtest.greet=127.0.0.1:0/plain".to_string()));
    })
    .await
}

/// Ruling 24: `dev` reads `listeners.bind` as `serve` does and binds the listener of an active package; the package serves
/// it. The twin: with no token the package is inactive and nothing is bound.
#[tokio::test]
async fn dev_binds_the_listener_of_an_active_package() {
    let dir = ferrobase_testlog::private_tempdir();
    let added = [("package.json", FBTEST_PACKAGE_JSON)];
    let active = dev_with_greet_bind(&added, dir.path()).await;
    let port = greet_port(&active).expect("the active package has its listener");
    assert!(port > 0);
    assert_eq!(greeting_on(port).await, "hello\r\n");
    active.stop().await;

    let inactive = Harness::start(&fixture(), &added, |options| {
        options.settings.auth.set.push(("listeners.bind".to_string(), "fbtest.greet=127.0.0.1:0/plain".to_string()));
    })
    .await;
    assert_eq!(greet_port(&inactive), None, "an inactive package binds nothing");
    inactive.stop().await;
}

/// A restart of the backend keeps the socket: the port stays, and the new package instance serves it. The log tells the
/// instances apart: the restart stops the old package and starts the new one, and the greeting of the same socket then
/// comes from the new instance.
#[tokio::test]
async fn dev_keeps_its_listener_across_a_backend_restart() {
    let capture = ferrobase_testlog::Capturing::start();
    let dir = ferrobase_testlog::private_tempdir();
    let v1 = hello_server("v1");
    let added = [("package.json", FBTEST_PACKAGE_JSON), ("packages/notes/server/index.ts", v1.as_str())];
    let mut h = dev_with_greet_bind(&added, dir.path()).await;
    let port = greet_port(&h).expect("the active package has its listener");
    assert_eq!(greeting_on(port).await, "hello\r\n");
    assert_eq!((capture.named("package_state").len(), capture.named("package_stopped").len()), (1, 0));

    h.send_one(h.write("packages/notes/server/index.ts", &hello_server("v2")));
    assert_eq!(backend_state(&mut h).await, BackendState::Restarted);
    assert_eq!(
        (capture.named("package_state").len(), capture.named("package_stopped").len()),
        (2, 1),
        "the old instance stopped and a new one started"
    );
    assert_eq!(greet_port(&h), Some(port), "the same binds keep the same socket");
    assert_eq!(greeting_on(port).await, "hello\r\n");
    h.stop().await;
}

/// The re-resolve of the package settings at a backend restart logs its warnings (a key of a package that is not
/// installed), and a change of the secret keys warns one time with its own code: a later batch with the same change does
/// not warn again.
#[tokio::test]
async fn dev_warns_at_a_restart_about_settings_and_new_secret_keys_once() {
    use std::os::unix::fs::PermissionsExt as _;

    let capture = ferrobase_testlog::Capturing::start();
    let (dir, app, data) = dev::copy_app(&fixture(), &[("package.json", FBTEST_PACKAGE_JSON)]);
    std::fs::create_dir_all(&data).unwrap();
    std::fs::set_permissions(&data, std::fs::Permissions::from_mode(0o700)).unwrap();
    let file = data.join("ferrobase.toml");
    std::fs::write(&file, "[pkg.nosuch]\nx = 1\n").unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
    let mut h = Harness::start_on(&app, &data, vec![dir], |_| {}).await;
    assert_eq!(capture.named("unknown_package_setting").len(), 1, "the start warns");

    h.send_one(h.write("packages/notes/server/index.ts", &hello_server("v2")));
    assert_eq!(backend_state(&mut h).await, BackendState::Restarted);
    assert_eq!(capture.named("unknown_package_setting").len(), 2, "the re-resolve warns again");
    assert!(capture.named("secret_keys_changed").is_empty());

    let manifest = "export default { name: 'crm', version: '1.0.0', description: 'Test package crm', peerVersions: { ferrobase: '*' }, secrets: { token: { description: 'A token' } } }\n";
    h.send_one(h.write("packages/crm/manifest.ts", manifest));
    assert_eq!(backend_state(&mut h).await, BackendState::Restarted);
    h.send_one(h.write("packages/notes/server/index.ts", &hello_server("v3")));
    assert_eq!(backend_state(&mut h).await, BackendState::Restarted);
    let warned = capture.named("secret_keys_changed");
    assert_eq!(warned.len(), 1, "one warning for one change: {warned:?}");
    assert_eq!(warned[0].field("code"), Some("secret_keys_changed"), "{:?}", warned[0]);
    h.stop().await;
}

/// The checks of the binds run when the session starts, before the database: a bind that names a listener that no
/// package declares stops the start.
#[tokio::test]
async fn dev_refuses_a_bad_bind_at_the_start() {
    let (_copy, app, data) = dev::copy_app(&fixture(), &[("package.json", FBTEST_PACKAGE_JSON)]);
    let mut options = Harness::options(&app, &data, 0);
    options.settings.auth.set.push(("listeners.bind".to_string(), "fbtest.nope=127.0.0.1:0/plain".to_string()));
    let (_sender, source) = ferrobase::dev::change::ChannelSource::new();
    let error = ferrobase::dev::session::DevSession::start(options, Box::new(source)).await.err().expect("the start fails");
    assert!(format!("{error:#}").contains("listener_unknown"), "{error:#}");
    assert!(!data.join("db/data.sqlite").exists(), "no database opened");
}

/// The bytes of the database file and of its WAL (an empty WAL and none are the same state).
fn database_bytes(data: &Path) -> (Vec<u8>, Option<Vec<u8>>) {
    let wal = std::fs::read(data.join("db/data.sqlite-wal")).ok().filter(|bytes| !bytes.is_empty());
    (std::fs::read(data.join("db/data.sqlite")).unwrap(), wal)
}

/// A data directory that an older Ferrobase made (its built-in package was named `core`) stops the start of `dev` with
/// `ledger_old_builtin_name` before the database opens: no byte of the database changes.
#[tokio::test]
async fn dev_refuses_an_old_data_directory_and_changes_nothing() {
    let (dir, app, data) = dev::copy_app(&fixture(), &[]);
    let dir = Harness::start_on(&app, &data, vec![dir], |_| {}).await.stop().await;
    let conn = ferrobase_data::connection::open(data.join("db/data.sqlite")).unwrap();
    conn.execute("UPDATE _migrations SET package = 'core' WHERE package = 'ferrobase'", []).unwrap();
    drop(conn);
    let before = database_bytes(&data);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let options = Harness::options(&app, &data, listener.local_addr().unwrap().port());
    let (_sender, source) = ferrobase::dev::change::ChannelSource::new();
    let error = ferrobase::dev::session::DevSession::start(options, Box::new(source)).await.err().expect("the start fails");
    drop(listener);
    assert!(format!("{error:#}").contains("ledger_old_builtin_name"), "{error:#}");
    assert!(database_bytes(&data) == before, "the refused start changed the database");
    drop(dir);
}

/// The packages `demo` and `extra` of the seed fixture, added to the copy of the dev fixture.
const SEEDED: [(&str, &str); 9] = [
    ("packages/demo/manifest.ts", include_str!("fixtures/seed/packages/demo/manifest.ts")),
    ("packages/demo/schema.ts", include_str!("fixtures/seed/packages/demo/schema.ts")),
    ("packages/demo/seed.ts", include_str!("fixtures/seed/packages/demo/seed.ts")),
    ("packages/demo/migrations/0001_init.sql", include_str!("fixtures/seed/packages/demo/migrations/0001_init.sql")),
    ("packages/demo/migrations/0002_dates.sql", include_str!("fixtures/seed/packages/demo/migrations/0002_dates.sql")),
    ("packages/demo/server/index.ts", include_str!("fixtures/seed/packages/demo/server/index.ts")),
    ("packages/demo/seed-assets/seed-titles.txt", include_str!("fixtures/seed/packages/demo/seed-assets/seed-titles.txt")),
    ("packages/extra/manifest.ts", include_str!("fixtures/seed/packages/extra/manifest.ts")),
    ("packages/extra/seed.ts", include_str!("fixtures/seed/packages/extra/seed.ts")),
];

/// N7: `dev --seed` on a new data directory restores the snapshot (the seeded user and its id are there); a second start on
/// the same directory, after a user was made, runs the seeds in place (the second run of the environment): the seeded user is
/// set back and the user of the person stays.
#[tokio::test]
async fn dev_seed_at_the_start() {
    use common::seed::{column, db_of, table};
    use ferrobase_data::seed::seed_user_id;

    let capture = ferrobase_testlog::Capturing::start();
    let (dir, app, data) = dev::copy_app(&fixture(), &SEEDED);
    let seeded = |options: &mut ferrobase::dev::session::SessionOptions| options.seed = Some(None);
    let first = Harness::start_on(&app, &data, vec![dir], seeded).await;
    let dirs = first.stop().await;
    let db = db_of(&data);
    let users = table(&db, "users");
    assert_eq!(column(&users, "email"), ["ann@example.test"]);
    assert_eq!(column(&users, "id"), [seed_user_id("ann@example.test")]);
    assert_eq!(capture.named("seed_snapshot_made").len(), 1, "the first start made the snapshot");
    assert!(capture.named("seed_none").is_empty());

    let made = common::auth_json(
        &data,
        &["create-user", "--email", "zed@example.test", "--role", "member", "--password-stdin"],
        "a long password of zed\n",
    );
    assert_eq!(made["ok"], true, "{made}");
    let before = capture.named("seed_done").len();
    let second = Harness::start_on(&app, &data, dirs, seeded).await;
    let _dirs = second.stop().await;
    let done = capture.named("seed_done");
    assert_eq!(done.len(), before + 1, "the second start ran the seeds in place");
    assert_eq!(done[before].field("run"), Some("2"), "{:?}", done[before]);
    assert_eq!(capture.named("seed_snapshot_made").len(), 1, "the second start made no snapshot");
    let emails = column(&table(&db, "users"), "email");
    assert!(emails.contains(&"zed@example.test".to_string()) && emails.contains(&"ann@example.test".to_string()), "{emails:?}");
}

/// Ruling 15: the in-place run of `dev --seed` takes the clock and the offset of its own start. The first start restores a
/// snapshot made at 2026-03-15 with offset 60; the second start, on the same directory, has a later day and another offset,
/// and its in-place run rewrites the dated rows of `n1`.
#[tokio::test]
async fn dev_seed_in_place_takes_the_clock_of_the_start() {
    use common::seed::{DUE_APRIL_2_MINUS_300, DUE_MARCH_15_PLUS_60, dates_of, db_of};

    let (dir, app, data) = dev::copy_app(&fixture(), &SEEDED);
    let clocked = |day: &'static str, offset: &'static str| {
        move |options: &mut ferrobase::dev::session::SessionOptions| {
            options.seed = Some(Some("test".to_string()));
            options.settings.auth.set.push(("seed.clock".to_string(), day.to_string()));
            options.settings.auth.set.push(("seed.utcOffsetMinutes".to_string(), offset.to_string()));
        }
    };
    let dirs = Harness::start_on(&app, &data, vec![dir], clocked("2026-03-15", "60")).await.stop().await;
    let db = db_of(&data);
    let (due, start, anchor, first) = dates_of(&db);
    assert_eq!((due, start.as_str(), anchor.as_str()), (DUE_MARCH_15_PLUS_60, "2025-12-01", "2026-03-15"), "the snapshot");

    let _dirs = Harness::start_on(&app, &data, dirs, clocked("2026-04-02", "-300")).await.stop().await;
    let (due, start, anchor, second) = dates_of(&db);
    // Three months before April 2026 is January 2026, day 1.
    assert_eq!((due, start.as_str(), anchor.as_str()), (DUE_APRIL_2_MINUS_300, "2026-01-01", "2026-04-02"), "the in-place run");
    assert!(second > first, "a new version: {first} then {second}");
}

/// Fix round 1, item 9: a seed that fails in the in-place run of `dev --seed` fails the start, and the backend stops: the
/// process holds the lock of the data directory no more. The test counts the holders in this process
/// (`BackendThreads::lock_holders`).
#[tokio::test]
async fn dev_stops_when_the_in_place_seed_fails() {
    use common::seed::{column, db_of, table};

    let (dir, app, data) = dev::copy_app(&fixture(), &SEEDED);
    let seeded = |options: &mut ferrobase::dev::session::SessionOptions| options.seed = Some(None);
    let _dirs = Harness::start_on(&app, &data, vec![dir], seeded).await.stop().await;
    std::fs::write(app.join("packages/extra/seed.ts"), "export default async () => { throw new Error('broken seed') }\n").unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut options = Harness::options(&app, &data, listener.local_addr().unwrap().port());
    options.seed = Some(None);
    let threads = options.threads.clone();
    let (_sender, source) = ferrobase::dev::change::ChannelSource::new();
    let error = ferrobase::dev::session::DevSession::start(options, Box::new(source)).await.err().expect("the start fails");
    drop(listener);
    assert!(format!("{error:#}").contains("broken seed"), "{error:#}");
    assert_eq!(threads.lock_holders(), 0, "the process holds the lock of the data directory after the failed start");
    assert_eq!(column(&table(&db_of(&data), "users"), "email"), ["ann@example.test"]);
}

/// Fix round 1, item 9: a restart of the backend does not seed again. The log has one snapshot, one restore and one seed run
/// after the start and after the restart.
#[tokio::test]
async fn a_dev_restart_does_not_seed_again() {
    let capture = ferrobase_testlog::Capturing::start();
    let (dir, app, data) = dev::copy_app(&fixture(), &SEEDED);
    let mut h = Harness::start_on(&app, &data, vec![dir], |options| options.seed = Some(None)).await;
    let counts = |capture: &ferrobase_testlog::Capturing| {
        (capture.named("seed_snapshot_made").len(), capture.named("seed_snapshot_restored").len(), capture.named("seed_done").len())
    };
    let before = counts(&capture);
    assert_eq!(before.0, 1);
    let source = std::fs::read_to_string(app.join("packages/demo/server/index.ts")).unwrap();
    h.send_one(h.write("packages/demo/server/index.ts", &format!("{source}\nhooks.before('demo/logs', 'create', () => {{}})\n")));
    assert_eq!(backend_state(&mut h).await, BackendState::Restarted);
    assert_eq!(counts(&capture), before, "the restart seeded nothing");
    h.stop().await;
}

// The client packages in dev (plan 4e, Task 13, rulings 16, 17, 41 and 42).

// The package is `shelf`: the fixture has a shell route `app/notes.tsx`, which a package `notes` that mounts routes would
// conflict with (ruling 6).
const NOTES_MANIFEST: &str = "export default { name: 'shelf', version: '1.0.0', description: 'Test package shelf', peerVersions: { ferrobase: '*' }, client: { routes: 'routes' } }\n";
const NOTES_NAV_MANIFEST: &str = "export default { name: 'shelf', version: '1.0.0', description: 'Test package shelf', peerVersions: { ferrobase: '*' }, client: { routes: 'routes', nav: { label: 'MARKER_NAV_LABEL', icon: 'notebook', order: 1 } } }\n";
const NOTES_ROUTE: &str = "export default function Notes() {\n    return <p>NOTES_ROUTE_ONE</p>\n}\n";
/// A shell page that reads `ferrobase:packages`, as a navigation bar does, and loads each lazy part.
const PACKAGES_PAGE: &str = "import { packages } from 'ferrobase:packages'\nexport default function Packages() {\n    return packages.map((p) => [p.name, p.nav, p.settings.map((s) => s.load()), p.help.map((h) => h.load())])\n}\n";
const HELP_A: &str = "---\ntitle: Topic A\nsummary: The first topic\n---\nHELP_BODY_ONE\n";

/// The fixture with the package `shelf` (a route and a help topic) and the page that reads the module.
fn client_added() -> Vec<(&'static str, &'static str)> {
    let mut added = ADDED.to_vec();
    added.extend([
        ("packages/shelf/manifest.ts", NOTES_MANIFEST),
        ("packages/shelf/routes/index.tsx", NOTES_ROUTE),
        ("packages/shelf/help/a.md", HELP_A),
        ("app/packages.tsx", PACKAGES_PAGE),
    ]);
    added
}

/// A session with Fast Refresh on the fixture of [`client_added`].
async fn start_with_client() -> Harness {
    web_only(Harness::start(&fixture(), &client_added(), |options| options.fast_refresh = true).await)
}

/// The lazy ids that a dev chunk names, as a page sees them: each string literal that ends with `?rolldown-lazy=1`, and
/// each token `@ext/<n>` (an id that a page may not see as it is).
fn lazy_ids_of(code: &str) -> Vec<String> {
    let mut ids = Vec::new();
    for (at, _) in code.match_indices("?rolldown-lazy=1\"") {
        let start = code[..at].rfind('"').map_or(0, |quote| quote + 1);
        ids.push(code[start..at + "?rolldown-lazy=1".len()].to_string());
    }
    for (at, _) in code.match_indices("\"@ext/") {
        let token: String = code[at + 1..].chars().take_while(|c| *c != '"').collect();
        ids.push(token);
    }
    ids.sort();
    ids.dedup();
    ids
}

/// What a new page reads of `ferrobase:packages`: the chunk of `app/packages.tsx` and each lazy part that it names (the
/// settings screens and the help texts).
async fn packages_text(h: &mut Harness) -> String {
    let (socket, ready) = h.socket().await;
    assert_eq!(ready["t"], "ready", "{ready}");
    let (status, chunk) = h.lazy("app/packages.tsx?rolldown-lazy=1", &socket.client).await;
    assert_eq!(status, 200, "{chunk}");
    let mut text = chunk.clone();
    let ids = lazy_ids_of(&chunk);
    assert!(!ids.is_empty(), "the chunk names no lazy part: {chunk}");
    for id in ids {
        let (status, part) = h.lazy(&id, &socket.client).await;
        assert_eq!(status, 200, "{id}: {part}");
        text.push_str(&part);
    }
    text
}

/// The `built` event of the next batch: its action, with a panic for any other event.
async fn next_action(h: &mut Harness) -> Action {
    built(h.event().await).2
}

/// D2: a new route file of a package that mounts routes is a Routes batch (a reload), and the entry has its key.
#[tokio::test]
async fn a_new_package_route_reloads_and_the_entry_has_it() {
    let mut h = start_with_client().await;
    let (_, entry) = h.get("/assets/entry.js").await;
    assert!(entry.contains("\"/app/shelf/index.tsx\"") && !entry.contains("\"/app/shelf/extra.tsx\""), "{entry}");
    h.send_one(h.write("packages/shelf/routes/extra.tsx", NOTES_ROUTE));
    assert_eq!(next_action(&mut h).await, Action::Reload);
    let (_, entry) = h.get("/assets/entry.js").await;
    assert!(entry.contains("\"/app/shelf/extra.tsx\""), "{entry}");
    h.send_one(h.remove("packages/shelf/routes/extra.tsx"));
    assert_eq!(next_action(&mut h).await, Action::Reload);
    let (_, entry) = h.get("/assets/entry.js").await;
    assert!(!entry.contains("\"/app/shelf/extra.tsx\""), "{entry}");
    h.stop().await;
}

/// Plan package-mounts: an edit of `ferrobase.packageRoutes` in the root `package.json` is the `config` class (a new
/// engine), and its full build has the route keys at the new mount.
#[tokio::test]
async fn a_change_of_package_routes_is_a_new_engine() {
    let mut h = start_with_client().await;
    let (_, entry) = h.get("/assets/entry.js").await;
    assert!(entry.contains("\"/app/shelf/index.tsx\""), "{entry}");
    let mut socket = page_on_home(&mut h).await;
    let package = h
        .read("package.json")
        .replace("\"type\": \"module\"", "\"type\": \"module\", \"ferrobase\": { \"packageRoutes\": { \"dir\": \"a/(app)\" } }");
    h.send_one(h.write("package.json", &package));
    assert_eq!(next_action(&mut h).await, Action::Reload);
    assert_eq!(socket.next().await["reason"], "config, routes or public");
    socket.close().await;
    let (_, entry) = h.get("/assets/entry.js").await;
    assert!(entry.contains("\"/app/a/(app)/shelf/index.tsx\"") && !entry.contains("\"/app/shelf/index.tsx\""), "{entry}");
    // The new engine has the number 2: its patches are under its own path.
    let mut socket = page_on_home(&mut h).await;
    h.send_one(h.write("app/Counter.tsx", &counter(&h, "SESSION_MOUNTS_TWO:")));
    assert_eq!(next_action(&mut h).await, Action::Refresh);
    let frame = socket.next().await;
    assert!(frame["js"]["url"].as_str().is_some_and(|url| url.starts_with("/__ferrobase/dev/payload/2/")), "{frame}");
    h.stop().await;
}

/// Spec 14.4.7: a change of the `exports` or of the `name` of a package's `package.json` is a full build (the files of
/// the imports by npm name can change); a change of another field is not.
#[tokio::test]
async fn a_change_of_exports_is_a_full_build() {
    let mut added = client_added();
    added.push(("packages/shelf/package.json", "{\"name\": \"@t/shelf\"}\n"));
    let mut h = web_only(Harness::start(&fixture(), &added, |options| options.fast_refresh = true).await);
    h.send_one(h.write("packages/shelf/package.json", "{\"name\": \"@t/shelf\", \"version\": \"1.0.0\"}\n"));
    assert_ne!(next_action(&mut h).await, Action::Reload, "a field that is not in the map");
    h.send_one(h.write(
        "packages/shelf/package.json",
        "{\"name\": \"@t/shelf\", \"version\": \"1.0.0\", \"exports\": {\"./ui/*\": \"./ui/*.tsx\"}}\n",
    ));
    assert_eq!(next_action(&mut h).await, Action::Reload, "a new exports key");
    h.send_one(h.write(
        "packages/shelf/package.json",
        "{\"name\": \"@t/shelf-two\", \"version\": \"1.0.0\", \"exports\": {\"./ui/*\": \"./ui/*.tsx\"}}\n",
    ));
    assert_eq!(next_action(&mut h).await, Action::Reload, "a new name");
    h.stop().await;
}

/// Q5 (B5): a manifest change that adds `client.nav` is one batch: the backend procedure reads the manifest before the
/// web task, so the full build of the same batch has the label in `ferrobase:packages`.
#[tokio::test]
async fn a_changed_nav_reaches_the_packages_module_in_one_batch() {
    let mut h = start_with_client().await;
    let before = packages_text(&mut h).await;
    assert!(!before.contains("MARKER_NAV_LABEL"), "{before}");
    h.send_one(h.write("packages/shelf/manifest.ts", NOTES_NAV_MANIFEST));
    assert_eq!(next_action(&mut h).await, Action::Reload);
    let after = packages_text(&mut h).await;
    assert!(after.contains("MARKER_NAV_LABEL"), "{after}");
    h.stop().await;
}

/// A shell page that reads `build` of `ferrobase:packages` as well as the packages.
const BUILD_PAGE: &str = "import { build, packages } from 'ferrobase:packages'\nexport default function Packages() {\n    return [build.app.commit, packages.map((p) => [p.name, p.settings.map((s) => s.load()), p.help.map((h) => h.load())])]\n}\n";

/// Plan G85, ruling 13: a load of the app that reads a new commit (here a new HEAD, and the same manifest written again
/// to start the load) is a Routes batch, and the new identity reaches `ferrobase:packages`.
#[tokio::test]
async fn a_new_commit_at_a_load_reaches_the_packages_module() {
    const OLD: &str = "1111111111111111111111111111111111111111";
    const NEW: &str = "2222222222222222222222222222222222222222";
    let old_ref = format!("{OLD}\n");
    let mut added = client_added();
    added.extend([("app/packages.tsx", BUILD_PAGE), (".git/HEAD", "ref: refs/heads/main\n"), (".git/refs/heads/main", old_ref.as_str())]);
    let mut h = web_only(Harness::start(&fixture(), &added, |options| options.fast_refresh = true).await);
    let before = packages_text(&mut h).await;
    assert!(before.contains(OLD) && !before.contains(NEW), "{before}");
    std::fs::write(h.path(".git/refs/heads/main"), format!("{NEW}\n")).unwrap();
    h.send_one(h.write("packages/shelf/manifest.ts", NOTES_MANIFEST));
    assert_eq!(next_action(&mut h).await, Action::Reload);
    let after = packages_text(&mut h).await;
    assert!(after.contains(NEW) && !after.contains(OLD), "{after}");
    h.stop().await;
}

/// D4: an edit of a help topic is a Routes batch, and the new body is in the help chunk. A new image that the topic links
/// is in the next build as an asset.
#[tokio::test]
async fn a_help_edit_rebuilds_the_module() {
    let mut h = start_with_client().await;
    assert!(packages_text(&mut h).await.contains("HELP_BODY_ONE"));
    h.send_one(h.write("packages/shelf/help/a.md", &HELP_A.replace("HELP_BODY_ONE", "HELP_BODY_TWO")));
    assert_eq!(next_action(&mut h).await, Action::Reload);
    let text = packages_text(&mut h).await;
    assert!(text.contains("HELP_BODY_TWO") && !text.contains("HELP_BODY_ONE"), "{text}");
    // The image and the link in one batch: the topic names a file that exists.
    let image = h.path("packages/shelf/help/images/pixel.png");
    std::fs::create_dir_all(image.parent().unwrap()).unwrap();
    std::fs::copy(repo().join("e2e-native/fixture/assets/pixel.png"), &image).unwrap();
    let linked = HELP_A.replace("HELP_BODY_ONE", "HELP_BODY_THREE ![a pixel](images/pixel.png)");
    h.send(vec![vec![
        ferrobase::dev::change::FileChange { path: image, kind: ferrobase::dev::change::ChangeKind::Create },
        h.write("packages/shelf/help/a.md", &linked),
    ]]);
    assert_eq!(next_action(&mut h).await, Action::Reload);
    let text = packages_text(&mut h).await;
    assert!(text.contains("HELP_BODY_THREE"), "{text}");
    // The markdown source names `images/pixel.png`; the asset is what the build emits for the file.
    let asset = text.split('"').find(|part| part.contains("/assets/pixel")).unwrap_or_else(|| panic!("no asset URL in {text}"));
    let (status, _) = h.get(asset).await;
    assert_eq!(status, 200, "{asset}");
    h.stop().await;
}

// Client slots in dev (plan 2026-12-22 client-slots, G32, Task 6).

/// `shelf` declares the slot `shelf.cards` and gives it the entries `{entries}` (a JS value).
fn slots_manifest(entries: &str) -> String {
    format!(
        "export default {{ name: 'shelf', version: '1.0.0', description: 'Test package shelf', peerVersions: {{ ferrobase: '*' }}, client: {{ routes: 'routes', slotTypes: {{ cards: 'slots/types#Card' }}, slots: {{ 'shelf.cards': {entries} }} }} }}\n"
    )
}

/// A slot entry whose text is `marker`.
fn slot_entry(marker: &str) -> String {
    format!("export default function Card() {{\n    return <p>{marker}</p>\n}}\n")
}

/// A shell page that reads the slot `shelf.cards` and loads each entry.
const SLOTS_PAGE: &str = "import { slot } from 'ferrobase:packages'\nexport default function Slots() {\n    return slot('shelf.cards').map((e) => e.load())\n}\n";

/// A session with Fast Refresh on the fixture of [`client_added`], where `shelf` gives the entry `slots/one` to its slot
/// `shelf.cards`, has the file `slots/two` that no slot names, and `app/packages.tsx` reads the slot.
async fn start_with_slots() -> Harness {
    let manifest = slots_manifest("'slots/one'");
    let (one, two) = (slot_entry("SLOT_ONE"), slot_entry("SLOT_TWO"));
    let mut added: Vec<(&str, &str)> =
        client_added().into_iter().filter(|(path, _)| !matches!(*path, "packages/shelf/manifest.ts" | "app/packages.tsx")).collect();
    added.extend([
        ("packages/shelf/manifest.ts", manifest.as_str()),
        ("packages/shelf/slots/types.ts", "export type Card = () => unknown\n"),
        ("packages/shelf/slots/one.tsx", one.as_str()),
        ("packages/shelf/slots/two.tsx", two.as_str()),
        ("app/packages.tsx", SLOTS_PAGE),
    ]);
    web_only(Harness::start(&fixture(), &added, |options| options.fast_refresh = true).await)
}

/// Spec 14.5: an edit of a slot entry file is a Fast Refresh (no full build), and a new page reads the new text.
#[tokio::test]
async fn a_slot_entry_edit_is_a_fast_refresh() {
    let mut h = start_with_slots().await;
    let before = packages_text(&mut h).await;
    assert!(before.contains("SLOT_ONE") && !before.contains("SLOT_TWO"), "{before}");
    h.send_one(h.write("packages/shelf/slots/one.tsx", &slot_entry("SLOT_ONE_CHANGED")));
    let (_, changed, action, _) = built(h.event().await);
    assert_eq!((changed.as_slice(), action), (&["packages/shelf/slots/one.tsx".to_string()][..], Action::Refresh));
    let after = packages_text(&mut h).await;
    assert!(after.contains("SLOT_ONE_CHANGED"), "{after}");
    h.stop().await;
}

/// Spec 14.5: a manifest change of `client.slots` is a full build, and the slot has the new list. A manifest that names an
/// entry file before it exists fails with `slot_entry_missing`; the file that comes then is a full build that resolves it.
#[tokio::test]
async fn a_slots_change_rebuilds_and_a_new_entry_file_resolves() {
    let mut h = start_with_slots().await;
    h.send_one(h.write("packages/shelf/manifest.ts", &slots_manifest("['slots/one', 'slots/two']")));
    assert_eq!(next_action(&mut h).await, Action::Reload);
    let text = packages_text(&mut h).await;
    assert!(text.contains("SLOT_ONE") && text.contains("SLOT_TWO"), "{text}");

    h.send_one(h.write("packages/shelf/manifest.ts", &slots_manifest("['slots/one', 'slots/three']")));
    let codes: std::collections::BTreeSet<String> =
        failed(h.event().await).iter().map(|error| error["code"].as_str().unwrap_or_default().to_string()).collect();
    assert_eq!(codes, std::collections::BTreeSet::from(["slot_entry_missing".to_string()]));
    h.send_one(h.write("packages/shelf/slots/three.tsx", &slot_entry("SLOT_THREE")));
    assert_eq!(next_action(&mut h).await, Action::Reload);
    let text = packages_text(&mut h).await;
    assert!(text.contains("SLOT_ONE") && text.contains("SLOT_THREE") && !text.contains("SLOT_TWO"), "{text}");
    h.stop().await;
}

/// The app's React in `dir/node_modules`: a package in a directory of its own has no `node_modules` above it, and React
/// Compiler wants the one copy of React that the app has (a package makes `react` a peer dependency and installs it).
fn give_react(dir: &Path) {
    std::fs::create_dir_all(dir.join("node_modules")).unwrap();
    let react = repo().join("example/node_modules/react").canonicalize().unwrap();
    std::os::unix::fs::symlink(react, dir.join("node_modules/react")).unwrap();
}

/// The package `shelf` of a copy of the fixture moved to a sibling directory, and `packages/shelf` a link to it.
fn link_shelf(app: &Path) -> tempfile::TempDir {
    let sibling = ferrobase_testlog::private_tempdir();
    std::fs::rename(app.join("packages/shelf"), sibling.path().join("shelf")).unwrap();
    give_react(&sibling.path().join("shelf"));
    std::os::unix::fs::symlink(sibling.path().join("shelf"), app.join("packages/shelf")).unwrap();
    sibling
}

/// D6: a package that is a link to a sibling directory, watched from the start: an edit of its route file reaches the
/// page as an update whose patch has the new text.
#[tokio::test]
async fn a_linked_package_route_reaches_the_page() {
    let (dir, app, data) = dev::copy_app(&fixture(), &client_added());
    let sibling = link_shelf(&app);
    let real = sibling.path().canonicalize().unwrap().join("shelf");
    let mut h = web_only(Harness::start_on(&app, &data, vec![dir, sibling], |options| options.fast_refresh = true).await);
    let (mut socket, ready) = h.socket().await;
    assert_eq!(ready["t"], "ready", "{ready}");
    h.visit(&mut socket, "packages/shelf/routes/index.tsx").await;
    std::fs::write(real.join("routes/index.tsx"), NOTES_ROUTE.replace("NOTES_ROUTE_ONE", "NOTES_ROUTE_CHANGED")).unwrap();
    h.send_one(ferrobase::dev::change::FileChange {
        path: real.join("routes/index.tsx"),
        kind: ferrobase::dev::change::ChangeKind::Update,
    });
    let (_, changed, action, _) = built(h.event().await);
    assert_eq!((changed.as_slice(), action), (&["packages/shelf/routes/index.tsx".to_string()][..], Action::Refresh));
    let frame = socket.next().await;
    let (url, _) = patch_url(&frame, 1);
    let (status, code) = h.get(&url).await;
    assert_eq!(status, 200, "{code}");
    assert!(code.contains("NOTES_ROUTE_CHANGED"), "{code}");
    h.stop().await;
}

/// The files of a package `extra` that mounts routes, in a sibling directory.
fn write_extra(sibling: &Path) {
    let manifest = "export default { name: 'extra', version: '1.0.0', description: 'A linked package', peerVersions: { ferrobase: '*' }, client: { routes: 'routes' } }\n";
    std::fs::write(sibling.join("manifest.ts"), manifest).unwrap();
    give_react(sibling);
    std::fs::create_dir_all(sibling.join("routes")).unwrap();
    std::fs::write(sibling.join("routes/index.tsx"), NOTES_ROUTE.replace("NOTES_ROUTE_ONE", "EXTRA_ROUTE_ONE")).unwrap();
}

/// D7 (ruling 17, the controller's ruling): a package that is linked while dev runs is picked up with no restart. The
/// session asks the watcher for its directory, writes one `info` line, and makes a Routes batch: the entry has the route,
/// and an edit in the new root has the classes of a package. Removing the link drops the root and the mount. A second
/// batch with the same set writes no second line.
#[tokio::test]
async fn a_package_linked_during_the_session_is_picked_up() {
    use dev::WatchCall;
    use ferrobase::dev::change::{ChangeKind, FileChange};

    let capture = ferrobase_testlog::Capturing::start();
    let mut h = start_with_client().await;
    let sibling = ferrobase_testlog::private_tempdir();
    write_extra(sibling.path());
    let real = sibling.path().canonicalize().unwrap();
    assert_eq!(h.watch.take(), [], "the start of this app has no root to add");

    std::os::unix::fs::symlink(&real, h.path("packages/extra")).unwrap();
    h.send_one(FileChange { path: h.path("packages/extra"), kind: ChangeKind::Create });
    assert_eq!(next_action(&mut h).await, Action::Reload);
    assert_eq!(h.watch.take(), [WatchCall::Add(real.clone())]);
    let lines = capture.named("linked_packages_changed");
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(lines[0].field("added").is_some_and(|added| added.contains(real.to_str().unwrap())), "{:?}", lines[0]);
    assert_eq!(lines[0].field("removed"), Some(""), "{:?}", lines[0]);
    let (_, entry) = h.get("/assets/entry.js").await;
    assert!(entry.contains("\"/app/extra/index.tsx\""), "{entry}");

    // A second batch with the same set: a change of `package.json` runs the re-scan again.
    let package = h.read("package.json");
    h.send_one(h.write("package.json", &format!("{package}\n")));
    next_action(&mut h).await;
    assert_eq!(h.watch.take(), [], "the same set asks the watcher for nothing");
    assert_eq!(capture.named("linked_packages_changed").len(), 1, "the same set writes no second line");

    // An edit in the new root has the classes of a package: the page gets an update with the new text.
    let (mut socket, ready) = h.socket().await;
    assert_eq!(ready["t"], "ready", "{ready}");
    h.visit(&mut socket, "packages/extra/routes/index.tsx").await;
    std::fs::write(real.join("routes/index.tsx"), NOTES_ROUTE.replace("NOTES_ROUTE_ONE", "EXTRA_ROUTE_CHANGED")).unwrap();
    h.send_one(FileChange { path: real.join("routes/index.tsx"), kind: ChangeKind::Update });
    let (_, changed, _, _) = built(h.event().await);
    assert_eq!(changed, ["packages/extra/routes/index.tsx"]);
    let frame = socket.next().await;
    let (url, _) = patch_url(&frame, 2);
    let (status, code) = h.get(&url).await;
    assert_eq!(status, 200, "{code}");
    assert!(code.contains("EXTRA_ROUTE_CHANGED"), "{code}");

    std::fs::remove_file(h.path("packages/extra")).unwrap();
    h.send_one(FileChange { path: h.path("packages/extra"), kind: ChangeKind::Delete });
    assert_eq!(next_action(&mut h).await, Action::Reload);
    assert_eq!(h.watch.take(), [WatchCall::Remove(real.clone())]);
    let (_, entry) = h.get("/assets/entry.js").await;
    assert!(!entry.contains("/app/extra/"), "{entry}");
    let lines = capture.named("linked_packages_changed");
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert_eq!(lines[1].field("added"), Some(""), "{:?}", lines[1]);
    assert!(lines[1].field("removed").is_some_and(|removed| removed.contains(real.to_str().unwrap())), "{:?}", lines[1]);
    h.stop().await;
}

/// A directory that the watcher cannot watch is a batch error of the kind `backend` that names it, and the next batch
/// tries again.
#[tokio::test]
async fn a_root_that_cannot_be_watched_is_a_backend_error_and_the_next_batch_tries_again() {
    use dev::WatchCall;
    use ferrobase::dev::change::{ChangeKind, FileChange};

    let mut h = start_with_client().await;
    let sibling = ferrobase_testlog::private_tempdir();
    write_extra(sibling.path());
    let real = sibling.path().canonicalize().unwrap();
    h.watch.fail_add(&real, true);
    std::os::unix::fs::symlink(&real, h.path("packages/extra")).unwrap();
    h.send_one(FileChange { path: h.path("packages/extra"), kind: ChangeKind::Create });
    h.web_only = false;
    let message = loop {
        if let Event::Backend { state: BackendState::Failed, message, .. } = h.event().await {
            break message.unwrap_or_default();
        }
    };
    h.web_only = true;
    assert!(message.contains(real.to_str().unwrap()), "{message}");
    assert_eq!(h.watch.take(), [WatchCall::Add(real.clone())]);
    h.watch.fail_add(&real, false);
    // A plain file change is no re-scan batch, and it still tries the directory again.
    let env = h.read("lib/env.ts");
    h.send_one(h.write("lib/env.ts", &format!("{env}\n")));
    next_action(&mut h).await;
    assert_eq!(h.watch.take(), [WatchCall::Add(real)], "the next batch tries the directory again");
    h.stop().await;
}

/// The companion `@ferrobase/fbclient-client`, copied from its fixture into `to`.
fn copy_companion(to: &Path) {
    fn copy(from: &Path, to: &Path) {
        std::fs::create_dir_all(to).unwrap();
        for entry in std::fs::read_dir(from).unwrap() {
            let entry = entry.unwrap();
            if entry.path().is_dir() {
                copy(&entry.path(), &to.join(entry.file_name()));
            } else {
                std::fs::copy(entry.path(), to.join(entry.file_name())).unwrap();
            }
        }
    }
    copy(&repo().join("crates/ferrobase/tests/fixtures/fbclient-client"), to);
    give_react(to);
}

const FBCLIENT_PACKAGE_JSON: &str =
    r#"{ "name": "fixture-dev", "private": true, "version": "0.0.0", "type": "module", "ferrobase": { "packages": ["fbclient"] } }"#;

/// A session whose app has a `node_modules/@ferrobase` of its own (the copy links the example's, which a test must not
/// write into), `fbclient` in the package set, a copy of its companion in `node_modules` (a store: no root, so the session
/// starts with the package set that has `fbclient` and no watched companion), and a sibling directory with the companion
/// that a test links in place of the copy.
async fn start_with_companion() -> (Harness, PathBuf, PathBuf) {
    let (dir, app, data) = dev::copy_app(&fixture(), &client_added());
    let scope = app.join("node_modules/@ferrobase");
    let example_scope = scope.canonicalize().unwrap();
    std::fs::remove_file(&scope).unwrap();
    std::fs::create_dir(&scope).unwrap();
    for entry in std::fs::read_dir(example_scope).unwrap() {
        let entry = entry.unwrap();
        std::os::unix::fs::symlink(entry.path(), scope.join(entry.file_name())).unwrap();
    }
    let sibling = ferrobase_testlog::private_tempdir();
    copy_companion(sibling.path());
    let real = sibling.path().canonicalize().unwrap();
    let link = app.join("node_modules/@ferrobase/fbclient-client");
    copy_companion(&link);
    std::fs::write(app.join("package.json"), FBCLIENT_PACKAGE_JSON).unwrap();
    let h = web_only(Harness::start_on(&app, &data, vec![dir, sibling], |options| options.fast_refresh = true).await);
    let link = h.path("node_modules/@ferrobase/fbclient-client");
    assert_eq!(h.watch.take(), [], "a companion in a store is no root");
    (h, link, real)
}

/// D8 and its twin (ruling 42: nothing under `node_modules` is watched): a link that a person makes by hand in
/// `node_modules` gives no event, so a change of `package.json` is what makes the session look again. With no such change
/// the watcher is not asked for the directory; with it, the directory is added, and an edit of the route file of the
/// companion reaches the page.
#[tokio::test]
async fn a_linked_companion_is_picked_up() {
    use dev::WatchCall;
    use ferrobase::dev::change::{ChangeKind, FileChange};

    let (mut h, link, real) = start_with_companion().await;
    // The person replaces the copy by a link: no event, as nothing under `node_modules` is watched.
    std::fs::remove_dir_all(&link).unwrap();
    std::os::unix::fs::symlink(&real, &link).unwrap();
    // The twin: `fbclient` is in the package set, so a session that looked again at each batch would add the root now.
    let env = h.read("lib/env.ts");
    h.send_one(h.write("lib/env.ts", &format!("{env}\n")));
    next_action(&mut h).await;
    assert_eq!(h.watch.take(), [], "a link with no change of package.json is not picked up");

    h.send_one(h.write("package.json", &format!("{FBCLIENT_PACKAGE_JSON}\n")));
    next_action(&mut h).await;
    assert_eq!(h.watch.take(), [WatchCall::Add(real.clone())]);
    let (_, entry) = h.get("/assets/entry.js").await;
    assert!(entry.contains("\"/app/fbclient/index.tsx\""), "{entry}");

    let (mut socket, ready) = h.socket().await;
    assert_eq!(ready["t"], "ready", "{ready}");
    h.visit(&mut socket, "node_modules/@ferrobase/fbclient-client/routes/index.tsx").await;
    std::fs::write(real.join("routes/index.tsx"), "export default function FbclientIndex() {\n    return 'MARKER_FBCLIENT_CHANGED'\n}\n")
        .unwrap();
    h.send_one(FileChange { path: real.join("routes/index.tsx"), kind: ChangeKind::Update });
    let (_, changed, _, _) = built(h.event().await);
    assert_eq!(changed, ["node_modules/@ferrobase/fbclient-client/routes/index.tsx"]);
    let frame = socket.next().await;
    let (url, _) = patch_url(&frame, 2);
    let (status, code) = h.get(&url).await;
    assert_eq!(status, 200, "{code}");
    assert!(code.contains("MARKER_FBCLIENT_CHANGED"), "{code}");
    h.stop().await;
}

/// Task 8, fix round 1, item 9, and item C of the Task 5 review of plan test-e2e: `dev` has none of the control routes of
/// test-server (product build: `control_paths` and `RESET_PATH`; `/_test/session` mints a session for any email). For each
/// of them, a `GET` and a `POST` with the headers of a control call get the status of a path that does not exist, never 401
/// or 403, and no answer has the error code `forbidden` of the control guard. The baseline is an unknown path below
/// `/_test/`, and it must get the status of an unknown path outside `/_test/` too, so a router that caught all of `/_test/`
/// could not set the baseline. The routes of the feature `test-support` (`/_test/convert*`, `/_test/log/*`, `/_test/live`)
/// are not control routes and are left out.
#[tokio::test]
async fn dev_has_no_test_session_route() {
    let h = start().await;
    let head = |method: &str, path: &str| {
        format!(
            "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nContent-Type: application/json\r\n\
             x-ferrobase-control: fbc_probe\r\nContent-Length: 0",
            h.port
        )
    };
    let unknown = "/_test/no-such-route-7f3a";
    let outside = "/no-such-route-7f3a";
    for method in ["GET", "POST"] {
        let (wanted, unknown_text) = h.raw_text(&head(method, unknown)).await;
        assert!(!matches!(wanted, 401 | 403), "{method} {unknown}: {unknown_text}");
        let (plain, outside_text) = h.raw_text(&head(method, outside)).await;
        assert_eq!(wanted, plain, "{method}: {unknown} answers as {outside}: {unknown_text}\n{outside_text}");
        let paths = ferrobase::test_server::control_paths().into_iter().chain([ferrobase::test_server::RESET_PATH]);
        for path in paths {
            let (status, text) = h.raw_text(&head(method, path)).await;
            assert_eq!(status, wanted, "{method} {path}: {text}");
            assert!(!matches!(status, 401 | 403), "{method} {path}: {text}");
            assert!(!text.contains("forbidden"), "{method} {path}: {text}");
        }
    }
    h.stop().await;
}

/// `Counter.tsx` of the fixture with the import `import { <name> } from '<specifier>'` and an export that uses it.
fn counter_importing(h: &Harness, name: &str, specifier: &str) -> String {
    let text = counter(h, "count:");
    format!("import {{ {name} }} from '{specifier}'\n{text}export const usesImport = () => {name}\n")
}

/// The next `update` frame of `socket` (the frames before it are skipped) and the text of its `js` part.
async fn next_patch(h: &Harness, socket: &mut DevSocket, engine: u64) -> (Value, String) {
    let (frame, _) = socket.next_of("update").await;
    let (url, _) = patch_url(&frame, engine);
    let (status, code) = h.get(&url).await;
    assert_eq!(status, 200, "{code}");
    (frame, code)
}

/// Plan nb-g40, Task 5 (R1): a file that no module uses and no failed import asks for is no work of the web engine: the
/// batch is `built` with no action and no frame. A failed import is still repaired by the new file that it names (that
/// half is a guard of R1 against a filter of the modules only).
#[tokio::test]
async fn a_file_that_no_module_uses_gives_no_build_and_a_new_file_for_a_failed_import_builds() {
    let mut h = start().await;
    let mut socket = page_on_home(&mut h).await;
    h.send_one(h.write("native-lab/notes.md", "# note\n\nplain text\n"));
    let (_, changed, action, _) = built(h.event().await);
    assert_eq!((changed.as_slice(), action), (&["native-lab/notes.md".to_string()][..], Action::None));
    h.send_one(h.write("app/Counter.tsx", &counter(&h, "SESSION_AFTER_NOTES:")));
    let (_, _, action, _) = built(h.event().await);
    assert_eq!(action, Action::Refresh);
    let frame = socket.next().await;
    assert_eq!(frame["js"]["changedIds"], json!(["app/Counter.tsx"]), "the notes batch sent a frame: {frame}");
    h.send_one(h.write("app/Counter.tsx", &counter_importing(&h, "freshValue", "../lib/fresh-value")));
    let errors = failed(h.event().await);
    assert!(errors.iter().any(|e| e["code"] == "unresolved_import"), "{errors:#?}");
    h.send_one(h.write("lib/fresh-value.ts", "export const freshValue = 'MARKER_FRESH_VALUE'\n"));
    built(h.event().await);
    // A batch with no work is `built` too: the repair must reach the page.
    let (_, code) = next_patch(&h, &mut socket, 1).await;
    assert!(code.contains("MARKER_FRESH_VALUE"), "{code}");
    h.stop().await;
}

/// Plan nb-g40, Task 5 (R4): a directory moved in is one `Create` of the directory. The session gives the engine the
/// file below it that the failed import would read, not the directory, and the repair reaches the page.
#[tokio::test]
async fn a_new_directory_repairs_a_failed_import_below_it() {
    use ferrobase::dev::change::{ChangeKind, FileChange};

    let mut h = start().await;
    let mut socket = page_on_home(&mut h).await;
    h.send_one(h.write("app/Counter.tsx", &counter_importing(&h, "freshValue", "../lib/fresh-value")));
    let errors = failed(h.event().await);
    assert!(errors.iter().any(|e| e["code"] == "unresolved_import"), "{errors:#?}");
    std::fs::create_dir_all(h.path("lib/fresh-value")).unwrap();
    std::fs::write(h.path("lib/fresh-value/index.ts"), "export const freshValue = 'MARKER_FRESH_DIR'\n").unwrap();
    h.send_one(FileChange { path: h.path("lib/fresh-value"), kind: ChangeKind::Create });
    built(h.event().await);
    let (frame, code) = next_patch(&h, &mut socket, 1).await;
    let ids = frame["js"]["changedIds"].as_array().unwrap_or_else(|| panic!("{frame}"));
    assert!(ids.iter().any(|id| id == "app/Counter.tsx" || id == "lib/fresh-value/index.ts"), "{frame}");
    assert!(code.contains("MARKER_FRESH_DIR"), "{code}");
    h.stop().await;
}

/// Plan nb-g40, final fix wave (R1): a new module with a syntax error enters the graph in a failed task; the fix of
/// that file is a change of a module of the engine, so the session does not drop it, and the repair reaches the page.
/// A guard against a Rolldown upgrade that records a module only after its parse.
#[tokio::test]
async fn a_new_module_with_a_syntax_error_then_its_fix_builds() {
    let mut h = start().await;
    let mut socket = page_on_home(&mut h).await;
    let broken = h.write("lib/broken.ts", "export const broken = (\n");
    let importer = h.write("app/Counter.tsx", &counter_importing(&h, "broken", "../lib/broken"));
    h.send(vec![vec![broken, importer]]);
    let errors = failed(h.event().await);
    assert!(!errors.is_empty(), "the syntax error gave no error");
    h.send_one(h.write("lib/broken.ts", "export const broken = 'MARKER_BROKEN_FIXED'\n"));
    built(h.event().await);
    let (_, code) = next_patch(&h, &mut socket, 1).await;
    assert!(code.contains("MARKER_BROKEN_FIXED"), "{code}");
    h.stop().await;
}

/// Plan nb-g40, Task 5 (R10 at the session level): the session drops a `Create` of `lib/widget.ts` (no module uses it,
/// no failed import asks for it), and the next edit of an importer of `lib/widget/` takes the file, as production does.
#[tokio::test]
async fn a_dropped_create_of_a_shadowing_file_then_an_importer_edit_takes_the_file() {
    let mut h = start().await;
    let mut socket = page_on_home(&mut h).await;
    let widget = h.write("lib/widget/index.ts", "export const w = 'MARKER_DIR'\n");
    let importer = h.write("app/Counter.tsx", &counter_importing(&h, "w", "../lib/widget"));
    h.send(vec![vec![widget, importer]]);
    built(h.event().await);
    let (_, code) = next_patch(&h, &mut socket, 1).await;
    assert!(code.contains("MARKER_DIR"), "{code}");
    h.send_one(h.write("lib/widget.ts", "export const w = 'MARKER_FILE'\n"));
    let (_, _, action, _) = built(h.event().await);
    assert_eq!(action, Action::None);
    let edited = counter_importing(&h, "w", "../lib/widget").replace("count:", "SESSION_WIDGET_EDITED:");
    h.send_one(h.write("app/Counter.tsx", &edited));
    built(h.event().await);
    let (_, code) = next_patch(&h, &mut socket, 1).await;
    assert!(code.contains("MARKER_FILE"), "the importer edit kept the cached directory: {code}");
    h.stop().await;
}

/// Plan nb-g40, Task 5 (R2 roots): a failed import of a bare subpath of a package that is no install (a directory of
/// the app, linked as `node_modules/@x/linked`) is repaired by a new file below the package root.
#[tokio::test]
async fn a_new_file_in_a_linked_package_repairs_a_bare_subpath_import() {
    let (dir, app, data) = dev::copy_app(&fixture(), &ADDED);
    std::fs::create_dir_all(app.join("linked-x/sub")).unwrap();
    std::fs::write(app.join("linked-x/package.json"), "{ \"name\": \"@x/linked\", \"version\": \"0.0.0\" }\n").unwrap();
    std::fs::write(app.join("linked-x/sub/old.ts"), "export const old = 1\n").unwrap();
    std::fs::create_dir_all(app.join("node_modules/@x")).unwrap();
    std::os::unix::fs::symlink(app.join("linked-x"), app.join("node_modules/@x/linked")).unwrap();
    let mut h = web_only(Harness::start_on(&app, &data, vec![dir], |options| options.fast_refresh = true).await);
    let mut socket = page_on_home(&mut h).await;
    h.send_one(h.write("app/Counter.tsx", &counter_importing(&h, "fresh", "@x/linked/sub/new")));
    let errors = failed(h.event().await);
    assert!(errors.iter().any(|e| e["code"] == "unresolved_import"), "{errors:#?}");
    h.send_one(h.write("linked-x/sub/new.ts", "export const fresh = 'MARKER_LINKED_NEW'\n"));
    built(h.event().await);
    // A batch with no work is `built` too: the repair must reach the page.
    let (_, code) = next_patch(&h, &mut socket, 1).await;
    assert!(code.contains("MARKER_LINKED_NEW"), "{code}");
    h.stop().await;
}

/// Plan nb-g40, Task 5 (R2 roots): a failed `#imports` import is repaired by the new file that the `imports` entry of
/// the app's `package.json` names.
#[tokio::test]
async fn a_new_file_repairs_a_hash_import() {
    let manifest =
        r##"{ "name": "fixture-dev", "private": true, "version": "0.0.0", "type": "module", "imports": { "#x/*": "./lib/x/*.ts" } }"##;
    let mut added = ADDED.to_vec();
    added.push(("package.json", manifest));
    let mut h = web_only(Harness::start(&fixture(), &added, |options| options.fast_refresh = true).await);
    let mut socket = page_on_home(&mut h).await;
    h.send_one(h.write("app/Counter.tsx", &counter_importing(&h, "fresh", "#x/fresh")));
    let errors = failed(h.event().await);
    assert!(errors.iter().any(|e| e["code"] == "unresolved_import"), "{errors:#?}");
    h.send_one(h.write("lib/x/fresh.ts", "export const fresh = 'MARKER_HASH_NEW'\n"));
    built(h.event().await);
    // A batch with no work is `built` too: the repair must reach the page.
    let (_, code) = next_patch(&h, &mut socket, 1).await;
    assert!(code.contains("MARKER_HASH_NEW"), "{code}");
    h.stop().await;
}
