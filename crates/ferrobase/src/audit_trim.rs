//! The retention trim of the audit log (design `docs/specs/2026-12-22-audit-core-design.md`, section 6): a core timer
//! that runs each hour. One run deletes the rows older than `audit.keepDays`, then the rows past the newest
//! `audit.maxPerRecord` of each record. Each step is one [`Database::system_write`] that deletes at most
//! [`STEP_ROWS`] rows, so a trim never holds the writer long; the deletes are captured, so each subscriber drops the rows
//! and each row leaves a tombstone. The writer's own trim (`WriterCommand::Trim`) is not captured and is not used.
//!
//! The per-record cap checks only the records that got a row since the run before: a watermark in the order of
//! (`_seq`, rowid) of `audit`, kept in memory by the [`TrimState`] of the instance. It starts before the first row, so
//! the first run after a start checks each record. A record gets more rows only by an insert (with a new `_seq`), and a
//! new `audit.maxPerRecord` needs a restart, so a record behind the watermark is not over the cap.
//!
//! The `Instance` (`serve`, `test-server`, an org of a shard) starts the timer. `ferrobase dev` does not: the audit log of
//! a long dev session grows with no limit.
use std::{
    pin::Pin,
    sync::{
        Arc, Mutex, PoisonError, Weak,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use ferrobase_data::{
    Database, WriteError,
    audit::{TrimCut, TrimStep, Watermark, trim_step},
};
use ferrobase_sync::time::{Every, Timer, TimerError, every};
use tokio::sync::mpsc::UnboundedSender;

use crate::audit_settings::AuditSettings;

/// The period of the trim.
pub const TRIM_PERIOD: Duration = Duration::from_secs(60 * 60);

const DAY_MS: i64 = 24 * 60 * 60 * 1000;

/// The most rows that one step deletes, and the most rows of `audit` that one step of the cap reads.
pub const STEP_ROWS: u32 = 1000;

/// What one run of the trim did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TrimReport {
    /// The time of the run in ms, from the clock of the database.
    pub at: i64,
    /// The rows that each step of the age cut deleted, in order. The last one is below [`STEP_ROWS`].
    pub aged: Vec<usize>,
    /// The rows that each step of the per-record cap deleted, in order.
    pub capped: Vec<usize>,
    /// The records whose rows the cap counted.
    pub examined: usize,
    /// The sequence number of the commit of the last step.
    pub seq: u64,
    /// True when a stop ended the run before its last step.
    pub stopped: bool,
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

/// The state of the trim of one instance: the watermark of the cap, and the stop.
#[derive(Debug, Default)]
pub struct TrimState {
    watermark: Mutex<Watermark>,
    stopped: AtomicBool,
}

impl TrimState {
    /// A state with the watermark before the first row: the first run checks each record.
    #[must_use]
    pub fn new() -> TrimState {
        TrimState::default()
    }

    /// No step starts after this call. A step that runs ends with its write.
    pub fn stop(&self) {
        self.stopped.store(true, Ordering::SeqCst);
    }

    /// The watermark of the cap.
    #[must_use]
    pub fn watermark(&self) -> Watermark {
        *self.watermark.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn is_stopped(&self) -> bool {
        self.stopped.load(Ordering::SeqCst)
    }

    /// One run of the trim on `db`: the age cut in steps until a step deletes fewer than [`STEP_ROWS`] rows, then the
    /// cap in steps until it reaches the last row. Before each step it checks the stop. It blocks on the writer: call it
    /// off the async threads.
    ///
    /// # Errors
    ///
    /// The error of the step that failed (`read_only` while the database is read-only). The steps before it stay
    /// committed, and the watermark keeps the place of the last cap step that ended.
    pub fn trim(&self, db: &Database, settings: AuditSettings) -> Result<TrimReport, WriteError> {
        let at = db.clock().now_ms();
        let before = at.saturating_sub(i64::from(settings.keep_days).saturating_mul(DAY_MS));
        let mut report = TrimReport { at, ..TrimReport::default() };
        loop {
            let Some(step) = self.step(db, TrimCut::Age { before }, &mut report)? else { return Ok(report) };
            report.aged.push(step.deleted);
            if !step.more {
                break;
            }
        }
        loop {
            let after = self.watermark();
            let cut = TrimCut::Cap { after, keep: settings.max_per_record };
            let Some(step) = self.step(db, cut, &mut report)? else { return Ok(report) };
            report.capped.push(step.deleted);
            report.examined += step.examined;
            // Only past the records that the step finished.
            *self.watermark.lock().unwrap_or_else(PoisonError::into_inner) = step.through;
            if !step.more {
                return Ok(report);
            }
            // Each step that asks for more deletes rows or moves the watermark. A step with neither would repeat
            // itself and hold the writer in a loop.
            if step.deleted == 0 && self.watermark() == after {
                tracing::warn!("a step of the audit trim made no progress; the cap goes on at the next run");
                return Ok(report);
            }
        }
    }

    /// One step of `cut`, or none after a stop (`report.stopped`).
    fn step(&self, db: &Database, cut: TrimCut, report: &mut TrimReport) -> Result<Option<TrimStep>, WriteError> {
        if self.is_stopped() {
            report.stopped = true;
            return Ok(None);
        }
        let (seq, step) = db.system_write(Vec::new(), move |tx| trim_step(tx, cut, STEP_ROWS))?;
        report.seq = seq;
        Ok(Some(step))
    }
}

/// The timer of the trim. Its drop stops the timer and each run that is on the way, before its next step.
pub struct AuditTrim {
    state: Arc<TrimState>,
    _every: Every,
}

impl AuditTrim {
    /// The state of the trim (for the tests).
    #[must_use]
    pub fn state(&self) -> Arc<TrimState> {
        self.state.clone()
    }
}

impl Drop for AuditTrim {
    fn drop(&mut self) {
        // A run on a blocking thread holds the database until it ends: it sees the stop before its next step.
        self.state.stop();
    }
}

/// Starts the timer of the trim on `timer`, with a new [`TrimState`]: one run each [`TRIM_PERIOD`], the first one period
/// after the call. It holds the database weakly, and stops when the returned [`AuditTrim`] is dropped. Each run sends
/// its report to `reports` when it is given (the tests wait on it).
///
/// # Errors
///
/// None in practice: the period is not 0.
pub fn start(
    db: &Arc<Database>,
    timer: Arc<dyn Timer>,
    settings: AuditSettings,
    reports: Option<UnboundedSender<AuditTrimReport>>,
) -> Result<AuditTrim, TimerError> {
    let weak: Weak<Database> = Arc::downgrade(db);
    let state = Arc::new(TrimState::new());
    let run_state = state.clone();
    let every = every("audit.trim", timer, TRIM_PERIOD, move || -> Pin<Box<dyn std::future::Future<Output = ()> + Send>> {
        let (weak, reports, state) = (weak.clone(), reports.clone(), run_state.clone());
        Box::pin(async move {
            let Some(db) = weak.upgrade() else { return };
            let outcome = ferrobase_log::spawn_blocking(move || state.trim(&db, settings)).await;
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
    })?;
    Ok(AuditTrim { state, _every: every })
}
