//! `ferrobase-router serve --root <dir>` (plan 9-2): the start of the router. This part reads and checks the settings
//! and the root, opens the store, and serves the admin socket until SIGTERM or SIGINT. The later tasks add the
//! shards, the front and the hooks of the admin ops.
use std::{io::Write as _, path::Path, sync::Arc};

use ferrobase_sync::time::SystemTimer;
use serde_json::json;
use tokio::signal::unix::{SignalKind, signal};

use crate::{
    admin::{self, ADMIN_SOCKET, Admin, NoHooks},
    privileged::{PrivError, Privileged},
    root::{Root, RootError},
    settings::{HostSystem, RouterSettings, SettingsError},
    store::{Store, StoreError},
};

/// A start error of the router.
#[derive(Debug, thiserror::Error)]
pub enum ServeError {
    /// `router.toml` or the uid checks.
    #[error(transparent)]
    Settings(#[from] SettingsError),
    /// The root directory.
    #[error(transparent)]
    Root(#[from] RootError),
    /// The control store.
    #[error(transparent)]
    Store(#[from] StoreError),
    /// The privileged steps: the root helper (ruling 37) or the root of `Direct` mode.
    #[error(transparent)]
    Privileged(#[from] PrivError),
    /// The admin socket or a signal handler.
    #[error("{0}")]
    Io(#[from] std::io::Error),
}

/// Runs the router of `root` until SIGTERM or SIGINT. After the bind of the admin socket it writes one line to stdout:
/// `{"event":"ready","adminSocket":"<path>"}`. At the stop it removes the socket file.
///
/// # Errors
///
/// A [`ServeError`] of the start.
pub async fn run(root: &Path) -> Result<(), ServeError> {
    let settings = RouterSettings::load(root)?;
    let mode = settings.check_uids(&HostSystem)?;
    let root = Root::check(root, mode)?;
    // The privileged steps (ruling 41): in `Helper` mode the start stops when the helper does not answer as root or its
    // `Hello` names another value (ruling 37). Task 4 gives it to the shards.
    let _privileged = Privileged::start(mode, &settings, Arc::new(SystemTimer)).await?;
    let store = Store::open(&root)?;
    let admin = Admin::start(store, &settings, Arc::new(NoHooks), Arc::new(SystemTimer)).await?;
    for slug in admin.resume_purges() {
        tracing::warn!(slug = %slug, "the purge of this org was cut by a restart; it goes on");
    }
    let mut terminate = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    let listener = admin::bind(&root)?;
    let socket = root.path().join(ADMIN_SOCKET);
    let ready = json!({ "event": "ready", "adminSocket": socket.to_string_lossy() });
    let mut stdout = std::io::stdout().lock();
    writeln!(stdout, "{ready}")?;
    stdout.flush()?;
    drop(stdout);
    tokio::select! {
        () = admin::serve(listener, Arc::new(admin)) => {}
        _ = terminate.recv() => {}
        _ = interrupt.recv() => {}
    }
    std::fs::remove_file(&socket)?;
    Ok(())
}
