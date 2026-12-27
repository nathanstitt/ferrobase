//! `--test-yjs-max-structs` of `ferrobase test-server` (plan 2d-3 Task 19b; rulings 25 and 28): only that command takes
//! it, its value is bounded, and it lowers the decode limit of the server. The app is a copy of `e2e/fixture-yjs`.
use std::{
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
    process::{Child, ChildStdin, Stdio},
    sync::{Arc, Mutex, PoisonError, Weak},
};

use ferrobase_sync::{
    test_support::{Client, Frame, test_id},
    yjs_wire::{FrameKind, YjsFrame, ulid_bytes},
};
use serde_json::{Value, json};

use crate::{
    common::{EXAMPLE, control_post, copy_dir, exit_output, ferrobase, wait_guarded},
    yjs_api::{At, update},
};

/// A copy of `e2e/fixture-yjs` with its migration and its web build. The tests that run at one time in one process share
/// it, and the last one removes it.
struct App {
    _root: tempfile::TempDir,
    app: PathBuf,
    web: PathBuf,
}

fn run_ok(args: &[&str]) {
    let output = ferrobase(args).output().unwrap();
    assert!(output.status.success(), "ferrobase {args:?}: {}", String::from_utf8_lossy(&output.stderr));
}

fn app() -> Arc<App> {
    static APP: Mutex<Weak<App>> = Mutex::new(Weak::new());
    let mut shared = APP.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(app) = shared.upgrade() {
        return app;
    }
    let made = Arc::new({
        let root = ferrobase_testlog::private_tempdir();
        let app = root.path().join("app");
        copy_dir(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../../e2e/fixture-yjs"), &app);
        std::os::unix::fs::symlink(Path::new(EXAMPLE).join("node_modules").canonicalize().unwrap(), app.join("node_modules")).unwrap();
        let app_arg = app.to_str().unwrap();
        run_ok(&["migrate", "generate", "--app", app_arg, "--package", "docs", "--name", "init"]);
        let web = root.path().join("web");
        run_ok(&["build", "--app", app_arg, "--out", web.to_str().unwrap()]);
        App { _root: root, app, web }
    });
    *shared = Arc::downgrade(&made);
    made
}

struct Running {
    child: Child,
    stdin: Option<ChildStdin>,
    url: String,
    /// The ready line: its control token goes with each request to a control route.
    ready: Value,
    /// The app of the server: it stays until the child has ended.
    _app: Arc<App>,
}

/// `test-server` on the app, after its ready line; `max_structs` is the value of the option, if any.
fn start(max_structs: Option<&str>) -> Running {
    let app = app();
    let mut command = ferrobase(&["test-server", "--app", app.app.to_str().unwrap(), "--prebuilt", app.web.to_str().unwrap()]);
    if let Some(value) = max_structs {
        command.args(["--test-yjs-max-structs", value]);
    }
    let mut child = command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::inherit()).spawn().unwrap();
    let stdin = child.stdin.take();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
    let ready: Value = serde_json::from_str(&line).unwrap_or_else(|_| panic!("no ready line: {line:?}"));
    assert_eq!(ready["event"], "ready", "{ready}");
    Running { child, stdin, url: ready["url"].as_str().unwrap().to_string(), ready, _app: app }
}

impl Drop for Running {
    fn drop(&mut self) {
        drop(self.stdin.take());
        if let Err(message) = wait_guarded(&mut self.child)
            && !std::thread::panicking()
        {
            panic!("{message}");
        }
    }
}

/// The exit of a command that must not start: its stdout is empty.
fn refused_start(args: &[&str]) -> String {
    let output = exit_output(&mut ferrobase(args));
    assert!(!output.status.success(), "{args:?} exited with success");
    assert_eq!(String::from_utf8_lossy(&output.stdout), "", "{args:?} printed a ready line");
    String::from_utf8_lossy(&output.stderr).into_owned()
}

/// T1: `serve` and `dev` do not know the option.
#[test]
fn serve_and_dev_refuse_the_test_yjs_option() {
    let app = app();
    for command in ["serve", "dev"] {
        let stderr = refused_start(&[command, "--app", app.app.to_str().unwrap(), "--test-yjs-max-structs", "10"]);
        assert!(stderr.contains("unexpected argument '--test-yjs-max-structs'"), "{command}: {stderr}");
    }
}

/// T3: the value is from 1 to the limit of production. The twins are the two bounds.
#[test]
fn the_test_yjs_option_is_bounded() {
    let app = app();
    for value in ["0", "1000001"] {
        let stderr = refused_start(&["test-server", "--app", app.app.to_str().unwrap(), "--test-yjs-max-structs", value]);
        assert!(stderr.contains("invalid_config"), "{value}: {stderr}");
    }
    for value in ["1", "1000000"] {
        drop(start(Some(value)));
    }
}

/// Sends one update of `structs` items to a new document of a server with the option, and gives the kind and the payload
/// of the answer.
async fn answer_to(max_structs: Option<&str>, structs: usize) -> (FrameKind, String) {
    let server = start(max_structs);
    let made: Value = serde_json::from_str(
        &control_post(&server.url, &server.ready, "/_test/user")
            .send_string(&json!({"role": "member"}).to_string())
            .unwrap()
            .into_string()
            .unwrap(),
    )
    .unwrap();
    let port: u16 = server.url.rsplit_once(':').unwrap().1.trim_end_matches('/').parse().unwrap();
    let (mut client, _ready) = Client::connect_with_token(port, made["token"].as_str().unwrap()).await;
    let document = test_id("bd1");
    let row = json!({"id": test_id("d1"), "title": "t", "body": document});
    client
        .send(
            json!({"t": "write", "id": "w1", "key": "0123456789abcdef", "ops": [{"op": "insert", "collection": "docs/docs", "row": row}]}),
        )
        .await;
    loop {
        match client.next_frame().await {
            Frame::Json(message) if message["t"] == "writeResult" => {
                assert_eq!(message["ok"], true, "{message}");
                break;
            }
            Frame::Json(_) => {}
            Frame::Binary(frame) => panic!("a binary frame before the insert: {frame:?}"),
        }
    }
    let bits = ulid_bytes(&ferrobase_data::RowId::from(document)).unwrap();
    let frame = |kind, seq, payload: Vec<u8>| YjsFrame { kind, document: bits, seq, payload: payload.into() };
    client.send_yjs(&frame(FrameKind::StateRequest, 0, vec![0])).await;
    assert_eq!(binary(&mut client).await.kind, FrameKind::StateReply);
    // One string item for each struct, each after the one before it.
    let items = (0..structs)
        .map(|clock| {
            let at = if clock == 0 { At::Root("t") } else { At::After(5, u64::try_from(clock - 1).unwrap()) };
            (at, "a".to_string())
        })
        .collect();
    client.send_yjs(&frame(FrameKind::Update, 1, update(&[(5, 0, items)], &[]))).await;
    let answer = binary(&mut client).await;
    (answer.kind, String::from_utf8_lossy(&answer.payload).into_owned())
}

/// The next binary frame; `commit` frames of the insert are skipped.
async fn binary(client: &mut Client) -> YjsFrame {
    loop {
        if let Frame::Binary(frame) = client.next_frame().await {
            return frame;
        }
    }
}

/// T2: the option lowers `max_structs` of the server. y-octo refuses at a struct count ABOVE the limit
/// (`vendor/y-octo/src/doc/read/resolve.rs:468`, `if self.nodes.len() >= self.limits.max_structs` before it adds one
/// more), as the raw scan does (`ferrobase-yjs/src/server_id.rs`, `structs > limit`). So 11 structs are refused and 10
/// commit. The twin with no option commits the refused shape.
#[tokio::test]
async fn test_server_takes_the_test_yjs_option() {
    let (kind, payload) = answer_to(Some("10"), 11).await;
    assert_eq!(kind, FrameKind::Error, "{payload}");
    assert!(payload.contains("\"invalid_update\""), "{payload}");
    let (kind, payload) = answer_to(Some("10"), 10).await;
    assert_eq!(kind, FrameKind::Ack, "{payload}");
    let (kind, payload) = answer_to(None, 11).await;
    assert_eq!(kind, FrameKind::Ack, "{payload}");
}
