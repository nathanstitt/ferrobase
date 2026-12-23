//! The retention trim of the audit log (design `docs/specs/2026-12-22-audit-core-design.md`, section 6): a core timer
//! that runs each hour. One run deletes the rows older than `audit.keepDays`, then the rows past the newest
//! `audit.maxPerRecord` of each record. Each step is one [`Database::system_write`] that deletes at most
//! [`STEP_ROWS`] rows, so a trim never holds the writer long; the deletes are captured, so each subscriber drops the rows
//! and each row leaves a tombstone. The writer's own trim (`WriterCommand::Trim`) is not captured and is not used.
use std::{
    pin::Pin,
    sync::{Arc, Weak},
    time::Duration,
};

use ferrobase_data::{
    Database, WriteError,
    audit::{TrimCut, trim_step},
};
use ferrobase_sync::time::{Every, Timer, TimerError, every};
use tokio::sync::mpsc::UnboundedSender;

use crate::audit_settings::AuditSettings;

/// The period of the trim.
pub const TRIM_PERIOD: Duration = Duration::from_secs(60 * 60);

const DAY_MS: i64 = 24 * 60 * 60 * 1000;

/// The most rows that one step deletes.
pub const STEP_ROWS: u32 = 1000;

/// What one run of the trim did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TrimReport {
    /// The time of the run in ms, from the clock of the database.
    pub at: i64,
    /// The rows that each step of the age cut deleted, in order. The last one is below [`STEP_ROWS`].
    pub aged: Vec<usize>,
    /// The rows that each step of the per-record cap deleted, in order. The last one is below [`STEP_ROWS`].
    pub capped: Vec<usize>,
    /// The sequence number of the commit of the last step.
    pub seq: u64,
}

/// One run of the timer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuditTrimReport {
    /// The trim ran.
    Trimmed(TrimReport),
    /// The database is read-only: the run wrote nothing, and the timer runs again at its next period.
    ReadOnly,
    /// A run failed; the log has the detail, and the timer runs again at its next period.
    Failed {
        /// The error code.
        code: &'static str,
    },
}

/// One run of the trim on `db`: the age cut, then the per-record cap, each in steps until a step deletes fewer than
/// [`STEP_ROWS`] rows. It blocks on the writer: call it off the async threads.
///
/// # Errors
///
/// The error of the step that failed (`read_only` while the database is read-only). The steps before it stay committed.
pub fn trim(db: &Database, settings: AuditSettings) -> Result<TrimReport, WriteError> {
    let at = db.clock().now_ms();
    let before = at.saturating_sub(i64::from(settings.keep_days).saturating_mul(DAY_MS));
    let mut seq = 0;
    let aged = steps(db, TrimCut::Age { before }, &mut seq)?;
    let capped = steps(db, TrimCut::PerRecord { keep: settings.max_per_record }, &mut seq)?;
    Ok(TrimReport { at, aged, capped, seq })
}

/// The steps of `cut`, until a step deletes fewer than [`STEP_ROWS`] rows: the count of each. `seq` gets the commit of
/// each step.
fn steps(db: &Database, cut: TrimCut, seq: &mut u64) -> Result<Vec<usize>, WriteError> {
    let full = usize::try_from(STEP_ROWS).unwrap_or(usize::MAX);
    let mut counts = Vec::new();
    loop {
        let (commit, deleted) = db.system_write(Vec::new(), move |tx| trim_step(tx, cut, STEP_ROWS))?;
        *seq = commit;
        counts.push(deleted);
        if deleted < full {
            return Ok(counts);
        }
    }
}

/// Starts the timer of the trim on `timer`: one run each [`TRIM_PERIOD`], the first one period after the call. It holds
/// the database weakly, and stops when the returned [`Every`] is dropped. Each run sends its report to `reports` when it
/// is given (the tests wait on it).
///
/// # Errors
///
/// None in practice: the period is not 0.
pub fn start(
    db: &Arc<Database>,
    timer: Arc<dyn Timer>,
    settings: AuditSettings,
    reports: Option<UnboundedSender<AuditTrimReport>>,
) -> Result<Every, TimerError> {
    let weak: Weak<Database> = Arc::downgrade(db);
    every("audit.trim", timer, TRIM_PERIOD, move || -> Pin<Box<dyn std::future::Future<Output = ()> + Send>> {
        let (weak, reports) = (weak.clone(), reports.clone());
        Box::pin(async move {
            let Some(db) = weak.upgrade() else { return };
            let outcome = ferrobase_log::spawn_blocking(move || trim(&db, settings)).await;
            let report = match outcome {
                Ok(Ok(report)) => AuditTrimReport::Trimmed(report),
                // The read-only mode refuses each write while it lasts: no fault, so no warning each period.
                Ok(Err(WriteError::ReadOnly)) => {
                    tracing::debug!("the trim of the audit log did not write: the app is read-only; it runs again at its next period");
                    AuditTrimReport::ReadOnly
                }
                Ok(Err(error)) => {
                    tracing::warn!(code = error.code(), %error, "the trim of the audit log failed; it runs again at its next period");
                    AuditTrimReport::Failed { code: error.code() }
                }
                Err(error) => {
                    tracing::error!(%error, "the trim of the audit log did not end");
                    AuditTrimReport::Failed { code: "storage" }
                }
            };
            if let Some(reports) = reports {
                // No receiver is no error: the reports are for the tests.
                let _ = reports.send(report);
            }
        })
    })
}
