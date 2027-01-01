//! The convert service: it starts one worker process for each conversion and gives its answer to the caller. The
//! service holds a fixed number of places (`convert.workers`); a call that gets no place within `convert.waitMs` is
//! `server_busy`. A `*_within` call gives a shorter wait (server code gives the rest of its call less a margin, ruling
//! 27 of lane mail-gaps); a wait of zero is one try. A second pool (`convert.backgroundWorkers`) runs the background calls of the Rust packages (ruling 24
//! of plan mail-2): such a call never waits, and one org runs one of them at a time (its `BackgroundGate`). The worker
//! gets an empty environment, a private temp directory, its limits on the command line, and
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

/// The five settings of spec 19, and `convert.requireLandlock`.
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
    /// On Linux, a worker on a kernel with no Landlock refuses to run, and each call is `convert_failed`
    /// (`convert.requireLandlock`, default true). When false, the worker runs there with no read limit, and the
    /// service logs a WARN. No effect on another system: the worker has no read limit there.
    pub require_landlock: bool,
    /// The number of workers of the background pool (`convert.backgroundWorkers`, ruling 24 of plan mail-2): the calls
    /// of [`Convert::text_background`]. They never wait for a place, and they do not take a place of `workers`.
    pub background_workers: usize,
}

impl Default for ConvertSettings {
    fn default() -> ConvertSettings {
        ConvertSettings {
            workers: 2,
            wait: Duration::from_secs(10),
            memory_mb: 1024,
            cpu_ms: 60_000,
            timeout: Duration::from_secs(120),
            require_landlock: true,
            background_workers: 1,
        }
    }
}

/// The org gate (ruling 24 of plan mail-2): one background call of one org at a time. It is made one time for each
/// backend (an org) and cloned into each `PackageConvert` of that org, so a reload of the package set keeps it and two
/// orgs of a shard never share it.
#[derive(Debug, Clone)]
pub struct BackgroundGate(Arc<Semaphore>);

impl BackgroundGate {
    /// A new gate with its one place free.
    #[must_use]
    pub fn new() -> BackgroundGate {
        BackgroundGate(Arc::new(Semaphore::new(1)))
    }
}

impl Default for BackgroundGate {
    fn default() -> BackgroundGate {
        BackgroundGate::new()
    }
}

/// The one log line of a service about Landlock: none when the kernel has it or the system is not Linux.
fn log_landlock(require: bool, kernel_has_landlock: bool) {
    if kernel_has_landlock || !cfg!(target_os = "linux") {
        return;
    }
    if require {
        tracing::error!(
            "the kernel has no Landlock, so each conversion fails (convert_failed); set convert.requireLandlock to false to convert with no read limit"
        );
    } else {
        tracing::warn!("the kernel has no Landlock: the convert workers run with no read limit (convert.requireLandlock is false)");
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
    /// The worker of the running binary: `/proc/self/exe convert-worker` on Linux, `current_exe() convert-worker`
    /// elsewhere.
    ///
    /// # Errors
    /// When the path of the running binary is not known (not on Linux).
    pub fn current_binary() -> std::io::Result<WorkerCommand> {
        Ok(WorkerCommand { program: running_binary()?, args: vec![OsString::from(crate::worker::WORKER_ARG)] })
    }
}

/// The program of the running binary. On Linux it is `/proc/self/exe`, which the child opens at its exec: it is the
/// binary that runs, also when a new binary has replaced the file on disk (an upgrade) or the file was deleted. A path
/// from `current_exe()` would start the new binary, or no binary. The UTC step of `ferrobase` (`utc_zone`) execs this
/// program too.
///
/// # Errors
///
/// Never on Linux (the path is fixed).
#[cfg(target_os = "linux")]
pub fn running_binary() -> std::io::Result<PathBuf> {
    Ok(PathBuf::from("/proc/self/exe"))
}

/// The program of the running binary: the path of `current_exe()` (no system other than Linux has `/proc/self/exe`).
///
/// # Errors
///
/// `current_exe()` failed.
#[cfg(not(target_os = "linux"))]
pub fn running_binary() -> std::io::Result<PathBuf> {
    std::env::current_exe()
}

/// The output of a conversion to a file format.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Converted {
    /// The bytes of the output file.
    pub bytes: Vec<u8>,
    /// The parts of the document that the output does not keep.
    pub warnings: Vec<Degradation>,
}

/// The model of a document that `read` gives, as the JSON text of the worker. The service has checked the text: it is
/// one JSON value, nested at most `MAX_MODEL_DEPTH` levels. The text is never parsed into a tree in the service, so a
/// small hostile file cannot make the server hold a tree of a large model; [`ConvertedModel::model`] parses it for a
/// caller that needs the value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConvertedModel {
    text: String,
    /// The parts of the document that the model does not keep.
    pub warnings: Vec<Degradation>,
}

impl ConvertedModel {
    /// The checked JSON text of the model.
    pub fn text(&self) -> &str {
        &self.text
    }

    /// The checked JSON text of the model, with no copy.
    pub fn into_text(self) -> String {
        self.text
    }

    /// The model as a JSON value. The parse makes a tree in memory that is some times the size of the text.
    ///
    /// # Errors
    /// `Failed` when the text does not parse into a value. The check of the service makes no tree (`IgnoredAny`), and
    /// it accepts some text that this parse refuses, for example a lone surrogate in a string (`"\ud800"`). So this
    /// error can occur for a model that the service accepted. (A number out of the range of `f64`, `1e999`, parses: the
    /// workspace's `serde_json` has `arbitrary_precision`, which holds the number as text, not as an `f64`.)
    pub fn model(&self) -> Result<serde_json::Value, ConvertError> {
        parse_value(&self.text).map_err(|cause| failed_after_answer(&cause))
    }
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
    /// The converter does not support the format or the pair of formats. The text is [`UNSUPPORTED_MESSAGE`]: the
    /// worker's own text goes only to the log.
    #[error("{}", UNSUPPORTED_MESSAGE)]
    UnsupportedFormat,
    /// No place was free within the wait.
    #[error("the server is busy")]
    Busy,
    /// The input is over `MAX_INPUT_BYTES`.
    #[error("the input is over the limit of {MAX_INPUT_BYTES} bytes")]
    InputTooLarge,
    /// The file passes a size limit or a budget of the converter, such as the cell budget of a sheet. The text is
    /// [`TOO_LARGE_MESSAGE`]: the worker's own text, which names the limit, goes only to the log.
    #[error("{}", TOO_LARGE_MESSAGE)]
    TooLarge,
}

/// The text of each [`ConvertError::TooLarge`] error: fixed, so that no text of the worker reaches the caller.
pub const TOO_LARGE_MESSAGE: &str = "the file passes a size limit of the converter";

impl ConvertError {
    /// The error code of the API (spec 18.2). Spec 24 has no code of its own for a size limit, so each one is
    /// `convert_failed`.
    pub fn code(&self) -> &'static str {
        match self {
            ConvertError::Failed | ConvertError::InputTooLarge | ConvertError::TooLarge => "convert_failed",
            ConvertError::UnsupportedFormat => "unsupported_format",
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
    InputTooLarge,
    /// The worker reported an unsupported format. The text is the bounded, escaped form of the worker's text.
    #[error("unsupported format: {0}")]
    Unsupported(String),
    /// The worker reported a size limit or a budget of omnidoc. The text is the bounded, escaped form of the worker's
    /// text, which names the limit.
    #[error("the file passes a size limit of the converter: {0}")]
    Limit(String),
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
            Cause::InputTooLarge => ConvertError::InputTooLarge,
            Cause::Limit(_) => ConvertError::TooLarge,
            Cause::Unsupported(_) => ConvertError::UnsupportedFormat,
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
    /// The folders that each worker can read under its read limit (`read_limit::worker_read_dirs`).
    read_dirs: Arc<Vec<PathBuf>>,
    /// The places of the foreground pool (`convert.workers`).
    places: Arc<Semaphore>,
    /// The places of the background pool (`convert.backgroundWorkers`): apart from `places`, so a backlog of
    /// background work never takes a place of a foreground call.
    background: Arc<Semaphore>,
    /// The counter of [`Convert::background_freed`].
    freed: Arc<tokio::sync::watch::Sender<u64>>,
    probes: Probes,
}

/// The two places of one background call: a place of the background pool and the org gate. Their drop frees both,
/// then raises the counter of [`Convert::background_freed`], so a caller that wakes on the counter finds them free.
struct BackgroundPlaces {
    place: Option<tokio::sync::OwnedSemaphorePermit>,
    gate: Option<tokio::sync::OwnedSemaphorePermit>,
    freed: Arc<tokio::sync::watch::Sender<u64>>,
}

impl Drop for BackgroundPlaces {
    fn drop(&mut self) {
        drop(self.place.take());
        drop(self.gate.take());
        self.freed.send_modify(|count| *count = count.wrapping_add(1));
    }
}

impl Convert {
    /// A service with `settings.workers` foreground places and `settings.background_workers` background places. On
    /// Linux it finds the font folders of the read limit, and logs one line when the kernel has no Landlock: an ERROR
    /// when `require_landlock` is true (each call then fails), else a WARN (the workers run with no read limit).
    pub fn new(settings: ConvertSettings, command: WorkerCommand) -> Convert {
        // `Semaphore::new` panics over `MAX_PERMITS`; no machine runs that many workers.
        let places = Arc::new(Semaphore::new(settings.workers.min(Semaphore::MAX_PERMITS)));
        let background = Arc::new(Semaphore::new(settings.background_workers.min(Semaphore::MAX_PERMITS)));
        log_landlock(settings.require_landlock, crate::read_limit::kernel_has_landlock());
        let read_dirs = Arc::new(crate::read_limit::worker_read_dirs());
        Convert {
            settings,
            command: Arc::new(command),
            read_dirs,
            places,
            background,
            freed: Arc::new(tokio::sync::watch::Sender::new(0)),
            probes: Probes::default(),
        }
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
        self.file_within(bytes, from, to, self.settings.wait).await
    }

    /// As [`Convert::file`], with the wait at most `wait`.
    ///
    /// # Errors
    /// See [`ConvertError`].
    pub async fn file_within(&self, bytes: Vec<u8>, from: &str, to: &str, wait: Duration) -> Result<Converted, ConvertError> {
        let op = Op::File { from: from.to_string(), to: to.to_string() };
        let reply = self.call(op, vec![bytes], wait).await?;
        Ok(Converted { bytes: reply.data, warnings: reply.warnings })
    }

    /// Read `bytes` into the model of `format`.
    ///
    /// # Errors
    /// See [`ConvertError`].
    pub async fn read(&self, bytes: Vec<u8>, format: ModelFormat) -> Result<ConvertedModel, ConvertError> {
        self.read_within(bytes, format, self.settings.wait).await
    }

    /// As [`Convert::read`], with the wait at most `wait`.
    ///
    /// # Errors
    /// See [`ConvertError`].
    pub async fn read_within(&self, bytes: Vec<u8>, format: ModelFormat, wait: Duration) -> Result<ConvertedModel, ConvertError> {
        let reply = self.call(Op::Read { format }, vec![bytes], wait).await?;
        let text = answer_model(reply.data).map_err(|cause| failed_after_answer(&cause))?;
        Ok(ConvertedModel { text, warnings: reply.warnings })
    }

    /// Write `model` into a file of `format`, into `source` when it is given. The request has the model in its first
    /// data frame and the source in a second one. The JSON text of the model is nested at most `MAX_MODEL_DEPTH` levels
    /// (else `Failed`).
    ///
    /// # Errors
    /// See [`ConvertError`].
    pub async fn write(&self, model: &serde_json::Value, format: ModelFormat, source: Option<Vec<u8>>) -> Result<Converted, ConvertError> {
        let model = model_text(model, input_room(source.as_ref(), MAX_INPUT_BYTES)?)?;
        self.write_bytes(model, format, source, self.settings.wait).await
    }

    /// [`Convert::write`] of the JSON text `model`, with no tree of the model in memory. The text is one JSON value
    /// (else `Failed`), nested at most `MAX_MODEL_DEPTH` levels (else `Failed`), within the input limit with the source
    /// (else `InputTooLarge`).
    ///
    /// # Errors
    /// See [`ConvertError`].
    pub async fn write_text(&self, model: String, format: ModelFormat, source: Option<Vec<u8>>) -> Result<Converted, ConvertError> {
        self.write_text_within(model, format, source, self.settings.wait).await
    }

    /// As [`Convert::write_text`], with the wait at most `wait`.
    ///
    /// # Errors
    /// See [`ConvertError`].
    pub async fn write_text_within(
        &self,
        model: String,
        format: ModelFormat,
        source: Option<Vec<u8>>,
        wait: Duration,
    ) -> Result<Converted, ConvertError> {
        let model = checked_model_text(model, input_room(source.as_ref(), MAX_INPUT_BYTES)?)?;
        self.write_bytes(model, format, source, wait).await
    }

    async fn write_bytes(
        &self,
        model: Vec<u8>,
        format: ModelFormat,
        source: Option<Vec<u8>>,
        wait: Duration,
    ) -> Result<Converted, ConvertError> {
        let op = Op::Write { format, has_source: source.is_some() };
        let mut data = vec![model];
        data.extend(source);
        let reply = self.call(op, data, wait).await?;
        Ok(Converted { bytes: reply.data, warnings: reply.warnings })
    }

    /// The text of `bytes`, a file of `format`.
    ///
    /// # Errors
    /// See [`ConvertError`].
    pub async fn text(&self, bytes: Vec<u8>, format: &str) -> Result<ConvertedText, ConvertError> {
        self.text_within(bytes, format, self.settings.wait).await
    }

    /// As [`Convert::text`], with the wait at most `wait`.
    ///
    /// # Errors
    /// See [`ConvertError`].
    pub async fn text_within(&self, bytes: Vec<u8>, format: &str, wait: Duration) -> Result<ConvertedText, ConvertError> {
        let reply = self.call(Op::Text { format: format.to_string() }, vec![bytes], wait).await?;
        let text = String::from_utf8(reply.data).map_err(|_| failed_after_answer(&Cause::BadData))?;
        Ok(ConvertedText { text, warnings: reply.warnings })
    }

    /// The text of `bytes`, a file of `format`, in the background pool (ruling 24 of plan mail-2). The call never
    /// waits: it is `Busy` at once when no place of the background pool is free, or when `gate` (the org) already runs
    /// a background call. The wall time of the worker is `min(timeout, convert.timeoutMs)`, and at its end the service
    /// kills the worker (ruling 23).
    ///
    /// # Errors
    /// See [`ConvertError`].
    pub async fn text_background(
        &self,
        gate: &BackgroundGate,
        bytes: Vec<u8>,
        format: &str,
        timeout: Duration,
    ) -> Result<ConvertedText, ConvertError> {
        let op = Op::Text { format: format.to_string() };
        let reply = self.run_background(gate, op, vec![bytes], timeout).await.map_err(ConvertError::from)?;
        let text = String::from_utf8(reply.data).map_err(|_| failed_after_answer(&Cause::BadData))?;
        Ok(ConvertedText { text, warnings: reply.warnings })
    }

    /// A counter that rises each time a place of the background pool or an org gate is freed. A caller that got `Busy`
    /// reads it before its call and waits for a change, then tries again.
    pub fn background_freed(&self) -> tokio::sync::watch::Receiver<u64> {
        self.freed.subscribe()
    }

    async fn call(&self, op: Op, data: Vec<Vec<u8>>, wait: Duration) -> Result<Reply, ConvertError> {
        self.run(op, data, wait).await.map_err(ConvertError::from)
    }

    /// The path of each foreground call: the size check, a place of the foreground pool within `wait` (at most
    /// `convert.waitMs`), then the worker with the wall time `convert.timeoutMs`.
    async fn run(&self, op: Op, data: Vec<Vec<u8>>, wait: Duration) -> Result<Reply, Cause> {
        check_input(&data, MAX_INPUT_BYTES)?;
        let wait = wait.min(self.settings.wait);
        // One try first, with no `.await` before it: a wait of zero is `Busy` on the first poll, with no timer.
        let place = match Arc::clone(&self.places).try_acquire_owned() {
            Ok(place) => place,
            Err(_) if wait.is_zero() => return Err(Cause::Busy),
            // The semaphore is never closed; a closed one has no place either.
            Err(_) => match tokio::time::timeout(wait, Arc::clone(&self.places).acquire_owned()).await {
                Ok(Ok(place)) => place,
                _ => return Err(Cause::Busy),
            },
        };
        self.run_job(op, data, self.settings.timeout, place).await
    }

    /// The path of each background call (ruling 24 of plan mail-2): the size check, then the org gate and a place of
    /// the background pool, each with no wait, then the worker with the wall time `min(timeout, convert.timeoutMs)`
    /// (ruling 23). There is no `.await` before the places are taken, so a `Busy` is the answer of the first poll.
    async fn run_background(&self, gate: &BackgroundGate, op: Op, data: Vec<Vec<u8>>, timeout: Duration) -> Result<Reply, Cause> {
        check_input(&data, MAX_INPUT_BYTES)?;
        // A refused call frees what it took with no rise of the counter: no place was in use, so a caller that waits on
        // the counter must not wake for it.
        let Ok(gate) = Arc::clone(&gate.0).try_acquire_owned() else {
            return Err(Cause::Busy);
        };
        let Ok(place) = Arc::clone(&self.background).try_acquire_owned() else {
            return Err(Cause::Busy);
        };
        let held = BackgroundPlaces { place: Some(place), gate: Some(gate), freed: Arc::clone(&self.freed) };
        self.run_job(op, data, timeout.min(self.settings.timeout), held).await
    }

    /// The worker of one call in a task of its own, with the wall time `wall`. The task holds `place` (the places of
    /// the call) until the worker has exited, also when the caller stops waiting.
    async fn run_job<P: Send + 'static>(&self, op: Op, data: Vec<Vec<u8>>, wall: Duration, place: P) -> Result<Reply, Cause> {
        let gated = self.probes.is_gate(&op);
        let header = serde_json::to_vec(&Request { op }).map_err(|error| Cause::Start(std::io::Error::other(error)))?;
        let job = Job {
            settings: self.settings,
            wall,
            command: Arc::clone(&self.command),
            probes: self.probes.clone(),
            gated,
            read_dirs: Arc::clone(&self.read_dirs),
        };
        // The task of one call: it keeps the span of the caller, so its lines go to the org that converts.
        let task = ferrobase_spawn::spawn(async move {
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

/// `InputTooLarge`, with a log line, when the data frames of a request hold more than `limit` bytes together
/// (`MAX_INPUT_BYTES`; a unit test gives a small one). The limit holds for all the frames together: the model and the
/// source of `write`. The log line has the sizes, no input byte.
fn check_input(data: &[Vec<u8>], limit: u64) -> Result<(), Cause> {
    let total = data.iter().try_fold(0u64, |total, frame| u64::try_from(frame.len()).ok().and_then(|length| total.checked_add(length)));
    if total.is_none_or(|total| total > limit) {
        tracing::warn!(frames = data.len(), bytes = ?total, limit, "the input of a conversion is over the limit");
        return Err(Cause::InputTooLarge);
    }
    Ok(())
}

/// The bytes that the model of `write` can have: `limit` (`MAX_INPUT_BYTES`; a unit test gives a small one) less the
/// source. A source over the limit is `InputTooLarge`, with a log line.
fn input_room(source: Option<&Vec<u8>>, limit: u64) -> Result<u64, ConvertError> {
    let source_bytes = source.map_or(0, Vec::len);
    // The model and the source share the input limit, so the model is written into what the source leaves.
    u64::try_from(source_bytes).ok().and_then(|bytes| limit.checked_sub(bytes)).ok_or_else(|| {
        tracing::warn!(source_bytes, limit, "the source of a write is over the input limit");
        ConvertError::InputTooLarge
    })
}

/// The model text of a `read` answer, checked with no tree in memory. The worker has read a hostile file, so the depth
/// of its JSON text is bounded by a scan (`MAX_MODEL_DEPTH`) before the check, which has no recursion limit (a docx
/// model nests deeper than 128 levels).
fn answer_model(data: Vec<u8>) -> Result<String, Cause> {
    if !depth_within(&data, MAX_MODEL_DEPTH) {
        return Err(Cause::TooDeep);
    }
    let text = String::from_utf8(data).map_err(|_| Cause::BadData)?;
    if !is_one_json_value(&text) {
        return Err(Cause::BadData);
    }
    Ok(text)
}

/// True when `text` is the JSON text of one value. The check makes no tree (`IgnoredAny`) and runs with no recursion
/// limit, so the caller bounds the depth first (`depth_within`).
fn is_one_json_value(text: &str) -> bool {
    let mut probe = serde_json::Deserializer::from_str(text);
    probe.disable_recursion_limit();
    <serde::de::IgnoredAny as serde::Deserialize>::deserialize(&mut probe).is_ok() && probe.end().is_ok()
}

/// The value of the checked model text `text`. The depth of the text is bounded (`answer_model`), so the parse runs
/// with no recursion limit.
fn parse_value(text: &str) -> Result<serde_json::Value, Cause> {
    if !depth_within(text.as_bytes(), MAX_MODEL_DEPTH) {
        return Err(Cause::TooDeep);
    }
    // The parse turns the recursion limit off, so it keeps its own deserializer; the token check runs first.
    ferrobase_json::check_text(text.as_bytes()).map_err(|_| Cause::BadData)?;
    let mut deserializer = serde_json::Deserializer::from_str(text);
    deserializer.disable_recursion_limit();
    let model = serde::Deserialize::deserialize(&mut deserializer).map_err(|_| Cause::BadData)?;
    deserializer.end().map_err(|_| Cause::BadData)?;
    Ok(model)
}

/// The model text `model` of `write_text` as the bytes of the request: at most `room` bytes (else `InputTooLarge`),
/// nested at most `MAX_MODEL_DEPTH` levels and one JSON value (else `Failed`, with a log line).
fn checked_model_text(model: String, room: u64) -> Result<Vec<u8>, ConvertError> {
    if !u64::try_from(model.len()).is_ok_and(|length| length <= room) {
        tracing::warn!(model_bytes = model.len(), room, "the model of a write is over the input limit");
        return Err(ConvertError::InputTooLarge);
    }
    if !depth_within(model.as_bytes(), MAX_MODEL_DEPTH) {
        tracing::warn!(limit = MAX_MODEL_DEPTH, "the model is nested deeper than the limit");
        return Err(ConvertError::Failed);
    }
    if !is_one_json_value(&model) {
        tracing::warn!("the model is not the JSON text of one value");
        return Err(ConvertError::Failed);
    }
    Ok(model.into_bytes())
}

/// The JSON text of the model of `write`, at most `room` bytes (else `InputTooLarge`) and nested at most
/// `MAX_MODEL_DEPTH` levels (else `Failed`, with a log line), so that the worker gets no request that it must refuse.
fn model_text(model: &serde_json::Value, room: u64) -> Result<Vec<u8>, ConvertError> {
    let mut out = LimitedBytes { bytes: Vec::new(), room };
    if let Err(error) = serde_json::to_writer(&mut out, model) {
        if error.is_io() {
            tracing::warn!(room, "the model of a write is over the input limit");
            return Err(ConvertError::InputTooLarge);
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
    /// The wall time of this worker: `convert.timeoutMs`, or less for a background call (ruling 23 of plan mail-2).
    wall: Duration,
    command: Arc<WorkerCommand>,
    probes: Probes,
    gated: bool,
    read_dirs: Arc<Vec<PathBuf>>,
}

impl Job {
    async fn run(self, header: Vec<u8>, data: Vec<Vec<u8>>) -> Result<Reply, Cause> {
        // A directory that only this user can open.
        let dir = crate::private_temp::private_tempdir("ferrobase-convert-").map_err(Cause::Start)?;
        let mut command = tokio::process::Command::new(&self.command.program);
        command
            .args(&self.command.args)
            .arg("--memory-mb")
            .arg(self.settings.memory_mb.to_string())
            .arg("--cpu-ms")
            .arg(self.settings.cpu_ms.to_string())
            // The read limit: the private directory, and the font folders (read only).
            .arg("--tmpdir")
            .arg(dir.path());
        for read_dir in self.read_dirs.iter() {
            command.arg("--read-dir").arg(read_dir);
        }
        if !self.settings.require_landlock {
            command.arg("--landlock-optional");
        }
        command
            .env_clear()
            .env("TMPDIR", dir.path())
            .current_dir(dir.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            // A process group of its own (fix round 1 of Task 11a): a signal to the group of the worker, for example
            // `kill(0, …)`, never reaches the server. The kill below names the worker by its pid, so it still works.
            .process_group(0)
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
        let outcome = tokio::time::timeout(self.wall, exchange).await;
        let result = match outcome {
            Ok((answer, status)) => finish(answer, status),
            Err(_) => {
                // A kill is the only stop (spec 18.2). The wait reaps the worker before the place is free.
                let _ = child.start_kill();
                let status = reap(&mut child, &live).await;
                tracing::warn!(?status, timeout = ?self.wall, "the convert worker was killed at the wall time");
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
    let answer: Answer = ferrobase_json::from_slice(&header).map_err(|_| Cause::BadHeader)?;
    let consistent = if answer.ok { answer.error.is_none() && answer.has_data } else { answer.error.is_some() && !answer.has_data };
    if !consistent {
        return Err(Cause::Inconsistent);
    }
    let data = if answer.has_data { Some(read_frame_async(stdout, MAX_OUTPUT_BYTES).await.map_err(Cause::Frame)?) } else { None };
    Ok((answer, data))
}

/// What an exit code of a worker with no answer means (`worker::run`).
fn exit_reason(code: i32) -> &'static str {
    match code {
        2 => "a bad argument of the worker",
        3 => {
            "the worker did not set up its limits: the descriptor close, a resource limit, the read limit (also a kernel with no Landlock when convert.requireLandlock is true) or the network filter"
        }
        4 => "the degradation collector of the worker did not start",
        _ => "",
    }
}

/// The result of a worker that ended within the wall time.
fn finish(answer: Result<(Answer, Option<Vec<u8>>), Cause>, status: std::io::Result<std::process::ExitStatus>) -> Result<Reply, Cause> {
    let (answer, data) = match answer {
        Ok(answer) => answer,
        Err(cause) => {
            let reason = status.as_ref().ok().and_then(std::process::ExitStatus::code).map_or("", exit_reason);
            tracing::warn!(%cause, ?status, reason, "the convert worker gave no valid answer");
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
        Some(WorkerError::UnsupportedFormat { message }) => {
            let message = bounded(&message);
            tracing::warn!(%message, "the convert worker reported an unsupported format");
            Err(Cause::Unsupported(message))
        }
        Some(WorkerError::TooLarge { message }) => {
            let limit = bounded(&message);
            tracing::warn!(%limit, "the file passes a size limit of the converter");
            Err(Cause::Limit(limit))
        }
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
        let reply = self.run(op, Vec::new(), self.settings.wait).await?;
        Ok(Converted { bytes: reply.data, warnings: reply.warnings })
    }

    /// [`Convert::run_test_op`] of an operation that takes one data frame, `data` (`test.peak`).
    ///
    /// # Errors
    /// The [`Cause`] of the failure.
    pub async fn run_test_op_with(&self, op: Op, data: Vec<u8>) -> Result<Converted, Cause> {
        let reply = self.run(op, vec![data], self.settings.wait).await?;
        Ok(Converted { bytes: reply.data, warnings: reply.warnings })
    }

    /// [`Convert::run_test_op`] in the background pool, with the org gate `gate` and the wall time `timeout`, as
    /// [`Convert::text_background`] runs a call.
    ///
    /// # Errors
    /// The [`Cause`] of the failure.
    pub async fn run_test_op_background(&self, gate: &BackgroundGate, op: Op, timeout: Duration) -> Result<Converted, Cause> {
        let reply = self.run_background(gate, op, Vec::new(), timeout).await?;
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
        // Ruling 28 of lane mail-gaps (G222): 10 s, below the default wall limit of a call of server code.
        assert_eq!(settings.wait, Duration::from_secs(10));
        assert_eq!(settings.memory_mb, 1024);
        assert_eq!(settings.cpu_ms, 60_000);
        assert_eq!(settings.timeout, Duration::from_secs(120));
        // Fail closed: a kernel with no Landlock fails each call unless the owner of the server allows it.
        assert!(settings.require_landlock);
        // Ruling 24 of plan mail-2: one background worker by default.
        assert_eq!(settings.background_workers, 1);
    }

    // The log line of a worker that ends with no answer names the reason of its exit code.
    #[test]
    fn an_exit_with_no_answer_is_logged_with_its_reason() {
        use std::os::unix::process::ExitStatusExt;
        let ((), lines) = logged(|| {
            let result = finish(Err(Cause::Frame(FrameError::Closed)), Ok(std::process::ExitStatus::from_raw(3 << 8)));
            assert!(matches!(result, Err(Cause::Frame(FrameError::Closed))), "result: {:?}", result.map(|_| ()));
        });
        assert!(lines.iter().any(|line| line.contains("the read limit") && line.contains("Landlock")), "lines: {lines:?}");
        // The twin: a signal (no exit code) has no reason of a set-up step.
        let ((), lines) = logged(|| {
            let _ = finish(Err(Cause::Frame(FrameError::Closed)), Ok(std::process::ExitStatus::from_raw(9)));
        });
        assert!(lines.iter().all(|line| !line.contains("Landlock")), "lines: {lines:?}");
    }

    #[test]
    fn each_error_has_its_code() {
        assert_eq!(ConvertError::Failed.code(), "convert_failed");
        assert_eq!(ConvertError::InputTooLarge.code(), "convert_failed");
        assert_eq!(ConvertError::TooLarge.code(), "convert_failed");
        assert_eq!(ConvertError::TooLarge.to_string(), TOO_LARGE_MESSAGE);
        assert!(matches!(ConvertError::from(Cause::Limit("x".into())), ConvertError::TooLarge));
        assert_eq!(ConvertError::UnsupportedFormat.code(), "unsupported_format");
        assert_eq!(ConvertError::UnsupportedFormat.to_string(), UNSUPPORTED_MESSAGE);
        assert_eq!(ConvertError::Busy.code(), "server_busy");
        assert!(matches!(ConvertError::from(Cause::Timeout), ConvertError::Failed));
        assert!(matches!(ConvertError::from(Cause::Unsupported("x".into())), ConvertError::UnsupportedFormat));
    }

    /// The log lines of `run`, each as its message and its fields (`name=value`).
    fn logged<T>(run: impl FnOnce() -> T) -> (T, Vec<String>) {
        use tracing_subscriber::layer::SubscriberExt;
        #[derive(Clone, Default)]
        struct Lines(Arc<std::sync::Mutex<Vec<String>>>);
        struct Fields(String);
        impl tracing::field::Visit for Fields {
            fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
                self.0.push_str(&format!(" {}={value:?}", field.name()));
            }
        }
        impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Lines {
            fn on_event(&self, event: &tracing::Event<'_>, _ctx: tracing_subscriber::layer::Context<'_, S>) {
                let mut fields = Fields(event.metadata().level().to_string());
                event.record(&mut fields);
                self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(fields.0);
            }
        }
        let lines = Lines::default();
        let result = tracing::subscriber::with_default(tracing_subscriber::registry().with(lines.clone()), run);
        let lines = lines.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
        (result, lines)
    }

    /// True when exactly one line was logged, at WARN, with `text`, and no line holds `secret`.
    fn one_warning(lines: &[String], text: &str, secret: &str) -> bool {
        lines.len() == 1 && lines[0].starts_with("WARN") && lines[0].contains(text) && lines.iter().all(|line| !line.contains(secret))
    }

    // M2: each `TooLarge` refusal writes a log line with the sizes and no input byte.
    #[test]
    fn each_too_large_refusal_is_logged() {
        let data = vec![b"SECRET".to_vec(), b"SECRET".to_vec()];
        let (over, lines) = logged(|| check_input(&data, 11));
        assert!(matches!(over, Err(Cause::InputTooLarge)));
        assert!(one_warning(&lines, "the input of a conversion is over the limit", "SECRET"), "{lines:?}");
        let (at, lines) = logged(|| check_input(&data, 12));
        assert!(at.is_ok() && lines.is_empty(), "the twin at the limit passes with no line: {lines:?}");

        let source = b"SECRET".to_vec();
        let (over, lines) = logged(|| input_room(Some(&source), 5));
        assert!(matches!(over, Err(ConvertError::InputTooLarge)));
        assert!(one_warning(&lines, "the source of a write is over the input limit", "SECRET"), "{lines:?}");
        let (at, lines) = logged(|| input_room(Some(&source), 6));
        assert!(matches!(at, Ok(0)) && lines.is_empty(), "the twin: {lines:?}");

        let (over, lines) = logged(|| checked_model_text(r#"["SECRET"]"#.to_string(), 9));
        assert!(matches!(over, Err(ConvertError::InputTooLarge)));
        assert!(one_warning(&lines, "the model of a write is over the input limit", "SECRET"), "{lines:?}");

        let (over, lines) = logged(|| model_text(&serde_json::json!(["SECRET"]), 9));
        assert!(matches!(over, Err(ConvertError::InputTooLarge)));
        assert!(one_warning(&lines, "the model of a write is over the input limit", "SECRET"), "{lines:?}");
        let (at, lines) = logged(|| model_text(&serde_json::json!(["SECRET"]), 10));
        assert!(at.is_ok() && lines.is_empty(), "the twin at the room passes with no line: {lines:?}");
    }

    // M2: an unsupported format that the worker reports writes a log line, as a failure does.
    #[cfg(unix)]
    #[test]
    fn an_unsupported_format_is_logged() {
        use std::os::unix::process::ExitStatusExt;
        let answer = |error| Answer { ok: false, warnings: Vec::new(), error: Some(error), has_data: false };
        let unsupported = WorkerError::UnsupportedFormat { message: "no such format: abc".to_string() };
        let (result, lines) = logged(|| finish(Ok((answer(unsupported), None)), Ok(std::process::ExitStatus::from_raw(0))));
        assert!(matches!(result, Err(Cause::Unsupported(_))));
        assert!(one_warning(&lines, "unsupported format", "\u{0}"), "{lines:?}");
        // The twin: a good answer writes no line.
        let good = Answer { ok: true, warnings: Vec::new(), error: None, has_data: true };
        let (result, lines) = logged(|| finish(Ok((good, Some(b"x".to_vec()))), Ok(std::process::ExitStatus::from_raw(0))));
        assert!(result.is_ok() && lines.is_empty(), "{lines:?}");
    }

    // A size limit that the worker reports is `TooLarge` for the caller, with the fixed text, and the log line names
    // the limit (the worker's text, escaped and cut).
    #[cfg(unix)]
    #[test]
    fn a_size_limit_of_the_worker_is_too_large_and_logged() {
        use std::os::unix::process::ExitStatusExt;
        let answer = |error| Answer { ok: false, warnings: Vec::new(), error: Some(error), has_data: false };
        let limit = format!("grid too large: 65536 rows x 256 cols, limit 1048576\n{}", "x".repeat(1000));
        let too_large = WorkerError::TooLarge { message: limit };
        let (result, lines) = logged(|| finish(Ok((answer(too_large), None)), Ok(std::process::ExitStatus::from_raw(0))));
        let cause = result.err().expect("the answer is a failure");
        assert!(matches!(&cause, Cause::Limit(text) if text.contains("limit 1048576") && !text.contains('\n')), "{cause:?}");
        assert!(one_warning(&lines, "limit 1048576", "\n"), "{lines:?}");
        assert!(lines[0].len() < 400, "the log line is bounded: {} bytes", lines[0].len());
        let error = ConvertError::from(cause);
        assert!(matches!(error, ConvertError::TooLarge), "{error:?}");
        assert_eq!((error.code(), error.to_string().as_str()), ("convert_failed", TOO_LARGE_MESSAGE));
        // The twin: a failure that is not a size limit stays `Failed`.
        let failed = WorkerError::Failed { message: "read XLS: bad record".to_string() };
        let result = finish(Ok((answer(failed), None)), Ok(std::process::ExitStatus::from_raw(0)));
        assert!(matches!(result.map(|_| ()).map_err(ConvertError::from), Err(ConvertError::Failed)));
    }

    // M3: on Linux the worker is `/proc/self/exe`, the binary that runs, also when the file on disk was replaced.
    #[test]
    fn the_worker_is_the_running_binary() {
        let command = WorkerCommand::current_binary().expect("the binary is known");
        assert_eq!(command.args, [OsString::from(crate::worker::WORKER_ARG)]);
        if cfg!(target_os = "linux") {
            assert_eq!(command.program, PathBuf::from("/proc/self/exe"));
        } else {
            assert_eq!(command.program, std::env::current_exe().expect("the binary is known"));
        }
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
        let over = answer_model(text(MAX_MODEL_DEPTH + 1));
        assert!(matches!(over, Err(Cause::TooDeep)), "result: {:?}", over.map(|_| ()));
        // The twin: an answer at the limit is checked, past the recursion limit of serde_json (128), and kept as text.
        let at = answer_model(text(MAX_MODEL_DEPTH)).ok();
        assert_eq!(at.as_deref().map(str::as_bytes), Some(text(MAX_MODEL_DEPTH).as_slice()));
    }

    // The read answer is kept as text, so the check of the text is the only check that it is JSON.
    #[test]
    fn a_read_answer_that_is_not_one_json_value_is_refused() {
        for bad in [&b"[1"[..], b"[1] [2]", b"[1,]", b"{\"a\" 1}", b"\"\xff\"", b"", b"nul"] {
            let refused = answer_model(bad.to_vec());
            assert!(matches!(refused, Err(Cause::BadData)), "{:?}: {refused:?}", String::from_utf8_lossy(bad));
        }
        // The twin: the text of one value passes as it is, with its spaces and its number text.
        let good = b" {\"a\": [1.50, \"\\u00e9\", null, true]} ";
        assert_eq!(answer_model(good.to_vec()).ok().as_deref().map(str::as_bytes), Some(&good[..]));
        let model = ConvertedModel { text: String::from_utf8(good.to_vec()).expect("UTF-8"), warnings: Vec::new() };
        let parsed = model.model().expect("the text parses");
        assert_eq!(parsed["a"][1], serde_json::json!("é"));
    }

    // The doc of `ConvertedModel::model`: the check of the service accepts some text that the parse into a value
    // refuses, so `model` can give `Failed` for an accepted model.
    #[test]
    fn an_accepted_model_can_fail_to_parse() {
        let model = |text: &str| answer_model(text.as_bytes().to_vec()).map(|text| ConvertedModel { text, warnings: Vec::new() });
        let surrogate = model(r#"["\ud800"]"#);
        let result = surrogate.as_ref().map(ConvertedModel::model);
        assert!(matches!(result, Ok(Err(ConvertError::Failed))), "{:?}", result.map(|parsed| parsed.map(|_| ())));
        // The twin: a number out of the range of `f64` is accepted and parses (`arbitrary_precision`).
        let large = model("[1e999]").expect("the check accepts the text").model().expect("the text parses");
        assert!(large[0].is_number(), "{large}");
    }

    // The model text of `write_text`: within the room, one JSON value, and within the depth limit.
    #[test]
    fn a_written_model_text_is_checked() {
        assert!(matches!(checked_model_text("[12]".to_string(), 3), Err(ConvertError::InputTooLarge)));
        assert_eq!(checked_model_text("[12]".to_string(), 4).ok(), Some(b"[12]".to_vec()), "the twin at the room passes");
        for bad in ["[1", "[1] [2]", "", "{]"] {
            assert!(matches!(checked_model_text(bad.to_string(), u64::MAX), Err(ConvertError::Failed)), "{bad:?}");
        }
        let deep = String::from_utf8(text(MAX_MODEL_DEPTH + 1)).expect("UTF-8");
        assert!(matches!(checked_model_text(deep, u64::MAX), Err(ConvertError::Failed)));
        let at = String::from_utf8(text(MAX_MODEL_DEPTH)).expect("UTF-8");
        assert_eq!(checked_model_text(at, u64::MAX).ok(), Some(text(MAX_MODEL_DEPTH)), "the twin at the depth limit passes");
    }

    // The scan of the write request.
    #[test]
    fn a_written_model_over_the_depth_limit_is_refused() {
        let over = model_text(&nested(MAX_MODEL_DEPTH + 1), u64::MAX);
        assert!(matches!(over, Err(ConvertError::Failed)), "result: {:?}", over.map(|_| ()));
        // The twin: a model at the limit is sent.
        assert_eq!(model_text(&nested(MAX_MODEL_DEPTH), u64::MAX).ok(), Some(text(MAX_MODEL_DEPTH)));
    }

    /// The failure bound of a test that waits for an event; never reached on a good run.
    const HANG_GUARD: Duration = Duration::from_secs(60);

    // G222 (ruling 27 of lane mail-gaps): a wait of zero is one try for a place. With the one place held, the call is
    // `Busy` on its first poll, although `convert.waitMs` is 600 s. The twin: with the place free, the same call reaches
    // the worker (which does not exist here, so the answer is a failure, not `Busy`).
    #[tokio::test(flavor = "multi_thread", worker_threads = 1)]
    async fn a_zero_wait_is_busy_at_once() {
        use std::future::Future as _;
        use std::task::{Context, Poll, Waker};
        let command = WorkerCommand { program: PathBuf::from("/nonexistent/ferrobase-convert-worker"), args: Vec::new() };
        let convert = Convert::new(ConvertSettings { workers: 1, wait: Duration::from_secs(600), ..ConvertSettings::default() }, command);
        let place = Arc::clone(&convert.places).try_acquire_owned().expect("the one place is free");
        let mut held = std::pin::pin!(convert.text_within(vec![1], "html", Duration::ZERO));
        let first = held.as_mut().poll(&mut Context::from_waker(Waker::noop()));
        assert!(matches!(first, Poll::Ready(Err(ConvertError::Busy))), "first poll: {:?}", first.map(|result| result.map(|_| ())));

        drop(place);
        let Ok(free) = tokio::time::timeout(HANG_GUARD, convert.text_within(vec![1], "html", Duration::ZERO)).await else {
            panic!("the call with a free place did not end in {HANG_GUARD:?}");
        };
        assert!(!matches!(free, Err(ConvertError::Busy)), "twin: {:?}", free.map(|_| ()));
    }

    // The service parses an answer on a thread of the runtime of the server, whose stack is smaller than that of the
    // main thread: a model at the depth limit must fit in it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 1)]
    async fn a_model_at_the_depth_limit_parses_on_a_runtime_thread() {
        let data = text(MAX_MODEL_DEPTH);
        let test_thread = std::thread::current().id();
        let (thread, parsed) = ferrobase_spawn::spawn(async move {
            let thread = std::thread::current().id();
            let parsed = answer_model(data).and_then(|text| parse_value(&text)).map(|model| model == nested(MAX_MODEL_DEPTH));
            (thread, parsed)
        })
        .await
        .expect("the task ends");
        assert_ne!(thread, test_thread, "the parse ran on a worker thread of the runtime");
        assert!(matches!(parsed, Ok(true)), "result: {parsed:?}");
    }
}
