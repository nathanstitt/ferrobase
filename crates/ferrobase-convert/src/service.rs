//! The convert service: it starts one worker process for each conversion and gives its answer to the caller. The
//! service holds a fixed number of places (`convert.workers`); a call that gets no place within `convert.waitMs` is
//! `server_busy`. The worker gets an empty environment, a private temp directory, its limits on the command line, and
//! a wall time: at `convert.timeoutMs` the service kills it. Each failure of the worker is `convert_failed`, with a log
//! line that has the cause and the exit status (ruling 12).
use crate::frame::{FrameError, MAX_HEADER_BYTES, MAX_INPUT_BYTES, MAX_OUTPUT_BYTES, read_frame_async, write_frame_async};
use crate::model_depth::{MAX_MODEL_DEPTH, depth_within};
use crate::request::{Answer, Degradation, ModelFormat, Op, Request, WorkerError};
use std::ffi::OsString;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;
use tokio::process::{ChildStdin, ChildStdout};
use tokio::sync::Semaphore;

/// The five settings of spec 19.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConvertSettings {
    /// The number of workers that can run at the same time (`convert.workers`).
    pub workers: usize,
    /// How long a call waits for a place (`convert.waitMs`).
    pub wait: Duration,
    /// The address-space limit of a worker, in MiB (`convert.memoryMb`).
    pub memory_mb: u64,
    /// The CPU-time limit of a worker, in milliseconds (`convert.cpuMs`).
    pub cpu_ms: u64,
    /// The wall time of a worker; at its end the service kills the worker (`convert.timeoutMs`).
    pub timeout: Duration,
}

impl Default for ConvertSettings {
    fn default() -> ConvertSettings {
        ConvertSettings { workers: 2, wait: Duration::from_secs(30), memory_mb: 1024, cpu_ms: 60_000, timeout: Duration::from_secs(120) }
    }
}

/// How to start a worker: the program and the arguments before the limits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkerCommand {
    /// The program to start.
    pub program: PathBuf,
    /// The arguments before `--memory-mb` and `--cpu-ms`.
    pub args: Vec<OsString>,
}

impl WorkerCommand {
    /// The worker of the running binary: `current_exe() convert-worker`.
    ///
    /// # Errors
    /// When the path of the running binary is not known.
    pub fn current_binary() -> std::io::Result<WorkerCommand> {
        Ok(WorkerCommand { program: std::env::current_exe()?, args: vec![OsString::from(crate::worker::WORKER_ARG)] })
    }
}

/// The output of a conversion to a file format.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Converted {
    /// The bytes of the output file.
    pub bytes: Vec<u8>,
    /// The parts of the document that the output does not keep.
    pub warnings: Vec<Degradation>,
}

/// The model of a document that `read` gives.
#[derive(Debug, Clone, PartialEq)]
pub struct ConvertedModel {
    /// The model, as JSON.
    pub model: serde_json::Value,
    /// The parts of the document that the model does not keep.
    pub warnings: Vec<Degradation>,
}

/// The text of a document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConvertedText {
    /// The text.
    pub text: String,
    /// The parts of the document that the text does not keep.
    pub warnings: Vec<Degradation>,
}

/// The failure of a call, as the caller sees it.
#[derive(Debug, thiserror::Error)]
pub enum ConvertError {
    /// The conversion failed. The log has the cause.
    #[error("the conversion failed")]
    Failed,
    /// The converter does not support the format or the pair of formats. The text is always
    /// [`UNSUPPORTED_MESSAGE`]: the worker's own text goes only to the log.
    #[error("unsupported format: {0}")]
    UnsupportedFormat(String),
    /// No place was free within the wait.
    #[error("the server is busy")]
    Busy,
    /// The input is over `MAX_INPUT_BYTES`.
    #[error("the input is over the limit of {MAX_INPUT_BYTES} bytes")]
    TooLarge,
}

impl ConvertError {
    /// The error code of the API (spec 18.2).
    pub fn code(&self) -> &'static str {
        match self {
            ConvertError::Failed | ConvertError::TooLarge => "convert_failed",
            ConvertError::UnsupportedFormat(_) => "unsupported_format",
            ConvertError::Busy => "server_busy",
        }
    }
}

/// Why a call failed, in more detail than [`ConvertError`]. The log line has it, and the tests read it.
#[derive(Debug, thiserror::Error)]
pub enum Cause {
    /// No place was free within the wait.
    #[error("no place was free within the wait")]
    Busy,
    /// The input is over `MAX_INPUT_BYTES`.
    #[error("the input is over the limit")]
    TooLarge,
    /// The worker reported an unsupported format. The text is the bounded, escaped form of the worker's text.
    #[error("unsupported format: {0}")]
    Unsupported(String),
    /// The worker reported a failure. The text is the bounded, escaped form of the worker's text.
    #[error("the worker reported a failure: {0}")]
    Worker(String),
    /// The request was not made, or the worker did not start.
    #[error("the worker did not start: {0}")]
    Start(std::io::Error),
    /// A frame of the answer was refused: too long, cut, or a pipe error. An exit with no answer is `Closed`.
    #[error("the answer frame was refused: {0}")]
    Frame(FrameError),
    /// The answer header is not the JSON of an [`Answer`].
    #[error("the answer header is not valid")]
    BadHeader,
    /// The fields of the answer header contradict each other.
    #[error("the answer header is not consistent")]
    Inconsistent,
    /// The data of the answer is not what the operation gives (JSON for `read`, UTF-8 for `text`).
    #[error("the answer data is not valid")]
    BadData,
    /// The model of the answer is nested deeper than `MAX_MODEL_DEPTH`.
    #[error("the model of the answer is nested deeper than {MAX_MODEL_DEPTH} levels")]
    TooDeep,
    /// The worker did not answer within the wall time and was killed.
    #[error("the worker was killed at the wall time")]
    Timeout,
    /// The worker answered, but did not exit with code 0.
    #[error("the worker answered, then ended with {0}")]
    Exit(String),
    /// The task of the call ended with no result.
    #[error("the conversion task ended with no result")]
    Lost,
}

impl From<Cause> for ConvertError {
    fn from(cause: Cause) -> ConvertError {
        match cause {
            Cause::Busy => ConvertError::Busy,
            Cause::TooLarge => ConvertError::TooLarge,
            Cause::Unsupported(_) => ConvertError::UnsupportedFormat(UNSUPPORTED_MESSAGE.to_string()),
            _ => ConvertError::Failed,
        }
    }
}

/// The data of a good answer.
struct Reply {
    data: Vec<u8>,
    warnings: Vec<Degradation>,
}

/// The convert service. It is a field of the app object; its places are a field of it (no process-wide state).
pub struct Convert {
    settings: ConvertSettings,
    command: Arc<WorkerCommand>,
    places: Arc<Semaphore>,
    probes: Probes,
}

impl Convert {
    /// A service with `settings.workers` places.
    pub fn new(settings: ConvertSettings, command: WorkerCommand) -> Convert {
        // `Semaphore::new` panics over `MAX_PERMITS`; no machine runs that many workers.
        let places = Arc::new(Semaphore::new(settings.workers.min(Semaphore::MAX_PERMITS)));
        Convert { settings, command: Arc::new(command), places, probes: Probes::default() }
    }

    /// The settings that the service was made with.
    pub fn settings(&self) -> ConvertSettings {
        self.settings
    }

    /// Convert `bytes` from the format `from` to the format `to`.
    ///
    /// # Errors
    /// See [`ConvertError`].
    pub async fn file(&self, bytes: Vec<u8>, from: &str, to: &str) -> Result<Converted, ConvertError> {
        let op = Op::File { from: from.to_string(), to: to.to_string() };
        let reply = self.call(op, vec![bytes]).await?;
        Ok(Converted { bytes: reply.data, warnings: reply.warnings })
    }

    /// Read `bytes` into the model of `format`.
    ///
    /// # Errors
    /// See [`ConvertError`].
    pub async fn read(&self, bytes: Vec<u8>, format: ModelFormat) -> Result<ConvertedModel, ConvertError> {
        let reply = self.call(Op::Read { format }, vec![bytes]).await?;
        let model = answer_model(&reply.data).map_err(|cause| failed_after_answer(&cause))?;
        Ok(ConvertedModel { model, warnings: reply.warnings })
    }

    /// Write `model` into a file of `format`, into `source` when it is given. The request has the model in its first
    /// data frame and the source in a second one.
    ///
    /// # Errors
    /// See [`ConvertError`].
    pub async fn write(&self, model: &serde_json::Value, format: ModelFormat, source: Option<Vec<u8>>) -> Result<Converted, ConvertError> {
        let source_bytes = source.as_ref().map_or(0, Vec::len);
        // The model and the source share the input limit, so the model is written into what the source leaves.
        let room = u64::try_from(source_bytes).ok().and_then(|bytes| MAX_INPUT_BYTES.checked_sub(bytes)).ok_or(ConvertError::TooLarge)?;
        let model = model_text(model, room)?;
        let op = Op::Write { format, has_source: source.is_some() };
        let mut data = vec![model];
        data.extend(source);
        let reply = self.call(op, data).await?;
        Ok(Converted { bytes: reply.data, warnings: reply.warnings })
    }

    /// The text of `bytes`, a file of `format`.
    ///
    /// # Errors
    /// See [`ConvertError`].
    pub async fn text(&self, bytes: Vec<u8>, format: &str) -> Result<ConvertedText, ConvertError> {
        let reply = self.call(Op::Text { format: format.to_string() }, vec![bytes]).await?;
        let text = String::from_utf8(reply.data).map_err(|_| failed_after_answer(&Cause::BadData))?;
        Ok(ConvertedText { text, warnings: reply.warnings })
    }

    async fn call(&self, op: Op, data: Vec<Vec<u8>>) -> Result<Reply, ConvertError> {
        self.run(op, data).await.map_err(ConvertError::from)
    }

    /// The one path of each call: the size check, the place, then the worker in a task of its own. The task holds the
    /// place until the worker has exited, also when the caller stops waiting.
    async fn run(&self, op: Op, data: Vec<Vec<u8>>) -> Result<Reply, Cause> {
        // The limit holds for all the data frames of a request together (the model and the source of `write`).
        let total = data.iter().try_fold(0u64, |total, frame| u64::try_from(frame.len()).ok().and_then(|length| total.checked_add(length)));
        if total.is_none_or(|total| total > MAX_INPUT_BYTES) {
            return Err(Cause::TooLarge);
        }
        let gated = self.probes.is_gate(&op);
        let header = serde_json::to_vec(&Request { op }).map_err(|error| Cause::Start(std::io::Error::other(error)))?;
        // The semaphore is never closed; a closed one has no place either.
        let Ok(Ok(place)) = tokio::time::timeout(self.settings.wait, Arc::clone(&self.places).acquire_owned()).await else {
            return Err(Cause::Busy);
        };
        let job = Job { settings: self.settings, command: Arc::clone(&self.command), probes: self.probes.clone(), gated };
        let task = tokio::spawn(async move {
            let result = job.run(header, data).await;
            drop(place);
            result
        });
        task.await.unwrap_or_else(|error| {
            tracing::warn!(%error, "the conversion task ended with no result");
            Err(Cause::Lost)
        })
    }
}

/// The model of a `read` answer. The worker has read a hostile file, so the depth of its JSON text is bounded by a scan
/// (`MAX_MODEL_DEPTH`) before the parse, which has no recursion limit (a docx model nests deeper than 128 levels).
fn answer_model(data: &[u8]) -> Result<serde_json::Value, Cause> {
    if !depth_within(data, MAX_MODEL_DEPTH) {
        return Err(Cause::TooDeep);
    }
    let mut deserializer = serde_json::Deserializer::from_slice(data);
    deserializer.disable_recursion_limit();
    let model = serde::Deserialize::deserialize(&mut deserializer).map_err(|_| Cause::BadData)?;
    deserializer.end().map_err(|_| Cause::BadData)?;
    Ok(model)
}

/// The JSON text of the model of `write`, at most `room` bytes (else `TooLarge`) and nested at most `MAX_MODEL_DEPTH`
/// levels (else `Failed`, with a log line), so that the worker gets no request that it must refuse.
fn model_text(model: &serde_json::Value, room: u64) -> Result<Vec<u8>, ConvertError> {
    let mut out = LimitedBytes { bytes: Vec::new(), room };
    if let Err(error) = serde_json::to_writer(&mut out, model) {
        if error.is_io() {
            return Err(ConvertError::TooLarge);
        }
        tracing::warn!(%error, "the model was not serialized");
        return Err(ConvertError::Failed);
    }
    if !depth_within(&out.bytes, MAX_MODEL_DEPTH) {
        tracing::warn!(limit = MAX_MODEL_DEPTH, "the model is nested deeper than the limit");
        return Err(ConvertError::Failed);
    }
    Ok(out.bytes)
}

/// A buffer that refuses bytes past its room: the model of `write` is refused before it grows over the input limit.
struct LimitedBytes {
    bytes: Vec<u8>,
    room: u64,
}

impl std::io::Write for LimitedBytes {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let fits = u64::try_from(self.bytes.len() + buf.len()).is_ok_and(|length| length <= self.room);
        if !fits {
            return Err(std::io::Error::other("the model is over the input limit"));
        }
        self.bytes.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// The longest form of a text of the worker in a log line or a cause.
const MAX_WORKER_TEXT: usize = 200;

/// A text of the worker (which has read a hostile file and can quote it) in a bounded, escaped form: its `Debug` form,
/// cut to `MAX_WORKER_TEXT` characters. It never reaches the caller.
fn bounded(text: &str) -> String {
    let escaped = format!("{text:?}");
    match escaped.char_indices().nth(MAX_WORKER_TEXT) {
        Some((cut, _)) => format!("{}...", &escaped[..cut]),
        None => escaped,
    }
}

/// The text of each `unsupported_format` error: fixed, so that no text of the worker reaches the caller.
pub const UNSUPPORTED_MESSAGE: &str = "the format, or the pair of formats, is not supported";

/// A failure that the service finds after a good answer. It is logged here, as each other failure is.
fn failed_after_answer(cause: &Cause) -> ConvertError {
    tracing::warn!(%cause, "the conversion failed");
    ConvertError::Failed
}

/// One run of one worker.
struct Job {
    settings: ConvertSettings,
    command: Arc<WorkerCommand>,
    probes: Probes,
    gated: bool,
}

impl Job {
    async fn run(self, header: Vec<u8>, data: Vec<Vec<u8>>) -> Result<Reply, Cause> {
        let dir = private_dir().map_err(Cause::Start)?;
        let mut command = tokio::process::Command::new(&self.command.program);
        command
            .args(&self.command.args)
            .arg("--memory-mb")
            .arg(self.settings.memory_mb.to_string())
            .arg("--cpu-ms")
            .arg(self.settings.cpu_ms.to_string())
            .env_clear()
            .env("TMPDIR", dir.path())
            .current_dir(dir.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        let mut child = command.spawn().map_err(|error| {
            tracing::warn!(%error, "the convert worker did not start");
            Cause::Start(error)
        })?;
        let live = self.probes.live();
        let _running = self.probes.running();
        let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
            let _ = child.start_kill();
            let status = reap(&mut child, &live).await;
            tracing::warn!(?status, "the convert worker has no pipe");
            return Err(Cause::Start(std::io::Error::other("the worker has no pipe")));
        };
        let exchange = async {
            let answer = exchange(stdin, stdout, &header, &data, &self.probes, self.gated).await;
            // The pipes are closed now, so a worker that writes after its answer ends too.
            let status = reap(&mut child, &live).await;
            (answer, status)
        };
        let outcome = tokio::time::timeout(self.settings.timeout, exchange).await;
        let result = match outcome {
            Ok((answer, status)) => finish(answer, status),
            Err(_) => {
                // A kill is the only stop (spec 18.2). The wait reaps the worker before the place is free.
                let _ = child.start_kill();
                let status = reap(&mut child, &live).await;
                tracing::warn!(?status, timeout = ?self.settings.timeout, "the convert worker was killed at the wall time");
                Err(Cause::Timeout)
            }
        };
        drop(dir);
        result
    }
}

/// Wait for the exit of the worker. Only an exit status counts as a reap for the probe of live children.
async fn reap(child: &mut tokio::process::Child, live: &LiveChild) -> std::io::Result<std::process::ExitStatus> {
    let status = child.wait().await;
    if status.is_ok() {
        live.reaped();
    }
    status
}

/// A new directory that only this user can open.
#[cfg(unix)]
fn private_dir() -> std::io::Result<tempfile::TempDir> {
    use std::os::unix::fs::PermissionsExt;
    tempfile::Builder::new().prefix("ferrobase-convert-").permissions(std::fs::Permissions::from_mode(0o700)).tempdir()
}

#[cfg(not(unix))]
fn private_dir() -> std::io::Result<tempfile::TempDir> {
    tempfile::Builder::new().prefix("ferrobase-convert-").tempdir()
}

/// Write the request and read the answer at the same time: a worker that refuses its input early answers before it
/// reads the rest, and the answer is what counts. The stdin of the worker stays open until the answer is read.
async fn exchange(
    mut stdin: ChildStdin,
    mut stdout: ChildStdout,
    header: &[u8],
    data: &[Vec<u8>],
    probes: &Probes,
    gated: bool,
) -> Result<(Answer, Option<Vec<u8>>), Cause> {
    let write = async {
        write_frame_async(&mut stdin, header).await?;
        for frame in data {
            write_frame_async(&mut stdin, frame).await?;
        }
        probes.open_gate_on(gated, &mut stdin).await?;
        Ok::<(), FrameError>(())
    };
    let read = read_answer(&mut stdout);
    tokio::pin!(write, read);
    let mut writing = true;
    loop {
        tokio::select! {
            answer = &mut read => return answer,
            written = &mut write, if writing => {
                writing = false;
                if let Err(error) = written {
                    // The answer, or the lack of one, decides the result.
                    tracing::debug!(%error, "the request was not written whole");
                }
            }
        }
    }
}

/// The answer header with its own limit, then the data with the output limit. The worker has read a hostile file, so
/// the answer is checked: a good answer has data and no error; a failed one has an error and no data.
async fn read_answer(stdout: &mut ChildStdout) -> Result<(Answer, Option<Vec<u8>>), Cause> {
    let header = read_frame_async(stdout, MAX_HEADER_BYTES).await.map_err(Cause::Frame)?;
    let answer: Answer = serde_json::from_slice(&header).map_err(|_| Cause::BadHeader)?;
    let consistent = if answer.ok { answer.error.is_none() && answer.has_data } else { answer.error.is_some() && !answer.has_data };
    if !consistent {
        return Err(Cause::Inconsistent);
    }
    let data = if answer.has_data { Some(read_frame_async(stdout, MAX_OUTPUT_BYTES).await.map_err(Cause::Frame)?) } else { None };
    Ok((answer, data))
}

/// The result of a worker that ended within the wall time.
fn finish(answer: Result<(Answer, Option<Vec<u8>>), Cause>, status: std::io::Result<std::process::ExitStatus>) -> Result<Reply, Cause> {
    let (answer, data) = match answer {
        Ok(answer) => answer,
        Err(cause) => {
            tracing::warn!(%cause, ?status, "the convert worker gave no valid answer");
            return Err(cause);
        }
    };
    match &status {
        Ok(status) if status.success() => {}
        other => {
            let status = format!("{other:?}");
            tracing::warn!(%status, "the convert worker answered, then did not exit with code 0");
            return Err(Cause::Exit(status));
        }
    }
    match answer.error {
        None => Ok(Reply { data: data.unwrap_or_default(), warnings: answer.warnings }),
        Some(WorkerError::UnsupportedFormat { message }) => Err(Cause::Unsupported(bounded(&message))),
        Some(WorkerError::Failed { message }) => {
            let message = bounded(&message);
            tracing::warn!(%message, "the convert worker reported a failure");
            Err(Cause::Worker(message))
        }
    }
}

/// What the tests see of the service: the count of running workers and of live children, and the gate of
/// `test.gate`. A product build has none of it.
#[derive(Clone, Default)]
struct Probes {
    #[cfg(feature = "test-support")]
    state: Arc<ProbeState>,
}

#[cfg(feature = "test-support")]
struct ProbeState {
    running: tokio::sync::watch::Sender<usize>,
    live: std::sync::atomic::AtomicUsize,
    gate: tokio::sync::watch::Sender<bool>,
}

#[cfg(feature = "test-support")]
impl Default for ProbeState {
    fn default() -> ProbeState {
        ProbeState {
            running: tokio::sync::watch::Sender::new(0),
            live: std::sync::atomic::AtomicUsize::new(0),
            gate: tokio::sync::watch::Sender::new(false),
        }
    }
}

/// Counts down at its drop.
struct ProbeGuard {
    #[cfg(feature = "test-support")]
    release: Option<Box<dyn FnOnce() + Send>>,
}

impl Drop for ProbeGuard {
    fn drop(&mut self) {
        #[cfg(feature = "test-support")]
        if let Some(release) = self.release.take() {
            release();
        }
    }
}

/// One started worker for the count of live children. Only [`reap`] counts it down, when the exit status is known: a
/// child that was killed and not reaped stays counted, also after its drop.
struct LiveChild {
    #[cfg(feature = "test-support")]
    state: Arc<ProbeState>,
    #[cfg(feature = "test-support")]
    reaped: std::sync::atomic::AtomicBool,
}

impl LiveChild {
    fn reaped(&self) {
        #[cfg(feature = "test-support")]
        if !self.reaped.swap(true, std::sync::atomic::Ordering::SeqCst) {
            self.state.live.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
        }
    }
}

#[cfg(feature = "test-support")]
impl Probes {
    fn is_gate(&self, op: &Op) -> bool {
        matches!(op, Op::TestGate)
    }

    fn live(&self) -> LiveChild {
        self.state.live.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        LiveChild { state: Arc::clone(&self.state), reaped: std::sync::atomic::AtomicBool::new(false) }
    }

    fn running(&self) -> ProbeGuard {
        self.state.running.send_modify(|count| *count += 1);
        let state = Arc::clone(&self.state);
        ProbeGuard { release: Some(Box::new(move || state.running.send_modify(|count| *count -= 1))) }
    }

    async fn open_gate_on(&self, gated: bool, stdin: &mut ChildStdin) -> Result<(), FrameError> {
        use tokio::io::AsyncWriteExt;
        if !gated {
            return Ok(());
        }
        let mut open = self.state.gate.subscribe();
        // The sender is a field of `state`, which this function holds, so the wait ends only when the gate opens.
        if open.wait_for(|open| *open).await.is_err() {
            return Ok(());
        }
        stdin.write_all(&[1]).await?;
        stdin.flush().await?;
        Ok(())
    }
}

#[cfg(not(feature = "test-support"))]
impl Probes {
    fn is_gate(&self, _op: &Op) -> bool {
        false
    }

    fn live(&self) -> LiveChild {
        LiveChild {}
    }

    fn running(&self) -> ProbeGuard {
        ProbeGuard {}
    }

    async fn open_gate_on(&self, _gated: bool, _stdin: &mut ChildStdin) -> Result<(), FrameError> {
        Ok(())
    }
}

/// The test hooks of the service. A product build has none of them.
#[cfg(feature = "test-support")]
impl Convert {
    /// Run a test operation of the worker through the same path as the four calls, and give the detailed cause of a
    /// failure.
    ///
    /// # Errors
    /// The [`Cause`] of the failure.
    pub async fn run_test_op(&self, op: Op) -> Result<Converted, Cause> {
        let reply = self.run(op, Vec::new()).await?;
        Ok(Converted { bytes: reply.data, warnings: reply.warnings })
    }

    /// The count of workers that hold a place and have started. A test waits on it for an event, not a time.
    pub fn running_workers(&self) -> tokio::sync::watch::Receiver<usize> {
        self.state_ref().running.subscribe()
    }

    /// The count of worker processes that started and whose exit status the service has not yet read.
    pub fn live_children(&self) -> usize {
        self.state_ref().live.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Open the gate: each `test.gate` worker, running or later, gets its byte and answers.
    pub fn open_gate(&self) {
        self.state_ref().gate.send_replace(true);
    }

    fn state_ref(&self) -> &ProbeState {
        &self.probes.state
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_defaults_are_those_of_spec_19() {
        let settings = ConvertSettings::default();
        assert_eq!(settings.workers, 2);
        assert_eq!(settings.wait, Duration::from_secs(30));
        assert_eq!(settings.memory_mb, 1024);
        assert_eq!(settings.cpu_ms, 60_000);
        assert_eq!(settings.timeout, Duration::from_secs(120));
    }

    #[test]
    fn each_error_has_its_code() {
        assert_eq!(ConvertError::Failed.code(), "convert_failed");
        assert_eq!(ConvertError::TooLarge.code(), "convert_failed");
        assert_eq!(ConvertError::UnsupportedFormat("x".into()).code(), "unsupported_format");
        assert_eq!(ConvertError::Busy.code(), "server_busy");
        assert!(matches!(ConvertError::from(Cause::Timeout), ConvertError::Failed));
        assert!(matches!(ConvertError::from(Cause::Unsupported("x".into())), ConvertError::UnsupportedFormat(_)));
    }

    #[test]
    fn a_worker_text_is_escaped_and_cut() {
        assert_eq!(bounded("short"), "\"short\"");
        let escaped = bounded("line\nnext\u{1b}[31m");
        assert!(!escaped.contains('\n') && !escaped.contains('\u{1b}'), "escaped: {escaped}");
        let long = bounded(&"é".repeat(1000));
        assert_eq!(long.chars().count(), MAX_WORKER_TEXT + 3);
        assert!(long.ends_with("..."));
    }

    /// `levels` nested arrays around one number.
    fn nested(levels: usize) -> serde_json::Value {
        let mut value = serde_json::json!(1);
        for _ in 0..levels {
            value = serde_json::Value::Array(vec![value]);
        }
        value
    }

    fn text(levels: usize) -> Vec<u8> {
        serde_json::to_vec(&nested(levels)).expect("the value is written")
    }

    // The scan of the read answer.
    #[test]
    fn a_read_answer_over_the_depth_limit_is_refused() {
        let over = answer_model(&text(MAX_MODEL_DEPTH + 1));
        assert!(matches!(over, Err(Cause::TooDeep)), "result: {:?}", over.map(|_| ()));
        // The twin: an answer at the limit is parsed, past the recursion limit of serde_json (128).
        assert_eq!(answer_model(&text(MAX_MODEL_DEPTH)).ok(), Some(nested(MAX_MODEL_DEPTH)));
        assert!(matches!(answer_model(b"[1"), Err(Cause::BadData)));
    }

    // The scan of the write request.
    #[test]
    fn a_written_model_over_the_depth_limit_is_refused() {
        let over = model_text(&nested(MAX_MODEL_DEPTH + 1), u64::MAX);
        assert!(matches!(over, Err(ConvertError::Failed)), "result: {:?}", over.map(|_| ()));
        // The twin: a model at the limit is sent.
        assert_eq!(model_text(&nested(MAX_MODEL_DEPTH), u64::MAX).ok(), Some(text(MAX_MODEL_DEPTH)));
    }

    // The service parses an answer on a thread of the runtime of the server, whose stack is smaller than that of the
    // main thread: a model at the depth limit must fit in it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 1)]
    async fn a_model_at_the_depth_limit_parses_on_a_runtime_thread() {
        let data = text(MAX_MODEL_DEPTH);
        let test_thread = std::thread::current().id();
        let (thread, parsed) = tokio::spawn(async move {
            let thread = std::thread::current().id();
            let parsed = answer_model(&data).map(|model| model == nested(MAX_MODEL_DEPTH));
            (thread, parsed)
        })
        .await
        .expect("the task ends");
        assert_ne!(thread, test_thread, "the parse ran on a worker thread of the runtime");
        assert!(matches!(parsed, Ok(true)), "result: {parsed:?}");
    }
}
