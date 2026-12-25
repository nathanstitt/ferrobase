//! The frame policy of a page document in `ferrobase serve` (plan G11, Task 5): a package function of
//! `pages.frameAncestors` gives the `frame-ancestors` sources of the SPA document of a page whose path matches its
//! pattern. Each other answer keeps its headers, each other directive of the policy stays byte-equal, and each failure
//! gives `frame-ancestors 'none'` and `X-Frame-Options: DENY`.
//!
//! The app is a copy of the example with a package `forms`: its table `forms/forms` holds a token and its list of
//! origins, which the test writes through a public route (no form of the app writes them).
use crate::common;
use crate::server_code::package_server;
use crate::static_files::{manifest_of, navigate};

use std::io::{BufRead, BufReader, Read};
use std::process::Stdio;
use std::sync::mpsc;

use common::raw_http::{Reply, request, request_with_body};
use common::{Server, example_copy, exit_output, ferrobase};
use ferrobase_sync::test_support::HANG_GUARD;

/// The imports of the server code of `forms`, and the fixed answers of some tokens.
const FORMS_IMPORTS: &str = r#"import { pages, routes } from 'ferrobase:server'
import { eq } from '@ferrobase/client/filter'
import { fields } from './ferrobase-fields'
const form = fields['forms/forms']
const fixed: Record<string, unknown> = {
    shape: { origins: [] }, wildcard: ['https://*.a.example'], path: ['https://a.example/path'], script: ['javascript:x'],
    crlf: ['https://a.example\r\nX-Evil: 1'], mixed: ['HTTPS://A.Example', 'https://a.example/'],
}
"#;

/// The frame function of the form pages.
const FORMS_FRAME: &str = r#"pages.frameAncestors('/p/forms/:token', async ({ params }, ctx) => {
    if (params.token === 'throw') throw new Error('boom')
    if (params.token in fixed) return fixed[params.token] as string[]
    const rows = await ctx.admin.db.find('forms/forms', { where: eq(form.token, params.token) })
    if (rows.length === 0) return 'any'
    return rows[0].origins === null ? 'any' : JSON.parse(rows[0].origins)
})
"#;

/// The route that writes a form, or changes its list.
const FORMS_ROUTES: &str = r#"// The test writes a form, or changes its list (no form of the app writes them).
routes.post('/forms', async (request, ctx) => {
    const { token, origins } = await request.json()
    const rows = await ctx.admin.db.find('forms/forms', { where: eq(form.token, token) })
    const value = origins === null ? null : JSON.stringify(origins)
    if (rows.length === 0) await ctx.admin.db.create('forms/forms', { token, origins: value })
    else await ctx.admin.db.update('forms/forms', rows[0].id, { origins: value })
    return Response.json({ token })
}, { public: true })
"#;

const FORMS_SCHEMA: &str = "import { and, collection, defineSchema, text } from '@ferrobase/client/schema'\n\nexport default defineSchema({\n    forms: collection({ fields: { token: text(), origins: text() }, rules: { read: () => and(), create: () => and(), update: () => and() } }),\n})\n";

/// The frame function of the package `notes` of the example (e2e/frames.spec.ts): one line of its server code.
const EXAMPLE_FRAME: &str =
    "pages.frameAncestors('/p/forms/:token', async ({ params }) => (await kv.get<'any' | string[]>(`embed:${params.token}`)) ?? 'none')\n";

/// Takes the frame function of `notes` out of the copy `app` of the example: the package `forms` registers the same
/// pattern, and two patterns of one shape refuse the load (`frame_conflict`). The line must be there, so that a change
/// of the example shows here and does not leave a second function in the app.
fn remove_example_frame_function(app: &std::path::Path) {
    let index = app.join("packages/notes/server/index.ts");
    let code = std::fs::read_to_string(&index).unwrap();
    assert_eq!(code.matches(EXAMPLE_FRAME).count(), 1, "the frame function of the example is one line: {EXAMPLE_FRAME}");
    std::fs::write(&index, code.replace(EXAMPLE_FRAME, "")).unwrap();
}

/// A copy of the example with the package `forms` (a table with a migration, a public HTML file below `/p/forms/`) and
/// the server code `code`.
fn example_with_forms_code(code: &str) -> tempfile::TempDir {
    let app = example_copy();
    remove_example_frame_function(app.path());
    common::manifest::write_manifest(app.path(), "forms", &[]);
    std::fs::write(app.path().join("packages/forms/schema.ts"), FORMS_SCHEMA).unwrap();
    let migrated = exit_output(&mut ferrobase(&[
        "migrate",
        "generate",
        "--app",
        app.path().to_str().unwrap(),
        "--package",
        "forms",
        "--name",
        "init",
    ]));
    assert_eq!(migrated.status.code(), Some(0), "{}", String::from_utf8_lossy(&migrated.stderr));
    let public = app.path().join("public/p/forms");
    std::fs::create_dir_all(&public).unwrap();
    std::fs::write(public.join("static.html"), "<p>static</p>").unwrap();
    package_server::write_server(app.path(), "forms", "index.ts", code);
    let types = exit_output(&mut ferrobase(&["types", "--app", app.path().to_str().unwrap()]));
    assert_eq!(types.status.code(), Some(0), "{}", String::from_utf8_lossy(&types.stderr));
    app
}

fn example_with_forms() -> tempfile::TempDir {
    example_with_forms_code(&[FORMS_IMPORTS, FORMS_FRAME, FORMS_ROUTES].concat())
}

/// A server of `serve` (a build at start), with its stderr read on its own thread from the start: a full pipe would
/// hold the server.
struct Served {
    server: Option<Server>,
    stderr: Option<mpsc::Receiver<String>>,
    data: tempfile::TempDir,
    _app: tempfile::TempDir,
}

/// All that the server wrote to stderr, after its end. A reader that does not end in `HANG_GUARD` fails the test.
fn stderr_text(stderr: &mpsc::Receiver<String>) -> String {
    stderr.recv_timeout(HANG_GUARD).unwrap_or_else(|_| panic!("the stderr reader did not end in {HANG_GUARD:?}"))
}

impl Served {
    fn start(app: tempfile::TempDir) -> Served {
        Served::start_with(app, &[])
    }

    /// As [`Served::start`], with the flags `flags` of `serve`.
    fn start_with(app: tempfile::TempDir, flags: &[&str]) -> Served {
        let data = ferrobase_testlog::private_tempdir();
        let mut child =
            common::serve_command(app.path(), data.path()).args(flags).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
        let mut pipe = child.stderr.take().unwrap();
        let (text, stderr) = mpsc::channel();
        // The receiver, not a join, waits for the reader, so a pipe that stays open fails at the guard.
        let _reader = ferrobase_log::spawn_thread(move || {
            let mut all = String::new();
            let _ = pipe.read_to_string(&mut all);
            let _ = text.send(all);
        });
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
        let Ok(ready) = serde_json::from_str::<serde_json::Value>(&line) else {
            drop(Server { child, url: String::new() });
            panic!("no ready line: {line:?}\nstderr:\n{}", stderr_text(&stderr));
        };
        assert_eq!(ready["event"], "ready");
        let url = ready["url"].as_str().unwrap().to_string();
        Served { server: Some(Server { child, url }), stderr: Some(stderr), data, _app: app }
    }

    fn server(&self) -> &Server {
        self.server.as_ref().unwrap()
    }

    /// Stops the server and gives all that it wrote to stderr.
    fn stop(mut self) -> String {
        drop(self.server.take());
        stderr_text(&self.stderr.take().unwrap())
    }

    /// The path of the entry asset of the build at start.
    fn entry_asset(&self) -> String {
        format!("/{}", manifest_of(&self.data.path().join("build")).entry)
    }
}

/// Writes the form `token` with the list `origins` (`null`: any origin).
fn put_form(server: &Server, token: &str, origins: serde_json::Value) {
    let body = serde_json::json!({ "token": token, "origins": origins }).to_string();
    let reply = request_with_body(server, "POST", "/api/forms/forms", &[("Content-Type", "application/json")], body.as_bytes());
    assert_eq!(reply.status, 200, "{}", String::from_utf8_lossy(&reply.body));
}

fn csp(reply: &Reply) -> &str {
    reply.header("content-security-policy").expect("a policy")
}

/// The parts of `policy` other than `frame-ancestors`, in order.
fn base_parts(policy: &str) -> Vec<&str> {
    policy.split("; ").filter(|part| !part.starts_with("frame-ancestors ")).collect()
}

/// The source list of the one `frame-ancestors` part of `policy`.
fn frame_sources(policy: &str) -> &str {
    let parts: Vec<&str> = policy.split("; ").filter_map(|part| part.strip_prefix("frame-ancestors ")).collect();
    assert_eq!(parts.len(), 1, "one frame-ancestors part: {policy}");
    parts[0]
}

/// The page `path` may be framed by `sources` only, and the other parts of its policy are those of `/a`.
fn assert_framed(server: &Server, path: &str, sources: &str) {
    let page = navigate(server, path);
    assert_eq!(page.status, 200, "{path}");
    assert_eq!(frame_sources(csp(&page)), sources, "{path}");
    assert_eq!(page.header("x-frame-options"), None, "{path}: no X-Frame-Options when a frame is allowed");
    let plain = navigate(server, "/a");
    assert_eq!(base_parts(csp(&page)), base_parts(csp(&plain)), "{path}: the other parts are those of /a");
}

/// The page `path` keeps `'none'` and `DENY`, and the other parts of its policy are those of `/a`.
fn assert_not_framed(server: &Server, path: &str) {
    let page = navigate(server, path);
    assert_eq!(page.status, 200, "{path}");
    assert_eq!(frame_sources(csp(&page)), "'none'", "{path}");
    assert_eq!(page.header("x-frame-options"), Some("DENY"), "{path}");
    let plain = navigate(server, "/a");
    assert_eq!(base_parts(csp(&page)), base_parts(csp(&plain)), "{path}: the other parts are those of /a");
}

#[test]
fn an_open_form_may_be_framed_by_any_origin() {
    let served = Served::start(example_with_forms());
    put_form(served.server(), "open", serde_json::Value::Null);
    assert_framed(served.server(), "/p/forms/open", "*");
}

#[test]
fn listed_origins_are_the_only_frame_ancestors() {
    let served = Served::start(example_with_forms());
    put_form(served.server(), "listed", serde_json::json!(["https://a.example"]));
    assert_framed(served.server(), "/p/forms/listed", "https://a.example");
    assert_framed(served.server(), "/p/forms/mixed", "https://a.example");
}

/// The function says `'any'` for a token with no form: the page itself shows that the form is not there.
#[test]
fn an_unknown_token_is_any_and_the_page_decides() {
    let served = Served::start(example_with_forms());
    assert_framed(served.server(), "/p/forms/nothing-here", "*");
}

#[test]
fn other_pages_keep_none_and_deny() {
    let served = Served::start(example_with_forms());
    put_form(served.server(), "open", serde_json::Value::Null);
    for path in ["/p/forms/open/x", "/a", "/", "/p/forms"] {
        assert_not_framed(served.server(), path);
    }
}

#[test]
fn each_failure_gives_none_and_deny() {
    let served = Served::start(example_with_forms());
    let tokens = ["throw", "shape", "wildcard", "path", "script", "crlf"];
    for token in tokens {
        assert_not_framed(served.server(), &format!("/p/forms/{token}"));
    }
    let stderr = served.stop();
    assert_eq!(stderr.matches("frame_ancestors_failed").count(), tokens.len(), "one warn line for each token: {stderr}");
    assert!(stderr.contains("boom"), "the throw is in the line: {stderr}");
}

#[test]
fn an_exact_file_and_an_asset_never_call_the_function() {
    let served = Served::start(example_with_forms());
    let file = navigate(served.server(), "/p/forms/static.html");
    assert_eq!(file.status, 200);
    assert!(String::from_utf8_lossy(&file.body).contains("<p>static</p>"), "the file, not the SPA document");
    assert_eq!(frame_sources(csp(&file)), "'none'", "the function would answer * for the token static.html");
    assert_eq!(file.header("x-frame-options"), Some("DENY"));
    let asset = navigate(served.server(), &served.entry_asset());
    assert_eq!(asset.status, 200);
    assert_eq!(asset.header("content-security-policy"), None);
    assert_eq!(asset.header("x-frame-options"), None);
}

#[test]
fn a_list_change_shows_at_the_next_load() {
    let served = Served::start(example_with_forms());
    put_form(served.server(), "moved", serde_json::json!(["https://a.example"]));
    assert_framed(served.server(), "/p/forms/moved", "https://a.example");
    put_form(served.server(), "moved", serde_json::json!(["https://b.example"]));
    assert_framed(served.server(), "/p/forms/moved", "https://b.example");
}

/// Review focus 2: a revalidation of a framed page gives the policy of now, so a removed origin stops at the next one.
#[test]
fn a_304_of_a_framed_page_carries_the_policy_of_now() {
    let served = Served::start(example_with_forms());
    put_form(served.server(), "moved", serde_json::json!(["https://a.example"]));
    let first = navigate(served.server(), "/p/forms/moved");
    let etag = first.header("etag").expect("an etag").to_string();
    put_form(served.server(), "moved", serde_json::json!(["https://b.example"]));
    let again = request(
        served.server(),
        "GET",
        "/p/forms/moved",
        &[("Accept", "text/html,application/xhtml+xml,*/*;q=0.8"), ("If-None-Match", &etag)],
    );
    assert_eq!(again.status, 304);
    assert_eq!(frame_sources(csp(&again)), "https://b.example");
    assert_eq!(again.header("x-frame-options"), None);
}

/// Review focus 1: the match decodes the path; a decoded `/` matches no pattern, and a trailing `/` matches. The static
/// files refuse a decoded `/` before the page fallback: the answer is a 404 with no page, so nothing asks the function.
#[test]
fn a_path_that_does_not_decode_to_a_page_pattern_keeps_none() {
    let served = Served::start(example_with_forms());
    put_form(served.server(), "open", serde_json::Value::Null);
    let refused = navigate(served.server(), "/p/forms/a%2Fb");
    assert_eq!(refused.status, 404, "no page document");
    assert_eq!(refused.header("content-security-policy"), None);
    assert!(refused.body.is_empty(), "a 404 with nothing to frame");
    assert_framed(served.server(), "/p/forms/open/", "*");
}

/// The policy with its one `frame-ancestors` part removed: each other byte, in order.
fn without_frame_part(policy: &str) -> String {
    frame_sources(policy);
    base_parts(policy).join("; ")
}

/// Coordinator addition 1: the same app and client source with and without the frame function give the same bytes of
/// each other directive, on each page.
#[test]
fn every_other_directive_is_byte_equal_with_and_without_a_frame_function() {
    let with = Served::start(example_with_forms());
    let without = Served::start(example_with_forms_code(&[FORMS_IMPORTS, FORMS_ROUTES].concat()));
    for served in [&with, &without] {
        put_form(served.server(), "open", serde_json::Value::Null);
        put_form(served.server(), "listed", serde_json::json!(["https://a.example"]));
    }
    // The positive control: the function of `with` runs.
    assert_eq!(frame_sources(csp(&navigate(with.server(), "/p/forms/open"))), "*");
    for path in ["/p/forms/open", "/p/forms/listed", "/p/forms/throw", "/p/forms/nothing-here", "/a", "/"] {
        let (framed, plain) = (navigate(with.server(), path), navigate(without.server(), path));
        assert_eq!((framed.status, plain.status), (200, 200), "{path}");
        assert_eq!(without_frame_part(csp(&framed)), without_frame_part(csp(&plain)), "{path}");
        assert_eq!(framed.header("referrer-policy"), plain.header("referrer-policy"), "{path}");
        assert_eq!(frame_sources(csp(&plain)), "'none'", "{path}: no frame function");
        assert_eq!(plain.header("x-frame-options"), Some("DENY"), "{path}: no frame function");
    }
}

/// Coordinator addition 2: a function that lets any origin frame each page it is asked about changes no answer but
/// that of a page document that its pattern matches.
#[test]
fn a_function_that_answers_any_for_each_input_changes_no_other_path() {
    let served = Served::start(example_with_forms_code(
        "import { pages } from 'ferrobase:server'\npages.frameAncestors('/p/forms/:token', () => 'any')\n",
    ));
    let server = served.server();
    assert_framed(server, "/p/forms/x", "*");
    let base = navigate(server, "/a");
    let base_csp = csp(&base).to_string();
    assert_eq!(frame_sources(&base_csp), "'none'");
    let accept = ("Accept", "text/html,application/xhtml+xml,*/*;q=0.8");
    let html = [
        "/",
        "/index.html",
        "/a",
        "/p",
        "/p/forms",
        "/p/forms/x/y",
        "/p/forms/x/y/z",
        "/P/forms/x",
        "/p/Forms/x",
        "/p/forms/static.html",
        "/p/%66orms/open",
        "/%70/forms/open",
    ];
    for path in html {
        for method in ["GET", "HEAD"] {
            let reply = request(server, method, path, &[accept]);
            assert_eq!(reply.status, 200, "{method} {path}");
            assert_eq!(csp(&reply), base_csp, "{method} {path}: the policy of /a");
            assert_eq!(reply.header("x-frame-options"), Some("DENY"), "{method} {path}");
        }
    }
    let entry = served.entry_asset();
    let others = [
        (entry.as_str(), 200),
        ("/assets/a_1_preload.js", 200),
        ("/assets/nope.js", 404),
        ("/favicon.ico", 200),
        ("/p/forms/..", 404),
        // A decoded `/` is no key of the static files: a 404 before the page fallback.
        ("/p/forms/a%2Fb", 404),
        ("/api/forms/x", 404),
        ("/api/nothing", 404),
    ];
    for (path, status) in others {
        let reply = request(server, "GET", path, &[accept]);
        assert_eq!(reply.status, status, "{path}");
        assert_eq!(reply.header("content-security-policy"), None, "{path}");
        assert_eq!(reply.header("x-frame-options"), None, "{path}");
    }
}

/// Plan G73 with G11: the `csp.connectSrc` origin of the package that frames a page is in `connect-src` of that page
/// and of `/a`, byte for byte; only `frame-ancestors` differs.
#[test]
fn a_package_connect_src_origin_is_in_the_framed_page_and_in_each_other_page() {
    let app = example_with_forms();
    std::fs::write(
        app.path().join("packages/forms/manifest.ts"),
        "export default { name: 'forms', version: '1.0.0', description: 'Test package forms', peerVersions: { ferrobase: '*' }, csp: { connectSrc: ['https://api.example'] } }\n",
    )
    .unwrap();
    let served = Served::start(app);
    put_form(served.server(), "listed", serde_json::json!(["https://a.example"]));
    let (framed, plain) = (navigate(served.server(), "/p/forms/listed"), navigate(served.server(), "/a"));
    let connect_src =
        |reply: &Reply| csp(reply).split("; ").find(|part| part.starts_with("connect-src ")).expect("connect-src").to_string();
    assert!(connect_src(&framed).split(' ').any(|source| source == "https://api.example"), "{}", csp(&framed));
    assert_eq!(connect_src(&framed), connect_src(&plain));
    assert_eq!(frame_sources(csp(&framed)), "https://a.example");
    assert_eq!(frame_sources(csp(&plain)), "'none'");
}

/// G136: more page loads than frame call permits wait for one, so each load of a burst gets the answer of the function.
/// The function holds its permit for 20 ms of the clock of server code (server code has no timer). Four shared threads
/// let the four calls run at one time on a machine of any size.
#[test]
fn forty_page_loads_at_once_all_get_the_answer_of_the_function() {
    let app = example_with_forms_code(
        "import { pages } from 'ferrobase:server'\npages.frameAncestors('/p/forms/:token', () => {\n    const end = Date.now() + 20\n    while (Date.now() < end) {}\n    return 'any'\n})\n",
    );
    let served = Served::start_with(app, &["--shared-threads", "4"]);
    let server = served.server();
    let start = std::sync::Barrier::new(40);
    let answers: Vec<String> = std::thread::scope(|scope| {
        let loads: Vec<_> = (0..40)
            .map(|_| {
                ferrobase_log::spawn_scoped(scope, || {
                    start.wait();
                    frame_sources(csp(&navigate(server, "/p/forms/x"))).to_string()
                })
            })
            .collect();
        loads.into_iter().map(|load| load.join().unwrap()).collect()
    });
    assert_eq!(answers, vec!["*"; 40]);
}
