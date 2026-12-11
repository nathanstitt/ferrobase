//! The scratch server of fact N1 (plan of part 5e, Task 3): it serves the native dev bundle of `DevNative` to a stock
//! React Native debug binary, at the stock paths, and prints one JSON line on stdout for each request, each socket
//! frame and each bundle answer that ended. Not a product path: Task 21 deletes it.
//!
//! `native_dev_spike --app <dir> --platform <ios|android> --port <n> [--fail]`. With `--fail`, each bundle answer is the
//! JSON error of spec 7 with status 500 (for the red screen).
use std::{convert::Infallible, path::PathBuf, sync::Arc};

use anyhow::{Context, bail};
use axum::{
    Router,
    body::{Body, Bytes},
    extract::{
        Request,
        ws::{Message, WebSocketUpgrade},
    },
    http::{HeaderMap, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::get,
};
use ferrobase_build::{CompileWatch, DevNative, NativeDevOptions, Platform, ReactCompiler, lower, process_environment};
use futures_util::StreamExt;
use serde_json::json;

/// The boundary of the multipart answer.
const BOUNDARY: &str = "ferrobase-dev-spike";

/// What the server answers for a bundle request.
struct Served {
    platform: Platform,
    /// The head line and the lowered chunk; `None` with `--fail`.
    bundle: Option<String>,
}

struct Args {
    app: PathBuf,
    platform: Platform,
    port: u16,
    fail: bool,
}

fn args() -> anyhow::Result<Args> {
    let mut app = None;
    let mut platform = None;
    let mut port = 8081;
    let mut fail = false;
    let mut list = std::env::args().skip(1);
    while let Some(arg) = list.next() {
        match arg.as_str() {
            "--app" => app = list.next().map(PathBuf::from),
            "--platform" => {
                platform = Some(list.next().context("--platform needs a value")?.parse::<Platform>().map_err(anyhow::Error::msg)?);
            }
            "--port" => port = list.next().context("--port needs a value")?.parse()?,
            "--fail" => fail = true,
            other => bail!("unknown argument {other}"),
        }
    }
    Ok(Args { app: app.context("--app is required")?, platform: platform.context("--platform is required")?, port, fail })
}

/// One JSON line on stdout.
fn emit(value: &serde_json::Value) {
    println!("{value}");
}

fn text(headers: &HeaderMap, name: header::HeaderName) -> Option<String> {
    headers.get(name).and_then(|value| value.to_str().ok()).map(String::from)
}

async fn log_request(request: Request, next: Next) -> Response {
    let headers = request.headers();
    emit(&json!({
        "request": format!("{} {}", request.method(), request.uri()),
        "accept": text(headers, header::ACCEPT),
        "origin": text(headers, header::ORIGIN),
        "host": text(headers, header::HOST),
        "userAgent": text(headers, header::USER_AGENT),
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

async fn bundle(served: Arc<Served>, request: Request) -> Response {
    let path = request.uri().path();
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
    let text = if args.fail {
        None
    } else {
        let options = NativeDevOptions {
            platform: args.platform,
            env: process_environment(),
            fast_refresh: false,
            react_compiler: ReactCompiler::FromApp,
            cache: None,
            maps: false,
            watch: CompileWatch::default(),
            engine: 1,
        };
        let (dev, task) = DevNative::start(&args.app, options).await?;
        dev.register_client("spike").await;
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
        let head = format!(r#"var __FERROBASE_DEV__={{"client":"spike","origin":"http://localhost:{}"}};"#, args.port);
        emit(&json!({ "built": args.platform.as_str(), "bytes": lowered.len(), "warnings": task.warnings.len() }));
        dev.close().await?;
        Some(format!("{head}\n{lowered}"))
    };
    let served = Arc::new(Served { platform: args.platform, bundle: text });
    let app = Router::new()
        .route("/status", get(|| async { "packager-status:running" }))
        .route("/message", get(|upgrade: WebSocketUpgrade| async move { socket("/message", upgrade) }))
        .route("/hot", get(|upgrade: WebSocketUpgrade| async move { socket("/hot", upgrade) }))
        .fallback(move |request: Request| bundle(served.clone(), request))
        .layer(middleware::from_fn(log_request));
    let listener =
        tokio::net::TcpListener::bind(("127.0.0.1", args.port)).await.with_context(|| format!("bind 127.0.0.1:{}", args.port))?;
    emit(&json!({ "listening": listener.local_addr()?.to_string() }));
    axum::serve(listener, app).await?;
    Ok(())
}
