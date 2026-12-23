//! The dev session with native engines (`docs/specs/2026-12-10-native-dev-5e-design.md`, sections 6 to 9 and 22): the
//! stock React Native paths on the router of the session, one engine for each platform beside the web engine, and the
//! secret. The app is a copy of `e2e-native/fixture`. Each test drives a `ChannelSource` and waits on the events of the
//! session, the hooks of `ferrobase::test_hooks`, frames and HTTP answers, never on time.
use crate::dev;
use crate::log_lines::{test_log, test_log_all};

use axum::{
    body::Body,
    http::{Request, StatusCode},
    response::Response,
};
use dev::{Harness, body, head_of, repo, shared_ios};
use ferrobase::dev::events::{BuildState, Event};
use ferrobase::dev::frames::ClientPlatform;
use ferrobase::dev::native_sockets::RELOAD_FRAME;
use ferrobase::dev::rules::Action;
use ferrobase::test_hooks::file_reads;
use ferrobase_build::Platform;
use ferrobase_sync::test_support::HANG_GUARD;
use futures_util::StreamExt;
use serde_json::{Value, json};
use tower::ServiceExt;

/// The marker of the home page of the fixture.
const MARKER: &str = "MARKER_HOME";

/// A session on the native fixture with both native engines.
async fn native() -> Harness {
    let mut h = Harness::start_native(&[Platform::Ios, Platform::Android], &[], |_| {}).await;
    h.web_only = true;
    h
}

/// A session on the native fixture with the iOS engine only: the test of one platform starts one native engine (each
/// first build of the debug binary of the tests costs about 7 s of one core).
async fn ios() -> Harness {
    let mut h = Harness::start_native(&[Platform::Ios], &[], |_| {}).await;
    h.web_only = true;
    h
}

/// The home page with `marker` in place of [`MARKER`], as one change.
fn change_home(h: &Harness, marker: &str) -> ferrobase::dev::change::FileChange {
    let text = h.read("app/index.tsx");
    assert!(text.contains(MARKER), "the fixture's home page changed");
    h.write("app/index.tsx", &text.replace(MARKER, marker))
}

/// The header `name` of `response`, as text.
fn header(response: &Response, name: &str) -> String {
    response.headers().get(name).and_then(|value| value.to_str().ok()).unwrap_or_default().to_string()
}

/// The platform and the build number of an engine event.
fn engine_of(event: &Event) -> (ClientPlatform, Option<u64>) {
    match event {
        Event::Built { platform, build, .. } => (*platform, Some(*build)),
        Event::Failed { platform, .. } => (*platform, None),
        other => panic!("not an engine event: {other:?}"),
    }
}

/// The next `bundle` event; the events before it are skipped.
async fn bundle_event(h: &mut Harness) -> Event {
    loop {
        let event = h.event().await;
        if matches!(event, Event::Bundle { .. }) {
            return event;
        }
    }
}

/// A stream of the text chunks of a body, one at a time.
struct Chunks(axum::body::BodyDataStream);

impl Chunks {
    fn of(response: Response) -> Chunks {
        Chunks(response.into_body().into_data_stream())
    }

    /// Reads until the text read holds `end`; the text read.
    async fn until(&mut self, read: &mut String, end: &str) {
        while !read.contains(end) {
            let chunk = tokio::time::timeout(HANG_GUARD, self.0.next()).await.expect("no chunk within the hang guard");
            let chunk = chunk.expect("the body ended").unwrap();
            read.push_str(std::str::from_utf8(&chunk).unwrap());
        }
    }
}

/// The boundary of a multipart answer.
fn boundary_of(response: &Response) -> String {
    let content_type = header(response, "content-type");
    content_type.split("boundary=\"").nth(1).and_then(|rest| rest.strip_suffix('"')).unwrap_or_else(|| panic!("{content_type}")).to_string()
}

/// A multipart bundle request of iOS whose ticks come from the test: the answer, and the sender of its ticks.
async fn multipart_request(h: &Harness) -> (Response, tokio::sync::mpsc::Sender<()>) {
    let ticks = h.native_hooks.bundle_ticks();
    let response = h.get_with("/index.bundle?platform=ios&dev=true", Some("multipart/mixed")).await;
    assert_eq!(response.status(), StatusCode::OK);
    (response, ticks)
}

/// The text of the progress part of spec 7.
fn progress(boundary: &str) -> String {
    format!("\r\n--{boundary}\r\nContent-Type: application/json\r\n\r\n{{\"done\":0,\"total\":1}}")
}

#[tokio::test]
async fn status_answers_the_packager_text() {
    let h = shared_ios();
    let response = h.get_with("/status", None).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert!(header(&response, "content-type").starts_with("text/plain"), "{}", header(&response, "content-type"));
    assert_eq!(header(&response, "cache-control"), "no-store");
    assert_eq!(body(response).await, "packager-status:running");
}

#[tokio::test]
async fn with_no_native_engine_status_is_404_and_a_bundle_names_the_flag() {
    let h = Harness::start_native(&[], &[], |_| {}).await;
    assert_eq!(h.get_with("/status", None).await.status(), StatusCode::NOT_FOUND);
    for platform in ["ios", "android"] {
        let response = h.get_with(&format!("/index.bundle?platform={platform}"), None).await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        let error: Value = serde_json::from_str(&body(response).await).unwrap();
        assert_eq!(error["type"], "native_dev_disabled");
        assert!(error["message"].as_str().unwrap().contains(&format!("--native {platform}")), "{error}");
    }
    h.stop().await;
}

#[tokio::test]
async fn the_plain_bundle_has_the_head_line_and_the_lowered_text() {
    let mut h = native().await;
    let session = match &h.ready {
        Event::Ready { session, native, .. } => {
            assert_eq!(native.len(), 2, "{native:?}");
            assert!(native.iter().all(|engine| engine.build == 1 && engine.state == BuildState::Ok), "{native:?}");
            session.clone()
        }
        other => panic!("{other:?}"),
    };
    for platform in ["android", "ios"] {
        let response = h.get_with(&format!("/.expo/.virtual-metro-entry.bundle?platform={platform}&dev=true"), None).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(header(&response, "content-type"), "application/javascript; charset=utf-8");
        assert_eq!(header(&response, "cache-control"), "no-store");
        let text = body(response).await;
        let head = head_of(&text);
        assert_eq!(head["platform"], platform);
        assert_eq!(head["session"], session.as_str());
        assert_eq!(head["build"], 1);
        assert!(text.contains(MARKER), "the bundle has not the home page");
        assert!(!text.contains("export default"), "the text is not lowered");
        match bundle_event(&mut h).await {
            Event::Bundle { platform: of, build, bytes, multipart, .. } => {
                assert_eq!((of.as_str(), build, bytes, multipart), (platform, 1, text.len() as u64, false));
            }
            other => panic!("{other:?}"),
        }
    }
    h.stop().await;
}

#[tokio::test]
async fn the_multipart_bundle_has_one_progress_part_per_tick() {
    let mut h = ios().await;
    let (held, release) = h.native_hooks.hold_native_task(Platform::Ios);
    h.send_one(change_home(&h, "MARKER_MULTIPART"));
    tokio::time::timeout(HANG_GUARD, held).await.expect("the task was not held").unwrap();
    let (response, ticks) = multipart_request(&h).await;
    let boundary = boundary_of(&response);
    let mut chunks = Chunks::of(response);
    let mut read = String::new();
    chunks.until(&mut read, "multipart response").await;
    ticks.send(()).await.unwrap();
    chunks.until(&mut read, &progress(&boundary)).await;
    let _ = release.send(());
    chunks.until(&mut read, &format!("\r\n--{boundary}--\r\n")).await;
    assert_eq!(read.matches(&progress(&boundary)).count(), 1, "{read:.300}");
    let last = read.split(&format!("\r\n--{boundary}\r\nContent-Type: application/javascript\r\nX-Http-Status: 200\r\n\r\n")).nth(1);
    let last = last.unwrap_or_else(|| panic!("no last part: {read:.500}"));
    assert_eq!(head_of(last)["build"], 2);
    assert!(last.contains("MARKER_MULTIPART"), "the last part is not of the held task");
    let events = h.engine_events(2).await;
    assert_eq!(events.iter().map(engine_of).map(|(platform, _)| platform).collect::<Vec<_>>(), [ClientPlatform::Web, ClientPlatform::Ios]);
    h.stop().await;
}

#[tokio::test]
async fn a_bundle_request_during_a_task_gets_the_build_of_that_task() {
    let mut h = ios().await;
    let (held, release) = h.native_hooks.hold_native_task(Platform::Ios);
    h.send_one(change_home(&h, "MARKER_DURING"));
    tokio::time::timeout(HANG_GUARD, held).await.expect("the task was not held").unwrap();
    let (response, ticks) = multipart_request(&h).await;
    let boundary = boundary_of(&response);
    let mut chunks = Chunks::of(response);
    let mut read = String::new();
    // A progress part comes only while the request waits: the request waits for the task.
    ticks.send(()).await.unwrap();
    chunks.until(&mut read, &progress(&boundary)).await;
    let _ = release.send(());
    chunks.until(&mut read, &format!("\r\n--{boundary}--\r\n")).await;
    assert!(read.contains("MARKER_DURING"), "the bundle is not of the task that ran");
    assert!(!read.contains(MARKER), "the bundle is of the build before the task");
    h.engine_events(2).await;
    h.stop().await;
}

#[tokio::test]
async fn two_bundle_requests_get_one_lowering() {
    let h = ios().await;
    let (first, second) = tokio::join!(h.bundle("ios"), h.bundle("ios"));
    assert_eq!(h.native_hooks.lowerings(Platform::Ios).await, 1);
    assert_eq!(first.1.split_once('\n').unwrap().1, second.1.split_once('\n').unwrap().1, "two texts of one build");
    assert_ne!(first.0["client"], second.0["client"], "two answers with one client id");
    for head in [&first.0, &second.0] {
        assert!(ferrobase::dev::clients::is_client_id(head["client"].as_str().unwrap()), "{head}");
    }
    h.stop().await;
}

#[tokio::test]
async fn a_dropped_bundle_request_does_not_stop_the_loop() {
    let mut h = ios().await;
    let (held, release) = h.native_hooks.hold_native_task(Platform::Ios);
    h.send_one(change_home(&h, "MARKER_DROPPED"));
    tokio::time::timeout(HANG_GUARD, held).await.expect("the task was not held").unwrap();
    let (response, ticks) = multipart_request(&h).await;
    let boundary = boundary_of(&response);
    let mut chunks = Chunks::of(response);
    let mut read = String::new();
    ticks.send(()).await.unwrap();
    chunks.until(&mut read, &progress(&boundary)).await;
    drop(chunks);
    let _ = release.send(());
    let first = h.engine_events(2).await;
    assert!(first.iter().all(|event| matches!(event, Event::Built { .. })), "{first:?}");
    let home = h.read("app/index.tsx");
    h.send_one(h.write("app/index.tsx", &home.replace("MARKER_DROPPED", "MARKER_NEXT")));
    let next = h.engine_events(2).await;
    assert_eq!(next.iter().map(engine_of).next_back(), Some((ClientPlatform::Ios, Some(3))), "{next:?}");
    h.stop().await;
}

#[tokio::test]
async fn a_failed_first_build_answers_the_json_error_with_500() {
    let broken = "export default function Home() {\n    return <View nativeID=\"MARKER_BROKEN\"\n}\n";
    let h = Harness::start_native(&[Platform::Ios], &[("app/index.tsx", broken)], |_| {}).await;
    match &h.ready {
        Event::Ready { native, .. } => {
            assert!(native.iter().all(|engine| engine.state == BuildState::Failed && engine.build == 0), "{native:?}");
        }
        other => panic!("{other:?}"),
    }
    let response = h.get_with("/index.bundle?platform=ios", None).await;
    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(header(&response, "content-type"), "application/json");
    let error: Value = serde_json::from_str(&body(response).await).unwrap();
    assert!(error["message"].as_str().unwrap().contains("app/index.tsx"), "{error}");
    let response = h.get_with("/index.bundle?platform=ios", Some("multipart/mixed")).await;
    assert_eq!(response.status(), StatusCode::OK);
    let boundary = boundary_of(&response);
    let text = body(response).await;
    let last = format!("\r\n--{boundary}\r\nContent-Type: application/json\r\nX-Http-Status: 500\r\n\r\n");
    let json = text.split(&last).nth(1).unwrap_or_else(|| panic!("{text}"));
    let json = json.strip_suffix(&format!("\r\n--{boundary}--\r\n")).unwrap();
    let error: Value = serde_json::from_str(json).unwrap();
    assert!(error["message"].as_str().unwrap().contains("app/index.tsx"), "{error}");
    h.stop().await;
}

#[tokio::test]
async fn a_bad_platform_is_400() {
    let h = shared_ios();
    for query in ["platform=web", "dev=true", "platform=../ios", "platform=ios&platform=android"] {
        let response = h.get_with(&format!("/index.bundle?{query}"), None).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{query}");
        let error: Value = serde_json::from_str(&body(response).await).unwrap();
        assert_eq!(error["type"], "bad_platform", "{query}");
    }
}

#[tokio::test]
async fn a_change_gives_one_built_for_each_engine() {
    let mut h = native().await;
    h.send_one(change_home(&h, "MARKER_CHANGED"));
    let events = h.engine_events(3).await;
    // No page holds the home route of the web engine, so its build stays (the rule of 5d); each native engine has
    // its own number.
    assert_eq!(
        events.iter().map(engine_of).collect::<Vec<_>>(),
        [(ClientPlatform::Web, Some(1)), (ClientPlatform::Android, Some(2)), (ClientPlatform::Ios, Some(2))]
    );
    for event in &events {
        if let Event::Built { changed, .. } = event {
            assert_eq!(changed, &["app/index.tsx"]);
        }
    }
    let (head, text) = h.bundle("android").await;
    assert_eq!(head["build"], 2);
    assert!(text.contains("MARKER_CHANGED"));
    h.stop().await;
}

#[tokio::test]
async fn a_new_route_file_is_a_full_build_of_each_engine_and_reload() {
    let mut h = ios().await;
    let (mut phone, head, ready) = h.phone("ios").await;
    assert_eq!(ready, json!({"t": "ready", "build": 1}));
    assert_eq!(head["build"], 1);
    h.send_one(h.write("app/fresh.tsx", "export default function Fresh() {\n    return 'MARKER_FRESH'\n}\n"));
    let events = h.engine_events(2).await;
    for event in &events {
        match event {
            Event::Built { action, .. } => assert_eq!(*action, Action::Reload, "{event:?}"),
            other => panic!("{other:?}"),
        }
    }
    let (reload, _) = phone.next_of("reload").await;
    assert_eq!(reload["build"], 2);
    let (head, text) = h.bundle("ios").await;
    assert_eq!(head["build"], 2);
    assert!(text.contains("MARKER_FRESH"), "the new route is not in the bundle");
    h.stop().await;
}

/// D5 (plan 4e, Task 13): a new route file of a package that mounts routes is a Routes batch of the native engine too, so
/// the next native bundle has the key of the new route.
#[tokio::test]
async fn the_native_engine_follows_the_mount() {
    let manifest = "export default { name: 'notes', version: '1.0.0', description: 'Test package notes', peerVersions: { ferrobase: '*' }, client: { routes: 'routes' } }\n";
    let route = "export default function Notes() {\n    return 'MARKER_NOTES_ROUTE'\n}\n";
    let added = [("packages/notes/manifest.ts", manifest), ("packages/notes/routes/index.tsx", route)];
    let mut h = Harness::start_native(&[Platform::Ios], &added, |_| {}).await;
    h.web_only = true;
    let (_, before) = h.bundle("ios").await;
    assert!(before.contains("\"/app/notes/index.tsx\"") && !before.contains("\"/app/notes/extra.tsx\""), "the first bundle");
    h.send_one(h.write("packages/notes/routes/extra.tsx", route));
    let events = h.engine_events(2).await;
    for event in &events {
        match event {
            Event::Built { action, .. } => assert_eq!(*action, Action::Reload, "{event:?}"),
            other => panic!("{other:?}"),
        }
    }
    let (_, after) = h.bundle("ios").await;
    assert!(after.contains("\"/app/notes/extra.tsx\""), "the new package route is not in the native bundle");
    h.stop().await;
}

/// Carried item 5 of Task 14: the build number of a new engine follows the number of the engine that it replaces.
#[tokio::test]
async fn a_config_change_makes_each_engine_new() {
    let mut h = ios().await;
    let (mut phone, _, _) = h.phone("ios").await;
    assert_eq!(h.native_hooks.lowerings(Platform::Ios).await, 1);
    let tsconfig = h.read("tsconfig.json");
    h.send_one(h.write("tsconfig.json", &format!("{tsconfig}\n")));
    let events = h.engine_events(2).await;
    assert_eq!(events.iter().map(engine_of).collect::<Vec<_>>(), [(ClientPlatform::Web, Some(2)), (ClientPlatform::Ios, Some(2))]);
    let (reload, _) = phone.next_of("reload").await;
    assert_eq!(reload["build"], 2);
    let (head, _) = h.bundle("ios").await;
    assert_eq!(head["build"], 2, "the new engine did not take the number after the old one");
    // A new engine lowers its first build: the count of the old engine is gone with it.
    assert_eq!(h.native_hooks.lowerings(Platform::Ios).await, 1, "the engine is not new");
    h.stop().await;
}

#[tokio::test]
async fn a_style_path_makes_the_native_style_module_again() {
    let mut h = ios().await;
    let (_, before) = h.bundle("ios").await;
    assert!(!before.contains("#13579b"));
    let css = h.read("global.css");
    assert!(css.contains("--color-ink: #111827;"), "the fixture's CSS entry changed");
    h.send_one(h.write("global.css", &css.replacen("--color-ink: #111827;", "--color-ink: #13579b;", 1)));
    h.engine_events(2).await;
    let (_, after) = h.bundle("ios").await;
    assert!(after.contains("#13579b"), "the bundle has not the new theme value");
    h.stop().await;
}

#[tokio::test]
async fn an_asset_is_served_by_its_path_with_a_platform_query() {
    let mut h = ios().await;
    let logo = std::fs::read(h.path("assets/logo.png")).unwrap();
    let response = h.get_with("/assets/assets/logo.png?platform=ios&hash=0123", None).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(header(&response, "content-type"), "image/png");
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
    assert_eq!(bytes.to_vec(), logo);
    // Correction 10: the path is percent-decoded before the match (a name with a space).
    std::fs::copy(h.path("assets/pixel.png"), h.path("assets/my pixel.png")).unwrap();
    let second = h.read("app/second.tsx");
    h.send_one(
        h.write("app/second.tsx", &format!("import spaced from '../assets/my pixel.png'\n{second}\nexport const spacedAsset = spaced\n")),
    );
    h.engine_events(2).await;
    let response = h.get_with("/assets/assets/my%20pixel.png?platform=ios&hash=1", None).await;
    assert_eq!(response.status(), StatusCode::OK);
    h.stop().await;
}

/// S13.
#[tokio::test]
async fn a_bundle_or_asset_request_cannot_read_a_file() {
    let h = shared_ios();
    let reads = file_reads(&h.app);
    for (path, status) in [
        ("/assets/../package.json?platform=ios", StatusCode::NOT_FOUND),
        ("/assets/%2e%2e/package.json?platform=ios", StatusCode::NOT_FOUND),
        ("/assets/assets/not-made.png?platform=ios", StatusCode::NOT_FOUND),
        ("/assets/package.json?platform=ios", StatusCode::NOT_FOUND),
        ("/x.bundle?platform=../ios", StatusCode::BAD_REQUEST),
        ("/assets/assets/logo.png?platform=../ios", StatusCode::BAD_REQUEST),
    ] {
        let request = Request::get("/").uri(path).body(Body::empty()).unwrap();
        assert_eq!(h.request(request).await.status(), status, "{path}");
    }
    assert_eq!(file_reads(&h.app), reads, "a request read a file");
}

/// S21.
#[tokio::test]
async fn no_ota_path_is_served() {
    let h = shared_ios();
    for path in ["/ota/v1", "/ota/v1/manifest", "/ota/v1/assets/x"] {
        for accept in [None, Some("text/html")] {
            assert_eq!(h.get_with(path, accept).await.status(), StatusCode::NOT_FOUND, "{path} {accept:?}");
        }
    }
}

#[tokio::test]
async fn the_refused_paths_are_404_not_the_page() {
    let h = shared_ios();
    for path in [
        "/open-stack-frame",
        "/open-url",
        "/open-debugger",
        "/inspector/device?name=x&app=y&device=z&profiling=false",
        "/json/list",
        "/debugger-frontend/index.html",
    ] {
        let response = h.get_with(path, Some("text/html")).await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{path}");
        assert!(!body(response).await.contains("<html"), "{path} is the page");
    }
    // `/message` and `/hot` are sockets (Task 16): a request that is no upgrade is refused, and is not the page.
    for path in ["/message?role=ios", "/hot"] {
        let response = h.get_with(path, Some("text/html")).await;
        assert!(response.status().is_client_error(), "{path}: {}", response.status());
        assert!(!body(response).await.contains("<html"), "{path} is the page");
    }
}

/// Review 16, item 6: the copies of the shared session of a process that ended are removed; the copy of a live process
/// and an entry that is no process id stay.
#[test]
fn the_copies_of_ended_processes_are_removed() {
    let parent = ferrobase_testlog::private_tempdir();
    let mut child = std::process::Command::new("true").spawn().unwrap();
    let ended = child.id().to_string();
    child.wait().unwrap();
    let own = std::process::id().to_string();
    for name in [ended.as_str(), own.as_str(), "not-a-process"] {
        std::fs::create_dir_all(parent.path().join(name).join("app")).unwrap();
    }
    dev::remove_stale_copies(parent.path());
    assert!(!parent.path().join(&ended).exists(), "the copy of an ended process stays");
    assert!(parent.path().join(&own).exists());
    assert!(parent.path().join("not-a-process").exists());
}

/// The parent and the process directory of the shared session: a missing one is made with mode 0700, and an existing
/// one of this user with a wider mode is set back to 0700 (`DirBuilder::mode` does not change an existing directory).
#[test]
fn a_shared_session_directory_is_private_also_when_it_exists() {
    use std::os::unix::fs::PermissionsExt;
    let root = ferrobase_testlog::private_tempdir();
    let uid = dev::own_uid();
    let mode = |path: &std::path::Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
    let missing = root.path().join("missing");
    dev::private_dir_of(&missing, uid);
    assert_eq!(mode(&missing), 0o700);
    let wide = root.path().join("wide");
    std::fs::create_dir(&wide).unwrap();
    std::fs::set_permissions(&wide, std::fs::Permissions::from_mode(0o755)).unwrap();
    dev::private_dir_of(&wide, uid);
    assert_eq!(mode(&wide), 0o700);
}

/// A link in the place of the shared directory stops the test: the copy would go where the link points.
#[test]
#[should_panic(expected = "is not a directory")]
fn a_link_in_the_place_of_a_shared_session_directory_stops_the_test() {
    let root = ferrobase_testlog::private_tempdir();
    let target = ferrobase_testlog::private_tempdir();
    let link = root.path().join("link");
    std::os::unix::fs::symlink(target.path(), &link).unwrap();
    dev::private_dir_of(&link, dev::own_uid());
}

/// A directory of another user id in the place of the shared directory stops the test.
#[test]
#[should_panic(expected = "belongs to another user")]
fn a_directory_of_another_user_stops_the_test() {
    let root = ferrobase_testlog::private_tempdir();
    dev::private_dir_of(root.path(), dev::own_uid().wrapping_add(1));
}

/// Spec 17: the session serves no native map. A map holds the source of the app, so the bundle's map and a patch's map
/// are kept in memory for `/symbolicate` only.
#[tokio::test]
async fn no_path_serves_a_native_map() {
    let mut h = Harness::start_native(&[Platform::Ios], &[], |options| options.fast_refresh = true).await;
    h.web_only = true;
    let (mut phone, head, _) = h.phone("ios").await;
    let secret = head["secret"].as_str().unwrap().to_string();
    h.send_one(change_home(&h, "MARKER_NO_MAP"));
    h.engine_events(2).await;
    let (frame, _) = phone.next_of("update").await;
    let url = frame["js"]["url"].as_str().unwrap().to_string();
    assert_eq!(h.native_hooks.kept_patch_maps().len(), 1, "the session keeps the map of the patch, so a path could serve it");
    let paths = [
        "/index.bundle.map?platform=ios".to_string(),
        "/index.bundle.map?platform=ios&dev=true".to_string(),
        "/index.map".to_string(),
        "/.expo/.virtual-metro-entry.map?platform=ios".to_string(),
        format!("{url}.map"),
    ];
    for path in paths {
        for with_secret in [false, true] {
            let mut request = Request::get(&path);
            if with_secret {
                request = request.header("x-ferrobase-dev-secret", &secret);
            }
            let response = h.request(request.body(Body::empty()).unwrap()).await;
            let status = response.status();
            let text = body(response).await;
            assert!(!text.contains("\"mappings\""), "{path} (secret {with_secret}) served a map: {text:.200}");
            let wanted = if with_secret || !path.contains("/payload/") { StatusCode::NOT_FOUND } else { StatusCode::FORBIDDEN };
            assert_eq!(status, wanted, "{path} (secret {with_secret})");
        }
    }
    h.stop().await;
}

/// S7: every event line, every frame of a web socket and of a native socket, each web file of the site, each error
/// answer and the log lines have no secret; only the head line has it.
#[tokio::test]
async fn the_secret_is_only_in_the_head_line() {
    /// Reads the events up to the next `native` event of the state `state`, or up to `engines` engine events, into
    /// `lines`.
    async fn record(h: &mut Harness, lines: &mut Vec<String>, engines: usize, gone: bool) {
        let mut seen = 0;
        loop {
            let event = h.event().await;
            lines.push(event.line());
            match event {
                Event::Built { .. } | Event::Failed { .. } => seen += 1,
                Event::Native { state: ferrobase::dev::events::NativeState::Gone, .. } if gone => return,
                _ => {}
            }
            if !gone && seen == engines {
                return;
            }
        }
    }
    // Every level, `TRACE` included (Review 16, item 6).
    let capture = test_log_all("dev_native::the_secret_is_only_in_the_head_line");
    // Fast Refresh is on, so the change below gives the phone a patch and the session keeps its map.
    let mut h = Harness::start_native(&[Platform::Ios], &[], |options| options.fast_refresh = true).await;
    h.web_only = true;
    let mut lines = vec![h.ready.line()];
    let (mut web, web_ready) = h.socket().await;
    let (mut phone, head, phone_ready) = h.phone("ios").await;
    let secret = head["secret"].as_str().unwrap().to_string();
    assert_eq!(secret.len(), 43);
    let mut frames = vec![web_ready, phone_ready];
    phone.send(json!({"t": "log", "level": "warn", "message": "from the phone"})).await;
    h.send_one(change_home(&h, "MARKER_SECRET"));
    record(&mut h, &mut lines, 2, false).await;
    // The maps that the session keeps for `/symbolicate` (stage 3): the bundle's and the patch's.
    let (bundle_maps, patch_maps) = (h.native_hooks.kept_bundle_maps(), h.native_hooks.kept_patch_maps());
    assert_eq!(bundle_maps.len(), 1, "the session keeps the map of the bundle that the phone loaded");
    assert_eq!(patch_maps.len(), 1, "the session keeps the map of the patch");
    assert!(patch_maps[0].contains("MARKER_SECRET"), "the map of the patch has the source: {:.300}", patch_maps[0]);
    let kept: Vec<String> = bundle_maps.into_iter().chain(patch_maps).collect();
    h.send_one(h.write("app/second.tsx", "export default function Broken( {\n"));
    record(&mut h, &mut lines, 2, false).await;
    for socket in [&mut web, &mut phone] {
        let (error, before) = socket.next_of("error").await;
        frames.push(error);
        frames.extend(before);
    }
    // The phone reloads: a new bundle and a new socket; it gets the error in `ready`.
    let (again, _, ready) = h.phone("ios").await;
    assert_eq!(ready["error"]["kind"], "build", "{ready}");
    frames.push(ready);
    let mut answers = Vec::new();
    let page = body(h.get_with("/", Some("text/html")).await).await;
    for src in page.split("src=\"").skip(1).chain(page.split("href=\"").skip(1)) {
        let path = &src[..src.find('"').unwrap()];
        if path.starts_with('/') {
            answers.push(body(h.get_with(path, None).await).await);
        }
    }
    answers.push(page);
    for path in [
        "/index.bundle?platform=web",
        "/assets/x.png?platform=ios",
        "/inspector/device",
        "/__ferrobase/dev/payload/3/x.js",
        "/__ferrobase/dev/payload/2/x.js",
    ] {
        answers.push(body(h.get_with(path, None).await).await);
    }
    for socket in [phone, again] {
        socket.close().await;
        record(&mut h, &mut lines, 0, true).await;
    }
    web.close().await;
    assert!(lines.iter().any(|line| line.contains("\"event\":\"log\"")), "no log event");
    assert!(lines.iter().any(|line| line.contains("\"event\":\"bundle\"")), "no bundle event");
    let log = capture.text();
    // A line starts with its level (the lines of the tests have no time).
    let below_info = log.lines().any(|line| line.starts_with("DEBUG ") || line.starts_with("TRACE "));
    assert!(below_info, "the capture has no line below INFO: {log:.300}");
    for (what, texts) in [
        ("an event", lines),
        ("a frame", frames.iter().map(Value::to_string).collect()),
        ("an answer", answers),
        ("a kept map", kept),
        ("the log", vec![capture.all_text()]),
    ] {
        for text in texts {
            assert!(!text.contains(&secret), "{what} has the secret: {text:.300}");
        }
    }
    h.stop().await;
}

/// The bundle text must not hold the boundary of its multipart answer: React Native's reader would end the part at it.
#[tokio::test]
async fn the_boundary_is_not_in_the_bundle_text() {
    let h = ios().await;
    h.native_hooks.next_boundary(MARKER);
    let response = h.get_with("/index.bundle?platform=ios", Some("multipart/mixed")).await;
    assert_eq!(boundary_of(&response), MARKER);
    let text = body(response).await;
    let last = format!("\r\n--{MARKER}\r\nContent-Type: application/json\r\nX-Http-Status: 500\r\n\r\n");
    let json = text.split(&last).nth(1).unwrap_or_else(|| panic!("{text:.500}"));
    assert_eq!(json.matches(MARKER).count(), 1, "the error repeats the boundary or the bundle went out: {json:.500}");
    let response = h.get_with("/index.bundle?platform=ios", Some("multipart/mixed")).await;
    let boundary = boundary_of(&response);
    let text = body(response).await;
    let bundle = text.split("X-Http-Status: 200\r\n\r\n").nth(1).unwrap();
    assert_eq!(bundle.matches(&boundary).count(), 1, "only the closing boundary");
    h.stop().await;
}

/// Spec 16.
#[tokio::test]
async fn after_a_failed_later_build_a_phone_gets_the_last_good_bundle_and_ready_has_the_error() {
    let mut h = ios().await;
    h.send_one(h.write("app/second.tsx", "export default function Broken( {\n"));
    let events = h.engine_events(2).await;
    assert!(events.iter().all(|event| matches!(event, Event::Failed { .. })), "{events:?}");
    let (head, text) = h.bundle("ios").await;
    assert_eq!(head["build"], 1);
    assert!(text.contains(MARKER));
    let (_phone, ready) = h.phone_hello(&head, 1).await;
    assert_eq!(ready["t"], "ready", "{ready}");
    assert_eq!(ready["build"], 1);
    assert_eq!(ready["error"]["kind"], "build", "{ready}");
    assert_eq!(ready["error"]["errors"][0]["file"], "app/second.tsx", "{ready}");
    h.stop().await;
}

/// Spec 7. Conflict with the brief (the spec wins): the warning for `bytecode=hermes` from iOS is noise, so iOS gets two
/// warnings (`dev=false`, `minify=true`), and Android one for `bytecode=hermes`.
#[tokio::test]
async fn a_production_form_query_gives_one_warning_for_each_platform_and_value() {
    let capture = test_log("dev_native::a_production_form_query_gives_one_warning_for_each_platform_and_value");
    let h = native().await;
    let plain = h.bundle("ios").await.1;
    let plain = plain.split_once('\n').unwrap().1.to_string();
    for _ in 0..2 {
        for value in ["dev=false", "minify=true", "bytecode=hermes"] {
            let response = h.get_with(&format!("/index.bundle?platform=ios&{value}"), None).await;
            assert_eq!(response.status(), StatusCode::OK);
            assert_eq!(body(response).await.split_once('\n').unwrap().1, plain, "{value}: not the plain development bundle");
        }
    }
    let response = h.get_with("/index.bundle?platform=android&bytecode=hermes", None).await;
    assert_eq!(response.status(), StatusCode::OK);
    let log = capture.text();
    let warnings = |platform: &str, value: &str| {
        log.lines().filter(|line| line.contains("WARN") && line.contains(&format!("{platform} ")) && line.contains(value)).count()
    };
    assert_eq!((warnings("ios", "dev=false"), warnings("ios", "minify=true"), warnings("ios", "bytecode=hermes")), (1, 1, 0), "{log}");
    assert_eq!(warnings("android", "bytecode=hermes"), 1, "{log}");
    h.stop().await;
}

/// Spec 7: `/assets` with no `platform` is the web site's.
#[tokio::test]
async fn an_asset_request_with_no_platform_goes_to_the_web_site() {
    let h = shared_ios();
    let page = body(h.get_with("/", Some("text/html")).await).await;
    let at = page.find("src=\"/assets/").unwrap_or_else(|| panic!("{page:.1000}")) + "src=\"".len();
    let path = &page[at..at + page[at..].find('"').unwrap()];
    let response = h.get_with(path, None).await;
    assert_eq!(response.status(), StatusCode::OK, "{path}");
    assert!(body(response).await.len() > 100);
    let response = h.get_with(&format!("{path}?platform=ios"), None).await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND, "{path} of the iOS engine");
}

/// Carried item 3 of Task 14: a router that is served with no peer address refuses each request with 500.
#[tokio::test]
async fn a_request_with_no_peer_is_refused_with_500() {
    let h = Harness::start_native(&[], &[], |_| {}).await;
    let request = Request::get("/status").header("host", format!("localhost:{}", h.port)).body(Body::empty()).unwrap();
    let response = tokio::time::timeout(HANG_GUARD, h.router.clone().oneshot(request)).await.unwrap().unwrap();
    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(header(&response, "x-content-type-options"), "nosniff");
    h.stop().await;
}

/// The home page of the fixture with a syntax error at line 2, column 47 (the `<View` that has no `>`).
const BROKEN_HOME: &str = "export default function Home() {\n    return <View nativeID=\"MARKER_BROKEN\"\n}\n";

/// The query of the `/message` socket of the stock Android binary (fact N1), of the app `app`.
fn android_message(app: &str) -> String {
    format!("/message?device=sdk_gphone16k_arm64%20-%2017%20-%20API%2037&app={app}&clientid=BridgelessDevSupportManager")
}

/// The native id of the fixture app (its `bundleId` and `applicationId`).
const APP_ID: &str = "org.ferrobase.e2e.fixture";

/// A session whose first iOS build failed; the bundle request of the phone got the JSON error, and its red screen opened
/// `/message` (fact N1). Then the fix: the iOS `/message` socket gets the reload frame, and the next bundle request is
/// 200 (Review Focus 2, spec 16).
async fn failed_then_fixed() -> (Harness, dev::StockSocket) {
    let mut h = Harness::start_native(&[Platform::Ios], &[("app/index.tsx", BROKEN_HOME)], |_| {}).await;
    h.web_only = true;
    // The `failed` event of the first iOS build, after `ready`.
    let first = h.engine_events(1).await;
    assert!(matches!(first[..], [Event::Failed { platform: ClientPlatform::Ios, .. }]), "{first:?}");
    let response = h.get_with(&format!("/index.bundle?platform=ios&app={APP_ID}"), Some("multipart/mixed")).await;
    let text = body(response).await;
    assert!(text.contains("X-Http-Status: 500"), "{text:.500}");
    let message = h.stock_socket("/message?role=ios").await;
    h.stock.until_message_sockets(1).await;
    let fixed = std::fs::read_to_string(repo().join("e2e-native/fixture/app/index.tsx")).unwrap();
    h.send_one(h.write("app/index.tsx", &fixed));
    let events = h.engine_events(2).await;
    assert_eq!(
        events.iter().map(engine_of).collect::<Vec<_>>(),
        [(ClientPlatform::Web, Some(1)), (ClientPlatform::Ios, Some(1))],
        "{events:?}"
    );
    match &events[1] {
        Event::Built { action, .. } => assert_eq!(*action, Action::Reload, "the first good build is no reload"),
        other => panic!("{other:?}"),
    }
    (h, message)
}

#[tokio::test]
async fn a_failed_first_build_then_the_fix_reloads_by_message() {
    let (h, message) = failed_then_fixed().await;
    assert_eq!(message.close_and_read().await, [RELOAD_FRAME], "the red screen got no reload");
    let (head, text) = h.bundle("ios").await;
    assert_eq!(head["build"], 1);
    assert!(text.contains(MARKER), "the bundle after the fix is not the fixed home page");
    h.stop().await;
}

#[tokio::test]
async fn a_second_failure_after_the_fix_shows_in_logbox() {
    let (mut h, first) = failed_then_fixed().await;
    assert_eq!(first.close_and_read().await, [RELOAD_FRAME]);
    // The app loaded: its JavaScript opened the dev socket, and the binary opened `/message` again.
    let (mut phone, _, ready) = h.phone("ios").await;
    assert_eq!(ready["t"], "ready", "{ready}");
    let message = h.stock_socket("/message?role=ios").await;
    h.stock.until_message_sockets(1).await;
    h.send_one(h.write("app/index.tsx", BROKEN_HOME));
    let events = h.engine_events(2).await;
    assert!(events.iter().all(|event| matches!(event, Event::Failed { .. })), "{events:?}");
    let (error, _) = phone.next_of("error").await;
    assert_eq!(error["kind"], "build", "{error}");
    let first = &error["errors"][0];
    assert_eq!(first["file"], "app/index.tsx", "{error}");
    let frame = first["frame"].as_str().unwrap_or_else(|| panic!("the error has no code frame: {error}"));
    let line = first["line"].as_u64().unwrap();
    assert!(frame.lines().any(|text| text.starts_with(&format!("> {line} | "))), "the frame does not mark line {line}:\n{frame}");
    assert!(frame.lines().any(|text| text.trim_start().starts_with("| ") && text.ends_with('^')), "no caret line:\n{frame}");
    assert!(frame.contains("MARKER_BROKEN"), "the frame is not of the source:\n{frame}");
    assert_eq!(message.close_and_read().await, Vec::<String>::new(), "a phone with a dev socket got a reload by /message");
    h.stop().await;
}

#[tokio::test]
async fn reload_goes_to_message_only_when_the_platform_has_no_dev_socket() {
    let mut h = native().await;
    // iOS runs its JavaScript: a dev socket, and its `/message`. Android has `/message` only (no bundle request is in its
    // start: an app whose good bundle did not say `hello` gets no reload by `/message`, G81).
    let (mut phone, _, _) = h.phone("ios").await;
    let ios_message = h.stock_socket("/message?role=ios").await;
    let android = h.stock_socket(&android_message(APP_ID)).await;
    // Another app on the same emulator (fact N1) and a socket whose query names no platform.
    let other_app = h.stock_socket(&android_message("org.other.app")).await;
    let no_platform = h.stock_socket("/message").await;
    h.stock.until_message_sockets(4).await;
    h.send_one(h.write("app/fresh.tsx", "export default function Fresh() {\n    return 'MARKER_FRESH'\n}\n"));
    let events = h.engine_events(3).await;
    assert!(events.iter().all(|event| matches!(event, Event::Built { action: Action::Reload, .. })), "{events:?}");
    let (reload, _) = phone.next_of("reload").await;
    assert_eq!(reload["build"], 2);
    assert_eq!(ios_message.close_and_read().await, Vec::<String>::new(), "iOS has a dev socket, and got a reload by /message");
    assert_eq!(android.close_and_read().await, [RELOAD_FRAME], "Android has no dev socket, and got no reload");
    assert_eq!(other_app.close_and_read().await, Vec::<String>::new(), "another app got the reload");
    // N1 found the platform in each stock query, so a socket with none is no binary of the facts; it gets each reload.
    assert_eq!(no_platform.close_and_read().await, [RELOAD_FRAME]);
    h.stop().await;
}

/// A new route file: a full build and a `reload` (the change of the report of G81).
fn new_route(h: &Harness) -> ferrobase::dev::change::FileChange {
    h.write("app/late.tsx", "export default function Late() {\n    return 'MARKER_LATE'\n}\n")
}

/// Reads the events up to the next `native` event of the state `state`.
async fn until_native(h: &mut Harness, state: ferrobase::dev::events::NativeState) {
    loop {
        if matches!(h.event().await, Event::Native { state: found, .. } if found == state) {
            return;
        }
    }
}

/// G81: the binary opens `/message` and loads a good bundle; its JavaScript starts, and the dev socket of the shell
/// is not open yet. A change in that window gives no reload by `/message` (React Native would tear down the context
/// in the middle of its start). The late dev socket says `hello` with the old build and gets `reload` through itself.
async fn a_started_app_gets_no_reload_by_message(platform: Platform, message_query: &str) {
    let mut h = Harness::start_native(&[platform], &[], |_| {}).await;
    h.web_only = true;
    let message = h.stock_socket(message_query).await;
    h.stock.until_message_sockets(1).await;
    let response = h.get_with(&format!("/index.bundle?platform={}&dev=true&minify=false&app={APP_ID}", platform.as_str()), None).await;
    assert_eq!(response.status(), StatusCode::OK);
    let head = head_of(&body(response).await);
    h.send_one(new_route(&h));
    let events = h.engine_events(2).await;
    assert!(events.iter().all(|event| matches!(event, Event::Built { action: Action::Reload, .. })), "{events:?}");
    let (_phone, first) = h.phone_hello(&head, head["build"].as_u64().unwrap()).await;
    assert_eq!(first["t"], "reload", "the late dev socket of the old build got no reload: {first}");
    assert_eq!(message.close_and_read().await, Vec::<String>::new(), "a starting app got a reload by /message");
    h.stop().await;
}

#[tokio::test]
async fn a_starting_android_app_gets_no_reload_by_message() {
    a_started_app_gets_no_reload_by_message(Platform::Android, &android_message(APP_ID)).await;
}

#[tokio::test]
async fn a_starting_ios_app_gets_no_reload_by_message() {
    a_started_app_gets_no_reload_by_message(Platform::Ios, "/message?role=ios").await;
}

/// The answer of the router of `h` to a GET of `path`, from a copy of the router: the caller can read the events of
/// `h` while the request waits.
fn get_on_copy(h: &Harness, path: &str) -> impl Future<Output = Response> + use<> {
    let (router, port) = (h.router.clone(), h.port);
    let mut request = Request::get(path).body(Body::empty()).unwrap();
    request.extensions_mut().insert(axum::extract::ConnectInfo(std::net::SocketAddr::from(([127, 0, 0, 1], 50_000))));
    request.headers_mut().insert("host", format!("localhost:{port}").parse().unwrap());
    async move { tokio::time::timeout(HANG_GUARD, router.oneshot(request)).await.expect("no answer within the hang guard").unwrap() }
}

/// G81, fix round 1: the bundle request of a start is in flight (it took its build, and its lowering step waits) when
/// a change task ends with a reload. The app gets no reload by `/message`: it is in its start from its request on.
#[tokio::test]
async fn an_app_whose_bundle_request_is_in_flight_gets_no_reload_by_message() {
    let mut h = Harness::start_native(&[Platform::Android], &[], |_| {}).await;
    h.web_only = true;
    let message = h.stock_socket(&android_message(APP_ID)).await;
    h.stock.until_message_sockets(1).await;
    let (reached, release) = h.native_hooks.hold_next_bundle(Platform::Android).await;
    let request = get_on_copy(&h, &format!("/index.bundle?platform=android&dev=true&minify=false&app={APP_ID}"));
    let during = async {
        tokio::time::timeout(HANG_GUARD, reached).await.expect("the request was not held").unwrap();
        h.send_one(new_route(&h));
        let events = h.engine_events(2).await;
        assert!(events.iter().all(|event| matches!(event, Event::Built { action: Action::Reload, .. })), "{events:?}");
        let _ = release.send(());
    };
    let (response, ()) = tokio::join!(request, during);
    assert_eq!(response.status(), StatusCode::OK);
    let head = head_of(&body(response).await);
    let (_phone, first) = h.phone_hello(&head, head["build"].as_u64().unwrap()).await;
    assert_eq!(first["t"], "reload", "the dev socket of the old build got no reload: {first}");
    assert_eq!(message.close_and_read().await, Vec::<String>::new(), "an app in its start got a reload by /message");
    h.stop().await;
}

/// G81, fix round 1: a bundle request that ends with no answer (the binary dropped the connection while the request
/// waited for a task) ends the start, so the app gets the reload by `/message` (ruling R13).
#[tokio::test]
async fn a_dropped_bundle_request_ends_the_start() {
    let mut h = ios().await;
    let message = h.stock_socket("/message?role=ios").await;
    h.stock.until_message_sockets(1).await;
    let (held, release) = h.native_hooks.hold_native_task(Platform::Ios);
    h.send_one(new_route(&h));
    tokio::time::timeout(HANG_GUARD, held).await.expect("the task was not held").unwrap();
    let (response, ticks) = multipart_request(&h).await;
    let boundary = boundary_of(&response);
    let mut chunks = Chunks::of(response);
    let mut read = String::new();
    // A progress part comes only while the request waits.
    ticks.send(()).await.unwrap();
    chunks.until(&mut read, &progress(&boundary)).await;
    drop(chunks);
    let _ = release.send(());
    let events = h.engine_events(2).await;
    assert!(events.iter().all(|event| matches!(event, Event::Built { action: Action::Reload, .. })), "{events:?}");
    assert_eq!(message.close_and_read().await, [RELOAD_FRAME], "an app with no bundle got no reload");
    h.stop().await;
}

/// R13 stays: an app whose dev socket was open and closed (its JavaScript is gone) gets the reload by `/message`.
#[tokio::test]
async fn an_app_whose_dev_socket_closed_gets_the_reload_by_message() {
    let mut h = ios().await;
    let message = h.stock_socket("/message?role=ios").await;
    h.stock.until_message_sockets(1).await;
    let response = h.get_with(&format!("/index.bundle?platform=ios&dev=true&minify=false&app={APP_ID}"), None).await;
    let head = head_of(&body(response).await);
    let (phone, ready) = h.phone_hello(&head, head["build"].as_u64().unwrap()).await;
    assert_eq!(ready["t"], "ready", "{ready}");
    phone.close().await;
    until_native(&mut h, ferrobase::dev::events::NativeState::Gone).await;
    h.send_one(new_route(&h));
    h.engine_events(2).await;
    assert_eq!(message.close_and_read().await, [RELOAD_FRAME], "an app with no JavaScript got no reload");
    h.stop().await;
}

/// R13 stays: an app whose bundle request got the JSON error of a failed build (its red screen) gets the reload by
/// `/message` when the fix comes. Its `/message` socket opened before the request, so no new socket marks a new start.
/// (An engine serves its last good build after a failed task, so an error answer comes only from an engine with no
/// good build; the unit tests of `native_sockets` cover an error answer after a good one.)
#[tokio::test]
async fn an_app_whose_bundle_request_failed_gets_the_reload_by_message() {
    let mut h = Harness::start_native(&[Platform::Android], &[("app/index.tsx", BROKEN_HOME)], |_| {}).await;
    h.web_only = true;
    let first = h.engine_events(1).await;
    assert!(matches!(first[..], [Event::Failed { platform: ClientPlatform::Android, .. }]), "{first:?}");
    let message = h.stock_socket(&android_message(APP_ID)).await;
    h.stock.until_message_sockets(1).await;
    let bundle = format!("/index.bundle?platform=android&dev=true&minify=false&app={APP_ID}");
    assert_eq!(h.get_with(&bundle, None).await.status(), StatusCode::INTERNAL_SERVER_ERROR);
    let good = std::fs::read_to_string(repo().join("e2e-native/fixture/app/index.tsx")).unwrap();
    h.send_one(h.write("app/index.tsx", &good));
    let events = h.engine_events(2).await;
    let android =
        events.iter().any(|event| matches!(event, Event::Built { platform: ClientPlatform::Android, action: Action::Reload, .. }));
    assert!(android, "{events:?}");
    assert_eq!(message.close_and_read().await, [RELOAD_FRAME], "the red screen got no reload");
    h.stop().await;
}

#[tokio::test]
async fn the_hot_socket_gets_no_frame() {
    let mut h = ios().await;
    let mut hot = h.stock_socket("/hot").await;
    // The two frames of the stock HMR client (fact N1) are read and dropped.
    hot.send(r#"{"type":"log-opt-in"}"#).await;
    hot.send(r#"{"type":"register-entrypoints","entryPoints":["http://localhost:8081/index.bundle?platform=ios"]}"#).await;
    h.stock.until_hot_sockets(1).await;
    h.send_one(change_home(&h, "MARKER_HOT_ONE"));
    h.engine_events(2).await;
    h.send_one(h.write("app/fresh.tsx", "export default function Fresh() {\n    return 'MARKER_FRESH'\n}\n"));
    h.engine_events(2).await;
    assert_eq!(hot.close_and_read().await, Vec::<String>::new());
    h.stop().await;
}

/// The next `built` event of `platform` (the events before it are skipped).
async fn built_of(h: &mut Harness, platform: ClientPlatform) -> Event {
    loop {
        let event = h.event().await;
        if matches!(&event, Event::Built { platform: of, .. } if *of == platform) {
            return event;
        }
    }
}

/// Review 15, item 3: a native task runs apart from the web engine's work. While a task of the iOS engine is held, the
/// web task of the batch ends with its `built` event, and a lazy request of a page is answered.
#[tokio::test]
async fn a_held_native_task_holds_no_web_work() {
    let mut h = ios().await;
    let (page, _) = h.socket().await;
    let (held, release) = h.native_hooks.hold_native_task(Platform::Ios);
    h.send_one(change_home(&h, "MARKER_HELD"));
    tokio::time::timeout(HANG_GUARD, held).await.expect("the iOS task was not held").unwrap();
    built_of(&mut h, ClientPlatform::Web).await;
    let chunks = h.kept.lazy_chunks();
    let (status, text) = h.lazy("app/second.tsx?rolldown-lazy=1", &page.client).await;
    // Review 16, item 6: the lazy compile ran while the native task was held: a chunk of the route, and one more chunk.
    assert_eq!(status, 200, "{text:.300}");
    assert!(text.contains("MARKER_SECOND"), "{text:.300}");
    assert_eq!(h.kept.lazy_chunks(), chunks + 1);
    release.send(()).unwrap();
    built_of(&mut h, ClientPlatform::Ios).await;
    h.stop().await;
}

/// Review 16, item 1: a `delivered` frame of a phone while a native task of its engine runs does not hold the loop: a
/// lazy request and the web task of the next batch complete.
#[tokio::test]
async fn a_delivered_frame_during_a_native_task_holds_no_web_work() {
    let mut h = ios().await;
    let (page, _) = h.socket().await;
    let (mut phone, _, first) = h.phone("ios").await;
    assert_eq!(first["t"], "ready", "{first}");
    let (held, release) = h.native_hooks.hold_native_task(Platform::Ios);
    h.send_one(change_home(&h, "MARKER_HELD_D"));
    tokio::time::timeout(HANG_GUARD, held).await.expect("the iOS task was not held").unwrap();
    built_of(&mut h, ClientPlatform::Web).await;
    phone.send(json!({"t": "delivered", "file": "hmr_patch_1.js"})).await;
    let (status, text) = tokio::time::timeout(HANG_GUARD, h.lazy("app/second.tsx?rolldown-lazy=1", &page.client))
        .await
        .expect("the lazy request got no answer while the native task was held");
    assert_eq!(status, 200, "{text:.300}");
    let second = h.read("app/second.tsx");
    h.send_one(h.write("app/second.tsx", &second.replace("MARKER_SECOND", "MARKER_SECOND_D")));
    built_of(&mut h, ClientPlatform::Web).await;
    release.send(()).unwrap();
    built_of(&mut h, ClientPlatform::Ios).await;
    h.stop().await;
}

/// Review 15, item 3: the lowering step of a bundle request runs outside the lock of the engine, so the next task of
/// the engine does not wait for it.
#[tokio::test]
async fn a_bundle_request_that_lowers_holds_no_native_task() {
    let mut h = ios().await;
    let (reached, release) = h.native_hooks.hold_next_bundle(Platform::Ios).await;
    let url = format!("http://127.0.0.1:{}/index.bundle?platform=ios", h.port);
    // The bundle is over the 10 MB of ureq's `into_string`: the whole body is read from its reader.
    let request = ferrobase_log::spawn_blocking(move || {
        let answer = ureq::get(&url).call().unwrap();
        let status = answer.status();
        let mut text = String::new();
        std::io::Read::read_to_string(&mut answer.into_reader(), &mut text).unwrap();
        (status, text)
    });
    assert_eq!(tokio::time::timeout(HANG_GUARD, reached).await.expect("the request was not held").unwrap(), 1);
    h.send_one(change_home(&h, "MARKER_WHILE_LOWERING"));
    let built = built_of(&mut h, ClientPlatform::Ios).await;
    assert!(matches!(built, Event::Built { build: 2, .. }), "{built:?}");
    release.send(()).unwrap();
    let (status, text) = request.await.unwrap();
    assert_eq!(status, 200);
    // The request took build 1 before the task: its head line and its text are of build 1.
    assert_eq!(head_of(&text)["build"], 1);
    assert!(text.contains(MARKER));
    h.stop().await;
}

/// The next engine event (`built` or `failed`) of `platform`; the events before it are skipped.
async fn engine_event_of(h: &mut Harness, platform: ClientPlatform) -> Event {
    loop {
        let event = h.event().await;
        if matches!(&event, Event::Built { platform: of, .. } | Event::Failed { platform: of, .. } if *of == platform) {
            return event;
        }
    }
}

/// Copies the fixture file `from` to `to` (bytes, so an image stays an image): the change is `Create` for a new file,
/// else `Update`.
fn copy_in(h: &Harness, from: &str, to: &str) -> ferrobase::dev::change::FileChange {
    use ferrobase::dev::change::{ChangeKind, FileChange};
    let path = h.path(to);
    let kind = if path.exists() { ChangeKind::Update } else { ChangeKind::Create };
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, std::fs::read(h.path(from)).unwrap()).unwrap();
    FileChange { path, kind }
}

/// The `registerAsset` call of the test's asset `assets/scaled.png` in the iOS bundle, with no white space (the dev
/// bundle is printed over many lines). The name is unique in the fixture, and the call must also name the directory.
async fn registered_scaled(h: &Harness, built: &Event) -> String {
    let Event::Built { build, .. } = built else { panic!("{built:?}") };
    let (head, text) = h.bundle("ios").await;
    assert_eq!(head["build"], *build, "the bundle is not of the last iOS build");
    let calls: Vec<String> = text
        .split("registerAsset(")
        .skip(1)
        .map(|call| call[..call.find("})").unwrap_or(call.len())].split_whitespace().collect())
        .filter(|call: &String| call.contains("name:\"scaled\","))
        .collect();
    assert_eq!(calls.len(), 1, "the asset scaled is not registered once: {calls:?}");
    assert!(calls[0].contains("httpServerLocation:\"/assets/assets\","), "{}", calls[0]);
    calls[0].clone()
}

/// The value of `hash` of a `registerAsset` call with no white space.
fn hash_of(call: &str) -> &str {
    call.split("hash:\"").nth(1).and_then(|rest| rest.split('"').next()).unwrap_or_else(|| panic!("no hash: {call}"))
}

/// Writes the asset `assets/scaled.png` with the scales 1 and 3 (copies of the fixture's `pixel` files, so the test owns
/// each file of the asset) and the home page with an import of it, sent as one change; waits for the iOS `built` event.
/// The `registerAsset` call of the asset.
async fn import_scaled(h: &mut Harness) -> String {
    copy_in(h, "assets/pixel.png", "assets/scaled.png");
    copy_in(h, "assets/pixel@3x.png", "assets/scaled@3x.png");
    let home = h.read("app/index.tsx");
    h.send_one(
        h.write("app/index.tsx", &format!("import scaled from '../assets/scaled.png'\n{home}\nexport const scaledAsset = scaled\n")),
    );
    let built = engine_event_of(h, ClientPlatform::Ios).await;
    assert!(matches!(built, Event::Built { .. }), "{built:?}");
    let call = registered_scaled(h, &built).await;
    assert!(call.contains("scales:[1,3],"), "{call}");
    call
}

/// Plan nb-g40, Task 1 (guard of R12): the scale files of an asset are no module ids, and the session passes an edit of
/// one to the engine today, so the module of the asset is made again with the new hash.
#[tokio::test]
async fn today_an_edit_of_a_scale_file_of_a_used_asset_rebuilds() {
    let mut h = ios().await;
    let before = import_scaled(&mut h).await;
    // The bytes of another image of the same type: a new hash.
    let edited = copy_in(&h, "assets/pixel@2x.png", "assets/scaled@3x.png");
    assert_eq!(edited.kind, ferrobase::dev::change::ChangeKind::Update);
    h.send_one(edited);
    let built = engine_event_of(&mut h, ClientPlatform::Ios).await;
    match &built {
        Event::Built { changed, .. } => assert_eq!(changed, &["assets/scaled@3x.png"]),
        other => panic!("{other:?}"),
    }
    let after = registered_scaled(&h, &built).await;
    assert!(after.contains("scales:[1,3],"), "{after}");
    assert_ne!(hash_of(&before), hash_of(&after), "the bundle has the old hash of the asset");
    h.stop().await;
}

/// Plan nb-g40, Task 1 (guard of R12): a new scale file of a used asset is no module id, and the session passes it to
/// the engine today, so the module of the asset registers the new scale.
#[tokio::test]
async fn today_a_new_scale_file_of_a_used_asset_rebuilds() {
    let mut h = ios().await;
    let before = import_scaled(&mut h).await;
    let created = copy_in(&h, "assets/pixel@2x.png", "assets/scaled@2x.png");
    assert_eq!(created.kind, ferrobase::dev::change::ChangeKind::Create);
    h.send_one(created);
    let built = engine_event_of(&mut h, ClientPlatform::Ios).await;
    match &built {
        Event::Built { changed, .. } => assert_eq!(changed, &["assets/scaled@2x.png"]),
        other => panic!("{other:?}"),
    }
    let after = registered_scaled(&h, &built).await;
    assert!(after.contains("scales:[1,2,3],"), "{after}");
    assert_ne!(hash_of(&before), hash_of(&after), "the bundle has the old hash of the asset");
    h.stop().await;
}

/// Plan nb-g40, Task 5 (R12 at the session level): a scale file of a used asset is no module id; its `Delete` still
/// reaches the engine, and the module of the asset no longer registers the scale.
#[tokio::test]
async fn a_deleted_scale_file_of_a_used_asset_rebuilds() {
    let mut h = ios().await;
    import_scaled(&mut h).await;
    h.send_one(h.remove("assets/scaled@3x.png"));
    let built = engine_event_of(&mut h, ClientPlatform::Ios).await;
    match &built {
        Event::Built { changed, .. } => assert_eq!(changed, &["assets/scaled@3x.png"]),
        other => panic!("{other:?}"),
    }
    let after = registered_scaled(&h, &built).await;
    assert!(after.contains("scales:[1],"), "{after}");
    h.stop().await;
}

/// Plan nb-g40, Task 1 (guard of R11), red until Task 5: an import of a missing file under `public/` fails each engine;
/// the new file repairs the iOS build.
#[tokio::test]
async fn a_missing_public_file_of_a_failed_load_rebuilds() {
    let mut h = ios().await;
    let home = h.read("app/index.tsx");
    h.send_one(h.write("app/index.tsx", &format!("import fresh from '../public/fresh.png'\n{home}\nexport const freshAsset = fresh\n")));
    let events = h.engine_events(2).await;
    assert!(events.iter().all(|event| matches!(event, Event::Failed { .. })), "{events:?}");
    let created = copy_in(&h, "assets/pixel.png", "public/fresh.png");
    assert_eq!(created.kind, ferrobase::dev::change::ChangeKind::Create);
    h.send_one(created);
    let built = engine_event_of(&mut h, ClientPlatform::Ios).await;
    assert!(matches!(built, Event::Built { .. }), "{built:?}");
    h.stop().await;
}

/// The `built` and `failed` events until the iOS `built` or `failed` event for which `last` is true (kept, last).
async fn engine_events_until(h: &mut Harness, last: impl Fn(&Event) -> bool) -> Vec<Event> {
    let mut seen = Vec::new();
    loop {
        let event = h.event().await;
        if !matches!(event, Event::Built { .. } | Event::Failed { .. }) {
            continue;
        }
        let ios =
            matches!(&event, Event::Built { platform: ClientPlatform::Ios, .. } | Event::Failed { platform: ClientPlatform::Ios, .. });
        let done = ios && last(&event);
        seen.push(event);
        if done {
            return seen;
        }
    }
}

/// Plan nb-g40, Task 5 (R1): a file that no module uses gives no failed build of an engine; a later edit builds, and a
/// failed import is still repaired by the new file that it names.
#[tokio::test]
async fn a_file_that_no_module_uses_gives_no_native_build_and_a_new_file_for_a_failed_import_builds() {
    let mut h = ios().await;
    h.send_one(h.write("native-lab/notes.md", "# note\n\nplain text\n"));
    // The web event of the notes batch first, so that the next change is a batch of its own.
    let mut seen = Vec::new();
    loop {
        let event = h.event().await;
        let web =
            matches!(&event, Event::Built { platform: ClientPlatform::Web, .. } | Event::Failed { platform: ClientPlatform::Web, .. });
        if matches!(event, Event::Built { .. } | Event::Failed { .. }) {
            seen.push(event);
        }
        if web {
            break;
        }
    }
    h.send_one(change_home(&h, "MARKER_AFTER_NOTES"));
    seen.extend(engine_events_until(&mut h, |event| matches!(event, Event::Built { changed, .. } if changed == &["app/index.tsx"])).await);
    assert!(!seen.iter().any(|event| matches!(event, Event::Failed { .. })), "{seen:#?}");
    let (_, bundle) = h.bundle("ios").await;
    assert!(bundle.contains("MARKER_AFTER_NOTES"), "the iOS bundle has not the edit");

    let home = h.read("app/index.tsx");
    let importing = format!(
        "import {{ freshValue }} from '../lib/fresh-value'\n{home}\n(globalThis as Record<string, unknown>).freshValue = freshValue\n"
    );
    h.send_one(h.write("app/index.tsx", &importing));
    let events = h.engine_events(2).await;
    assert!(events.iter().all(|event| matches!(event, Event::Failed { .. })), "{events:#?}");
    h.send_one(h.write("lib/fresh-value.ts", "export const freshValue = 'MARKER_FRESH_VALUE'\n"));
    let events = h.engine_events(2).await;
    assert!(events.iter().all(|event| matches!(event, Event::Built { .. })), "{events:#?}");
    let (_, bundle) = h.bundle("ios").await;
    assert!(bundle.contains("MARKER_FRESH_VALUE"), "the iOS bundle has not the repair");
    h.stop().await;
}

/// Plan nb-g40, final fix wave (R1): a new module with a syntax error enters the graph in a failed task; its fix is a
/// change of a module of each engine, so the session does not drop it, and the repair reaches the bundle.
#[tokio::test]
async fn a_new_module_with_a_syntax_error_then_its_fix_builds_on_native() {
    let mut h = ios().await;
    let home = h.read("app/index.tsx");
    let importing = format!("import {{ broken }} from '../lib/broken'\n{home}\n(globalThis as Record<string, unknown>).broken = broken\n");
    let broken = h.write("lib/broken.ts", "export const broken = (\n");
    let importer = h.write("app/index.tsx", &importing);
    h.send(vec![vec![broken, importer]]);
    let events = h.engine_events(2).await;
    assert!(events.iter().all(|event| matches!(event, Event::Failed { .. })), "{events:#?}");
    h.send_one(h.write("lib/broken.ts", "export const broken = 'MARKER_BROKEN_FIXED'\n"));
    let events = h.engine_events(2).await;
    assert!(events.iter().all(|event| matches!(event, Event::Built { .. })), "{events:#?}");
    let (_, bundle) = h.bundle("ios").await;
    assert!(bundle.contains("MARKER_BROKEN_FIXED"), "the iOS bundle has not the fix");
    h.stop().await;
}

/// Plan nb-g40, Task 5 (R6): a class in a file that no module uses is an input of the native style module (the class
/// scan reads the file), so its `Create` and its `Delete` make the style module again; the file does not reach the
/// engine as an entry. No module change follows, which would make the style module again and hide a miss.
#[tokio::test]
async fn a_class_in_a_file_that_no_module_uses_reaches_the_native_style_module() {
    let mut h = ios().await;
    let (_, before) = h.bundle("ios").await;
    assert!(!before.contains("2468ac"), "the fixture has the test's color");
    h.send_one(h.write("lib/classes.md", "<p class=\"bg-[#2468ac]\"></p>\n"));
    let seen = engine_events_until(&mut h, |_| true).await;
    assert!(!seen.iter().any(|event| matches!(event, Event::Failed { .. })), "{seen:#?}");
    let (_, with_class) = h.bundle("ios").await;
    assert!(with_class.contains("#2468ac"), "the style module has not the new class");
    h.send_one(h.remove("lib/classes.md"));
    let seen = engine_events_until(&mut h, |_| true).await;
    assert!(!seen.iter().any(|event| matches!(event, Event::Failed { .. })), "{seen:#?}");
    let (_, without) = h.bundle("ios").await;
    assert!(!without.contains("2468ac"), "the style module keeps the removed class");
    h.stop().await;
}

/// Plan nb-g40, Task 5 fix round (R6): a stylesheet that Tailwind read for the native style module through `@import`,
/// with a name that is no `.css` name (so the dev module has no `require` of it, and it is no module) and outside the
/// class scan (the scan base is the entry's directory `styles/`), in a session with no web page. Its edit makes the
/// style module again, and the phone gets an update whose patch has the new value.
#[tokio::test]
async fn an_imported_stylesheet_that_is_no_module_and_outside_the_scan_reaches_the_phone() {
    let fixture = repo().join("e2e-native/fixture");
    let css = std::fs::read_to_string(fixture.join("global.css")).unwrap();
    let imports = "@import 'tailwindcss';\n@import 'uniwind';\n";
    let theme = css.strip_prefix(imports).expect("the fixture's CSS entry changed").to_string();
    assert!(theme.contains("--color-ink: #111827;"), "the fixture's theme changed");
    let layout = std::fs::read_to_string(fixture.join("app/_layout.tsx")).unwrap();
    assert!(layout.starts_with("import '../global.css'\n"), "the fixture's layout changed");
    let layout = layout.replacen("import '../global.css'", "import '../styles/global.css'", 1);
    let entry = format!("{imports}@import '../theme/tokens.pcss';\n");
    let added = [("styles/global.css", entry.as_str()), ("theme/tokens.pcss", theme.as_str()), ("app/_layout.tsx", layout.as_str())];
    let mut h = Harness::start_native(&[Platform::Ios], &added, |options| options.fast_refresh = true).await;
    h.web_only = true;
    let (mut phone, line, _) = h.phone("ios").await;
    let secret = line["secret"].as_str().unwrap().to_string();
    let (_, before) = h.bundle("ios").await;
    assert!(!before.contains("2b4d6f"), "the fixture has the test's color");
    h.send_one(h.write("theme/tokens.pcss", &theme.replacen("--color-ink: #111827;", "--color-ink: #2b4d6f;", 1)));
    let (frame, _) = phone.next_of("update").await;
    let url = frame["js"]["url"].as_str().unwrap_or_else(|| panic!("no js part: {frame}"));
    let request = Request::get(url).header("x-ferrobase-dev-secret", &secret).body(Body::empty()).unwrap();
    let response = h.request(request).await;
    assert_eq!(response.status(), StatusCode::OK);
    let code = body(response).await;
    assert!(code.contains("#2b4d6f"), "the patch has not the new value:\n{code}");
    h.stop().await;
}
