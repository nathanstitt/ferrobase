//! The backup of an org before its park (plan 9-2, ruling 22). Backups stay a feature of each org: its `backup.*` keys
//! come through the plan's `set` and `operator.env`. A parked org writes nothing, so before the idle close the router
//! sends `backup.now` through the shard's `POST /org/control` (rulings 30 and 42) when the org has a
//! `backup.schedule` and its newest set is due again by `CronSpec::next_after`, or it has no set. The call has the
//! long limit of the shard client: the park waits at most [`BACKUP_WAIT`]. A failure keeps the org open; the idle
//! sweep tries again after [`BACKUP_RETRY`].
use std::time::Duration;

use ferrobase_config::CronSpec;
use ferrobase_sync::time::Timer;
use serde_json::{Value, json};

use crate::{
    org_files::OrgFiles,
    settings::RouterSettings,
    store::OrgRow,
    supervise::client::{LONG_LIMIT, ShardClient, ShardRefusal},
};

/// The longest wait of a park for its backup: one constant with the limit of a control op of the shard client.
pub const BACKUP_WAIT: Duration = LONG_LIMIT;

/// The time after a failed backup before the next try (prep R-6).
pub const BACKUP_RETRY: Duration = Duration::from_secs(30 * 60);

/// The key of the schedule of the backups of an org.
const SCHEDULE_KEY: &str = "backup.schedule";

/// An error of the backup before a park. No variant holds a value of a source.
#[derive(Debug, thiserror::Error)]
pub enum BackupError {
    /// The org files cannot be read.
    #[error("the org files cannot be read: {0}")]
    OrgFiles(String),
    /// `backup.schedule` is not a cron text.
    #[error("backup.schedule is not a cron text: {0}")]
    Schedule(String),
    /// A control op failed.
    #[error("the control op {op} failed: {code}")]
    Control {
        /// The op.
        op: &'static str,
        /// The code of the shard, or `unreachable`.
        code: String,
    },
}

/// What the backup before a park did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BeforeClose {
    /// The org has no `backup.schedule`: backups are off.
    Off,
    /// The newest set is not due again.
    NotDue,
    /// `backup.now` ran.
    Done,
}

/// The schedule of `row` from its `set` and its `operator.env`, the sources of its open; `None` when it has none.
///
/// # Errors
///
/// [`BackupError::OrgFiles`].
pub fn schedule_of(row: &OrgRow, settings: &RouterSettings) -> Result<Option<String>, BackupError> {
    let Some(plan) = settings.plans.get(&row.plan) else {
        return Err(BackupError::OrgFiles(format!("router.toml has no plan {}", row.plan)));
    };
    let contents = OrgFiles::contents(row, plan, settings).map_err(|error| BackupError::OrgFiles(error.to_string()))?;
    let name = ferrobase_config::Registry::env_name(SCHEDULE_KEY);
    let from_env = contents.env.lines().filter_map(|line| line.split_once('=')).find(|(one, _)| *one == name).map(|(_, value)| value);
    // The order of the core: `set` before the env file (`ferrobase-config/src/layers.rs` `Layers::raw`).
    let value = contents.set.get(SCHEDULE_KEY).map(String::as_str).or(from_env).map(str::trim).filter(|value| !value.is_empty());
    Ok(value.map(str::to_string))
}

/// The backup of the open org `slug` before its park, with the schedule `schedule` at the clock time `now_ms`: the
/// newest set of `backup.list`, and `backup.now` when it is due again or there is no set. The whole of it waits at
/// most [`BACKUP_WAIT`] on `timer` (M3).
///
/// # Errors
///
/// A [`BackupError`]: the org stays open.
pub async fn before_close(
    client: &ShardClient,
    slug: &str,
    schedule: Option<&str>,
    now_ms: i64,
    timer: &dyn Timer,
) -> Result<BeforeClose, BackupError> {
    tokio::select! {
        done = backup_if_due(client, slug, schedule, now_ms) => done,
        () = timer.sleep(BACKUP_WAIT) => Err(BackupError::Control { op: "backup", code: "timed_out".to_string() }),
    }
}

/// [`before_close`] with no bound of its own.
async fn backup_if_due(client: &ShardClient, slug: &str, schedule: Option<&str>, now_ms: i64) -> Result<BeforeClose, BackupError> {
    let Some(schedule) = schedule else { return Ok(BeforeClose::Off) };
    let spec = CronSpec::parse(schedule).map_err(|error| BackupError::Schedule(error.to_string()))?;
    let list = call(client, slug, "backup.list").await?;
    let newest =
        list.get("sets").and_then(Value::as_array).into_iter().flatten().filter_map(|set| set.get("at").and_then(Value::as_i64)).max();
    let due = newest.is_none_or(|at| spec.next_after(at).is_some_and(|next| next <= now_ms));
    if !due {
        return Ok(BeforeClose::NotDue);
    }
    call(client, slug, "backup.now").await?;
    Ok(BeforeClose::Done)
}

/// The control op `op` of `slug` (with no args) through the shard, and its result.
async fn call(client: &ShardClient, slug: &str, op: &'static str) -> Result<Value, BackupError> {
    let answer = client.control(slug, op, json!({})).await.map_err(|error| failed(op, &error))?;
    answer.result().map_err(|code| BackupError::Control { op, code })
}

/// The error of the control op `op`.
fn failed(op: &'static str, error: &ShardRefusal) -> BackupError {
    let code = match error {
        ShardRefusal::TimedOut(_) => "timed_out".to_string(),
        other => other.code().unwrap_or("unreachable").to_string(),
    };
    BackupError::Control { op, code }
}
