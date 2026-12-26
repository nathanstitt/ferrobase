//! `ferrobase dev` (`docs/specs/2026-12-07-build-5d-web-dev-design.md`, sections 5, 14 and 17): the real binary on a
//! copy of `e2e/fixture-dev`, with the real file watcher. Each wait is on a line of stdout or stderr, an HTTP answer or
//! a frame of a dev socket; `HANG_GUARD` is a failure, not a wait.
use crate::common;
use crate::dev;
use crate::dev_server;

use std::{
    io::{Read, Write},
    net::{TcpStream, UdpSocket},
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
};

use common::ferrobase;
use dev_server::{DevServer, dev_command, dev_copy, spawn_dev_command, start_dev, start_dev_command};
use ferrobase_sync::test_support::HANG_GUARD;
use serde_json::{Value, json};

/// The text of `app/index.tsx` after the change of a test.
const CHANGED_INDEX: &str =
    "import { Counter } from './Counter'\n\nexport default function Home() {\n    return <div data-changed=\"1\"><Counter /></div>\n}\n";

/// The status and the body of a request of the text `head` (the request line and the headers, with no end line).
fn raw(port: u16, head: &str) -> (u16, String) {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream.set_read_timeout(Some(HANG_GUARD)).unwrap();
    stream.write_all(format!("{head}\r\nConnection: close\r\n\r\n").as_bytes()).unwrap();
    let mut answer = Vec::new();
    let mut buffer = [0u8; 8192];
    loop {
        match stream.read(&mut buffer) {
            Ok(0) => break,
            Ok(count) => answer.extend_from_slice(&buffer[..count]),
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock || error.kind() == std::io::ErrorKind::TimedOut => {
                panic!("no answer to {head:?} within the hang guard")
            }
            Err(_) => break,
        }
        // An upgrade answer has no body and keeps the connection.
        if answer.starts_with(b"HTTP/1.1 101") && answer.windows(4).any(|w| w == b"\r\n\r\n") {
            break;
        }
    }
    let text = String::from_utf8_lossy(&answer).to_string();
    let status = text.split(' ').nth(1).unwrap_or_else(|| panic!("no status: {text:?}")).parse().unwrap();
    let body = text.split_once("\r\n\r\n").map_or_default(|(_, body)| body.to_string());
    (status, body)
}

/// The request line and `Host` of a GET of `path`.
fn get_head(port: u16, path: &str) -> String {
    format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}")
}

/// The headers of a WebSocket upgrade of the dev socket.
fn upgrade_head(port: u16, origin: &str) -> String {
    format!(
        "{}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nOrigin: {origin}",
        get_head(port, "/__ferrobase/dev/ws")
    )
}

/// The output of `command`, which must end; `HANG_GUARD` is a failure.
fn finished(mut command: Command) -> Output {
    let child = command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    let pid = child.id().to_string();
    let (ended, end) = std::sync::mpsc::channel();
    ferrobase_log::spawn_thread(move || {
        let _ = ended.send(child.wait_with_output());
    });
    end.recv_timeout(HANG_GUARD)
        .unwrap_or_else(|_| {
            let _ = Command::new("kill").args(["-KILL", &pid]).status();
            panic!("the command did not end within the hang guard")
        })
        .unwrap()
}

/// Each path below `app` but `node_modules`, sorted.
fn paths_of(app: &Path) -> Vec<PathBuf> {
    let mut paths: Vec<PathBuf> = walkdir::WalkDir::new(app)
        .into_iter()
        .filter_entry(|entry| entry.file_name() != "node_modules")
        .filter_map(Result::ok)
        .map(|entry| entry.path().strip_prefix(app).unwrap().to_path_buf())
        .collect();
    paths.sort();
    paths
}

/// Writes `CHANGED_INDEX` to the app's `app/index.tsx` and gives the next event, which must be `built` of that file.
fn write_and_build(server: &mut DevServer, app: &Path) -> Value {
    std::fs::write(app.join("app/index.tsx"), CHANGED_INDEX).unwrap();
    let built = server.next_event();
    assert_eq!(built["event"], "built", "{built}");
    assert_eq!(built["changed"], json!(["app/index.tsx"]), "{built}");
    built
}

/// The value of the field `name` of the event line `line` (`name=value`, a whole token).
fn field_of<'a>(line: &'a str, name: &str) -> &'a str {
    let prefix = format!("{name}=");
    line.split_whitespace().find_map(|token| token.strip_prefix(&prefix)).unwrap_or_else(|| panic!("no {name}: {line}"))
}

/// The settings event of server code of `server` (`RUST_LOG=info`).
fn settings_line(server: &DevServer) -> String {
    server.wait_stderr(|line| line.contains("server_code_settings"));
    server.stderr_now().into_iter().find(|line| line.contains("server_code_settings")).unwrap_or_default()
}

/// T6b of the g105 fix wave: with no value, `dev` resolves the defaults of g105: 2 idle runtimes on each shared thread
/// and 2 `after` runs for each shared thread (at most half of the places). `dev` has no flag and reads no key for them
/// (only the route flags and `--always-reuse-runtimes`). The twin: `--always-reuse-runtimes` sets its own field and
/// leaves the two defaults as they are.
#[test]
fn dev_resolves_the_defaults_of_idle_runtimes_and_after_runs() {
    for (args, always) in [(&[][..], "false"), (&["--always-reuse-runtimes"][..], "true")] {
        let (_dir, app, data) = dev_copy();
        let mut command = dev_command(&app, &data);
        command.args(args).env("RUST_LOG", "info");
        let server = start_dev_command(command);
        let line = settings_line(&server);
        let threads: usize = field_of(&line, "shared_threads").parse().unwrap();
        let bytes = |field: &str| field_of(&line, field).parse::<usize>().unwrap() * 1024 * 1024;
        let places = ferrobase_js::places_in(bytes("shared_thread_memory_mb"), bytes("shared_call_memory_mb"));
        let after = (2 * threads).min(threads * places / 2).max(1).to_string();
        assert_eq!(field_of(&line, "shared_idle_runtimes"), "2", "{args:?}: {line}");
        assert_eq!(field_of(&line, "after_hook_concurrency"), after, "{args:?}: {line}");
        assert_eq!(field_of(&line, "always_reuse_runtimes"), always, "{args:?}: {line}");
    }
}

/// `dev` refuses a most loaded size with which one call place does not fit the memory of a shared thread (G148), as
/// `serve` does, and names both keys.
#[test]
fn dev_refuses_a_place_that_does_not_fit_a_shared_thread() {
    let (_dir, app, data) = dev_copy();
    let mut command = dev_command(&app, &data);
    command.arg("--watch-poll").env("FERROBASE_SERVER_CODE_LOADED_MEMORY_MAX_MB", "3000");
    let output = finished(command);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{stderr}");
    let advice = "raise serverCode.sharedThreadMemoryMb or lower serverCode.loadedMemoryMaxMb";
    assert!(stderr.contains(advice), "the refusal names the keys: {stderr}");
}

/// `dev` checks and runs the server code under `serverCode.loadedMemoryMaxMb` of its layers (G148), as `serve` does.
#[test]
fn dev_loads_server_code_under_the_loaded_memory_max_of_its_layers() {
    let (_dir, app, data) = dev_copy();
    common::keep_80_mib_at_load(&app.join("packages/notes/server/index.ts"));
    let mut command = dev_command(&app, &data);
    // This test changes no file, so it needs no event of the file system.
    command.arg("--watch-poll").env("FERROBASE_SERVER_CODE_LOADED_MEMORY_MAX_MB", "128");
    let server = start_dev_command(command);
    assert_eq!(server.ready["state"], "ok", "{}", server.ready);
}

#[test]
fn the_ready_line_has_the_fields_of_the_spec() {
    let (_dir, app, data) = dev_copy();
    let server = start_dev(&app, &data, &[]);
    let ready = &server.ready;
    assert_eq!(ready["event"], "ready", "{ready}");
    assert_eq!(ready["mode"], "dev", "{ready}");
    assert_eq!(ready["state"], "ok", "{ready}");
    assert_eq!(ready["build"], 1, "{ready}");
    let session = ready["session"].as_str().unwrap_or_else(|| panic!("no session: {ready}"));
    assert!(session.len() == 32 && session.bytes().all(|b| b.is_ascii_hexdigit()), "{ready}");
    assert!(ready["url"].as_str().is_some_and(|url| url.starts_with("http://127.0.0.1:")), "{ready}");
    assert!(ready["seq"].is_u64(), "{ready}");
}

#[test]
fn a_file_write_gives_a_built_line() {
    let (_dir, app, data) = dev_copy();
    let mut server = start_dev(&app, &data, &[]);
    write_and_build(&mut server, &app);
}

#[test]
fn watch_poll_gives_a_built_line() {
    let (_dir, app, data) = dev_copy();
    let mut server = start_dev(&app, &data, &["--watch-poll"]);
    write_and_build(&mut server, &app);
}

/// The first build reads no route (lazy routes, fact U3): a syntax error in `app/index.tsx` or in the root layout shows
/// only when a page opens a route, and the first build is `ok`. So the broken input here is one that the first build
/// reads, the env file of development: an invalid line is a build error of the app.
#[test]
fn a_broken_app_at_start_gives_ready_with_failed_and_the_shell_page() {
    let (_dir, app, data) = dev_copy();
    std::fs::write(app.join(".env.development"), "FERROBASE_PUBLIC_X='one'trailing\n").unwrap();
    let mut server = start_dev(&app, &data, &[]);
    assert_eq!(server.ready["state"], "failed", "{}", server.ready);
    assert_eq!(server.ready["build"], 0, "{}", server.ready);
    let failed = server.next_event();
    assert_eq!(failed["event"], "failed", "{failed}");
    assert_eq!(failed["errors"][0]["file"], ".env.development", "{failed}");
    let is_error_line = |line: &str| line.contains(".env.development:1") && line.contains("env_file_invalid");
    server.wait_stderr(is_error_line);
    let (status, page) = raw(server.port(), &get_head(server.port(), "/"));
    assert_eq!(status, 200, "{page}");
    assert!(page.contains("/__ferrobase/dev/client.js"), "{page}");
    assert!(!page.contains("/assets/entry.js"), "{page}");
    std::fs::write(app.join(".env.development"), "FERROBASE_PUBLIC_X='one'\n").unwrap();
    let built = server.next_event();
    assert_eq!(built["event"], "built", "{built}");
    assert_eq!(built["changed"], json!([".env.development"]), "{built}");
    let (_, page) = raw(server.port(), &get_head(server.port(), "/"));
    assert!(page.contains("/assets/entry.js"), "{page}");
    // The reader of stderr reads to the end of the pipe: each line of the process is in the buffer.
    let stderr = server.stop();
    let errors: Vec<&String> = stderr.iter().filter(|line| is_error_line(line)).collect();
    assert_eq!(errors.len(), 1, "{}", stderr.join("\n"));
}

/// The last line of stdout of `ferrobase build --json` of `app`, as JSON.
fn production_build(app: &Path) -> Value {
    let out = ferrobase_testlog::private_tempdir();
    let output = finished(ferrobase(&["build", "--app", app.to_str().unwrap(), "--out", out.path().to_str().unwrap(), "--json"]));
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    let line = stdout.lines().last().unwrap_or_else(|| panic!("no stdout: {output:?}"));
    serde_json::from_str(line).unwrap_or_else(|_| panic!("not a JSON line: {output:?}"))
}

/// Ruling (Task 26): a route conflict at the start of `ferrobase dev` is refused with `route_conflict`, as production
/// refuses it: `ready` with `failed`, then `failed` with the code, the file and the message of `ferrobase build`.
#[test]
fn a_route_conflict_at_start_is_the_error_of_production() {
    let (_dir, app, data) = dev_copy();
    std::fs::write(app.join("app/notes.tsx"), "export default function A() { return null }\n").unwrap();
    std::fs::create_dir(app.join("app/notes")).unwrap();
    std::fs::write(app.join("app/notes/index.tsx"), "export default function B() { return null }\n").unwrap();
    let production = production_build(&app)["error"].clone();
    assert_eq!(production["code"], "route_conflict", "{production}");
    let mut server = start_dev(&app, &data, &[]);
    assert_eq!(server.ready["state"], "failed", "{}", server.ready);
    let failed = server.next_event();
    assert_eq!(failed["event"], "failed", "{failed}");
    let error = &failed["errors"][0];
    assert_eq!((&error["code"], &error["file"], &error["message"]), (&production["code"], &production["file"], &production["message"]));
}

/// `app/index.tsx` and `app/(home)/index.tsx` are both the URL `/`. Production builds them with the warning
/// `route_warning` (One accepts both, and a URL opens one of them), and dev mode does the same: `ready` with `ok`, and
/// the warning in the log (spec 14: a warning is in the `built` event and in the log), at start and after a batch.
#[test]
fn two_pages_of_one_url_at_start_are_the_warning_of_production() {
    let (_dir, app, data) = dev_copy();
    std::fs::create_dir(app.join("app/(home)")).unwrap();
    std::fs::write(app.join("app/(home)/index.tsx"), "export default function Home() {\n    return null\n}\n").unwrap();
    let production = production_build(&app);
    assert!(production["error"].is_null(), "{production}");
    let warning = &production["warnings"][0];
    assert_eq!(warning["code"], "route_warning", "{production}");
    let message = warning["message"].as_str().unwrap().to_string();
    let mut server = start_dev(&app, &data, &[]);
    assert_eq!(server.ready["state"], "ok", "{}", server.ready);
    server.wait_stderr(|line| line.contains("route_warning") && line.contains(&message));
    // A batch with a third page of `/`: its warning is in the `built` event and in the log.
    std::fs::create_dir(app.join("app/(more)")).unwrap();
    std::fs::write(app.join("app/(more)/index.tsx"), "export default function More() {\n    return null\n}\n").unwrap();
    let built = server.next_event();
    assert_eq!(built["event"], "built", "{built}");
    let third = built["warnings"]
        .as_array()
        .and_then(|warnings| {
            warnings.iter().find_map(|warning| warning["message"].as_str().filter(|text| text.contains("app/(more)/index.tsx")))
        })
        .unwrap_or_else(|| panic!("no warning of app/(more)/index.tsx: {built}"))
        .to_string();
    server.wait_stderr(|line| line.contains("route_warning") && line.contains(&third));
}

#[test]
fn another_host_another_origin_and_a_cross_site_request_get_403() {
    let (_dir, app, data) = dev_copy();
    let server = start_dev(&app, &data, &[]);
    let port = server.port();
    // The same requests with good headers pass: the 403s come from the checks.
    assert_eq!(raw(port, &get_head(port, "/")).0, 200);
    assert_eq!(raw(port, &upgrade_head(port, &format!("http://127.0.0.1:{port}"))).0, 101);
    let url = format!("{}/", server.url);
    let status = match ureq::get(&url).set("Host", "evil.com").call() {
        Ok(response) => response.status(),
        Err(ureq::Error::Status(status, _)) => status,
        Err(error) => panic!("GET {url}: {error}"),
    };
    assert_eq!(status, 403, "another Host");
    assert_eq!(raw(port, &upgrade_head(port, "http://evil.com")).0, 403, "another Origin");
    assert_eq!(raw(port, &format!("{}\r\nSec-Fetch-Site: cross-site", get_head(port, "/"))).0, 403, "a cross-site request");
}

#[tokio::test]
async fn an_unknown_lazy_id_gets_404() {
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::{connect_async, tungstenite::Message};

    let (_dir, app, data) = dev_copy();
    let server = start_dev(&app, &data, &[]);
    let port = server.port();
    let client = "00000001-0000-4000-8000-000000000001";
    // A page that said `hello` and got `ready`: its lazy requests reach the engine.
    let (mut socket, _) = connect_async(format!("ws://127.0.0.1:{port}/__ferrobase/dev/ws")).await.unwrap();
    let hello = json!({"t": "hello", "client": client, "session": server.ready["session"], "build": server.ready["build"]});
    socket.send(Message::text(hello.to_string())).await.unwrap();
    let first = tokio::time::timeout(HANG_GUARD, socket.next()).await.expect("no frame within the hang guard").unwrap().unwrap();
    let first: Value = serde_json::from_str(first.to_text().unwrap()).unwrap();
    assert_eq!(first["t"], "ready", "{first}");
    let lazy = |id: &str| raw(port, &get_head(port, &format!("/__ferrobase/dev/lazy?id={id}&client={client}")));
    let (status, code) = lazy("app%2Findex.tsx%3Frolldown-lazy%3D1");
    assert_eq!(status, 200, "a lazy route of the app: {code}");
    assert_eq!(lazy("%2Fetc%2Fpasswd%3Frolldown-lazy%3D1").0, 404);
    assert_eq!(lazy("app%2Fnothing.tsx%3Frolldown-lazy%3D1").0, 404);
}

/// The entry and the lazy chunk of `/` (`app/index.tsx`) that a page of `server` gets.
async fn entry_and_home_chunk(server: &DevServer, client: &str) -> (String, String) {
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::{connect_async, tungstenite::Message};

    let port = server.port();
    let (mut socket, _) = connect_async(format!("ws://127.0.0.1:{port}/__ferrobase/dev/ws")).await.unwrap();
    let hello = json!({"t": "hello", "client": client, "session": server.ready["session"], "build": server.ready["build"]});
    socket.send(Message::text(hello.to_string())).await.unwrap();
    let first = tokio::time::timeout(HANG_GUARD, socket.next()).await.expect("no frame within the hang guard").unwrap().unwrap();
    assert!(first.to_text().unwrap().contains("\"ready\""), "{first:?}");
    let (status, entry) = raw(port, &get_head(port, "/assets/entry.js"));
    assert_eq!(status, 200);
    let (status, chunk) =
        raw(port, &get_head(port, &format!("/__ferrobase/dev/lazy?id=app%2Findex.tsx%3Frolldown-lazy%3D1&client={client}")));
    assert_eq!(status, 200, "{chunk}");
    (entry, chunk)
}

/// Task 30: `dev` gives the value of `--no-fast-refresh` to the session. With Fast Refresh the page runs the refresh
/// script (the blocker fix: it puts the runtime into React's hook) and the chunk of a route registers its components;
/// with the flag the page has no refresh script and no output has refresh code.
#[tokio::test]
async fn no_fast_refresh_is_a_flag() {
    let (_dir, app, data) = dev_copy();
    let server = start_dev(&app, &data, &[]);
    let port = server.port();
    let (entry, chunk) = entry_and_home_chunk(&server, "00000001-0000-4000-8000-000000000004").await;
    assert!(raw(port, &get_head(port, "/")).1.contains("/__ferrobase/dev/refresh.js"), "the page has no refresh script");
    let (status, script) = raw(port, &get_head(port, "/__ferrobase/dev/refresh.js"));
    assert_eq!(status, 200);
    assert!(script.contains("injectIntoGlobalHook"), "the refresh script puts no runtime into the hook");
    assert!(!entry.contains("injectIntoGlobalHook"), "the entry has the refresh runtime");
    assert!(chunk.contains("$RefreshReg$"), "the chunk of the home page registers no component");
    drop(server);
    let (_dir, app, data) = dev_copy();
    let server = start_dev(&app, &data, &["--no-fast-refresh"]);
    let port = server.port();
    let (entry, chunk) = entry_and_home_chunk(&server, "00000001-0000-4000-8000-000000000005").await;
    for (name, code) in [("entry", &entry), ("chunk", &chunk)] {
        assert!(!code.contains("$RefreshReg$") && !code.contains("injectIntoGlobalHook"), "the {name} has refresh code");
    }
    assert!(!raw(port, &get_head(port, "/")).1.contains("refresh.js"), "the page has a refresh script");
    assert_eq!(raw(port, &get_head(port, "/__ferrobase/dev/refresh.js")).0, 404);
}

/// Review 26, item 2: a route that does not compile gives the `failed` event on stdout and an `error:` line on stderr
/// (README, "Develop"), and the page still gets 200 with the module that waits.
#[tokio::test]
async fn a_route_that_does_not_compile_gives_the_failed_event_and_an_error_line() {
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::{connect_async, tungstenite::Message};

    let (_dir, app, data) = dev_copy();
    std::fs::write(app.join("app/about.tsx"), "export default function About( {\n").unwrap();
    let mut server = start_dev(&app, &data, &[]);
    let port = server.port();
    let client = "00000001-0000-4000-8000-000000000003";
    let (mut socket, _) = connect_async(format!("ws://127.0.0.1:{port}/__ferrobase/dev/ws")).await.unwrap();
    let hello = json!({"t": "hello", "client": client, "session": server.ready["session"], "build": server.ready["build"]});
    socket.send(Message::text(hello.to_string())).await.unwrap();
    let first = tokio::time::timeout(HANG_GUARD, socket.next()).await.expect("no frame within the hang guard").unwrap().unwrap();
    assert!(first.to_text().unwrap().contains("\"ready\""), "{first:?}");
    let (status, _) = raw(port, &get_head(port, &format!("/__ferrobase/dev/lazy?id=app%2Fabout.tsx%3Frolldown-lazy%3D1&client={client}")));
    assert_eq!(status, 200);
    let failed = loop {
        let event = server.next_event();
        if event["event"] == "failed" {
            break event;
        }
    };
    assert_eq!(failed["changed"], json!([]), "{failed}");
    assert_eq!(failed["errors"][0]["file"], "app/about.tsx", "{failed}");
    // The text log format quotes each text field (`log_format.rs`).
    server.wait_stderr(|line| line.contains("error: app/about.tsx:") && line.contains("code=\"syntax_error\""));
}

#[test]
fn the_listener_is_on_the_loopback_address() {
    let (_dir, app, data) = dev_copy();
    let server = start_dev(&app, &data, &[]);
    let port = server.port();
    // A UDP connect sends no packet: it only picks the address of the interface of the route.
    let probe = UdpSocket::bind("0.0.0.0:0").unwrap();
    let address = probe.connect("192.0.2.1:9").and_then(|()| probe.local_addr()).map(|addr| addr.ip());
    let address = match address {
        Ok(ip) if !ip.is_loopback() && !ip.is_unspecified() => ip,
        _ => panic!("this test needs a network interface"),
    };
    let refused = TcpStream::connect((address, port)).expect_err("the server answers on another address than the loopback");
    assert_eq!(refused.kind(), std::io::ErrorKind::ConnectionRefused, "{address}: {refused}");
    TcpStream::connect(("127.0.0.1", port)).unwrap();
}

#[test]
fn no_file_appears_in_the_app_directory() {
    let (_dir, app, data) = dev_copy();
    let before = paths_of(&app);
    let mut server = start_dev(&app, &data, &[]);
    write_and_build(&mut server, &app);
    assert_eq!(paths_of(&app), before);
}

/// A locked data directory is exit 1; a flag that `dev` does not have is exit 2: `--host`, and the two flags of the dev
/// mode, which part 1c removed (each client signs in). Their names are made at run time, so that this file does not
/// hold them (`readme.rs`, `no_file_names_the_dev_mode`).
#[test]
fn a_locked_data_directory_is_exit_1_and_a_bad_flag_is_exit_2() {
    let (_dir, app, data) = dev_copy();
    let _server = start_dev(&app, &data, &[]);
    let second = finished(dev_command(&app, &data));
    assert_eq!(second.status.code(), Some(1), "{second:?}");
    let stderr = String::from_utf8_lossy(&second.stderr);
    assert!(stderr.contains("in use by another ferrobase server"), "{stderr}");

    let (_other, app, data) = dev_copy();
    let (app, data) = (app.to_str().unwrap(), data.to_str().unwrap());
    let (user_flag, auth_flag) = (["--dev", "-user"].concat(), ["--insecure", "-dev-auth"].concat());
    for flags in [&["--host", "0.0.0.0"][..], &[auth_flag.as_str()], &[user_flag.as_str(), "0616C696365000000000000000"]] {
        let mut args = vec!["dev", "--app", app, "--data", data];
        args.extend_from_slice(flags);
        let refused = finished(ferrobase(&args));
        assert_eq!(refused.status.code(), Some(2), "{flags:?}: {refused:?}");
    }
}

/// The files of the database directory whose name ends with `-wal`: SQLite deletes the write-ahead log when the last
/// connection closes, so a log that stays after the process ended is the mark of a stop that did not close the
/// database.
fn write_ahead_logs(data: &Path) -> Vec<PathBuf> {
    walkdir::WalkDir::new(data)
        .into_iter()
        .filter_map(Result::ok)
        .filter(|entry| entry.file_name().to_string_lossy().ends_with("-wal"))
        .map(walkdir::DirEntry::into_path)
        .collect()
}

/// Ruling (Task 26): `ferrobase dev` stops in order on SIGINT and SIGTERM. The dev socket and the sync socket get a
/// close frame (the sync socket 1001, ruling before Task 27), the backend stops (the database closes: no write-ahead log stays), and the exit code is that of the
/// signal (128 + its number), never 0 (spec 5). The child process gets the signal from `kill`.
async fn a_signal_stops_the_server_in_order(signal: &str, code: i32) {
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::{connect_async, tungstenite::Message};

    let (_dir, app, data) = dev_copy();
    let mut server = start_dev(&app, &data, &[]);
    let port = server.port();
    let (mut page, _) = connect_async(format!("ws://127.0.0.1:{port}/__ferrobase/dev/ws")).await.unwrap();
    let hello = json!({"t": "hello", "client": "00000001-0000-4000-8000-000000000002", "session": server.ready["session"], "build": server.ready["build"]});
    page.send(Message::text(hello.to_string())).await.unwrap();
    let first = tokio::time::timeout(HANG_GUARD, page.next()).await.expect("no frame within the hang guard").unwrap().unwrap();
    assert!(first.to_text().unwrap().contains("\"ready\""), "{first:?}");
    let (mut sync, _) = connect_async(format!("ws://127.0.0.1:{port}/ws")).await.unwrap();
    assert!(!write_ahead_logs(&data).is_empty(), "the running database has a write-ahead log");
    let killed = Command::new("kill").args([&format!("-{signal}"), &server.child.id().to_string()]).status().unwrap();
    assert!(killed.success());
    // Each socket gets a close frame before the process ends (an end of the process alone gives no frame).
    let mut codes = Vec::new();
    for (name, socket) in [("the dev socket", &mut page), ("the sync socket", &mut sync)] {
        let mut closed = None;
        while let Ok(Some(Ok(message))) = tokio::time::timeout(HANG_GUARD, socket.next()).await {
            if let Message::Close(frame) = message {
                closed = Some(frame.map(|frame| u16::from(frame.code)));
                break;
            }
        }
        codes.push(closed.unwrap_or_else(|| panic!("{name} got no close frame")));
    }
    // A final stop is no restart (ruling before Task 27): the sync socket closes with 1001 ("going away"), not 1012.
    assert_eq!(codes[1], Some(1001), "the close code of the sync socket");
    let status = server.wait_exit();
    let stderr = server.stop();
    assert_eq!(status.code(), Some(code), "{status:?}\n{}", stderr.join("\n"));
    assert_eq!(write_ahead_logs(&data), Vec::<PathBuf>::new(), "{}", stderr.join("\n"));
    // Review of Task 25: the stop of the macOS watcher logs no error (its stream has no device to purge).
    let purge: Vec<&String> = stderr.iter().filter(|line| line.contains("FSEventsPurgeEventsForDeviceUpToEventId")).collect();
    assert!(purge.is_empty(), "{purge:?}");
}

#[tokio::test]
async fn sigterm_stops_the_server_in_order() {
    a_signal_stops_the_server_in_order("TERM", 143).await;
}

#[tokio::test]
async fn sigint_stops_the_server_in_order() {
    a_signal_stops_the_server_in_order("INT", 130).await;
}

/// Sends the signal `signal` (`INT` or `TERM`) to the process of `server`.
fn signal(server: &DevServer, signal: &str) {
    let killed = Command::new("kill").args([&format!("-{signal}"), &server.child.id().to_string()]).status().unwrap();
    assert!(killed.success());
}

/// Review 26, item 3 (ruling): a signal during the first build stops the command at once. The hook holds the schema
/// evaluation of the start for ever; with no cancel, the process would never end.
#[test]
fn a_signal_during_the_first_build_stops_at_once() {
    let (_dir, app, data) = dev_copy();
    let mut command = dev_command(&app, &data);
    command.env("FERROBASE_TEST_HOLD_SCHEMA_EVALUATION", "1");
    let mut server = spawn_dev_command(command);
    server.wait_stderr(|line| line.contains("test hook: the schema evaluation is held"));
    signal(&server, "TERM");
    let status = server.wait_exit();
    assert_eq!(status.code(), Some(143), "{status:?}\n{}", server.stderr_now().join("\n"));
}

/// Review 26, items 3 and 4 (ruling): a signal during a batch that does not end cancels the batch and stops in order:
/// the sync socket closes with 1001, the database closes cleanly, and the exit code is that of the signal. The hook
/// holds the schema evaluation of the batch for ever (the schema has the mark of the hook). The sync socket opens only
/// when the batch is held: a socket with no `hello` closes with 4000 (`no_hello`) 10 s after its open (2a spec, section
/// 10), and the batch can start later than that after the write.
#[tokio::test]
async fn a_signal_during_a_held_batch_stops_in_order() {
    use futures_util::StreamExt;
    use tokio_tungstenite::{connect_async, tungstenite::Message};

    let (_dir, app, data) = dev_copy();
    let mut command = dev_command(&app, &data);
    command.env("FERROBASE_TEST_HOLD_SCHEMA_EVALUATION", "marked");
    let server = start_dev_command(command);
    let port = server.port();
    let schema = app.join("packages/notes/schema.ts");
    let text = std::fs::read_to_string(&schema).unwrap();
    std::fs::write(&schema, format!("globalThis.ferrobase_test_hold = 1\n{text}")).unwrap();
    server.wait_stderr(|line| line.contains("test hook: the schema evaluation is held"));
    let (mut sync, _) = connect_async(format!("ws://127.0.0.1:{port}/ws")).await.unwrap();
    signal(&server, "INT");
    let mut code = None;
    while let Ok(Some(Ok(message))) = tokio::time::timeout(HANG_GUARD, sync.next()).await {
        if let Message::Close(frame) = message {
            code = Some(frame.map(|frame| u16::from(frame.code)));
            break;
        }
    }
    assert_eq!(code, Some(Some(1001)), "the close of the sync socket");
    let mut server = server;
    let status = server.wait_exit();
    let stderr = server.stop();
    assert_eq!(status.code(), Some(130), "{status:?}\n{}", stderr.join("\n"));
    assert_eq!(write_ahead_logs(&data), Vec::<PathBuf>::new(), "{}", stderr.join("\n"));
}

/// Review 26, items 3 and 4 (ruling): the stop closes the listener first (no client gets in after the sockets
/// closed), and a second signal during a stop that cannot end exits at once with the code of the signal. The hook holds
/// a write of the running database, so the stop of the backend waits (up to its limit of 30 s, after which the exit
/// code would be 1).
#[test]
fn a_second_signal_exits_at_once_and_the_stop_closes_the_listener_first() {
    let (_dir, app, data) = dev_copy();
    let mut command = dev_command(&app, &data);
    command.env("FERROBASE_TEST_DEV_HOLD_WRITE_ON_STDIN", "1").stdin(Stdio::piped());
    let mut server = start_dev_command(command);
    let port = server.port();
    server.child.stdin.take().unwrap().write_all(b"hold\n").unwrap();
    server.wait_stderr(|line| line.contains("test hook: a write is held"));
    signal(&server, "INT");
    server.wait_stderr(|line| line.contains("stopping: the listeners are closed"));
    let refused = TcpStream::connect(("127.0.0.1", port)).map_err(|error| error.kind());
    assert_eq!(refused.err(), Some(std::io::ErrorKind::ConnectionRefused), "a connection after the stop started");
    signal(&server, "INT");
    let status = server.wait_exit();
    let stderr = server.stop();
    assert_eq!(status.code(), Some(130), "{status:?}\n{}", stderr.join("\n"));
    assert!(stderr.iter().any(|line| line.contains("a second signal")), "{}", stderr.join("\n"));
}

/// G40 (ruling 6 of the plan dev-fixes): a long turn of the loop does not stop new connections. The hook
/// `FERROBASE_TEST_DEV_HOLD_BATCH_ON_STDIN` holds the batch turn of a write on the thread of the loop with a blocking
/// wait, as a long synchronous merge does. A GET on a new connection must get its answer while the turn is held. The
/// release (a line on stdin, then the end of stdin, so that no later batch is held) gives the `built` event. The test
/// needs the multi-thread runtime with 2 or more workers (a machine with 2 or more CPUs): the hold blocks one worker,
/// as a long synchronous turn does, and a listener task must run on another.
#[test]
fn the_server_answers_while_a_batch_turn_is_held() {
    let (_dir, app, data) = dev_copy();
    let mut command = dev_command(&app, &data);
    command.env("FERROBASE_TEST_DEV_HOLD_BATCH_ON_STDIN", "1").stdin(Stdio::piped());
    let mut server = start_dev_command(command);
    let port = server.port();
    std::fs::write(app.join("app/index.tsx"), CHANGED_INDEX).unwrap();
    server.wait_stderr(|line| line.contains("test hook: the batch turn is held"));
    assert_eq!(raw(port, &get_head(port, "/")).0, 200, "a GET while the batch turn is held");
    let mut stdin = server.child.stdin.take().unwrap();
    stdin.write_all(b"release\n").unwrap();
    drop(stdin);
    let built = server.next_event();
    assert_eq!(built["event"], "built", "{built}");
    assert_eq!(built["changed"], json!(["app/index.tsx"]), "{built}");
}

/// The plan's corrections after the review of Task 21: a stop of the backend that cannot end must not hold the exit of
/// the process (the runtime's drop would wait for the blocking task that waits for the database). The proof is by
/// events, with the test hook `FERROBASE_TEST_DEV_END_ON_STDIN` of the binary (feature `test-support`): at a line on
/// stdin, the binary holds a write of the running database, fires the limit of the stop, and ends the change source;
/// the loop then stops the backend, which fails. The process must end with exit 1 and the failure on stderr; a process
/// that waited for the held write would never end (`HANG_GUARD` is a failure, not a wait).
#[test]
fn a_stop_that_cannot_end_does_not_hold_the_exit() {
    let (_dir, app, data) = dev_copy();
    let mut command = dev_command(&app, &data);
    command.env("FERROBASE_TEST_DEV_END_ON_STDIN", "1").stdin(Stdio::piped());
    let mut server = start_dev_command(command);
    server.child.stdin.take().unwrap().write_all(b"end\n").unwrap();
    let status = server.wait_exit();
    assert_eq!(status.code(), Some(1), "{status:?}");
    let stderr = server.stop();
    assert!(stderr.iter().any(|line| line.contains("did not stop")), "{}", stderr.join("\n"));
}

/// `ferrobase dev` of the native fixture with the arguments `more`.
fn native_command(app: &Path, data: &Path, more: &[&str]) -> Command {
    let mut command = dev_command(app, data);
    command.args(more);
    command
}

/// Writes the home page of the native fixture with another marker, and waits for a `built` line of each of `count`
/// engines; the lines must name the changed file.
fn change_native_home(server: &mut DevServer, app: &Path, count: usize) -> Vec<String> {
    let index = std::fs::read_to_string(app.join("app/index.tsx")).unwrap();
    std::fs::write(app.join("app/index.tsx"), index.replace("MARKER_HOME", "MARKER_CHANGED")).unwrap();
    let mut platforms = Vec::new();
    while platforms.len() < count {
        let event = server.next_event();
        if event["event"] == "built" || event["event"] == "failed" {
            assert_eq!(event["event"], "built", "{event}");
            assert_eq!(event["changed"], json!(["app/index.tsx"]), "{event}");
            platforms.push(event["platform"].as_str().unwrap().to_string());
        }
    }
    platforms.sort();
    platforms
}

#[test]
fn native_ios_gives_a_ready_line_with_the_engine_and_the_addresses() {
    let (_dir, app, data) = dev::copy_native_app(&[]);
    let server = start_dev_command(native_command(&app, &data, &["--native", "ios"]));
    let ready = &server.ready;
    let port = server.port();
    assert_eq!(ready["native"].as_array().map(Vec::len), Some(1), "{ready}");
    assert_eq!(ready["native"][0]["platform"], "ios", "{ready}");
    assert_eq!(ready["native"][0]["state"], "ok", "{ready}");
    assert_eq!(ready["native"][0]["build"], 1, "{ready}");
    assert_eq!(ready["addresses"], json!([{"target": "ios-simulator", "url": format!("http://localhost:{port}")}]), "{ready}");
}

#[test]
fn native_android_gives_the_emulator_and_usb_addresses() {
    let (_dir, app, data) = dev::copy_native_app(&[]);
    let server = start_dev_command(native_command(&app, &data, &["--native", "android"]));
    let port = server.port();
    assert_eq!(
        server.ready["addresses"],
        json!([
            {"target": "android-emulator", "url": format!("http://10.0.2.2:{port}")},
            {"target": "android-usb", "url": format!("http://localhost:{port}")}
        ]),
        "{}",
        server.ready
    );
}

#[test]
fn without_native_the_ready_line_has_no_engine_and_no_address() {
    let (_dir, app, data) = dev_copy();
    let server = start_dev(&app, &data, &[]);
    assert_eq!(server.ready["native"], json!([]), "{}", server.ready);
    assert_eq!(server.ready["addresses"], json!([]), "{}", server.ready);
}

#[test]
fn status_answers_on_the_binary() {
    let (_dir, app, data) = dev::copy_native_app(&[]);
    let server = start_dev_command(native_command(&app, &data, &["--native", "ios"]));
    let (status, body) = raw(server.port(), &get_head(server.port(), "/status"));
    assert_eq!((status, body.as_str()), (200, "packager-status:running"));
}

#[test]
fn a_file_write_gives_a_built_line_for_each_engine() {
    let (_dir, app, data) = dev::copy_native_app(&[]);
    let mut server = start_dev_command(native_command(&app, &data, &["--native", "ios"]));
    assert_eq!(change_native_home(&mut server, &app, 2), ["ios", "web"]);
}

#[test]
fn native_two_times_the_same_platform_is_a_usage_error() {
    let (_dir, app, data) = dev::copy_native_app(&[]);
    let output = finished(native_command(&app, &data, &["--native", "ios", "--native", "ios"]));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(2), "{stderr}");
    assert!(stderr.contains("--native ios is given more than once"), "{stderr}");
}

#[test]
fn native_with_an_unknown_platform_is_a_usage_error() {
    let (_dir, app, data) = dev::copy_native_app(&[]);
    let output = finished(native_command(&app, &data, &["--native", "windows"]));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(2), "{stderr}");
    // The message names the value and the two platforms, so the exit code 2 is not that of another usage error.
    assert!(stderr.contains("unknown platform \"windows\"") && stderr.contains("ios and android"), "{stderr}");
    assert!(output.stdout.is_empty(), "a server started: {}", String::from_utf8_lossy(&output.stdout));
}

/// S9: each bad combination of `--lan` and `--device` is a usage error (exit 2) with the message of its variant, and
/// no server starts. An address that no interface has is refused too (`NotOurs`).
#[test]
fn the_lan_flags_that_are_refused() {
    let (_dir, app, data) = dev::copy_native_app(&[]);
    let cases: [(&[&str], &str); 7] = [
        (&["--lan", "192.168.1.2"], "--lan needs one or more --device <IP>"),
        (&["--device", "192.168.1.7"], "--device needs --lan <address>"),
        (&["--lan", "my-mac.local", "--device", "192.168.1.7"], "--lan my-mac.local: not an IP address"),
        (&["--lan", "0.0.0.0", "--device", "192.168.1.7"], "--lan 0.0.0.0: only a private or link-local address"),
        (&["--lan", "8.8.8.8", "--device", "192.168.1.7"], "--lan 8.8.8.8: only a private or link-local address"),
        (&["--lan", "192.168.1.2", "--device", "8.8.8.8"], "--device 8.8.8.8: not a private or link-local IP address"),
        (&["--lan", "10.255.255.254", "--device", "192.168.1.7"], "no interface of this machine has this address"),
    ];
    for (flags, message) in cases {
        let output = finished(native_command(&app, &data, flags));
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(2), "{flags:?}: {stderr}");
        assert!(stderr.contains(message), "{flags:?}: {stderr}");
        assert!(output.stdout.is_empty(), "a server started: {}", String::from_utf8_lossy(&output.stdout));
    }
    let many: Vec<String> = (1..=17).flat_map(|n| ["--device".to_string(), format!("192.168.1.{n}")]).collect();
    let mut flags = vec!["--lan", "192.168.1.200"];
    flags.extend(many.iter().map(String::as_str));
    let output = finished(native_command(&app, &data, &flags));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(2), "{stderr}");
    assert!(stderr.contains("--device: at most 16 addresses"), "{stderr}");
}

/// A private address that an interface of this machine has: the address of the route to the outside, else the one that CI
/// gives (`ci.yml`: a dummy interface on Linux, an alias of `lo0` on macOS). A test that needs it fails with no address.
#[cfg(unix)]
fn private_address() -> std::net::IpAddr {
    // A UDP connect sends no packet: it only picks the address of the interface of the route.
    let probe = UdpSocket::bind("0.0.0.0:0").unwrap();
    let routed = probe.connect("192.0.2.1:9").and_then(|()| probe.local_addr()).map(|addr| addr.ip());
    let candidates = routed.into_iter().chain(["10.77.0.1".parse().unwrap()]);
    candidates
        .filter(|address| ferrobase::dev::lan::is_private(*address))
        .find(|address| UdpSocket::bind((*address, 0)).is_ok())
        .expect("this test needs a private address: add one (ci.yml does) or join a network")
}

/// The TCP sockets in the state LISTEN of the process `pid`, as the system tells it (`lsof`), sorted.
#[cfg(unix)]
fn listening_sockets(pid: u32) -> Vec<String> {
    let output = Command::new("lsof")
        .args(["-nP", "-a", "-iTCP", "-sTCP:LISTEN", "-Fn", "-p", &pid.to_string()])
        .output()
        .expect("this test needs the program lsof");
    let mut sockets: Vec<String> =
        String::from_utf8_lossy(&output.stdout).lines().filter_map(|line| line.strip_prefix('n')).map(ToString::to_string).collect();
    sockets.sort();
    sockets
}

/// `ferrobase dev` on `port`, with the flags `more`.
#[cfg(unix)]
fn lan_command(app: &Path, data: &Path, port: &str, more: &[&str]) -> Command {
    let mut command = ferrobase(&["dev", "--app", app.to_str().unwrap(), "--data", data.to_str().unwrap(), "--port", port]);
    command.args(more);
    command
}

/// S10: two listening sockets, the loopback address and the LAN address, on one port; none is `0.0.0.0` or `::`. The
/// line of `ready` has `lanUrl`, and the log has the one line of the listener. (Windows has no `lsof`; its CI job has no
/// private address either, see `ci.yml`.)
#[cfg(unix)]
#[test]
fn the_listeners_are_loopback_and_the_lan_address_only() {
    let lan = private_address();
    let (_dir, app, data) = dev::copy_native_app(&[]);
    let lan_text = lan.to_string();
    let server = start_dev_command(lan_command(&app, &data, "0", &["--lan", &lan_text, "--device", "10.9.9.9"]));
    let port = server.port();
    assert_eq!(server.ready["lanUrl"], format!("http://{lan}:{port}"), "{}", server.ready);
    assert!(server.ready["addresses"].as_array().unwrap().contains(&json!({"target": "lan", "url": format!("http://{lan}:{port}")})));
    // Each address opens (the guard answers 403 to a peer that is not a device; the connection still opens).
    TcpStream::connect(("127.0.0.1", port)).unwrap();
    TcpStream::connect((lan, port)).unwrap();
    let mut expected = vec![format!("127.0.0.1:{port}"), format!("{lan}:{port}")];
    expected.sort();
    assert_eq!(listening_sockets(server.child.id()), expected, "exactly the loopback and the LAN address, no wildcard");
    let log = server.stop();
    let line = format!("the LAN listener {lan}:{port} answers only 10.9.9.9");
    assert_eq!(log.iter().filter(|text| text.contains("the LAN listener")).count(), 1, "{}", log.join("\n"));
    assert!(log.iter().any(|text| text.contains(&line)), "{}", log.join("\n"));
}

/// After part 1c a `--lan` start needs no flag of an unverified user id: the server starts with the LAN listener and its
/// auth routes answer (`/api/auth/config` says that a first superuser is still to be made).
#[cfg(unix)]
#[test]
fn lan_starts_with_sign_in() {
    let lan = private_address();
    let (_dir, app, data) = dev::copy_native_app(&[]);
    let lan_text = lan.to_string();
    let server = start_dev_command(lan_command(&app, &data, "0", &["--lan", &lan_text, "--device", "10.9.9.9"]));
    let port = server.port();
    assert_eq!(server.ready["lanUrl"], format!("http://{lan}:{port}"), "{}", server.ready);
    let (status, body) = raw(port, &get_head(port, "/api/auth/config"));
    assert_eq!(status, 200, "{body}");
    let config: Value = serde_json::from_str(body.trim()).unwrap_or_else(|_| panic!("not JSON: {body:?}"));
    assert_eq!(config["setupRequired"], true, "{config}");
}

/// A `--lan` address that no socket can take on the port is a start failure that names it (exit 1).
#[cfg(unix)]
#[test]
fn a_lan_address_that_cannot_be_bound_is_a_start_failure() {
    let lan = private_address();
    // Another socket holds the LAN address on that port. The loopback address on that port is in use too: this test holds
    // it, or another process of the run already does. Either way the failure must name the LAN address, which `dev` binds
    // first when the port is given, so no other process can change the result.
    let holder = std::net::TcpListener::bind((lan, 0)).unwrap();
    let port_number = holder.local_addr().unwrap().port();
    let _loopback = std::net::TcpListener::bind(("127.0.0.1", port_number)).ok();
    let port = port_number.to_string();
    let (_dir, app, data) = dev::copy_native_app(&[]);
    let lan_text = lan.to_string();
    let output = finished(lan_command(&app, &data, &port, &["--lan", &lan_text, "--device", "10.9.9.9"]));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains(&format!("cannot listen on {lan}:{port}")), "{stderr}");
    assert!(output.stdout.is_empty(), "a server started: {}", String::from_utf8_lossy(&output.stdout));
}

/// Ruling 12: `dev` has no key of `serve`, so `--set` of one is refused and names the key.
#[test]
fn dev_refuses_a_set_of_a_key_of_serve() {
    let (_dir, app, data) = dev_copy();
    let mut command = dev_command(&app, &data);
    command.args(["--set", "sync.maxConnections=5"]);
    let output = finished(command);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("sync.maxConnections") && stderr.contains("does not exist"), "{stderr}");
}

/// Writes into `app` the code of `notes` with the JS listener `notes.hello` (it greets with `HELLO`) and the grant of it.
fn add_hello_listener(app: &Path) {
    let manifest = "export default { name: 'notes', version: '1.0.0', description: 'Test package notes', peerVersions: { ferrobase: '*' }, server: 'server/index.ts', capabilities: { listen: ['hello'] } }\n";
    let code = "import { listeners } from 'ferrobase:server'\n\nlisteners.define('notes.hello', {\n    port: 7070,\n    async onConnect(ctx) {\n        await ctx.write('HELLO\\r\\n')\n    },\n    onFrame() {},\n})\n";
    std::fs::write(app.join("packages/notes/manifest.ts"), manifest).unwrap();
    std::fs::write(app.join("packages/notes/server/index.ts"), code).unwrap();
}

/// Plan 3c-2, ruling 4: `dev` takes `--listen` and a flag for each key `listeners.*`, and it reads the keys from the env
/// as `serve` does. A limit out of range (by its flag, and by its env name) and a bind of a name that the bundle does not
/// define each stop the start with the key. The twin: good values of the same flags and env name start `dev`, which
/// binds the listener from the value of `--listen` (its `listener_bound` line has `source` `value`; a default bind has
/// `default`, see T14 in `js_listeners.rs`) and serves it, and the cap of `--listeners-max-connections 1` refuses a second
/// connection with no byte. No port is chosen by the test: a port that the test takes and drops can be taken by another
/// process before `dev` binds it.
#[test]
fn dev_takes_the_flags_and_the_env_of_the_listeners() {
    /// The flags, the env value, and the texts of the refusal.
    type Refusal<'a> = (&'a [&'a str], Option<(&'a str, &'a str)>, [&'a str; 2]);
    let refusals: [Refusal; 3] = [
        (&["--listeners-max-connections", "0"], None, ["listeners.maxConnections", "must be a whole number"]),
        (&[], Some(("FERROBASE_LISTENERS_FRAME_MS", "0")), ["listeners.frameMs", "must be a whole number"]),
        (&["--listen", "notes.nope=127.0.0.1:0/plain"], None, ["listener_unknown", "listeners.bind"]),
    ];
    for (args, env, wanted) in refusals {
        let (_dir, app, data) = dev_copy();
        add_hello_listener(&app);
        let mut command = dev_command(&app, &data);
        command.args(args);
        if let Some((name, value)) = env {
            command.env(name, value);
        }
        let output = finished(command);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "{args:?} {env:?}: {stderr}");
        for text in wanted {
            assert!(stderr.contains(text), "{args:?} {env:?}: no {text}: {stderr}");
        }
    }
    let (_dir, app, data) = dev_copy();
    add_hello_listener(&app);
    let mut command = dev_command(&app, &data);
    command.args(["--listen", "notes.hello=127.0.0.1:0/plain", "--listeners-max-connections", "1"]);
    command.env("FERROBASE_LISTENERS_FRAME_MS", "1000");
    let server = start_dev_command(command);
    server.wait_stderr(|line| line.contains("listener_bound: notes.hello listens on 127.0.0.1:"));
    let line = server.stderr_now().into_iter().find(|line| line.contains("listener_bound: notes.hello")).unwrap();
    let port: u16 = line
        .split_whitespace()
        .find_map(|word| word.strip_prefix("port="))
        .and_then(|port| port.trim_matches('"').parse().ok())
        .unwrap_or_else(|| panic!("no port in {line:?}"));
    let source = line.split_whitespace().find_map(|word| word.strip_prefix("source=")).map(|source| source.trim_matches('"'));
    assert_eq!(source, Some("value"), "the bind comes from --listen, not from the default: {line}");
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream.set_read_timeout(Some(HANG_GUARD)).unwrap();
    let mut greeting = [0u8; 7];
    stream.read_exact(&mut greeting).unwrap();
    assert_eq!(&greeting, b"HELLO\r\n");
    // `--listeners-max-connections 1`: a second connection while the first is open gets no byte.
    let mut second = TcpStream::connect(("127.0.0.1", port)).unwrap();
    second.set_read_timeout(Some(HANG_GUARD)).unwrap();
    let mut rest = Vec::new();
    second.read_to_end(&mut rest).unwrap();
    assert!(rest.is_empty(), "the cap refuses the second connection with no byte: {rest:?}");
}

#[test]
fn the_help_of_native_says_what_it_does_and_has_no_experimental_label() {
    let output = finished(ferrobase(&["dev", "--help"]));
    let help = String::from_utf8_lossy(&output.stdout).to_string();
    let line = help.lines().skip_while(|line| !line.contains("--native")).nth(1).unwrap_or_default();
    assert!(line.trim_start().starts_with("Serve a native bundle"), "{help}");
    assert!(!help.contains("Experimental"), "{help}");
}

#[test]
fn dev_starts_no_program() {
    let programs = ferrobase_testlog::private_tempdir();
    let mark = programs.path().join("started");
    let bin = programs.path().join("bin");
    std::fs::create_dir(&bin).unwrap();
    for name in ["adb", "xcrun", "security", "open", "node"] {
        let script = bin.join(name);
        std::fs::write(&script, format!("#!/bin/sh\necho {name} >> {}\nexit 1\n", mark.display())).unwrap();
        std::fs::set_permissions(&script, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    }
    let (_dir, app, data) = dev::copy_native_app(&[]);
    let mut command = native_command(&app, &data, &["--native", "ios", "--native", "android"]);
    command.env("PATH", &bin);
    let mut server = start_dev_command(command);
    assert_eq!(change_native_home(&mut server, &app, 3), ["android", "ios", "web"]);
    assert!(!mark.exists(), "a program started: {}", std::fs::read_to_string(&mark).unwrap_or_default());
    // The control: the stand-ins do record a start. `dev device` is the command that starts programs.
    let mut device = ferrobase(&["dev", "device", "--platform", "android"]);
    device.env("PATH", &bin);
    finished(device);
    assert!(mark.exists(), "the stand-in programs record no start, so the check above proves nothing");
}

#[test]
fn a_host_of_the_emulator_passes_only_with_native_android() {
    let (_dir, app, data) = dev::copy_native_app(&[]);
    let android = start_dev_command(native_command(&app, &data, &["--native", "android"]));
    let head = |port: u16| format!("GET /status HTTP/1.1\r\nHost: 10.0.2.2:{port}");
    assert_eq!(raw(android.port(), &head(android.port())).0, 200);
    let (_dir2, app2, data2) = dev::copy_native_app(&[]);
    let ios = start_dev_command(native_command(&app2, &data2, &["--native", "ios"]));
    assert_eq!(raw(ios.port(), &head(ios.port())).0, 403);
    // The same request with the loopback host passes on the same server, so the 403 is the rule of the host and not
    // a server that refuses everything.
    assert_eq!(raw(ios.port(), &format!("GET /status HTTP/1.1\r\nHost: localhost:{}", ios.port())).0, 200);
}

/// The `PATH` directory with a stand-in `adb` and `xcrun`: each prints a fixed output and records its arguments.
fn device_programs() -> (tempfile::TempDir, PathBuf) {
    let dir = ferrobase_testlog::private_tempdir();
    let bin = dir.path().join("bin");
    std::fs::create_dir(&bin).unwrap();
    let record = dir.path().join("calls");
    let adb =
        format!("#!/bin/sh\necho \"adb $*\" >> {}\nprintf 'List of devices attached\\nemulator-5554\\tdevice\\n'\n", record.display());
    let simctl = r#"{"devices":{"rt":[{"udid":"AAAA-1111","name":"iPhone 17","state":"Booted"}]}}"#;
    // The `PATH` holds only these two files, so a script can use shell built-ins only.
    let xcrun = format!("#!/bin/sh\necho \"xcrun $*\" >> {}\nprintf '%s\\n' '{simctl}'\n", record.display());
    for (name, text) in [("adb", adb), ("xcrun", xcrun)] {
        std::fs::write(bin.join(name), text).unwrap();
        std::fs::set_permissions(bin.join(name), std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    }
    (dir, bin)
}

#[test]
fn dev_device_with_no_app_and_no_data_is_accepted() {
    let (dir, bin) = device_programs();
    let mut command = ferrobase(&["dev", "device", "--port", "8081", "--ios-bundle-id", "org.example.app", "--json"]);
    command.env("PATH", &bin);
    let output = finished(command);
    assert_eq!(output.status.code(), Some(0), "{}", String::from_utf8_lossy(&output.stderr));
    let stdout = String::from_utf8_lossy(&output.stdout);
    let json: Value = serde_json::from_str(&stdout).unwrap_or_else(|_| panic!("not one JSON object: {stdout:?}"));
    let devices = json["devices"].as_array().unwrap_or_else(|| panic!("{json}"));
    let ids: Vec<_> =
        devices.iter().map(|d| (d["platform"].as_str().unwrap(), d["id"].as_str().unwrap(), d["ok"].as_bool().unwrap())).collect();
    assert_eq!(ids, [("android", "emulator-5554", true), ("ios", "AAAA-1111", true)], "{json}");
    let calls = std::fs::read_to_string(dir.path().join("calls")).unwrap();
    assert!(calls.contains("adb -s emulator-5554 reverse tcp:8081 tcp:8081"), "{calls}");
    assert!(calls.contains("xcrun simctl spawn AAAA-1111 defaults write org.example.app RCT_jsLocation localhost:8081"), "{calls}");
}

#[test]
fn dev_device_with_a_bad_bundle_id_is_a_usage_error() {
    let (dir, bin) = device_programs();
    for bad in ["a b", "$(x)", "-x", "NSGlobalDomain", "nodot", "a..b"] {
        let mut command = ferrobase(&["dev", "device", &format!("--ios-bundle-id={bad}")]);
        command.env("PATH", &bin);
        let output = finished(command);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(2), "{bad:?}: {stderr}");
        assert!(stderr.contains("invalid value") && stderr.contains("a bundle id has 1 to 255 characters"), "{bad:?}: {stderr}");
    }
    assert!(!dir.path().join("calls").exists(), "a program started");
}

/// A `PATH` directory that holds ONLY stand-in scripts named `security`, `xcrun` and `adb`, which write their
/// arguments to a file. The real `security` program is not on that `PATH`, so a test with it cannot change a trust
/// setting of the user (spec 21 of 5e). Returns the temporary directory (also the home of the child), the `PATH`
/// directory, the path of a CA directory that does not exist yet, and the file of the recorded calls.
fn trust_programs() -> (tempfile::TempDir, PathBuf, PathBuf, PathBuf) {
    use std::os::unix::fs::PermissionsExt;
    let dir = ferrobase_testlog::private_tempdir();
    let bin = dir.path().join("bin");
    std::fs::create_dir(&bin).unwrap();
    let record = dir.path().join("calls");
    let simctl = r#"{"devices":{"rt":[{"udid":"AAAA-1111","name":"iPhone 17","state":"Booted"}]}}"#;
    let scripts = [
        ("security", String::new()),
        ("xcrun", format!("case \"$2\" in list) printf '%s\\n' '{simctl}';; esac\n")),
        ("adb", "case \"$1\" in devices) printf 'List of devices attached\\nemulator-5554\\tdevice\\n';; esac\n".to_string()),
    ];
    for (name, tail) in scripts {
        // Shell built-ins only: the `PATH` has no other program.
        let text = format!("#!/bin/sh\necho \"{name} $*\" >> '{}'\n{tail}", record.display());
        std::fs::write(bin.join(name), text).unwrap();
        std::fs::set_permissions(bin.join(name), std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let ca = dir.path().join("ca dir");
    (dir, bin, ca, record)
}

/// The lines that the stand-in programs recorded (none when no program ran).
fn recorded(record: &Path) -> Vec<String> {
    std::fs::read_to_string(record).unwrap_or_default().lines().map(String::from).collect()
}

/// Rulings of Task 33: with no `--udid`, `--serial` or `--all-booted`, `dev trust` changes the host only. It does not
/// even list the simulators and the emulators.
#[test]
fn dev_trust_with_no_device_flag_runs_no_device_program() {
    let (dir, bin, ca, record) = trust_programs();
    for args in [&["dev", "trust", "--json"][..], &["dev", "trust", "--remove", "--json"][..]] {
        let mut command = ferrobase(args);
        command.env("PATH", &bin).env("HOME", dir.path()).env("FERROBASE_DEV_CA_DIR", &ca);
        let output = finished(command);
        assert_eq!(output.status.code(), Some(0), "{args:?}: {}", String::from_utf8_lossy(&output.stderr));
        let stdout = String::from_utf8_lossy(&output.stdout);
        let json: Value = serde_json::from_str(&stdout).unwrap_or_else(|_| panic!("not one JSON object: {stdout:?}"));
        let platforms: Vec<&str> = json["devices"].as_array().unwrap().iter().map(|d| d["platform"].as_str().unwrap()).collect();
        assert!(platforms.iter().all(|p| *p == "host"), "{args:?}: {json}");
        let calls = recorded(&record);
        assert!(calls.iter().all(|line| line.starts_with("security ")), "{args:?}: a device program ran: {calls:?}");
    }
}

/// A named device is the only device that changes: `--udid` and `--serial` are repeatable, the lists are not read, and
/// a device that is booted but not named (AAAA-1111, emulator-5554) gets nothing.
#[test]
fn dev_trust_changes_only_the_named_devices() {
    let (dir, bin, ca, record) = trust_programs();
    let flags = ["--udid", "BBBB-2222", "--udid", "CCCC-3333", "--serial", "R58M123", "--serial", "R58M456"];
    let run = |extra: &[&str]| {
        let mut args = vec!["dev", "trust", "--json"];
        args.extend_from_slice(extra);
        args.extend_from_slice(&flags);
        let mut command = ferrobase(&args);
        command.env("PATH", &bin).env("HOME", dir.path()).env("FERROBASE_DEV_CA_DIR", &ca);
        finished(command)
    };
    let output = run(&[]);
    assert_eq!(output.status.code(), Some(0), "{}", String::from_utf8_lossy(&output.stderr));
    // The programs get the private copy of the checked certificate (Trust review, item 1), not `ca.pem`.
    let pem = ca.join("ca.install.pem").display().to_string();
    let calls = recorded(&record);
    for udid in ["BBBB-2222", "CCCC-3333"] {
        assert!(calls.iter().any(|line| line == &format!("xcrun simctl keychain {udid} add-root-cert {pem}")), "{udid}: {calls:?}");
    }
    for serial in ["R58M123", "R58M456"] {
        let push = format!("adb -s {serial} push {pem} /sdcard/Download/ferrobase-dev-ca.pem");
        assert!(calls.iter().any(|line| line == &push), "{serial}: {calls:?}");
    }
    let devices: Vec<&String> = calls.iter().filter(|line| !line.starts_with("security ")).collect();
    assert_eq!(devices.len(), 4, "a list was read or another device changed: {devices:?}");
    // `--remove` with named devices: the serials lose the file; a simulator gets the command to erase its trust.
    let output = run(&["--remove"]);
    assert_eq!(output.status.code(), Some(0), "{}", String::from_utf8_lossy(&output.stderr));
    let calls = recorded(&record);
    assert!(calls.iter().any(|line| line == "adb -s R58M123 shell rm -f /sdcard/Download/ferrobase-dev-ca.pem"), "{calls:?}");
    assert!(!calls.iter().any(|line| line.contains("AAAA-1111") || line.contains("emulator-5554")), "{calls:?}");
}

/// A device id that has characters a program could read as an option or a shell word is a usage error: no program runs.
#[test]
fn dev_trust_refuses_a_bad_device_id() {
    let (dir, bin, ca, record) = trust_programs();
    for flags in [["--udid", "-x"], ["--udid", "a b"], ["--serial", "$(x)"], ["--serial", "-s"]] {
        let mut args = vec!["dev", "trust"];
        args.extend_from_slice(&flags);
        let mut command = ferrobase(&args);
        command.env("PATH", &bin).env("HOME", dir.path()).env("FERROBASE_DEV_CA_DIR", &ca);
        let output = finished(command);
        assert_eq!(output.status.code(), Some(2), "{flags:?}: {}", String::from_utf8_lossy(&output.stderr));
    }
    assert!(recorded(&record).is_empty(), "a program started");
}

/// `ferrobase dev trust --all-booted`: the host, each booted simulator and each running emulator (the way that
/// `dev trust` ran before the rulings of Task 33).
#[test]
fn dev_trust_json_with_stand_in_programs() {
    use std::os::unix::fs::PermissionsExt;
    let (dir, bin, ca, record) = trust_programs();
    let run = |args: &[&str]| {
        let mut command = ferrobase(args);
        command.env("PATH", &bin).env("HOME", dir.path()).env("FERROBASE_DEV_CA_DIR", &ca);
        finished(command)
    };
    let output = run(&["dev", "trust", "--all-booted", "--json"]);
    assert_eq!(output.status.code(), Some(0), "{}", String::from_utf8_lossy(&output.stderr));
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(stdout.lines().count(), 1, "{stdout}");
    let json: Value = serde_json::from_str(&stdout).unwrap_or_else(|_| panic!("not one JSON object: {stdout:?}"));
    let platforms: Vec<&str> = json["devices"].as_array().unwrap().iter().map(|d| d["platform"].as_str().unwrap()).collect();
    assert_eq!(platforms, ["host", "ios", "android"], "{json}");
    let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&ca), 0o700);
    assert_eq!(mode(&ca.join("ca.key")), 0o600);
    assert!(ca.join("ca.pem").is_file());
    // The checked copy that the programs read is deleted after the calls (review 36).
    assert!(!ca.join("ca.install.pem").exists());
    let pem = ca.join("ca.install.pem").display().to_string();
    let calls = std::fs::read_to_string(&record).unwrap();
    if cfg!(target_os = "macos") {
        let keychain = dir.path().join("Library/Keychains/login.keychain-db");
        let install = format!("security add-trusted-cert -r trustRoot -p ssl -k {} {pem}", keychain.display());
        assert!(calls.lines().any(|line| line == install), "{calls}");
    } else {
        assert!(!calls.contains("security"), "{calls}");
    }
    assert!(calls.lines().any(|line| line == format!("xcrun simctl keychain AAAA-1111 add-root-cert {pem}")), "{calls}");
    assert!(calls.lines().any(|line| line == format!("adb -s emulator-5554 push {pem} /sdcard/Download/ferrobase-dev-ca.pem")), "{calls}");
    // `--remove` takes it out and deletes the directory.
    let output = run(&["dev", "trust", "--all-booted", "--remove", "--json"]);
    assert_eq!(output.status.code(), Some(0), "{}", String::from_utf8_lossy(&output.stderr));
    assert!(!ca.exists(), "the CA directory is still there");
    let calls = std::fs::read_to_string(&record).unwrap();
    if cfg!(target_os = "macos") {
        assert!(calls.lines().any(|line| line == format!("security remove-trusted-cert {pem}")), "{calls}");
    }
    assert!(calls.lines().any(|line| line == "adb -s emulator-5554 shell rm -f /sdcard/Download/ferrobase-dev-ca.pem"), "{calls}");
}

#[test]
fn dev_with_no_subcommand_still_needs_app_and_data() {
    let output = finished(ferrobase(&["dev"]));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(2), "{stderr}");
    assert!(stderr.contains("--app") && stderr.contains("--data"), "{stderr}");
}

#[test]
fn tls_port_with_no_tls_is_a_usage_error() {
    let (_dir, app, data) = dev_copy();
    let mut command = dev_command(&app, &data);
    command.args(["--tls-port", "9443"]);
    let output = finished(command);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(2), "{stderr}");
    assert!(stderr.contains("--tls-port") && stderr.contains("--tls"), "{stderr}");
    assert!(output.stdout.is_empty(), "a server started: {}", String::from_utf8_lossy(&output.stdout));
}

/// `ferrobase dev --tls --tls-port 0` of `app` on `data`, with the CA in `ca`.
fn tls_dev(app: &Path, data: &Path, ca: &Path) -> DevServer {
    let mut command = dev_command(app, data);
    command.args(["--tls", "--tls-port", "0"]).env("FERROBASE_DEV_CA_DIR", ca);
    start_dev_command(command)
}

/// The status and the whole answer of a GET of `path` over TLS to `port`, with the CA of `ca_pem` as the only root.
fn https_get(ca_pem: &str, port: u16, path: &str) -> (u16, String) {
    use rustls::pki_types::{CertificateDer, pem::PemObject};
    let mut roots = rustls::RootCertStore::empty();
    roots.add(CertificateDer::from_pem_slice(ca_pem.as_bytes()).unwrap()).unwrap();
    let config = rustls::ClientConfig::builder_with_provider(ferrobase::dev::tls::provider())
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
    let name = rustls::pki_types::ServerName::try_from("localhost").unwrap();
    let connection = rustls::ClientConnection::new(std::sync::Arc::new(config), name).unwrap();
    let tcp = TcpStream::connect(("127.0.0.1", port)).unwrap();
    tcp.set_read_timeout(Some(HANG_GUARD)).unwrap();
    let mut stream = rustls::StreamOwned::new(connection, tcp);
    stream.write_all(format!("GET {path} HTTP/1.1\r\nHost: localhost:{port}\r\nConnection: close\r\n\r\n").as_bytes()).unwrap();
    let mut answer = Vec::new();
    // A close with no close_notify is an error after the answer; the bytes before it are the answer.
    let _ = stream.read_to_end(&mut answer);
    let text = String::from_utf8_lossy(&answer).to_string();
    let status = text.split(' ').nth(1).unwrap_or_else(|| panic!("no status: {text:?}")).parse().unwrap();
    (status, text)
}

#[test]
fn the_ready_line_has_the_tls_url_and_the_ca_url() {
    let (_dir, app, data) = dev_copy();
    let ca = ferrobase_testlog::private_tempdir();
    let server = tls_dev(&app, &data, &ca.path().join("ca"));
    let ready = &server.ready;
    let tls_url = ready["tlsUrl"].as_str().unwrap_or_else(|| panic!("no tlsUrl: {ready}"));
    assert!(tls_url.starts_with("https://127.0.0.1:"), "{ready}");
    assert_eq!(ready["caUrl"], json!(format!("{}/__ferrobase/dev/ca.pem", server.url)), "{ready}");
    assert!(ready["addresses"].as_array().unwrap().contains(&json!({"target": "tls", "url": tls_url})), "{ready}");
    let (status, body) = raw(server.port(), &get_head(server.port(), "/__ferrobase/dev/ca.pem"));
    assert_eq!(status, 200, "{body}");
    assert_eq!(body, std::fs::read_to_string(ca.path().join("ca/ca.pem")).unwrap());
    // TLS review, item 1: the SHA-256 fingerprint of the CA is in the ready line and in the log, for the comparison on
    // a phone.
    let fingerprint = sha256_fingerprint(&body);
    assert_eq!(ready["caFingerprint"], json!(fingerprint), "{ready}");
    server.wait_stderr(|line| line.contains(&fingerprint));
}

/// The SHA-256 of the DER of the certificate of `pem`, in upper-case hex pairs with colons.
fn sha256_fingerprint(pem: &str) -> String {
    use rustls::pki_types::{CertificateDer, pem::PemObject};
    use sha2::Digest;
    let der = CertificateDer::from_pem_slice(pem.as_bytes()).unwrap();
    sha2::Sha256::digest(&der).iter().map(|byte| format!("{byte:02X}")).collect::<Vec<_>>().join(":")
}

#[test]
fn tls_port_0_takes_a_free_port() {
    let (_dir, app, data) = dev_copy();
    let ca = ferrobase_testlog::private_tempdir();
    let server = tls_dev(&app, &data, &ca.path().join("ca"));
    let tls_url = server.ready["tlsUrl"].as_str().unwrap_or_else(|| panic!("no tlsUrl: {}", server.ready)).to_string();
    let port: u16 = tls_url.rsplit(':').next().unwrap().parse().unwrap();
    assert_ne!(port, 0);
    assert_ne!(port, server.port());
    let pem = std::fs::read_to_string(ca.path().join("ca/ca.pem")).unwrap();
    // The dev fixture has no native engine, so `/status` is 404: the page is the check.
    let (status, text) = https_get(&pem, port, "/");
    assert_eq!(status, 200, "{text}");
    assert!(text.contains("name=\"ferrobase-dev\""), "{text}");
}

/// Each input of `seed.clock` of `ferrobase dev --seed` (it reads no configuration file): `--set`, the process env, the
/// `.env` file of the data directory and `ferrobase.seed.clock` of the app's `package.json`. A day starts the seed clock
/// at its UTC noon.
mod seed_clock_inputs {
    use super::*;
    use common::seed::{CLOCK_DAY, CLOCK_DAY_NOON_MS, assert_notes_start_at, set_package_clock, write_private};

    /// A copy of the dev fixture with the packages `demo` and `extra` of the seed fixture (as `dev_session.rs` adds them),
    /// and its data directory (made, 0700).
    fn seeded_dev_copy() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let (dir, app, data) = dev_copy();
        let packages = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/seed/packages");
        for name in ["demo", "extra"] {
            common::copy_dir(&packages.join(name), &app.join("packages").join(name));
        }
        std::fs::create_dir(&data).unwrap();
        std::fs::set_permissions(&data, std::os::unix::fs::PermissionsExt::from_mode(0o700)).unwrap();
        (dir, app, data)
    }

    /// `ferrobase dev --seed` with `more` flags and `env`, until the seed snapshot is in the data directory; then the
    /// server stops in order (SIGTERM), so the database closes before the test reads it.
    fn seed_with_dev(app: &Path, data: &Path, more: &[&str], env: &[(&str, &str)]) {
        let mut command = dev_command(app, data);
        command.arg("--seed").args(more).envs(env.iter().copied()).env("RUST_LOG", "info");
        let mut server = start_dev_command(command);
        server.wait_stderr(|line| line.contains("seed_snapshot_restored"));
        let stopped = Command::new("kill").args(["-TERM", &server.child.id().to_string()]).status().unwrap();
        assert!(stopped.success());
        server.wait_exit();
    }

    #[test]
    fn the_set_flag() {
        let (_dir, app, data) = seeded_dev_copy();
        seed_with_dev(&app, &data, &["--set", &format!("seed.clock={CLOCK_DAY}")], &[]);
        assert_notes_start_at(&data, CLOCK_DAY_NOON_MS);
    }

    #[test]
    fn the_env() {
        let (_dir, app, data) = seeded_dev_copy();
        seed_with_dev(&app, &data, &[], &[("FERROBASE_SEED_CLOCK", CLOCK_DAY)]);
        assert_notes_start_at(&data, CLOCK_DAY_NOON_MS);
    }

    #[test]
    fn the_env_file() {
        let (_dir, app, data) = seeded_dev_copy();
        write_private(&data.join(".env"), &format!("FERROBASE_SEED_CLOCK={CLOCK_DAY}\n"));
        seed_with_dev(&app, &data, &[], &[]);
        assert_notes_start_at(&data, CLOCK_DAY_NOON_MS);
    }

    #[test]
    fn the_package_json() {
        let (_dir, app, data) = seeded_dev_copy();
        set_package_clock(&app, CLOCK_DAY);
        seed_with_dev(&app, &data, &[], &[]);
        assert_notes_start_at(&data, CLOCK_DAY_NOON_MS);
    }

    /// The flag wins over the env, which `the_order` of `seed_command.rs` puts above the files and `package.json`.
    #[test]
    fn the_set_flag_wins_over_the_env() {
        let (_dir, app, data) = seeded_dev_copy();
        seed_with_dev(&app, &data, &["--set", &format!("seed.clock={CLOCK_DAY}")], &[("FERROBASE_SEED_CLOCK", "2026-03-16")]);
        assert_notes_start_at(&data, CLOCK_DAY_NOON_MS);
    }
}
