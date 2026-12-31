//! The fault seam of an operation (feature `test-support`, ruling 46 of plan 4c): `FERROBASE_TEST_OP_FAULT` names one
//! step that fails. The variable is read at each step, never kept in a static: a test sets it on the command of the child.

/// The variable that names the fault.
pub const FAULT_VARIABLE: &str = "FERROBASE_TEST_OP_FAULT";

/// A step that fails on purpose.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpFault {
    /// The plan of step 1 fails.
    Plan,
    /// The build of step 3 fails.
    Build,
    /// The load of the pool of step 4 fails.
    Load,
    /// The memory check finds no free memory.
    Memory,
    /// The backup of step 5 fails.
    Backup,
    /// The migration transaction fails before its commit.
    Migrate,
    /// The publish of step 7 fails (a live operation).
    Publish,
    /// The process aborts inside the migration transaction, after its DDL and before its commit (`kill-in-hold`).
    KillInHold,
    /// The process aborts after the commit of the migration transaction and before the end of the row
    /// (`kill-after-commit`).
    KillAfterCommit,
    /// Inside the work of the hold, the server logs `operation_hold_gate` and waits for one line on the Unix socket
    /// `<data>/test-gate.sock` (`hold-gate`).
    HoldGate,
    /// In step 3, the server logs `operation_build_gate` and waits for one line on the Unix socket `<data>/test-gate.sock`
    /// (`build-gate`); a stop of `serve` cuts the wait.
    BuildGate,
    /// After the hold of a live operation and before the update service loads again, the server logs
    /// `operation_publish_gate` and waits for one line on the Unix socket `<data>/test-gate.sock` (`publish-gate`).
    PublishGate,
    /// A ledger row is added after step 1, so the hold finds another ledger.
    Stale,
    /// A `_packages` row changes its version after step 1, so the hold finds other rows.
    StalePackages,
    /// The swap of a live operation panics after its last replacement (`swap-panic`): the commit and the swap stand, and
    /// the writer answers an error, so the operation ends `done_with_errors`.
    SwapPanic,
    /// The swap of a live operation panics before its first replacement (`swap-panic-early`): the commit stands, and the
    /// old generation still serves.
    SwapPanicEarly,
    /// As `SwapPanicEarly`, for an operation of kind `upgrade` only (`swap-panic-early-upgrade`), so the downgrade that
    /// goes back runs with the same server.
    SwapPanicEarlyUpgrade,
    /// The task of a live operation panics after the hold committed (`panic-after-commit`).
    PanicAfterCommit,
    /// The stop of the database of a start-time operation reports a failure (`stop-fail`), after the hold ended.
    StopFail,
    /// The task of a live operation panics before its steps (`task-panic`).
    TaskPanic,
    /// The record of the operation (step 2) cannot be written (`begin`).
    Begin,
    /// The end of the operation cannot be written (`end`), after the steps ran.
    End,
    /// An operation with no server panics after its build (step 3), when the module tree of the new set is made
    /// (`panic-after-build`).
    PanicAfterBuild,
}

impl OpFault {
    fn parse(text: &str) -> Option<OpFault> {
        Some(match text {
            "plan" => OpFault::Plan,
            "build" => OpFault::Build,
            "load" => OpFault::Load,
            "memory" => OpFault::Memory,
            "backup" => OpFault::Backup,
            "migrate" => OpFault::Migrate,
            "publish" => OpFault::Publish,
            "kill-in-hold" => OpFault::KillInHold,
            "kill-after-commit" => OpFault::KillAfterCommit,
            "hold-gate" => OpFault::HoldGate,
            "build-gate" => OpFault::BuildGate,
            "publish-gate" => OpFault::PublishGate,
            "stale" => OpFault::Stale,
            "stale_packages" => OpFault::StalePackages,
            "swap-panic" => OpFault::SwapPanic,
            "swap-panic-early" => OpFault::SwapPanicEarly,
            "swap-panic-early-upgrade" => OpFault::SwapPanicEarlyUpgrade,
            "panic-after-commit" => OpFault::PanicAfterCommit,
            "stop-fail" => OpFault::StopFail,
            "task-panic" => OpFault::TaskPanic,
            "begin" => OpFault::Begin,
            "end" => OpFault::End,
            "panic-after-build" => OpFault::PanicAfterBuild,
            _ => return None,
        })
    }
}

/// True when the variable names `fault` now.
#[must_use]
pub fn is(fault: OpFault) -> bool {
    std::env::var(FAULT_VARIABLE).ok().as_deref().and_then(OpFault::parse) == Some(fault)
}

/// The faults `kill-in-hold` and `kill-after-commit`: one `error` line `operation_killed`, then the process aborts as a
/// kill would end it (no destructor, no rollback by the process: SQLite recovers at the next open).
pub fn abort_now(place: &str) -> ! {
    tracing::error!(event = "operation_killed", place, "operation_killed: the process aborts (test fault)");
    std::process::abort()
}

/// The file name of the Unix socket of a gate in the data directory.
pub const TEST_GATE: &str = "test-gate.sock";

/// The gate of `hold-gate`, on the writer thread inside the hold: binds the socket `path`, logs `operation_hold_gate`,
/// and blocks until one line comes on one connection.
///
/// # Errors
/// The socket cannot be bound or read.
pub fn hold_gate(path: &std::path::Path) -> std::io::Result<()> {
    use std::io::BufRead as _;
    remove_socket(path)?;
    let listener = std::os::unix::net::UnixListener::bind(path)?;
    tracing::info!(event = "operation_hold_gate", "operation_hold_gate: the hold waits for a line on {}", path.display());
    let (stream, _) = listener.accept()?;
    let mut line = String::new();
    std::io::BufReader::new(stream).read_line(&mut line)?;
    remove_socket(path)
}

/// The gate of `build-gate`, in step 3: binds the socket `path`, logs `operation_build_gate`, and waits until one line
/// comes on one connection. The drop of the future (a stop of `serve`) ends the wait.
///
/// # Errors
/// The socket cannot be bound or read.
pub async fn build_gate(path: &std::path::Path) -> std::io::Result<()> {
    async_gate(path, "operation_build_gate").await
}

/// The gate of `publish-gate`, after the hold: as [`build_gate`], with the line `operation_publish_gate`.
///
/// # Errors
/// The socket cannot be bound or read.
pub async fn publish_gate(path: &std::path::Path) -> std::io::Result<()> {
    async_gate(path, "operation_publish_gate").await
}

/// An async gate: binds the socket `path`, logs `event`, and waits until one line comes on one connection.
async fn async_gate(path: &std::path::Path, event: &'static str) -> std::io::Result<()> {
    use tokio::io::AsyncBufReadExt as _;
    let remove = async || match tokio::fs::remove_file(path).await {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    };
    remove().await?;
    let listener = tokio::net::UnixListener::bind(path)?;
    tracing::info!(event, "{event}: the operation waits for a line on {}", path.display());
    let (stream, _) = listener.accept().await?;
    let mut line = String::new();
    tokio::io::BufReader::new(stream).read_line(&mut line).await?;
    remove().await
}

/// Removes the socket file `path`; a file that is not there is no error.
fn remove_socket(path: &std::path::Path) -> std::io::Result<()> {
    match std::fs::remove_file(path) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}
