//! A `serve` in the test process (`ferrobase::serve_until`), for the tests that run more than one app in one process or
//! that give a start its engine counts (plan 9-0).
use std::{path::Path, sync::Arc};

use super::PUBLIC_URL;

/// The command of a convert worker in a test: the binary `ferrobase` (the test binary is no worker).
pub fn convert_worker() -> ferrobase_convert::service::WorkerCommand {
    ferrobase_convert::service::WorkerCommand {
        program: env!("CARGO_BIN_EXE_ferrobase").into(),
        args: vec![std::ffi::OsString::from("convert-worker")],
    }
}

/// A convert service with the default settings and the worker [`convert_worker`], for the embedding of a supervised
/// instance that a test opens with no shard.
pub fn convert_service() -> Arc<ferrobase_convert::service::Convert> {
    Arc::new(ferrobase_convert::service::Convert::new(ferrobase_convert::service::ConvertSettings::default(), convert_worker()))
}

/// The layers of an org of a shard (plan 9-1, ruling 7): the public URL [`PUBLIC_URL`] in `set`, and the env file
/// `<dir>/supervisor.env` (mode 0600) with the lines `env`. `dir` must be a private directory outside the app.
pub fn org_layers(dir: &Path, env: &str) -> ferrobase::shard_settings::OrgLayers {
    use std::os::unix::fs::PermissionsExt as _;
    let file = dir.join("supervisor.env");
    std::fs::write(&file, env).unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
    let set = [("http.publicUrl".to_string(), PUBLIC_URL.to_string())].into_iter().collect();
    ferrobase::shard_settings::OrgLayers::new(set, file)
}

/// A prebuilt directory of `app` for an org with no operator package and no settings that change the set: the output of
/// `ferrobase build --data` on a new data directory (an org of a shard never builds, and opens only a build of its own
/// set, plan 9-1 ruling 2b). Orgs with that set share it.
pub fn prebuilt_of(app: &Path) -> tempfile::TempDir {
    let (out, data) = (super::private_dir(), super::private_dir());
    let (app_text, data_text, out_text) = (app.to_str().unwrap(), data.path().to_str().unwrap(), out.path().to_str().unwrap());
    let mut build = super::ferrobase(&["build", "--app", app_text, "--data", data_text, "--out", out_text]);
    let output = super::guarded_output(&mut build);
    assert!(output.status.success(), "the build of {}: {}", app.display(), String::from_utf8_lossy(&output.stderr));
    out
}

/// The log of the process of a test binary that runs orgs: the dispatch of these routes is the global subscriber, set at
/// the first call, as in a shard. Each org registers its own delivery in them.
pub fn process_log_routes() -> &'static ferrobase_log::LogRoutes {
    static ROUTES: std::sync::OnceLock<ferrobase_log::LogRoutes> = std::sync::OnceLock::new();
    ROUTES.get_or_init(|| {
        ferrobase_testlog::keep_call_sites_open();
        let routes = ferrobase_log::LogRoutes::new(false);
        tracing::dispatcher::set_global_default(routes.dispatch().clone()).expect("the global subscriber");
        routes
    })
}

/// The backup settings with the default directory of `data` (`Settings::default` has no data directory to resolve).
pub fn backup_in(data: &Path) -> ferrobase::backup_settings::BackupSettings {
    ferrobase::backup_settings::BackupSettings {
        target: ferrobase::backup_settings::BackupTargetChoice::Local {
            dir: ferrobase::backup_settings::BackupSettings::default_dir(data),
        },
        ..Default::default()
    }
}

/// A `serve_until` in this process with the engine counts `counts`: the pools of the start count there, and their
/// `full()` stops the server. It gives the task of the server, the receiver of the URL of its ready line, and the sender
/// of its stop.
pub fn serve_counted(
    app: &Path,
    data: &Path,
    counts: &Arc<ferrobase_js::EngineCounts>,
) -> (tokio::task::JoinHandle<anyhow::Result<()>>, tokio::sync::oneshot::Receiver<String>, tokio::sync::oneshot::Sender<()>) {
    let (sent, url) = tokio::sync::oneshot::channel::<String>();
    let (stop_sender, stop_receiver) = tokio::sync::oneshot::channel::<()>();
    let (app_dir, data_dir, counts) = (app.to_path_buf(), data.to_path_buf(), counts.clone());
    let server = ferrobase_log::spawn(async move {
        let flags = vec![("http.publicUrl".to_string(), PUBLIC_URL.to_string())];
        let settings = ferrobase::Settings {
            auth: ferrobase::AuthStart { flags, ..Default::default() },
            backup: backup_in(&data_dir),
            ..ferrobase::Settings::default()
        };
        let serve = ferrobase::Serve {
            app_dir: &app_dir,
            data: &data_dir,
            port: 0,
            source_maps: false,
            prebuilt: None,
            settings,
            auth: ferrobase::AuthServe::product(),
            engine_counts: counts,
        };
        let ends = ferrobase::Ends {
            stop: async move {
                let _ = stop_receiver.await;
                "SIGTERM"
            },
            ready: Box::new(move |line: &serde_json::Value| {
                let _ = sent.send(line["url"].as_str().unwrap_or_default().to_string());
                Ok(())
            }),
        };
        ferrobase::serve_until(serve, ends).await
    });
    (server, url, stop_sender)
}

/// The port of the URL of a ready line.
pub fn port_of(url: &str) -> u16 {
    url.rsplit(':').next().unwrap().parse().unwrap()
}
