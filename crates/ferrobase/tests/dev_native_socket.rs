//! The dev socket with native clients (`docs/specs/2026-12-10-native-dev-5e-design.md`, section 9 and S5, S6): the
//! secret of a native `hello`, the state of each engine, the `log` frames, and the socket limit. The app is a copy of
//! `e2e-native/fixture`; each test waits on frames, events and HTTP answers, never on time.
#[path = "common/dev.rs"]
#[expect(dead_code, reason = "the harness is shared with the other tests of the dev session")]
mod dev;

use axum::http::StatusCode;
use dev::{DevSocket, Harness, shared_ios};
use ferrobase::dev::clients::CLOSE_SECRET;
use ferrobase::dev::events::{Event, NativeState};
use ferrobase::dev::frames::{ClientPlatform, LogLevel, MAX_CLIENT_FRAME, MAX_DEV_SOCKETS, MAX_LOG_MESSAGE};
use ferrobase::dev::native_sockets::RELOAD_FRAME;
use ferrobase::dev::rules::Action;
use ferrobase_build::Platform;
use serde_json::{Value, json};
use tokio_tungstenite::{
    connect_async,
    tungstenite::{Error, client::IntoClientRequest, http::HeaderValue},
};

/// A session on the native fixture with the native engine of `platform` only (each first build of the debug binary of
/// the tests costs about 7 s of one core).
async fn native(platform: Platform) -> Harness {
    let mut h = Harness::start_native(&[platform], &[], |_| {}).await;
    h.web_only = true;
    h
}

/// A session with the iOS engine only.
async fn ios() -> Harness {
    native(Platform::Ios).await
}

/// The home page with `marker` in place of `MARKER_HOME`, as one change.
fn change_home(h: &Harness, marker: &str) -> ferrobase::dev::change::FileChange {
    let text = h.read("app/index.tsx");
    h.write("app/index.tsx", &text.replace("MARKER_HOME", marker))
}

/// The next event that `pick` takes; the events before it are skipped.
async fn next_event<T>(h: &mut Harness, mut pick: impl FnMut(Event) -> Option<T>) -> T {
    loop {
        if let Some(found) = pick(h.event().await) {
            return found;
        }
    }
}

/// A native `hello` of the head line `head` with the secret `secret` (none: no `secret` field).
async fn hello_with_secret(h: &Harness, head: &Value, secret: Option<&str>) -> DevSocket {
    let client = head["client"].as_str().unwrap();
    let mut socket = h.connect(client).await;
    let mut hello =
        json!({"t": "hello", "client": client, "session": head["session"], "build": head["build"], "platform": head["platform"]});
    if let Some(secret) = secret {
        hello["secret"] = json!(secret);
    }
    socket.send(hello).await;
    socket
}

/// S5.
#[tokio::test]
async fn a_native_hello_with_a_wrong_secret_is_closed() {
    // Another session: the shared session of this test binary (ruling 1 of Task 16: one first build less).
    let (other_head, _) = shared_ios().bundle("ios").await;
    let other_secret = other_head["secret"].as_str().unwrap().to_string();
    let mut h = ios().await;
    let (head, _) = h.bundle("ios").await;
    let secret = head["secret"].as_str().unwrap().to_string();
    let mut wrong = secret.clone().into_bytes();
    wrong[42] = if wrong[42] == b'A' { b'B' } else { b'A' };
    let wrong = String::from_utf8(wrong).unwrap();
    for given in [None, Some(wrong.as_str()), Some(other_secret.as_str()), Some("")] {
        let mut socket = hello_with_secret(&h, &head, given).await;
        let (code, before) = socket.close_code().await;
        assert_eq!(code, Some(CLOSE_SECRET), "{given:?}");
        assert!(before.is_empty(), "a frame before the close: {before:?}");
        assert!(h.clients.ids().is_empty(), "the client is registered: {:?}", h.clients.ids());
    }
    // A native platform with no engine (this session has iOS only): no bundle of this session can name it.
    let mut socket = h.connect(head["client"].as_str().unwrap()).await;
    socket
        .send(json!({
            "t": "hello", "client": head["client"], "session": head["session"], "build": head["build"],
            "platform": "android", "secret": secret,
        }))
        .await;
    assert_eq!(socket.close_code().await, (Some(CLOSE_SECRET), Vec::new()));
    assert!(h.clients.ids().is_empty());
    // The good secret is let in; it is the first `native` event of the test.
    let mut good = hello_with_secret(&h, &head, Some(&secret)).await;
    assert_eq!(good.next().await, json!({"t": "ready", "build": 1}));
    let (client, state) = next_event(&mut h, |event| match event {
        Event::Native { client, state, .. } => Some((client, state)),
        _ => None,
    })
    .await;
    assert_eq!((client.as_str(), state), (head["client"].as_str().unwrap(), NativeState::Connected));
    h.stop().await;
}

#[tokio::test]
async fn a_native_hello_registers_with_the_engine_of_its_platform() {
    let mut h = ios().await;
    let (mut phone, head, ready) = h.phone("ios").await;
    assert_eq!(ready, json!({"t": "ready", "build": 1}));
    let client = head["client"].as_str().unwrap().to_string();
    let connected = next_event(&mut h, |event| match event {
        Event::Native { client, platform, state, .. } => Some((client, platform, state)),
        _ => None,
    })
    .await;
    assert_eq!(connected, (client.clone(), ClientPlatform::Ios, NativeState::Connected));
    assert_eq!(h.clients.ids(), std::slice::from_ref(&client));
    h.send_one(change_home(&h, "MARKER_REGISTERED"));
    let (reload, _) = phone.next_of("reload").await;
    assert_eq!(reload["build"], 2, "{reload}");
    phone.send(json!({"t": "applied", "build": 2, "result": "reload"})).await;
    let applied = next_event(&mut h, |event| match event {
        Event::Applied { client, platform, build, result } => Some((client, platform, build, result)),
        _ => None,
    })
    .await;
    assert_eq!(applied, (client.clone(), ClientPlatform::Ios, 2, Action::Reload));
    phone.close().await;
    let gone = next_event(&mut h, |event| match event {
        Event::Native { client, state: NativeState::Gone, .. } => Some(client),
        _ => None,
    })
    .await;
    assert_eq!(gone, client);
    h.stop().await;
}

#[tokio::test]
async fn two_clients_of_one_platform_have_their_own_ids_and_seq() {
    let mut h = ios().await;
    let (mut first, first_head, _) = h.phone("ios").await;
    let (mut second, second_head, _) = h.phone("ios").await;
    assert_ne!(first_head["client"], second_head["client"]);
    let mut ids = vec![first_head["client"].as_str().unwrap().to_string(), second_head["client"].as_str().unwrap().to_string()];
    ids.sort();
    assert_eq!(h.clients.ids(), ids);
    h.send_one(change_home(&h, "MARKER_TWO_PHONES"));
    h.engine_events(2).await;
    for phone in [&mut first, &mut second] {
        let (reload, before) = phone.next_of("reload").await;
        assert_eq!((reload["build"].as_u64(), before.len()), (Some(2), 0), "{reload}");
    }
    // Each phone reloads: a new bundle and a new socket, with a new id.
    first.close().await;
    second.close().await;
    let (first, again_head, ready) = h.phone("ios").await;
    assert_eq!(ready, json!({"t": "ready", "build": 2}));
    assert_ne!(again_head["client"], first_head["client"]);
    let (mut second, _, ready) = h.phone("ios").await;
    assert_eq!(ready, json!({"t": "ready", "build": 2}));
    // A reload of one gives the other no frame: its next frame is the reload of the next change.
    first.close().await;
    let (_first, _, ready) = h.phone("ios").await;
    assert_eq!(ready, json!({"t": "ready", "build": 2}));
    let home = h.read("app/index.tsx");
    h.send_one(h.write("app/index.tsx", &home.replace("MARKER_TWO_PHONES", "MARKER_THIRD")));
    let (reload, before) = second.next_of("reload").await;
    assert_eq!((reload["build"].as_u64(), before.len()), (Some(3), 0), "{reload} {before:?}");
    h.stop().await;
}

/// S6, on the router of the session: the engines are numbered in the order of their start (web 1, then the native
/// engine 2).
#[tokio::test]
async fn a_native_payload_needs_the_secret() {
    let h = shared_ios();
    let (head, _) = h.bundle("ios").await;
    let secret = head["secret"].as_str().unwrap();
    let path = "/__ferrobase/dev/payload/2/hmr_patch_1.js";
    assert_eq!(h.get_with(path, None).await.status(), StatusCode::FORBIDDEN);
    let request = axum::http::Request::get(path).header("x-ferrobase-dev-secret", secret).body(axum::body::Body::empty()).unwrap();
    assert_eq!(h.request(request).await.status(), StatusCode::NOT_FOUND, "with the secret");
    assert_eq!(h.get_with("/__ferrobase/dev/payload/1/hmr_patch_1.js", None).await.status(), StatusCode::NOT_FOUND);
}

/// Review Focus 3: a phone whose bundle is of an earlier start of the dev server (another secret) is closed with
/// 4003 and gets no frame; the shell then reloads one time (Task 11, `a_close_with_4003_reloads_one_time`). Its
/// `/message` socket gets nothing: the close is the only signal.
#[tokio::test]
async fn a_native_hello_with_the_secret_of_an_earlier_session_is_closed_with_4003() {
    // The earlier session: the shared session of this test binary, which started before this one.
    let (earlier, _) = shared_ios().bundle("ios").await;
    let mut h = ios().await;
    assert_ne!(h.bundle("ios").await.0["session"], earlier["session"]);
    let message = h.stock_socket("/message?role=ios").await;
    h.stock.until_message_sockets(1).await;
    let mut socket = hello_with_secret(&h, &earlier, earlier["secret"].as_str()).await;
    let (code, before) = socket.close_code().await;
    assert_eq!(code, Some(CLOSE_SECRET));
    assert!(before.is_empty(), "a frame before the close: {before:?}");
    assert!(h.clients.ids().is_empty(), "the client is registered: {:?}", h.clients.ids());
    // A change after the refused phone: the platform has no dev socket, so its reload goes by `/message`; the frame is
    // the first and only one on the socket, so no frame came for the refused `hello`.
    h.send_one(change_home(&h, "MARKER_EARLIER"));
    let built = next_event(&mut h, |event| match event {
        Event::Built { platform: ClientPlatform::Ios, action, .. } => Some(action),
        _ => None,
    })
    .await;
    assert_eq!(built, Action::Reload);
    assert_eq!(message.close_and_read().await, [RELOAD_FRAME]);
    h.stop().await;
}

/// Ruling 2 of Task 16: a task of the engine that changes nothing that a phone runs does not raise the build number
/// that a phone is compared with, so a phone that connects again after it gets `ready`, not a needless reload.
#[tokio::test]
async fn a_no_op_change_does_not_raise_the_build_of_a_phone() {
    let mut h = ios().await;
    let (phone, head, ready) = h.phone("ios").await;
    assert_eq!(ready, json!({"t": "ready", "build": 1}));
    // A file of the app that no module imports: the engine runs a task, and no client gets an update.
    h.send_one(h.write("lib/not-imported.ts", "export const unused = 'MARKER_UNUSED'\n"));
    let (build, action) = next_event(&mut h, |event| match event {
        Event::Built { platform: ClientPlatform::Ios, build, action, .. } => Some((build, action)),
        _ => None,
    })
    .await;
    assert_eq!((build, action), (1, Action::None), "the no-op task raised the build or reloaded");
    phone.close().await;
    let (_again, first) = h.phone_hello(&head, 1).await;
    assert_eq!(first, json!({"t": "ready", "build": 1}), "a phone that connects again after a no-op task reloads");
    let (head, text) = h.bundle("ios").await;
    assert_eq!(head["build"], 1);
    assert!(!text.contains("MARKER_UNUSED"));
    // A real change after it still raises the build by one.
    h.send_one(change_home(&h, "MARKER_AFTER_NO_OP"));
    let build = next_event(&mut h, |event| match event {
        Event::Built { platform: ClientPlatform::Ios, build, .. } => Some(build),
        _ => None,
    })
    .await;
    assert_eq!(build, 2);
    let (head, text) = h.bundle("ios").await;
    assert_eq!(head["build"], 2);
    assert!(text.contains("MARKER_AFTER_NO_OP"));
    h.stop().await;
}

#[tokio::test]
async fn a_log_frame_is_an_event_and_a_safe_line() {
    let mut h = native(Platform::Android).await;
    let (mut phone, head, _) = h.phone("android").await;
    phone.send(json!({"t": "log", "level": "error", "message": "bad \u{1b}[2J thing"})).await;
    let log = next_event(&mut h, |event| match event {
        Event::Log { client, platform, level, message } => Some((client, platform, level, message)),
        _ => None,
    })
    .await;
    assert_eq!(log, (head["client"].as_str().unwrap().to_string(), ClientPlatform::Android, LogLevel::Error, "bad \u{1b}[2J thing".into()));
    // The event line escapes the control character.
    let line = Event::Log { client: "c".into(), platform: ClientPlatform::Android, level: LogLevel::Error, message: log.3 }.line();
    assert!(!line.contains('\u{1b}'), "{line}");
    h.stop().await;
}

/// Review 13, item 2 (the plan's `a_log_frame_over_the_limit_closes_the_socket`, changed): a `log` frame over 16 KiB is
/// dropped and the socket stays; a frame over 64 KiB closes the socket.
#[tokio::test]
async fn a_log_frame_over_16_kib_is_dropped_and_one_over_64_kib_closes_the_socket() {
    let mut h = ios().await;
    let (mut phone, _, _) = h.phone("ios").await;
    phone.send(json!({"t": "log", "level": "log", "message": "x".repeat(MAX_LOG_MESSAGE + 1)})).await;
    phone.send(json!({"t": "log", "level": "log", "message": "after the long one"})).await;
    let message = next_event(&mut h, |event| match event {
        Event::Log { message, .. } => Some(message),
        _ => None,
    })
    .await;
    assert_eq!(message, "after the long one", "the long frame made an event, or the socket closed");
    phone.send_text(json!({"t": "log", "level": "log", "message": "y".repeat(MAX_CLIENT_FRAME)}).to_string()).await;
    let (_, before) = phone.close_code().await;
    assert!(before.is_empty(), "{before:?}");
    h.stop().await;
}

/// Review 15, item 1: a full build of a native engine that fails before it builds (two route files of one route) keeps
/// its errors: a phone that connects after it gets them in `ready`, as a web page does.
#[tokio::test]
async fn a_failed_full_build_gives_its_errors_to_a_phone_that_connects() {
    let mut h = ios().await;
    h.send_one(h.write("app/second/index.tsx", "export default function S() { return null }\n"));
    let errors = next_event(&mut h, |event| match event {
        Event::Failed { platform: ClientPlatform::Ios, errors, .. } => Some(errors),
        _ => None,
    })
    .await;
    assert_eq!(errors[0].code, "route_conflict", "{errors:?}");
    let (_phone, _, ready) = h.phone("ios").await;
    assert_eq!(ready["t"], "ready", "{ready}");
    assert_eq!(ready["error"]["kind"], "build", "{ready}");
    assert_eq!(ready["error"]["errors"][0]["code"], "route_conflict", "the phone got no error of the failed full build: {ready}");
    h.stop().await;
}

#[tokio::test]
async fn a_web_page_is_not_changed_by_a_native_engine() {
    let mut h = ios().await;
    let (mut web, ready) = h.socket().await;
    assert_eq!(ready, json!({"t": "ready", "build": 1}));
    // The page opens the home route, so the web engine gives it the change.
    h.visit(&mut web, "app/index.tsx").await;
    let (_phone, _, _) = h.phone("ios").await;
    h.send_one(change_home(&h, "MARKER_WEB"));
    let events = h.engine_events(2).await;
    match &events[0] {
        Event::Built { platform, build, action, .. } => assert_eq!((*platform, *build, *action), (ClientPlatform::Web, 2, Action::Reload)),
        other => panic!("{other:?}"),
    }
    let (reload, before) = web.next_of("reload").await;
    assert_eq!((reload["build"].as_u64(), before.len()), (Some(2), 0), "{reload} {before:?}");
    assert_eq!(reload["reason"], "no fast refresh");
    // One frame for the batch: the next frame is of the next batch.
    h.send_one(h.write("public/probe.txt", "probe\n"));
    let (next, before) = web.next_of("reload").await;
    assert_eq!((next["build"].as_u64(), before.len()), (Some(3), 0), "{next} {before:?}");
    h.stop().await;
}

#[tokio::test]
async fn a_phone_on_another_engine_build_gets_no_reload_loop() {
    let mut h = ios().await;
    // A Public file: only the web engine works, and its build goes ahead of the iOS build.
    h.send_one(h.write("public/probe.txt", "probe\n"));
    let web_build = next_event(&mut h, |event| match event {
        Event::Built { platform: ClientPlatform::Web, build, .. } => Some(build),
        _ => None,
    })
    .await;
    assert_eq!(web_build, 2);
    for _ in 0..3 {
        let (phone, head, first) = h.phone("ios").await;
        assert_eq!(head["build"], 1);
        assert_eq!(first, json!({"t": "ready", "build": 1}), "a phone of the iOS build got no ready");
        phone.close().await;
    }
    // One iOS change while the phone is away: its `hello` with the old build gets exactly one reload.
    let (head, _) = h.bundle("ios").await;
    h.send_one(
        h.write("lib/platform.native.ts", &format!("{}\nexport const probe = 'MARKER_NATIVE_ONLY'\n", h.read("lib/platform.native.ts"))),
    );
    let ios_build = next_event(&mut h, |event| match event {
        Event::Built { platform: ClientPlatform::Ios, build, .. } => Some(build),
        _ => None,
    })
    .await;
    assert_eq!(ios_build, 2);
    let (mut away, first) = h.phone_hello(&head, 1).await;
    assert_eq!(first["t"], "reload", "{first}");
    assert_eq!(first["build"], 2);
    assert_eq!(away.close_code().await.1, Vec::<Value>::new(), "more than one frame");
    let (phone, head, first) = h.phone("ios").await;
    assert_eq!(head["build"], 2);
    assert_eq!(first, json!({"t": "ready", "build": 2}));
    phone.close().await;
    h.stop().await;
}

/// Spec 9: a native client is one of the 32 dev sockets.
#[tokio::test]
async fn a_native_client_counts_in_the_limit_of_32_dev_sockets() {
    let h = ios().await;
    // Pages after `hello`: a socket that says nothing would close at the hello limit.
    let mut open = Vec::new();
    for _ in 0..MAX_DEV_SOCKETS - 1 {
        open.push(h.socket().await.0);
    }
    let (phone, _, ready) = h.phone("ios").await;
    assert_eq!(ready["t"], "ready");
    let url = format!("ws://127.0.0.1:{}/__ferrobase/dev/ws", h.port);
    match connect_async(url.into_client_request().unwrap()).await {
        Err(Error::Http(response)) => assert_eq!(response.status().as_u16(), 503),
        other => panic!("the 33rd socket was let in: {:?}", other.map(|_| ())),
    }
    drop(phone);
    drop(open);
    h.stop().await;
}

/// Carried item 2 of Task 14: the sync socket of `dev` takes the origins of the listener (spec 13): the Android
/// emulator's host with the port is let in, and a loopback name with another port is not.
#[tokio::test]
async fn the_sync_socket_takes_the_origins_of_the_listener() {
    let h = native(Platform::Android).await;
    let upgrade = |host: String, origin: String| {
        let port = h.port;
        async move {
            let mut request = format!("ws://127.0.0.1:{port}/ws").into_client_request().unwrap();
            request.headers_mut().insert("host", HeaderValue::from_str(&host).unwrap());
            request.headers_mut().insert("origin", HeaderValue::from_str(&origin).unwrap());
            match connect_async(request).await {
                Ok(_) => Ok(()),
                Err(Error::Http(response)) => Err(response.status().as_u16()),
                Err(other) => panic!("{other}"),
            }
        }
    };
    let port = h.port;
    assert_eq!(upgrade(format!("10.0.2.2:{port}"), format!("http://10.0.2.2:{port}")).await, Ok(()));
    assert_eq!(upgrade(format!("localhost:{port}"), format!("http://localhost:{port}")).await, Ok(()));
    assert_eq!(upgrade(format!("localhost:{port}"), format!("http://localhost:{}", port.wrapping_add(1))).await, Err(403));
    h.stop().await;
}

/// Review 16, item 2: the session reads the app's native id at the start (the One config of the fixture), so before any
/// bundle request a reload by `/message` goes to the app's socket and not to the socket of another app on the port.
#[tokio::test]
async fn before_a_bundle_request_a_reload_by_message_goes_only_to_the_app() {
    let mut h = native(Platform::Android).await;
    let other = h.stock_socket("/message?device=d&app=org.other.app&clientid=BridgelessDevSupportManager").await;
    let own = h.stock_socket("/message?device=d&app=org.ferrobase.e2e.fixture&clientid=BridgelessDevSupportManager").await;
    h.stock.until_message_sockets(2).await;
    // A new route: a reload, and Android has no dev socket, so it goes by `/message`.
    h.send_one(h.write("app/third.tsx", "export default function Third() {\n    return null\n}\n"));
    let events = h.engine_events(2).await;
    assert!(events.iter().all(|event| matches!(event, Event::Built { action: Action::Reload, .. })), "{events:?}");
    assert_eq!(other.close_and_read().await, Vec::<String>::new());
    assert_eq!(own.close_and_read().await, [RELOAD_FRAME]);
    h.stop().await;
}

/// A session with the iOS engine and Fast Refresh on (the web engine is engine 1, the iOS engine is engine 2).
async fn ios_with_fast_refresh() -> Harness {
    let mut h = Harness::start_native(&[Platform::Ios], &[], |options| options.fast_refresh = true).await;
    h.web_only = true;
    h
}

/// The home page with `marker`, and a loop whose closures read their own turn (the lowering step makes the copy per turn
/// that Hermes needs). The loop is not exported, so the module stays a component boundary.
fn change_home_with_loop(h: &Harness, marker: &str) -> ferrobase::dev::change::FileChange {
    let text = h.read("app/index.tsx").replace("MARKER_HOME", marker);
    let looped = format!(
        "{text}\nconst loopValues: (() => number)[] = []\nfor (let i = 0; i < 3; i++) {{\n    loopValues.push(() => i)\n}}\n(globalThis as Record<string, unknown>).__loopValues = loopValues.length\n"
    );
    h.write("app/index.tsx", &looped)
}

/// The status and the text of a GET of `url`, with the secret header when given.
async fn payload(h: &Harness, url: &str, secret: Option<&str>) -> (StatusCode, String) {
    let mut request = axum::http::Request::get(url);
    if let Some(secret) = secret {
        request = request.header("x-ferrobase-dev-secret", secret);
    }
    let response = h.request(request.body(axum::body::Body::empty()).unwrap()).await;
    (response.status(), dev::body(response).await)
}

/// The payload file name of an `update` frame of the engine `engine`.
fn file_of(frame: &Value, engine: u64) -> String {
    let url = frame["js"]["url"].as_str().unwrap_or_else(|| panic!("no js part: {frame}"));
    url.strip_prefix(&format!("/__ferrobase/dev/payload/{engine}/")).unwrap_or_else(|| panic!("{frame}")).to_string()
}

#[tokio::test]
async fn a_component_change_gives_a_native_client_an_update_with_a_payload_url() {
    let mut h = ios_with_fast_refresh().await;
    let (mut phone, head, _) = h.phone("ios").await;
    let secret = head["secret"].as_str().unwrap().to_string();
    h.send_one(change_home_with_loop(&h, "MARKER_NATIVE_UPDATE"));
    let events = h.engine_events(2).await;
    let action = events.iter().find_map(|event| match event {
        Event::Built { platform: ClientPlatform::Ios, action, .. } => Some(*action),
        _ => None,
    });
    assert_eq!(action, Some(Action::Refresh), "{events:?}");
    let (frame, before) = phone.next_of("update").await;
    assert_eq!(before.len(), 0, "{before:?}");
    let file = file_of(&frame, 2);
    assert_eq!((frame["build"].as_u64(), frame["js"]["seq"].as_u64(), frame.get("css")), (Some(2), Some(1), None), "{frame}");
    let url = frame["js"]["url"].as_str().unwrap();
    assert_eq!(payload(&h, url, None).await.0, StatusCode::FORBIDDEN, "no secret");
    let (status, code) = payload(&h, url, Some(&secret)).await;
    assert_eq!(status, StatusCode::OK, "{code}");
    assert!(code.contains("MARKER_NATIVE_UPDATE"), "{code}");
    assert!(!code.contains("let i"), "the loop of the patch keeps its let binding:\n{code}");
    let statement = format!("__rolldown_runtime__.payloadDelivered(\"{file}\");");
    assert!(code.lines().any(|line| line == statement), "no delivery statement:\n{code}");
    h.stop().await;
}

/// Review of stage 2, item 5: the style module is the last of `changedIds` in the frame, because the walk of the runtime
/// takes the last id first and the style module has to run before the components that use its classes.
#[tokio::test]
async fn the_style_module_is_last_in_the_changed_ids_of_the_frame() {
    let mut h = ios_with_fast_refresh().await;
    let (mut phone, _, _) = h.phone("ios").await;
    let css = h.read("global.css");
    assert!(css.contains("--color-ink: #111827;"), "the fixture's CSS entry changed");
    // The CSS file is the first change of the batch, so a frame that keeps the order of the batch has it first.
    let css_change = h.write("global.css", &css.replacen("--color-ink: #111827;", "--color-ink: #13579b;", 1));
    h.send(vec![vec![css_change, change_home(&h, "MARKER_IDS_ORDER")]]);
    h.engine_events(2).await;
    let (frame, _) = phone.next_of("update").await;
    let ids: Vec<&str> = frame["js"]["changedIds"].as_array().unwrap().iter().map(|id| id.as_str().unwrap()).collect();
    assert!(ids.len() >= 2, "{frame}");
    assert!(ids.last().is_some_and(|id| id.ends_with(".css")), "the style module is not last: {ids:?}");
    assert_eq!(ids.iter().filter(|id| id.ends_with(".css")).count(), 1, "{ids:?}");
    h.stop().await;
}

#[tokio::test]
async fn with_no_fast_refresh_a_native_client_gets_reload() {
    let h = ios().await;
    let (mut phone, _, _) = h.phone("ios").await;
    h.send_one(change_home(&h, "MARKER_NATIVE_NO_REFRESH"));
    let (frame, before) = phone.next_of("reload").await;
    assert_eq!((frame["build"].as_u64(), frame["reason"].as_str(), before.len()), (Some(2), Some("no fast refresh"), 0), "{frame}");
    h.stop().await;
}

#[tokio::test]
async fn a_native_client_and_a_web_page_get_their_own_updates_for_one_change() {
    let mut h = ios_with_fast_refresh().await;
    let (mut web, _) = h.socket().await;
    h.visit(&mut web, "app/index.tsx").await;
    let (mut phone, _, _) = h.phone("ios").await;
    h.send_one(change_home(&h, "MARKER_BOTH"));
    h.engine_events(2).await;
    let (web_frame, _) = web.next_of("update").await;
    let (phone_frame, _) = phone.next_of("update").await;
    let (web_file, phone_file) = (file_of(&web_frame, 1), file_of(&phone_frame, 2));
    assert_eq!((web_frame["js"]["seq"].as_u64(), phone_frame["js"]["seq"].as_u64()), (Some(1), Some(1)));
    assert!(web_file.ends_with(".js") && phone_file.ends_with(".js"), "{web_file} {phone_file}");
    h.stop().await;
}

#[tokio::test]
async fn a_web_patch_and_a_native_patch_both_stay_served() {
    let mut h = ios_with_fast_refresh().await;
    let (mut web, _) = h.socket().await;
    h.visit(&mut web, "app/index.tsx").await;
    let (mut phone, head, _) = h.phone("ios").await;
    let secret = head["secret"].as_str().unwrap().to_string();
    let mut urls = Vec::new();
    for marker in ["MARKER_STAYS_1", "MARKER_STAYS_2"] {
        let home = h.read("app/index.tsx");
        let previous = if marker == "MARKER_STAYS_1" { "MARKER_HOME" } else { "MARKER_STAYS_1" };
        h.send_one(h.write("app/index.tsx", &home.replace(previous, marker)));
        h.engine_events(2).await;
        let (web_frame, _) = web.next_of("update").await;
        let (phone_frame, _) = phone.next_of("update").await;
        for (frame, engine, socket) in [(&web_frame, 1, &mut web), (&phone_frame, 2, &mut phone)] {
            let file = file_of(frame, engine);
            socket.send(json!({"t": "delivered", "file": file})).await;
            socket.send(json!({"t": "applied", "build": frame["build"], "result": "refresh"})).await;
            urls.push((frame["js"]["url"].as_str().unwrap().to_string(), engine == 2));
        }
    }
    assert_eq!(urls.len(), 4);
    for (url, native) in &urls {
        let (status, code) = payload(&h, url, native.then_some(secret.as_str())).await;
        assert_eq!(status, StatusCode::OK, "{url}: {code}");
    }
    h.stop().await;
}

/// The debug fingerprint of the app copy of `h` for `platform`, as the session computes it.
fn debug_fingerprint(h: &Harness, platform: Platform) -> String {
    ferrobase_build::debug_fingerprint(&h.app, platform, ferrobase_build::BYTECODE_VERSION).unwrap().value
}

/// A native `hello` of a bundle head `head` that carries `fingerprint` (none: the field is absent); the socket and its
/// first frame.
async fn phone_with_fingerprint(h: &Harness, head: &Value, fingerprint: Option<&str>) -> (DevSocket, Value) {
    let client = head["client"].as_str().unwrap();
    let mut socket = h.connect(client).await;
    let mut hello = json!({
        "t": "hello", "client": client, "session": head["session"], "build": head["build"],
        "platform": head["platform"], "secret": head["secret"],
    });
    if let Some(fingerprint) = fingerprint {
        hello["fingerprint"] = json!(fingerprint);
    }
    socket.send(hello).await;
    let first = socket.next().await;
    (socket, first)
}

/// The `fingerprint` and the `warning` of the next `native` event that says `connected`.
async fn connected_event(h: &mut Harness) -> (Option<String>, Option<String>) {
    next_event(h, |event| match event {
        Event::Native { state: NativeState::Connected, fingerprint, warning, .. } => Some((fingerprint, warning)),
        _ => None,
    })
    .await
}

/// F3: another fingerprint is a warning in the event, in the log and on the phone; the phone stays registered.
#[tokio::test]
async fn a_native_hello_with_another_fingerprint_gets_a_warning_and_stays() {
    let mut h = ios().await;
    let ours = debug_fingerprint(&h, Platform::Ios);
    let (head, _) = h.bundle("ios").await;
    let (mut phone, ready) = phone_with_fingerprint(&h, &head, Some("0123456789abcdef0123")).await;
    assert_eq!(ready["t"], "ready", "{ready}");
    let message =
        format!("the debug binary was built for another native set (0123456789abcdef0123, now {ours}): build the debug binary again");
    let (fingerprint, warning) = connected_event(&mut h).await;
    assert_eq!((fingerprint.as_deref(), warning.as_deref()), (Some("0123456789abcdef0123"), Some(message.as_str())));
    assert_eq!(phone.next().await, json!({"t": "warn", "message": message}));
    assert_eq!(h.clients.ids(), [head["client"].as_str().unwrap().to_string()], "the client is not registered");
    // The client is not refused: a change still gives it its frame, and no second warning comes before it.
    h.send_one(change_home(&h, "MARKER_WARNED"));
    let (reload, before) = phone.next_of("reload").await;
    assert_eq!((reload["build"].as_u64(), before.len()), (Some(2), 0), "{reload} {before:?}");
    h.stop().await;
}

#[tokio::test]
async fn the_same_fingerprint_gives_no_warning() {
    let mut h = ios().await;
    let ours = debug_fingerprint(&h, Platform::Ios);
    let (head, _) = h.bundle("ios").await;
    let (mut phone, ready) = phone_with_fingerprint(&h, &head, Some(&ours)).await;
    assert_eq!(ready["t"], "ready", "{ready}");
    assert_eq!(connected_event(&mut h).await, (Some(ours), None));
    h.send_one(change_home(&h, "MARKER_SAME"));
    assert_eq!(phone.next().await["t"], "reload", "a frame came between ready and the reload");
    h.stop().await;
}

#[tokio::test]
async fn no_fingerprint_gives_no_warning() {
    let mut h = ios().await;
    let (head, _) = h.bundle("ios").await;
    let (mut phone, ready) = phone_with_fingerprint(&h, &head, None).await;
    assert_eq!(ready["t"], "ready", "{ready}");
    assert_eq!(connected_event(&mut h).await, (None, None));
    h.send_one(change_home(&h, "MARKER_NONE"));
    assert_eq!(phone.next().await["t"], "reload", "a frame came between ready and the reload");
    h.stop().await;
}

/// Review 36, item 3: a Config batch that leaves `package.json` unreadable keeps the last good fingerprint, so one bad
/// save does not clear the compare.
#[tokio::test]
async fn an_unreadable_package_json_keeps_the_last_good_fingerprint() {
    let mut h = ios().await;
    let before = debug_fingerprint(&h, Platform::Ios);
    // The build reads this file, so it must stay valid; a listed native file that is missing makes the fingerprint fail.
    let mut package: Value = serde_json::from_str(&h.read("package.json")).unwrap();
    package["ferrobase"] = json!({"nativeFiles": {"ios": ["ios-extra/Missing.plist"]}});
    h.send_one(h.write("package.json", &package.to_string()));
    h.engine_events(2).await;
    assert!(ferrobase_build::debug_fingerprint(&h.app, Platform::Ios, ferrobase_build::BYTECODE_VERSION).is_err());
    let (head, _) = h.bundle("ios").await;
    let (_phone, _) = phone_with_fingerprint(&h, &head, Some("0123456789abcdef0123")).await;
    let (_, warning) = connected_event(&mut h).await;
    let message =
        format!("the debug binary was built for another native set (0123456789abcdef0123, now {before}): build the debug binary again");
    assert_eq!(warning.as_deref(), Some(message.as_str()));
    h.stop().await;
}

/// A Config change (here a key of `package.json` that is an input of the fingerprint) makes the session compute the
/// debug fingerprint again: the value of the old app is a warning, the value of the new app is not.
#[tokio::test]
async fn a_package_json_change_computes_the_fingerprint_again() {
    let mut h = ios().await;
    let before = debug_fingerprint(&h, Platform::Ios);
    let mut package: Value = serde_json::from_str(&h.read("package.json")).unwrap();
    package["op-sqlite"] = json!({"sqliteVec": true});
    h.send_one(h.write("package.json", &package.to_string()));
    h.engine_events(2).await;
    let after = debug_fingerprint(&h, Platform::Ios);
    assert_ne!(before, after, "the change of package.json is no input of the fingerprint");
    let (head, _) = h.bundle("ios").await;
    let (old, _) = phone_with_fingerprint(&h, &head, Some(&before)).await;
    let (_, warning) = connected_event(&mut h).await;
    assert_eq!(
        warning.as_deref(),
        Some(format!("the debug binary was built for another native set ({before}, now {after}): build the debug binary again").as_str())
    );
    // The same client id connects again only after its first socket closed.
    old.close().await;
    next_event(&mut h, |event| matches!(event, Event::Native { state: NativeState::Gone, .. }).then_some(())).await;
    let (_new, _) = phone_with_fingerprint(&h, &head, Some(&after)).await;
    assert_eq!(connected_event(&mut h).await, (Some(after), None));
    h.stop().await;
}
