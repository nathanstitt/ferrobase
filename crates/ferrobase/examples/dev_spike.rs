//! Scratch server of the spikes U1 and U2. Task 14 deletes it.
//!
//! It serves the dev build of one app (`--app <dir> --port <n>`) for the browser test of fact U1
//! (`e2e/spike/dev-spike.spec.ts`): the page, the chunks, the lazy chunks of the routes, the patches, and a dev socket.
//! A file watcher on the app gives each change to the dev build, and each patch goes to the page that it is for. It
//! prints `{"event":"ready","url":…}` when it listens. It is no product: no overlay, no CSS, no reload rule.
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicU32, Ordering},
    },
};

use anyhow::{Context, anyhow};
use axum::{
    Router,
    extract::{
        Path as UrlPath, Query, State,
        ws::{Message, WebSocket, WebSocketUpgrade},
    },
    http::{StatusCode, header},
    response::{Html, IntoResponse, Response},
    routing::get,
};
use ferrobase_build::dev::{ChangeKind, ClientUpdate, DevOptions, DevOutput, DevWeb, FileChange, LazyError};
use rolldown_common::WatcherChangeKind;
use rolldown_fs_watcher::{FsEvent, FsEventHandler, FsWatcher, FsWatcherConfig};
use rolldown_utils::pattern_filter::StringOrRegex;
use tokio::sync::mpsc;

/// The globals that One's client expects (the `HTML_HEAD` of the web build), then the dev shell of the spike.
const PAGE: &str = r#"<!DOCTYPE html><html><head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1">
<script>globalThis['global'] = globalThis</script>
<script>globalThis['__vxrnIsSPA'] = true</script>
<script>globalThis["__one_server_context__"] = {"loaderProps":{"path":location.pathname,"params":{}},"loaderData":{}}</script>
<script>globalThis.__oneLoadedCSS = new Set([])</script>
<script>
(() => {
    const client = crypto.randomUUID();
    const waiting = [];
    const socket = new WebSocket(`ws://${location.host}/__ferrobase/dev/ws`);
    // The server acknowledges the hello and each delivered report after it handled them. `settled()` resolves when the
    // server handled all that the page sent: a test waits for it before it changes a file.
    let helloHandled;
    const hello = new Promise((resolve) => (helloHandled = resolve));
    let unacknowledged = 0;
    const idle = [];
    const send = (frame) => {
        if (frame.t === 'delivered') unacknowledged++;
        if (socket.readyState === 1) socket.send(JSON.stringify(frame));
        else waiting.push(frame);
    };
    const settled = async () => {
        await hello;
        if (unacknowledged > 0) await new Promise((resolve) => idle.push(resolve));
    };
    socket.onopen = () => {
        socket.send(JSON.stringify({ t: 'hello', client }));
        for (const frame of waiting.splice(0)) socket.send(JSON.stringify(frame));
    };
    const dev = { client, build: 1, send, settled };
    globalThis.__ferrobase_dev__ = dev;
    let applying = Promise.resolve();
    socket.onmessage = (event) => {
        const frame = JSON.parse(event.data);
        if (frame.t === 'ack' && frame.of === 'hello') helloHandled();
        if (frame.t === 'ack' && frame.of === 'delivered' && --unacknowledged === 0) for (const resolve of idle.splice(0)) resolve();
        if (frame.t !== 'update' || !frame.js) return;
        applying = applying.then(async () => {
            const result = await globalThis.__rolldown_runtime__.applyUpdate(frame.js);
            dev.build = frame.build;
            dispatchEvent(new CustomEvent('ferrobase:dev', { detail: { build: frame.build, result } }));
        });
    };
})();
</script>
<script type="module" src="/assets/entry.js"></script>
</head><body></body></html>
"#;

struct Spike {
    dev: DevWeb,
    /// The files of the last good build.
    output: Mutex<DevOutput>,
    /// The patches, by file name.
    patches: Mutex<HashMap<String, String>>,
    /// The socket of each page, by client id.
    sockets: Mutex<HashMap<String, mpsc::UnboundedSender<String>>>,
    /// The build number: 1 for the first build, one more for each good task.
    build: AtomicU32,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The value of the flag `name`.
fn flag(name: &str) -> anyhow::Result<String> {
    let args: Vec<String> = std::env::args().collect();
    let at = args.iter().position(|arg| arg == name).with_context(|| format!("{name} is required"))?;
    args.get(at + 1).cloned().with_context(|| format!("{name} needs a value"))
}

/// The code of a patch or a lazy chunk, with the report that the page ran it (fact R10).
fn with_report(code: &str, file: &str) -> String {
    format!("{code}\n__rolldown_runtime__.payloadDelivered({});\n", serde_json::Value::from(file))
}

struct Changes(mpsc::UnboundedSender<Vec<FsEvent>>);

impl FsEventHandler for Changes {
    fn handle_events(&mut self, events: Vec<FsEvent>) {
        // The receiver ends only when the server ends.
        let _ = self.0.send(events);
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let app = PathBuf::from(flag("--app")?).canonicalize().context("the app directory")?;
    let port: u16 = flag("--port")?.parse().context("--port")?;
    let (dev, first) = DevWeb::start(&app, DevOptions { fast_refresh: true, ..Default::default() }).await?;
    let output = first.build.map_err(|errors| anyhow!("the first build failed: {errors:#?}"))?;
    let spike =
        Arc::new(Spike { dev, output: Mutex::new(output), patches: Mutex::default(), sockets: Mutex::default(), build: AtomicU32::new(1) });

    let (events, mut batches) = mpsc::unbounded_channel();
    let config = FsWatcherConfig {
        use_debounce: true,
        ignored: Some(vec![StringOrRegex::String("**/node_modules".into())]),
        cwd: app.clone(),
        ..Default::default()
    };
    let mut watcher = FsWatcher::new(Changes(events), &config).map_err(|error| anyhow!("{error:?}"))?;
    watcher.watch_paths([app.clone()], |_| true).map_err(|error| anyhow!("{error:?}"))?;
    let worker = spike.clone();
    tokio::spawn(async move {
        while let Some(batch) = batches.recv().await {
            let changes: Vec<FileChange> = batch
                .into_iter()
                .map(|event| FileChange {
                    path: event.path,
                    kind: match event.kind {
                        WatcherChangeKind::Create => ChangeKind::Create,
                        WatcherChangeKind::Update => ChangeKind::Update,
                        WatcherChangeKind::Delete => ChangeKind::Delete,
                    },
                })
                .collect();
            run(&worker, &changes).await;
        }
    });

    let router = Router::new()
        .route("/assets/{*file}", get(asset))
        .route("/__ferrobase/dev/lazy", get(lazy))
        .route("/__ferrobase/dev/payload/{file}", get(payload))
        .route("/__ferrobase/dev/ws", get(socket))
        .fallback(get(|| async { Html(PAGE) }))
        .with_state(spike);
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", port)).await?;
    println!("{}", serde_json::json!({ "event": "ready", "url": format!("http://127.0.0.1:{port}") }));
    axum::serve(listener, router).await?;
    drop(watcher);
    Ok(())
}

/// One task for `changes`; each patch goes to its page.
async fn run(spike: &Spike, changes: &[FileChange]) {
    let task = spike.dev.change(changes).await;
    match task.build {
        Ok(output) => *lock(&spike.output) = output,
        Err(errors) => {
            eprintln!("the task failed: {errors:#?}");
            return;
        }
    }
    let build = spike.build.fetch_add(1, Ordering::SeqCst) + 1;
    for update in task.updates {
        let ClientUpdate::Patch { client, patch } = update else { continue };
        lock(&spike.patches).insert(patch.file.clone(), with_report(&patch.code, &patch.file));
        let frame = serde_json::json!({
            "t": "update",
            "build": build,
            "js": { "url": format!("/__ferrobase/dev/payload/{}", patch.file), "seq": patch.seq, "changedIds": patch.changed_ids },
        });
        if let Some(socket) = lock(&spike.sockets).get(&client) {
            // A page that went away gets nothing.
            let _ = socket.send(frame.to_string());
        }
    }
}

fn javascript(code: String) -> Response {
    ([(header::CONTENT_TYPE, "text/javascript"), (header::CACHE_CONTROL, "no-store")], code).into_response()
}

async fn asset(State(spike): State<Arc<Spike>>, UrlPath(file): UrlPath<String>) -> Response {
    if let Some(stub) = ferrobase_build::one_artifact_stub(&format!("/assets/{file}")) {
        return javascript(stub.to_string());
    }
    let Some(bytes) = lock(&spike.output).files.get(&format!("assets/{file}")).cloned() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let kind = match file.rsplit('.').next() {
        Some("js") => "text/javascript",
        Some("map") => "application/json",
        Some("css") => "text/css",
        Some("png") => "image/png",
        _ => "application/octet-stream",
    };
    ([(header::CONTENT_TYPE, kind), (header::CACHE_CONTROL, "no-store")], bytes).into_response()
}

async fn lazy(State(spike): State<Arc<Spike>>, Query(query): Query<HashMap<String, String>>) -> Response {
    let (Some(id), Some(client)) = (query.get("id"), query.get("client")) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    // The page can ask before its socket said hello: the engine keeps what it sends for a known client only.
    spike.dev.register_client(client).await;
    match spike.dev.lazy(id, client).await {
        Ok(chunk) => {
            *lock(&spike.output) = chunk.output;
            javascript(with_report(&chunk.code, &chunk.file))
        }
        Err(LazyError::Unknown) => StatusCode::NOT_FOUND.into_response(),
        Err(LazyError::Failed(errors)) => (StatusCode::INTERNAL_SERVER_ERROR, format!("{errors:#?}")).into_response(),
    }
}

async fn payload(State(spike): State<Arc<Spike>>, UrlPath(file): UrlPath<String>) -> Response {
    match lock(&spike.patches).get(&file).cloned() {
        Some(code) => javascript(code),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn socket(State(spike): State<Arc<Spike>>, upgrade: WebSocketUpgrade) -> Response {
    upgrade.on_upgrade(move |socket| serve_socket(spike, socket))
}

/// The frames of one page: `hello` registers its client, `delivered` reports a payload that it ran; each is
/// acknowledged (`{"t":"ack","of":…}`) after it was handled. The updates of its client go out.
async fn serve_socket(spike: Arc<Spike>, mut socket: WebSocket) {
    let (sender, mut outgoing) = mpsc::unbounded_channel::<String>();
    loop {
        tokio::select! {
            frame = outgoing.recv() => {
                let Some(frame) = frame else { return };
                if socket.send(Message::Text(frame.into())).await.is_err() {
                    return;
                }
            }
            incoming = socket.recv() => {
                let Some(Ok(Message::Text(text))) = incoming else { return };
                let Ok(frame) = serde_json::from_str::<serde_json::Value>(&text) else { return };
                let handled = match (frame["t"].as_str(), frame["client"].as_str(), frame["file"].as_str()) {
                    (Some("hello"), Some(client), _) => {
                        spike.dev.register_client(client).await;
                        lock(&spike.sockets).insert(client.to_string(), sender.clone());
                        "hello"
                    }
                    (Some("delivered"), _, Some(file)) => {
                        spike.dev.delivered(file).await;
                        "delivered"
                    }
                    _ => continue,
                };
                let ack = serde_json::json!({ "t": "ack", "of": handled }).to_string();
                if socket.send(Message::Text(ack.into())).await.is_err() {
                    return;
                }
            }
        }
    }
}
