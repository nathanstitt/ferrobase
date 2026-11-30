//! Static file server with SPA fallback to index.html.
use std::path::Path;

fn content_type(path: &Path) -> &'static str {
    match path.extension().and_then(|e| e.to_str()) {
        Some("html") => "text/html; charset=utf-8",
        Some("js") | Some("mjs") => "text/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("json") => "application/json",
        Some("png") => "image/png",
        Some("svg") => "image/svg+xml",
        _ => "application/octet-stream",
    }
}

pub fn serve(dir: &Path, port: u16) -> anyhow::Result<()> {
    let server = tiny_http::Server::http(("0.0.0.0", port)).map_err(|e| anyhow::anyhow!("{e}"))?;
    eprintln!("serving {} on http://localhost:{port}", dir.display());
    for request in server.incoming_requests() {
        let url_path = request.url().split('?').next().unwrap_or("/").trim_start_matches('/').to_string();
        let mut file = dir.join(&url_path);
        let has_extension = Path::new(&url_path).extension().is_some();
        if url_path.contains("..") || (!file.is_file() && has_extension) {
            let _ = request.respond(tiny_http::Response::empty(404));
            continue;
        }
        if !file.is_file() {
            // SPA fallback: a route path has no file
            file = dir.join("index.html");
        }
        let body = std::fs::read(&file).unwrap_or_default();
        let header = tiny_http::Header::from_bytes("Content-Type", content_type(&file)).unwrap();
        let _ = request.respond(tiny_http::Response::from_data(body).with_header(header));
    }
    Ok(())
}
