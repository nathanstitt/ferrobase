//! The automatic upgrades of operator packages (lane D, G15): [`mod@attempt`] is the work of one window, and [`start`]
//! runs one attempt in each window of `upgrades.*`. Only `serve` of an app source starts it; each other server with
//! `upgrades.auto = on` writes one line (`warn_not_here`).
use std::sync::Arc;

use ferrobase_data::operator_upgrades::window_key;
use tokio::sync::watch;
use tokio::task::JoinHandle;

use crate::upgrade_settings::{UpgradeSettings, WindowAt};
use attempt::{AttemptContext, UpgradeOps, attempt};

pub mod attempt;
pub(crate) mod ops;

/// What one attempt needs.
pub(crate) struct Runner {
    pub(crate) ctx: AttemptContext,
    pub(crate) ops: Arc<dyn UpgradeOps>,
}

/// The scheduler of the automatic upgrades: one task, which its drop aborts.
pub struct Scheduler {
    task: JoinHandle<()>,
    sleeping: watch::Receiver<Option<i64>>,
    #[cfg_attr(not(feature = "test-support"), expect(dead_code, reason = "only the test route starts an attempt"))]
    runner: Arc<Runner>,
}

impl Scheduler {
    /// The time that the scheduler waits for, in milliseconds since the Unix epoch; `None` while it runs an attempt and
    /// while `upgrades.auto` is off.
    #[must_use]
    pub fn sleeping(&self) -> watch::Receiver<Option<i64>> {
        self.sleeping.clone()
    }

    /// The runner, for the test route: it does not keep the database open.
    #[cfg(feature = "test-support")]
    pub(crate) fn runner(&self) -> std::sync::Weak<Runner> {
        Arc::downgrade(&self.runner)
    }

    /// Aborts the task and waits for its end, so that no new attempt starts. A step of an operation that the attempt
    /// spawned goes on; an attempt that is cut leaves its rows for the next start ([`attempt::mark_at_start`]).
    pub(crate) async fn end(mut self) {
        self.task.abort();
        // The task ends with the abort, so there is no result to read.
        let _ = (&mut self.task).await;
    }
}

impl Drop for Scheduler {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Starts the scheduler on the clock of `ctx`. It follows the changes of `settings`.
#[must_use]
pub fn start(ctx: AttemptContext, ops: Arc<dyn UpgradeOps>, settings: watch::Receiver<(u64, UpgradeSettings)>) -> Scheduler {
    let runner = Arc::new(Runner { ctx, ops });
    let (sent, sleeping) = watch::channel(None);
    let task = ferrobase_log::spawn(schedule(Arc::clone(&runner), settings, sent));
    Scheduler { task, sleeping, runner }
}

/// The line of a server that runs no scheduler while `upgrades.auto` is on.
pub(crate) fn warn_not_here(settings: &UpgradeSettings, reason: &str) {
    if settings.auto {
        tracing::warn!(
            event = "auto_upgrades_not_here",
            reason,
            "auto_upgrades_not_here: the setting upgrades.auto is on, and this server runs no automatic upgrade ({reason})"
        );
    }
}

/// Runs one attempt in each window, until the sender of the settings goes.
async fn schedule(runner: Arc<Runner>, mut settings: watch::Receiver<(u64, UpgradeSettings)>, sleeping: watch::Sender<Option<i64>>) {
    let clock = Arc::clone(&runner.ctx.clock);
    // The window that this task is done with, also when its claim failed: a fault of the record is not tried in a loop.
    let mut used = None;
    loop {
        let current = settings.borrow_and_update().1.clone();
        if !current.auto {
            sleeping.send_replace(None);
            if settings.changed().await.is_err() {
                return;
            }
            continue;
        }
        let next = match current.window_at(clock.now_ms()) {
            WindowAt::Before { start_ms } => start_ms,
            WindowAt::Inside { start_ms, end_ms } => {
                if used != Some(start_ms) && !has_row(&runner, start_ms).await {
                    sleeping.send_replace(None);
                    attempt(&runner.ctx, runner.ops.as_ref(), (start_ms, end_ms)).await;
                    used = Some(start_ms);
                    // The attempt takes time: the settings and the clock are read again.
                    continue;
                }
                match current.window_at(end_ms) {
                    WindowAt::Before { start_ms } => start_ms,
                    WindowAt::Inside { .. } => end_ms,
                }
            }
        };
        sleeping.send_replace(Some(next));
        tokio::select! {
            () = clock.sleep_until(next) => {}
            changed = settings.changed() => {
                if changed.is_err() {
                    return;
                }
            }
        }
    }
}

/// True when the window that starts at `start_ms` is not to be run: it has its row, or the record cannot be read (one
/// `error` line; the next window reads it again).
async fn has_row(runner: &Arc<Runner>, start_ms: i64) -> bool {
    let database = Arc::clone(&runner.ctx.database);
    let read = ferrobase_log::spawn_blocking(move || database.upgrade_set(&window_key(start_ms))).await;
    let error = match read {
        Ok(Ok(row)) => return row.is_some(),
        Ok(Err(error)) => error.to_string(),
        Err(error) => error.to_string(),
    };
    tracing::error!(event = "auto_upgrade_read_failed", %error, "auto_upgrade_read_failed: the upgrade does not run");
    true
}
