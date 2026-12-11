//! The scratch server of facts N1 and N3 (plan of part 5e, Tasks 3 and 5): it serves the native dev bundle of
//! `DevNative` to a stock React Native debug binary, at the stock paths, and prints one JSON line on stdout for each
//! request, each socket frame and each bundle answer that ended. Not a product path: Task 21 deletes it.
//!
//! `native_dev_spike --app <dir> --platform <ios|android> --port <n> [--fail] [--fast-refresh]`. With `--fail`, each
//! bundle answer is the JSON error of spec 7 with status 500 (for the red screen). The server builds a copy of the app
//! (in a temporary directory), so that a change does not write into the app.
//!
//! Fact N3 (Task 5): the engine stays open, with the client `spike` registered.
//! - `POST /spike/change?file=<path relative to the app>`, whose body is the new text of the file: it writes the file
//!   into the app copy, runs `DevNative::change`, keeps the lowered patch at its payload URL, and prints
//!   `{"changed": "<file>", "url": "<payload URL>", "seq": <n>}` (or `{"change-failed": "<file>", "reason": ...}`).
//! - `GET /spike/next` answers the last update as JSON: `{"url", "seq", "changedIds"}`.
//! - `GET <payload URL>` answers the patch text and prints `{"patch": "<url>"}`.
use std::{
    collections::HashMap,
    convert::Infallible,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError},
};

use anyhow::{Context, bail};
use axum::{
    Router,
    body::{Body, Bytes},
    extract::{
        Query, Request,
        ws::{Message, WebSocketUpgrade},
    },
    http::{HeaderMap, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use ferrobase_build::dev::{ChangeKind, ClientUpdate, FileChange, payload_url};
use ferrobase_build::{CompileWatch, DevNative, NativeDevOptions, Platform, ReactCompiler, lower, process_environment};
use futures_util::StreamExt;
use serde_json::json;

/// The boundary of the multipart answer.
const BOUNDARY: &str = "ferrobase-dev-spike";

/// The one client of the spike.
const CLIENT: &str = "spike";

/// The engine number in the payload URLs.
const ENGINE: u64 = 1;

/// The last update of the client, as `GET /spike/next` answers it.
#[derive(Clone)]
struct Update {
    url: String,
    seq: u32,
    changed_ids: Vec<String>,
}

/// What the server answers.
struct Served {
    platform: Platform,
    /// The head line and the lowered chunk; `None` with `--fail`.
    bundle: Option<String>,
    /// The engine, open for changes; `None` with `--fail`.
    dev: Option<DevNative>,
    /// The app copy that the engine builds.
    app: PathBuf,
    /// The last update.
    last: Mutex<Option<Update>>,
    /// Each patch by its payload URL: the file name and the code.
    payloads: Mutex<HashMap<String, (String, String)>>,
}

struct Args {
    app: PathBuf,
    platform: Platform,
    port: u16,
    fail: bool,
    fast_refresh: bool,
}

fn args() -> anyhow::Result<Args> {
    let mut app = None;
    let mut platform = None;
    let mut port = 8081;
    let mut fail = false;
    let mut fast_refresh = false;
    let mut list = std::env::args().skip(1);
    while let Some(arg) = list.next() {
        match arg.as_str() {
            "--app" => app = list.next().map(PathBuf::from),
            "--platform" => {
                platform = Some(list.next().context("--platform needs a value")?.parse::<Platform>().map_err(anyhow::Error::msg)?);
            }
            "--port" => port = list.next().context("--port needs a value")?.parse()?,
            "--fail" => fail = true,
            "--fast-refresh" => fast_refresh = true,
            other => bail!("unknown argument {other}"),
        }
    }
    Ok(Args { app: app.context("--app is required")?, platform: platform.context("--platform is required")?, port, fail, fast_refresh })
}

/// One JSON line on stdout.
fn emit(value: &serde_json::Value) {
    println!("{value}");
}

fn text(headers: &HeaderMap, name: header::HeaderName) -> Option<String> {
    headers.get(name).and_then(|value| value.to_str().ok()).map(String::from)
}

/// A copy of the app `from` in `to`, with no `node_modules`, `ios` or `android`. `to/node_modules` has a link to each
/// package of the app's `node_modules`, and a copy of `uniwind` (with its own `node_modules` as a link): uniwind's build
/// code reads `uniwind/uniwind.css`, and the read rule grants only a file inside the app (as the facts tests do).
fn copy_app(from: &Path, to: &Path) -> anyhow::Result<()> {
    for entry in walkdir::WalkDir::new(from).into_iter().filter_entry(|entry| {
        let relative = entry.path().strip_prefix(from).unwrap_or(entry.path());
        !matches!(
            relative.components().next().map(|c| c.as_os_str().to_string_lossy()).as_deref(),
            Some("node_modules" | "ios" | "android")
        )
    }) {
        let entry = entry?;
        let target = to.join(entry.path().strip_prefix(from)?);
        if entry.file_type().is_dir() {
            std::fs::create_dir_all(&target)?;
        } else {
            std::fs::copy(entry.path(), &target)?;
        }
    }
    let modules = to.join("node_modules");
    std::fs::create_dir_all(&modules)?;
    for entry in std::fs::read_dir(from.join("node_modules"))? {
        let entry = entry?;
        if entry.file_name() != "uniwind" {
            std::os::unix::fs::symlink(entry.path(), modules.join(entry.file_name()))?;
        }
    }
    let uniwind = from.join("node_modules/uniwind");
    for entry in walkdir::WalkDir::new(&uniwind).into_iter().filter_entry(|entry| entry.path() != uniwind.join("node_modules")) {
        let entry = entry?;
        let target = modules.join("uniwind").join(entry.path().strip_prefix(&uniwind)?);
        if entry.file_type().is_dir() {
            std::fs::create_dir_all(&target)?;
        } else {
            std::fs::copy(entry.path(), &target)?;
        }
    }
    std::os::unix::fs::symlink(uniwind.join("node_modules"), modules.join("uniwind/node_modules"))?;
    Ok(())
}

async fn log_request(request: Request, next: Next) -> Response {
    let headers = request.headers();
    emit(&json!({
        "request": format!("{} {}", request.method(), request.uri()),
        "accept": text(headers, header::ACCEPT),
        "origin": text(headers, header::ORIGIN),
        "host": text(headers, header::HOST),
        "userAgent": text(headers, header::USER_AGENT),
        // The host's clock in ms, for the time from the bundle request to the start line of the app (fact N5).
        "ms": std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |since| since.as_millis()),
    }));
    next.run(request).await
}

/// A socket that is accepted, whose frames are printed and dropped, and to which the server sends nothing.
fn socket(path: &'static str, upgrade: WebSocketUpgrade) -> Response {
    upgrade.on_upgrade(move |mut socket| async move {
        while let Some(Ok(message)) = socket.recv().await {
            let frame = match message {
                Message::Text(text) => text.to_string(),
                Message::Binary(bytes) => format!("<{} binary bytes>", bytes.len()),
                Message::Close(_) => break,
                Message::Ping(_) | Message::Pong(_) => continue,
            };
            emit(&json!({ "socket": path, "frame": frame }));
        }
        emit(&json!({ "socket": path, "closed": true }));
    })
}

/// The JSON error of spec 7 for the `--fail` answer.
fn failure() -> String {
    json!({
        "type": "syntax_error",
        "message": "app/index.tsx: the spike failed this build on purpose",
        "errors": [{ "description": "the spike failed this build on purpose", "filename": "app/index.tsx", "lineNumber": 1, "column": 1 }],
    })
    .to_string()
}

/// `POST /spike/change?file=<path>`: the body is the new text of the file.
async fn change(served: Arc<Served>, file: String, body: String) -> Response {
    let failed = |reason: String| {
        emit(&json!({ "change-failed": file, "reason": reason }));
        (StatusCode::BAD_REQUEST, reason).into_response()
    };
    let Some(dev) = &served.dev else { return failed("the server runs with --fail".into()) };
    if file.is_empty() || Path::new(&file).is_absolute() || file.split('/').any(|part| part == "..") {
        return failed(format!("{file} is not a path inside the app"));
    }
    let path = served.app.join(&file);
    if let Err(error) = std::fs::write(&path, &body) {
        return failed(format!("cannot write {file}: {error}"));
    }
    let task = dev.change(&[FileChange { path, kind: ChangeKind::Update }]).await;
    if let Err(errors) = &task.build {
        return failed(format!("the build failed: {}", errors.iter().map(|e| e.message.clone()).collect::<Vec<_>>().join("; ")));
    }
    let patch = task.updates.into_iter().find_map(|update| match update {
        ClientUpdate::Patch { client, patch } if client == CLIENT => Some(patch),
        _ => None,
    });
    let Some(patch) = patch else { return failed("the task gave no patch for the client spike".into()) };
    let url = payload_url(ENGINE, &patch.file);
    let update = Update { url: url.clone(), seq: patch.seq, changed_ids: patch.changed_ids.clone() };
    served.payloads.lock().unwrap_or_else(PoisonError::into_inner).insert(url.clone(), (patch.file.clone(), patch.code));
    *served.last.lock().unwrap_or_else(PoisonError::into_inner) = Some(update);
    let line = json!({ "changed": file, "url": url, "seq": patch.seq });
    emit(&line);
    axum::Json(line).into_response()
}

/// `GET /spike/next`: the last update.
fn next_update(served: &Served) -> Response {
    match served.last.lock().unwrap_or_else(PoisonError::into_inner).clone() {
        Some(update) => axum::Json(json!({ "url": update.url, "seq": update.seq, "changedIds": update.changed_ids })).into_response(),
        None => (StatusCode::NOT_FOUND, "no update yet").into_response(),
    }
}

/// A patch at its payload URL; the engine then has its modules as the client's.
async fn payload(served: &Served, path: &str) -> Option<Response> {
    let (file, code) = served.payloads.lock().unwrap_or_else(PoisonError::into_inner).get(path).cloned()?;
    emit(&json!({ "patch": path }));
    if let Some(dev) = &served.dev {
        dev.delivered(&file).await;
    }
    Some(([(header::CONTENT_TYPE, "application/javascript; charset=utf-8"), (header::CACHE_CONTROL, "no-store")], code).into_response())
}

async fn bundle(served: Arc<Served>, request: Request) -> Response {
    let path = request.uri().path();
    if let Some(answer) = payload(&served, path).await {
        return answer;
    }
    if !path.ends_with(".bundle") {
        return StatusCode::NOT_FOUND.into_response();
    }
    let multipart = text(request.headers(), header::ACCEPT).is_some_and(|accept| accept.contains("multipart/mixed"));
    let (status, kind, body) = match &served.bundle {
        Some(bundle) => (200, "application/javascript", bundle.clone()),
        None => (500, "application/json", failure()),
    };
    let bytes = body.len();
    let platform = served.platform.as_str();
    let ended = futures_util::stream::once(async move {
        emit(&json!({ "served": platform, "bytes": bytes, "status": status, "multipart": multipart }));
        Ok::<Bytes, Infallible>(Bytes::new())
    });
    if multipart {
        let text = format!(
            "If you are seeing this, your client does not support multipart response\r\n--{BOUNDARY}\r\nContent-Type: {kind}\r\nX-Http-Status: {status}\r\n\r\n{body}\r\n--{BOUNDARY}--\r\n"
        );
        let stream = futures_util::stream::iter([Ok::<Bytes, Infallible>(Bytes::from(text))]).chain(ended);
        return Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, format!("multipart/mixed; boundary=\"{BOUNDARY}\""))
            .header(header::CACHE_CONTROL, "no-store")
            .body(Body::from_stream(stream))
            .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response());
    }
    let stream = futures_util::stream::iter([Ok::<Bytes, Infallible>(Bytes::from(body))]).chain(ended);
    Response::builder()
        .status(StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR))
        .header(header::CONTENT_TYPE, format!("{kind}; charset=utf-8"))
        .header(header::CACHE_CONTROL, "no-store")
        .body(Body::from_stream(stream))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let args = args()?;
    let work = tempfile::tempdir()?;
    let app = work.path().join("app");
    copy_app(&args.app.canonicalize()?, &app)?;
    let app = app.canonicalize()?;
    let (text, dev) = if args.fail {
        (None, None)
    } else {
        let options = NativeDevOptions {
            platform: args.platform,
            env: process_environment(),
            fast_refresh: args.fast_refresh,
            react_compiler: ReactCompiler::FromApp,
            cache: None,
            maps: false,
            watch: CompileWatch::default(),
            engine: ENGINE,
        };
        let (dev, task) = DevNative::start(&app, options).await?;
        dev.register_client(CLIENT).await;
        let output = match task.build {
            Ok(output) => output,
            Err(errors) => {
                emit(
                    &json!({ "failed": errors.iter().map(|e| format!("{}: {}", e.file.as_deref().unwrap_or(""), e.message)).collect::<Vec<_>>() }),
                );
                bail!("the first build failed");
            }
        };
        let lowered = lower(&output.chunk)?;
        let head = format!(r#"var __FERROBASE_DEV__={{"client":"{CLIENT}","origin":"http://localhost:{}"}};"#, args.port);
        let warnings: Vec<String> = task.warnings.iter().map(|w| w.code.clone()).collect();
        emit(&json!({ "built": args.platform.as_str(), "bytes": lowered.len(), "warnings": warnings }));
        (Some(format!("{head}\n{lowered}")), Some(dev))
    };
    let served =
        Arc::new(Served { platform: args.platform, bundle: text, dev, app, last: Mutex::new(None), payloads: Mutex::new(HashMap::new()) });
    let change_served = served.clone();
    let next_served = served.clone();
    let router = Router::new()
        .route("/status", get(|| async { "packager-status:running" }))
        .route("/message", get(|upgrade: WebSocketUpgrade| async move { socket("/message", upgrade) }))
        .route("/hot", get(|upgrade: WebSocketUpgrade| async move { socket("/hot", upgrade) }))
        .route(
            "/spike/change",
            post(move |Query(query): Query<HashMap<String, String>>, body: String| {
                let served = change_served.clone();
                async move { change(served, query.get("file").cloned().unwrap_or_default(), body).await }
            }),
        )
        .route("/spike/next", get(move || async move { next_update(&next_served) }))
        .fallback(move |request: Request| bundle(served.clone(), request))
        .layer(middleware::from_fn(log_request));
    let listener =
        tokio::net::TcpListener::bind(("127.0.0.1", args.port)).await.with_context(|| format!("bind 127.0.0.1:{}", args.port))?;
    emit(&json!({ "listening": listener.local_addr()?.to_string() }));
    axum::serve(listener, router).await?;
    drop(work);
    Ok(())
}
