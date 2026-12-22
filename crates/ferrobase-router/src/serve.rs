//! `ferrobase-router serve --root <dir>` (plan 9-2): the start of the router. This part reads and checks the settings
//! and the root, takes the lock of the root, reaps leftover shards, opens the store, and serves the admin socket until
//! SIGTERM or SIGINT; then it stops each shard. The later tasks add the front and the hooks of the admin ops.
use std::{io::Write as _, path::Path, sync::Arc};

use ferrobase_sync::time::{SystemTimer, Timer};
use serde_json::json;
use tokio::signal::unix::{SignalKind, signal};

use crate::{
    admin::{self, ADMIN_SOCKET, Admin, NoHooks},
    lock::{LockError, RootLock},
    privileged::{PrivError, Privileged},
    root::{Root, RootError},
    settings::{HostSystem, RouterSettings, SettingsError},
    store::{Store, StoreError},
    supervise::{STOP_GRACE, Shards, SuperviseError},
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
    /// The lock of the root: another router runs on it.
    #[error(transparent)]
    Lock(#[from] LockError),
    /// The control store.
    #[error(transparent)]
    Store(#[from] StoreError),
    /// The privileged steps: the root helper (ruling 37) or the root of `Direct` mode.
    #[error(transparent)]
    Privileged(#[from] PrivError),
    /// The start checks of the shards (the cgroup settings).
    #[error(transparent)]
    Shards(#[from] SuperviseError),
    /// The admin socket or a signal handler.
    #[error("{0}")]
    Io(#[from] std::io::Error),
}

/// Runs the router of `root` until SIGTERM or SIGINT. The order of the start (checklist 7): the lock of the root, then
/// the reap of leftover shards (in `Helper` mode the helper runs it before it answers `Hello`), then the bind of the
/// admin socket and the first accept. After the bind it writes one line to stdout:
/// `{"event":"ready","adminSocket":"<path>","reaped":[<pid>…]}`. At the stop it stops each shard, removes the socket
/// file, and unlocks the root.
///
/// # Errors
///
/// A [`ServeError`] of the start.
pub async fn run(root: &Path) -> Result<(), ServeError> {
    let settings = RouterSettings::load(root)?;
    let mode = settings.check_uids(&HostSystem)?;
    let root = Root::check(root, mode)?;
    // Before the reap and before the bind, which removes the socket of an earlier router.
    let lock = RootLock::take(&root)?;
    let timer: Arc<dyn Timer> = Arc::new(SystemTimer);
    // The privileged steps (ruling 41): in `Helper` mode the start stops when the helper does not answer as root or its
    // `Hello` names another value (ruling 37).
    let privileged = Arc::new(Privileged::start(mode, &settings, Arc::clone(&timer)).await?);
    let reaped = privileged.reap().await?;
    for pid in &reaped {
        tracing::warn!(pid, "the start killed a leftover shard of an earlier router");
    }
    let shards = Shards::new(&settings, Arc::clone(&privileged), Arc::clone(&timer))?;
    let store = Store::open(&root)?;
    let admin = Admin::start(store, &settings, Arc::new(NoHooks), Arc::clone(&timer)).await?;
    for slug in admin.resume_purges() {
        tracing::warn!(slug = %slug, "the purge of this org was cut by a restart; it goes on");
    }
    let mut terminate = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    let listener = admin::bind(&root)?;
    let socket = root.path().join(ADMIN_SOCKET);
    let ready = json!({ "event": "ready", "adminSocket": socket.to_string_lossy(), "reaped": reaped });
    let mut stdout = std::io::stdout().lock();
    writeln!(stdout, "{ready}")?;
    stdout.flush()?;
    drop(stdout);
    tokio::select! {
        () = admin::serve(listener, Arc::new(admin)) => {}
        _ = terminate.recv() => {}
        _ = interrupt.recv() => {}
    }
    shards.stop_all(STOP_GRACE).await;
    std::fs::remove_file(&socket)?;
    drop(lock);
    Ok(())
}
