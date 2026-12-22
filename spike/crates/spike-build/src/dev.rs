//! Q7: dev mode for web. Rolldown's `DevEngine` watches files and rebuilds; the page reloads when a build is ready.
use std::{
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
};

use rolldown::ExperimentalOptions;
use rolldown_dev::{BundlerConfig, DevEngine, DevOptions, RebuildStrategy};

use crate::web;

/// The page knows its own build number and asks for the current one 5 times a second; it reloads when they differ.
/// The number is in the HTML, so a build that finishes before the first poll is still seen.
fn reload_script(build: u64) -> String {
    format!("<script>(function () {{ var mine = '{build}'; setInterval(function () {{ fetch('/__version').then(function (r) {{ return r.text() }}).then(function (v) {{ if (v !== mine) location.reload() }}).catch(function () {{}}) }}, 200) }})()</script>\n")
}

fn content_type(path: &Path) -> &'static str {
    match path.extension().and_then(|e| e.to_str()) {
        Some("html") => "text/html; charset=utf-8",
        Some("js") | Some("mjs") => "text/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("png") => "image/png",
        _ => "application/octet-stream",
    }
}

fn serve(dir: PathBuf, port: u16, version: Arc<AtomicU64>) -> anyhow::Result<()> {
    let server = tiny_http::Server::http(("0.0.0.0", port)).map_err(|e| anyhow::anyhow!("{e}"))?;
    std::thread::spawn(move || {
        for request in server.incoming_requests() {
            let url_path = request.url().split('?').next().unwrap_or("/").trim_start_matches('/').to_string();
            if url_path == "__version" {
                let _ = request.respond(tiny_http::Response::from_string(version.load(Ordering::SeqCst).to_string()));
                continue;
            }
            let mut file = dir.join(&url_path);
            if url_path.contains("..") || (!file.is_file() && Path::new(&url_path).extension().is_some()) {
                let _ = request.respond(tiny_http::Response::empty(404));
                continue;
            }
            if !file.is_file() {
                file = dir.join("index.html");
            }
            let header = tiny_http::Header::from_bytes("Content-Type", content_type(&file)).unwrap();
            let no_cache = tiny_http::Header::from_bytes("Cache-Control", "no-store").unwrap();
            let body = std::fs::read(&file).unwrap_or_default();
            let _ = request.respond(tiny_http::Response::from_data(body).with_header(header).with_header(no_cache));
        }
    });
    Ok(())
}

pub async fn run(app: &Path, out: &Path, port: u16) -> anyhow::Result<()> {
    let (mut options, plugins, stylesheets, out) = web::config(app, out, false, false)?;
    options.experimental = Some(ExperimentalOptions { incremental_build: Some(true), ..Default::default() });
    let version = Arc::new(AtomicU64::new(0));
    let last = Arc::new(Mutex::new(std::time::Instant::now()));
    let (callback_out, callback_version, callback_last) = (out.clone(), version.clone(), last.clone());
    let engine = DevEngine::new(
        BundlerConfig::new(options, plugins),
        DevOptions {
            rebuild_strategy: Some(RebuildStrategy::Always),
            on_output: Some(Arc::new(move |result| match result {
                Ok(output) => {
                    let mut names = vec![];
                    for asset in &output.assets {
                        let target = callback_out.join("assets").join(asset.filename());
                        let _ = std::fs::create_dir_all(target.parent().unwrap());
                        let _ = std::fs::write(&target, asset.content_as_bytes());
                        names.push(asset.filename().to_string());
                    }
                    let build = callback_version.load(Ordering::SeqCst) + 1;
                    if let Err(error) = web::write_html(&callback_out, &names, &stylesheets, &reload_script(build)) {
                        eprintln!("dev: {error}");
                        return;
                    }
                    callback_version.store(build, Ordering::SeqCst);
                    let mut last = callback_last.lock().unwrap();
                    eprintln!("dev: build {build} ready, {} files, {} ms since the last one", names.len(), last.elapsed().as_millis());
                    *last = std::time::Instant::now();
                }
                Err(error) => eprintln!("dev: build failed: {error:?}"),
            })),
            ..Default::default()
        },
    )?;
    serve(out, port, version)?;
    eprintln!("dev: http://localhost:{port}");
    engine.run().await?;
    engine.wait_for_close().await?;
    Ok(())
}

/// Probe: does `DevEngine` give HMR patches (not full reloads) when it is driven from Rust, with React Refresh on?
/// It builds in dev mode, registers one client, and prints each update for 8 seconds. The caller changes a file.
pub async fn hmr_probe(app: &Path, out: &Path) -> anyhow::Result<()> {
    use rolldown::{BundlerTransformOptions, DevModeOptions, Either, JsxOptions};
    use rolldown_common::HmrUpdate;
    let (mut options, plugins, _, _) = web::config(app, out, false, false)?;
    options.experimental =
        Some(ExperimentalOptions { incremental_build: Some(true), dev_mode: Some(DevModeOptions::default()), ..Default::default() });
    options.transform = Some(BundlerTransformOptions {
        jsx: Some(Either::Right(JsxOptions {
            runtime: Some("automatic".into()),
            development: Some(true),
            refresh: Some(Either::Left(true)),
            ..Default::default()
        })),
        ..Default::default()
    });
    let engine = DevEngine::new(
        BundlerConfig::new(options, plugins),
        DevOptions {
            rebuild_strategy: Some(RebuildStrategy::Always),
            on_hmr_updates: Some(Arc::new(|result| match result {
                Ok((updates, changed_files)) => {
                    for update in updates {
                        match update.update {
                            HmrUpdate::Patch(patch) => eprintln!(
                                "hmr: PATCH for {} — {} bytes of code, changed ids {:?}, has $RefreshReg$: {}",
                                update.client_id,
                                patch.code.len(),
                                patch.changed_ids,
                                patch.code.contains("$RefreshReg$")
                            ),
                            HmrUpdate::FullReload { reason } => eprintln!("hmr: FULL RELOAD — {reason}"),
                            HmrUpdate::Noop => eprintln!("hmr: noop"),
                        }
                    }
                    eprintln!("hmr: changed files {changed_files:?}");
                }
                Err(error) => eprintln!("hmr: error {error:?}"),
            })),
            ..Default::default()
        },
    )?;
    engine.run().await?;
    engine.register_client("probe".to_string()).await;
    eprintln!("hmr: ready");
    tokio::time::sleep(std::time::Duration::from_secs(8)).await;
    engine.close().await?;
    Ok(())
}
