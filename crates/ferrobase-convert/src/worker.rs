//! The worker: the hidden command `ferrobase convert-worker`. It sets its own limits before it reads a byte, then
//! reads one request from stdin, runs it, and writes one answer to stdout. One process runs one conversion.
use crate::frame::{FrameError, MAX_HEADER_BYTES, MAX_INPUT_BYTES, MAX_OUTPUT_BYTES, read_frame, write_frame};
use crate::model_depth::{MAX_MODEL_DEPTH, depth_within};
use crate::read_limit::{self, Applied, ReadLimit};
use crate::request::{Answer, Degradation, ModelFormat, Op, Request, WorkerError};
use std::ffi::OsString;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::{Arc, Mutex, PoisonError};
use tracing::field::{Field, Visit};
use tracing::{Event, Subscriber};
use tracing_subscriber::Layer;
use tracing_subscriber::filter::LevelFilter;
use tracing_subscriber::layer::{Context, SubscriberExt};

/// The first argument of the worker command.
pub const WORKER_ARG: &str = "convert-worker";

/// The most degradations that an answer lists. The rest is one last entry with the count.
const MAX_DEGRADATIONS: usize = 20;
/// The longest text of an answer header, in characters: the target and the message of a degradation, and the message of
/// the error. A longer text is cut on a character boundary and ends with `...`.
const MAX_ANSWER_TEXT: usize = 256;
/// The most bytes of one text of the header in JSON: serde_json writes one character as at most 6 bytes (`\u0001`), and
/// the text has two quotes.
const MAX_TEXT_JSON: usize = 6 * MAX_ANSWER_TEXT + 2;
/// The JSON of one degradation without its two texts: `{"target":,"message":},` is 23 bytes.
const ENTRY_FRAMING: usize = 24;
/// The JSON of the header without its degradations and its error text (91 bytes), with the count entry (at most 68
/// bytes), and the error text.
const HEADER_REST: usize = 256 + MAX_TEXT_JSON;
// The largest header that the worker writes fits the header frame that the service reads.
const _: () = assert!((MAX_DEGRADATIONS * (2 * MAX_TEXT_JSON + ENTRY_FRAMING) + HEADER_REST) as u64 <= MAX_HEADER_BYTES);

/// `text`, cut to `MAX_ANSWER_TEXT` characters: a cut text keeps its first `MAX_ANSWER_TEXT - 3` and ends with `...`.
fn cut(text: String) -> String {
    if text.char_indices().nth(MAX_ANSWER_TEXT).is_none() {
        return text;
    }
    let mut kept: String = text.chars().take(MAX_ANSWER_TEXT - 3).collect();
    kept.push_str("...");
    kept
}

/// `error` with its message cut to `MAX_ANSWER_TEXT` characters.
fn cut_error(error: WorkerError) -> WorkerError {
    match error {
        WorkerError::UnsupportedFormat { message } => WorkerError::UnsupportedFormat { message: cut(message) },
        WorkerError::TooLarge { message } => WorkerError::TooLarge { message: cut(message) },
        WorkerError::Failed { message } => WorkerError::Failed { message: cut(message) },
    }
}
/// The exit code of a bad argument.
const EXIT_BAD_ARGUMENT: u8 = 2;
/// The exit code of a limit that cannot be set.
const EXIT_LIMIT: u8 = 3;
/// The exit code of a degradation collector that cannot start.
const EXIT_COLLECTOR: u8 = 4;

/// The limits that a worker sets on itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// `RLIMIT_AS`: the address space, in bytes.
    pub memory_bytes: u64,
    /// `RLIMIT_CPU`: the CPU time, in whole seconds.
    pub cpu_seconds: u64,
    /// `RLIMIT_FSIZE`: the size of one file that the process writes, in bytes.
    pub file_bytes: u64,
}

/// The worker: parse `--memory-mb` and `--cpu-ms` of argv, set the limits, then read one request from stdin and write
/// one answer to stdout. The steps, in order: the argument parse, the close of each descriptor above 2, the resource
/// limits, the read limit (Landlock, Linux only), the network filter, the degradation collector, then the first read.
/// The exit code is 0 after an answer (also a failed one), 2 for a bad argument, 3 when the inherited descriptors
/// cannot be closed, a resource limit, the read limit or the network filter cannot be set, or the kernel has no
/// Landlock and `--landlock-optional` is not given (no request is read), 4 when the degradation collector cannot start
/// (no request is read), and 1 when the answer cannot be written.
///
/// Call only as the first step of a process's main: it closes each descriptor above 2, and sets the limits, the read
/// limit, the network filter and the global `tracing` subscriber of the whole process.
pub fn run() -> ExitCode {
    let args = match parse_args(std::env::args_os().skip(2)) {
        Ok(args) => args,
        Err(message) => {
            eprintln!("error: {message}");
            return ExitCode::from(EXIT_BAD_ARGUMENT);
        }
    };
    // Before each other step: a descriptor that the parent did not mark close-on-exec (a pipe of a concurrent spawn, a
    // jobserver pipe) must not reach the code that reads a hostile file.
    if let Err(message) = close_inherited(args.close_by_listing()) {
        eprintln!("error: {message}");
        return ExitCode::from(EXIT_LIMIT);
    }
    if let Err(message) = apply_limits(&args.limits) {
        eprintln!("error: {message}");
        return ExitCode::from(EXIT_LIMIT);
    }
    // Before the network filter, because the set-up of Landlock uses system calls of its own.
    if let Err(message) = limit_reads(&args) {
        eprintln!("error: {message}");
        return ExitCode::from(EXIT_LIMIT);
    }
    // After the limits, before the first byte of the request: a hostile file never meets a worker with a network.
    if let Err(error) = crate::sandbox::deny_network() {
        eprintln!("error: the network filter did not start: {error}");
        return ExitCode::from(EXIT_LIMIT);
    }
    let collector = Collector::default();
    // The default subscriber of this process only: the worker is a process of its own, made for one conversion.
    if tracing::subscriber::set_global_default(subscriber(collector.clone())).is_err() {
        eprintln!("error: the degradation collector did not start");
        return ExitCode::from(EXIT_COLLECTOR);
    }
    // A statement of its own: the lock of stdin ends here, so that an operation can read stdin again (`test.gate`).
    let request = read_request(&mut std::io::stdin().lock(), MAX_INPUT_BYTES);
    let reply = match request {
        Ok((request, data)) => handle(request.op, data, args.sheet_cells),
        Err(error) => Err(error),
    };
    match write_answer(&mut std::io::stdout().lock(), reply, collector.take()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: the answer was not written: {error}");
            ExitCode::FAILURE
        }
    }
}

/// The arguments of the worker.
#[derive(Debug)]
struct Args {
    limits: Limits,
    /// The sheet budget of the conversion, from `--memory-mb` (`sheet_cell_budget`).
    sheet_cells: usize,
    read_limit: ReadLimit,
    /// False with `--landlock-optional`: on a kernel with no Landlock the worker runs with no read limit.
    require_landlock: bool,
    /// `--test-landlock-unsupported` (test-support only): the worker acts as on a kernel with no Landlock.
    #[cfg(feature = "test-support")]
    landlock_unsupported: bool,
    /// `--test-close-by-listing` (test-support only): the worker closes its descriptors by the listing, as on a kernel
    /// with no `close_range`.
    #[cfg(feature = "test-support")]
    close_by_listing: bool,
}

impl Args {
    /// True when the descriptors are closed by the listing even where `close_range` exists. Only a test-support build
    /// can ask for it.
    #[cfg(feature = "test-support")]
    fn close_by_listing(&self) -> bool {
        self.close_by_listing
    }

    /// False: a product build has no test argument.
    #[cfg(not(feature = "test-support"))]
    fn close_by_listing(&self) -> bool {
        false
    }
}

/// Limit the reads of the worker (`read_limit`). A kernel with no Landlock is an error unless `--landlock-optional` is
/// given (fail closed). On a system other than Linux there is no limit (ruling 6).
fn limit_reads(args: &Args) -> Result<(), String> {
    // The test argument acts only where Landlock exists: on another system the worker never limits its reads.
    #[cfg(feature = "test-support")]
    let applied = if args.landlock_unsupported && cfg!(target_os = "linux") {
        Ok(Applied::KernelWithout)
    } else {
        read_limit::apply(&args.read_limit)
    };
    #[cfg(not(feature = "test-support"))]
    let applied = read_limit::apply(&args.read_limit);
    match applied? {
        Applied::Limited | Applied::NotLinux => Ok(()),
        Applied::KernelWithout if !args.require_landlock => Ok(()),
        Applied::KernelWithout => Err("the kernel has no Landlock, and the read limit is required".to_string()),
    }
}

/// `--memory-mb N --cpu-ms N --tmpdir PATH` in any order, each once, the numbers each at least 1 and the path absolute;
/// then zero or more `--read-dir PATH` (absolute), and `--landlock-optional` at most once.
fn parse_args(args: impl Iterator<Item = OsString>) -> Result<Args, String> {
    let mut memory_mb = None;
    let mut cpu_ms = None;
    let mut tmpdir = None;
    let mut read_dirs = Vec::new();
    let mut landlock_optional = false;
    #[cfg(feature = "test-support")]
    let mut landlock_unsupported = false;
    #[cfg(feature = "test-support")]
    let mut close_by_listing = false;
    let mut args = args;
    while let Some(name) = args.next() {
        let slot = match name.to_str() {
            Some("--memory-mb") => &mut memory_mb,
            Some("--cpu-ms") => &mut cpu_ms,
            Some(flag @ ("--tmpdir" | "--read-dir")) => {
                let path = args.next().map(PathBuf::from).filter(|path| path.is_absolute());
                let path = path.ok_or_else(|| format!("the value of {flag} is missing or not an absolute path"))?;
                if flag == "--read-dir" {
                    read_dirs.push(path);
                } else if tmpdir.replace(path).is_some() {
                    return Err("--tmpdir is repeated".to_string());
                }
                continue;
            }
            Some("--landlock-optional") if !landlock_optional => {
                landlock_optional = true;
                continue;
            }
            #[cfg(feature = "test-support")]
            Some("--test-landlock-unsupported") if !landlock_unsupported => {
                landlock_unsupported = true;
                continue;
            }
            #[cfg(feature = "test-support")]
            Some("--test-close-by-listing") if !close_by_listing => {
                close_by_listing = true;
                continue;
            }
            _ => return Err(format!("unknown or repeated argument {name:?}")),
        };
        let value = args.next().and_then(|value| value.to_str().and_then(|text| text.parse::<u64>().ok()));
        match value {
            Some(value) if value >= 1 && slot.is_none() => *slot = Some(value),
            _ => return Err(format!("the value of {name:?} is missing, repeated, or not a number of at least 1")),
        }
    }
    let (Some(memory_mb), Some(cpu_ms), Some(tmpdir)) = (memory_mb, cpu_ms, tmpdir) else {
        return Err("--memory-mb, --cpu-ms and --tmpdir are each needed".to_string());
    };
    let memory_bytes = memory_mb.checked_mul(1024 * 1024).ok_or("--memory-mb is too large")?;
    Ok(Args {
        // `RLIMIT_CPU` is in seconds, so a part of a second is rounded up.
        limits: Limits { memory_bytes, cpu_seconds: cpu_ms.div_ceil(1000), file_bytes: MAX_OUTPUT_BYTES },
        sheet_cells: sheet_cell_budget(memory_mb),
        read_limit: ReadLimit { tmpdir, read_dirs },
        require_landlock: !landlock_optional,
        #[cfg(feature = "test-support")]
        landlock_unsupported,
        #[cfg(feature = "test-support")]
        close_by_listing,
    })
}

/// Close each descriptor above 2. On Linux one `close_range` call does it. A kernel older than 5.9 has no
/// `close_range` (`ENOSYS`), and an old seccomp profile of a container refuses it (`EPERM`); then, as on macOS (which
/// has no `close_range` and no `closefrom`), the worker lists its descriptors (`/proc/self/fd`, `/dev/fd`) and closes
/// each one above 2. `by_listing` (a test-support argument) takes the listing on Linux too.
///
/// This is the one unsafe function of the workspace outside ferrobase-js.
#[cfg(unix)]
#[allow(unsafe_code, reason = "approved by the owner 2026-12-19: the close of the inherited descriptors")]
fn close_inherited(by_listing: bool) -> Result<(), String> {
    // SAFETY: unsafe approved by the owner 2026-12-19 (.superpowers/owner-unsafe-approval-2026-12-19.txt) for closing
    // inherited descriptors. The approval covers both paths of this item: the raw `close_range` call (Linux), and the
    // loop of `libc::close` over the listed descriptors (macOS, and the Linux fallback after ENOSYS or EPERM); the
    // owner confirmed on 2026-12-20 that the approval of 2026-12-19 covers the listing loop. `run` is the first step of
    // the process's main (ruling 7), and this close is its first step after the argument parse, so no other thread
    // exists yet, and no Rust object owns a descriptor above 2 at this point: the standard streams are 0, 1 and 2, the
    // parse opens nothing, and the listing below is dropped before the first close. So no `File` or `OwnedFd` can later
    // use or close a number that this function closed. The calls take integers only, no pointer.
    #[cfg(target_os = "linux")]
    if !by_listing {
        let (first, last, flags): (libc::c_uint, libc::c_uint, libc::c_uint) = (3, libc::c_uint::MAX, 0);
        // The raw system call, so that the close works on each libc (the wrapper needs glibc 2.34).
        if unsafe { libc::syscall(libc::SYS_close_range, first, last, flags) } == 0 {
            return Ok(());
        }
        let error = std::io::Error::last_os_error();
        // No `EINTR` is possible here: the process has installed no signal handler yet, so no signal can interrupt
        // the call and return to it (a signal with the default action ends or stops the process).
        if !matches!(error.raw_os_error(), Some(libc::ENOSYS | libc::EPERM)) {
            return Err(format!("the inherited descriptors were not closed: {error}"));
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = by_listing;
    let dir = if cfg!(target_os = "linux") { "/proc/self/fd" } else { "/dev/fd" };
    let mut numbers = Vec::new();
    let entries = std::fs::read_dir(dir).map_err(|error| format!("{dir} was not listed: {error}"))?;
    for entry in entries {
        let entry = entry.map_err(|error| format!("{dir} was not listed: {error}"))?;
        if let Some(number) = entry.file_name().to_str().and_then(|name| name.parse::<libc::c_int>().ok()) {
            numbers.push(number);
        }
    }
    // The listing is closed now. Its own descriptor is in the list, so its close gives `EBADF`, which is not an error.
    for number in numbers.into_iter().filter(|number| *number > 2) {
        if unsafe { libc::close(number) } != 0 {
            let error = std::io::Error::last_os_error();
            if error.raw_os_error() != Some(libc::EBADF) {
                return Err(format!("the inherited descriptor {number} was not closed: {error}"));
            }
        }
    }
    Ok(())
}

#[cfg(not(unix))]
fn close_inherited(_by_listing: bool) -> Result<(), String> {
    Err("the worker needs a Unix system to close its descriptors".to_string())
}

#[cfg(unix)]
fn apply_limits(limits: &Limits) -> Result<(), String> {
    use nix::sys::resource::{Resource, setrlimit};
    for (resource, value) in [
        (Resource::RLIMIT_AS, limits.memory_bytes),
        (Resource::RLIMIT_CPU, limits.cpu_seconds),
        (Resource::RLIMIT_FSIZE, limits.file_bytes),
        // No core file: the core of a killed worker would hold the document.
        (Resource::RLIMIT_CORE, 0),
    ] {
        match setrlimit(resource, value, value) {
            Ok(()) => {}
            // macOS refuses each finite address-space limit with EINVAL (a process there already maps more than any
            // sane limit), so the limit does not exist on macOS (ruling 6, fact B3). Linux, the deployment target,
            // never takes this arm.
            Err(nix::errno::Errno::EINVAL) if cfg!(target_os = "macos") && resource == Resource::RLIMIT_AS => {}
            Err(error) => return Err(format!("{resource:?} cannot be set: {error}")),
        }
    }
    Ok(())
}

#[cfg(not(unix))]
fn apply_limits(_limits: &Limits) -> Result<(), String> {
    Err("the worker needs a Unix system to set its limits".to_string())
}

fn failed(message: &str) -> WorkerError {
    WorkerError::Failed { message: message.to_string() }
}

/// The header frame, then the data frames of the operation: one input file, or the model of `write` and then its
/// source. The data frames of one request hold at most `limit` bytes together (`MAX_INPUT_BYTES`; a unit test gives a
/// small one).
fn read_request(input: &mut impl Read, limit: u64) -> Result<(Request, Vec<Vec<u8>>), WorkerError> {
    let header = read_frame(input, MAX_HEADER_BYTES).map_err(|error| frame_failure("the request header", &error))?;
    let request: Request = ferrobase_json::from_slice(&header).map_err(|_| failed("the request header is not valid"))?;
    let mut data = Vec::new();
    let mut room = limit;
    for _ in 0..data_frames(&request.op) {
        let frame = read_frame(input, room).map_err(|error| frame_failure("the request data", &error))?;
        room = room.saturating_sub(u64::try_from(frame.len()).unwrap_or(u64::MAX));
        data.push(frame);
    }
    Ok((request, data))
}

/// The number of data frames that follow the header of `op`.
fn data_frames(op: &Op) -> usize {
    match op {
        Op::File { .. } | Op::Text { .. } | Op::Read { .. } => 1,
        Op::Write { has_source, .. } => 1 + usize::from(*has_source),
        #[cfg(feature = "test-support")]
        Op::TestPeak { .. } => 1,
        #[cfg(feature = "test-support")]
        _ => 0,
    }
}

fn frame_failure(what: &str, error: &FrameError) -> WorkerError {
    failed(&format!("{what} was not read: {error}"))
}

fn write_answer(out: &mut impl Write, reply: Result<Vec<u8>, WorkerError>, warnings: Vec<Degradation>) -> Result<(), FrameError> {
    let (answer, data) = match reply {
        Ok(data) => (Answer { ok: true, warnings, error: None, has_data: true }, Some(data)),
        Err(error) => (Answer { ok: false, warnings, error: Some(cut_error(error)), has_data: false }, None),
    };
    let header = serde_json::to_vec(&answer).map_err(std::io::Error::other)?;
    write_frame(out, &header)?;
    if let Some(data) = data {
        write_frame(out, &data)?;
    }
    out.flush()?;
    Ok(())
}

/// Run one operation, with the sheet budget `sheet_cells`. Each failure is an answer; nothing here panics.
fn handle(op: Op, data: Vec<Vec<u8>>, sheet_cells: usize) -> Result<Vec<u8>, WorkerError> {
    // `read_request` read the number of frames that the operation takes.
    let mut frames = data.into_iter();
    let first = frames.next().unwrap_or_default();
    match op {
        Op::File { from, to } => convert_bytes(&from, &to, &first, sheet_cells),
        Op::Text { format } => convert_bytes(&format, "text", &first, sheet_cells),
        Op::Read { format } => read_model(format, &first, sheet_cells),
        Op::Write { format, has_source } => write_model(format, &first, frames.next().filter(|_| has_source)),
        #[cfg(feature = "test-support")]
        Op::TestPeak { from, to } => test_ops::peak(&from, &to, &first, sheet_cells),
        #[cfg(feature = "test-support")]
        test_op => test_ops::run(test_op),
    }
}

/// The model of the file `input` as JSON, in the form of omnidoc (spec ruling 47): Ferrobase adds no field and no
/// wrapper. An xlsx model whose sheets hold more than `sheet_cells` cells together is `TooLarge`.
fn read_model(format: ModelFormat, input: &[u8], sheet_cells: usize) -> Result<Vec<u8>, WorkerError> {
    match format {
        ModelFormat::Xlsx => {
            let workbook = omnidoc_xlsx::Workbook::open_bytes(input).map_err(|error| model_failure(&error))?;
            within_budget(&workbook, sheet_cells)?;
            model_json(&workbook)
        }
        ModelFormat::Docx => {
            // The model keeps the XML that it does not read (`RawXml`, `Kept`), so that a `write` into the source gives
            // it back; a caller can so put any XML into its own output (accepted by ruling).
            let options = omnidoc_docx::ReadOptions { keep_unknown: true };
            let document = omnidoc_docx::Document::open_bytes_with(input, options).map_err(|error| model_failure(&error))?;
            model_json(&document)
        }
    }
}

/// `TooLarge` when the sheets of `workbook` hold more than `sheet_cells` cells together. The JSON form of a sheet
/// writes each place of its range (`rows` x `cols`), also an empty one, so a small file with a far cell gives a large
/// model; the reader has no budget of its own.
fn within_budget(workbook: &omnidoc_xlsx::Workbook, sheet_cells: usize) -> Result<(), WorkerError> {
    let cells = workbook.sheets.iter().fold(0usize, |sum, sheet| sum.saturating_add(sheet.cells.rows().saturating_mul(sheet.cells.cols())));
    if cells > sheet_cells {
        return Err(WorkerError::TooLarge {
            message: format!("the sheets of the model hold {cells} cells, past the limit of {sheet_cells} cells"),
        });
    }
    Ok(())
}

/// The JSON text of a model, at most `MAX_OUTPUT_BYTES`.
fn model_json(model: &impl serde::Serialize) -> Result<Vec<u8>, WorkerError> {
    let mut out = BoundedOutput { bytes: Vec::new(), limit: MAX_OUTPUT_BYTES };
    serde_json::to_writer(&mut out, model).map_err(|error| {
        // `BoundedOutput` is the only source of an I/O error here.
        if error.is_io() { failed("the model is over the output limit") } else { failed("the model was not serialized") }
    })?;
    Ok(out.bytes)
}

/// The JSON `model` as a file: into `source` when it is given, else into a new file (rulings 15 and 16). The source
/// keeps each part that the model does not change with its stored bytes.
fn write_model(format: ModelFormat, model: &[u8], source: Option<Vec<u8>>) -> Result<Vec<u8>, WorkerError> {
    match format {
        ModelFormat::Xlsx => {
            let workbook: omnidoc_xlsx::Workbook = model_of(model)?;
            let mut file = match source {
                Some(source) => omnidoc_xlsx::File::edit(source).map_err(|error| model_failure(&error))?,
                None => omnidoc_xlsx::File::new(),
            };
            file.apply_workbook(&workbook).map_err(|error| model_failure(&error))?;
            let bytes = file.save().map_err(|error| model_failure(&error))?;
            within_output(bytes, MAX_OUTPUT_BYTES)
        }
        ModelFormat::Docx => {
            let document: omnidoc_docx::Document = model_of(model)?;
            let bytes = match source {
                // The editor reads the source with `keep_unknown`, as `read` does, so the model and the source agree.
                Some(source) => {
                    let mut editor = omnidoc_docx::Editor::open(&source).map_err(|error| model_failure(&error))?;
                    editor.set_document(document);
                    editor.save()
                }
                None => document.to_bytes(),
            }
            .map_err(|error| model_failure(&error))?;
            within_output(bytes, MAX_OUTPUT_BYTES)
        }
    }
}

/// `bytes` when they hold at most `limit` bytes (`MAX_OUTPUT_BYTES`; a unit test gives a small one), else `Failed`.
fn within_output(bytes: Vec<u8>, limit: u64) -> Result<Vec<u8>, WorkerError> {
    if u64::try_from(bytes.len()).is_ok_and(|length| length <= limit) { Ok(bytes) } else { Err(failed("the output is over the limit")) }
}

/// The value of the JSON `model`. A model that does not deserialize is `Failed` with the path of the field, the kind of
/// the error and its place. The message of serde can quote the model, so it is not in the text; the service puts this
/// text only in its log line (bounded), never in the answer to the caller.
fn model_of<T: serde::de::DeserializeOwned>(model: &[u8]) -> Result<T, WorkerError> {
    // A docx model nests deeper than the recursion limit of serde_json (128), so this one parse has no limit, and the
    // scan bounds the depth first.
    if !depth_within(model, MAX_MODEL_DEPTH) {
        return Err(failed(&format!("the model is nested deeper than {MAX_MODEL_DEPTH} levels")));
    }
    // The parse turns the recursion limit off, so it keeps its own deserializer; the token check runs first. Its
    // message names only the fixed token.
    ferrobase_json::check_text(model).map_err(|error| failed(&error.to_string()))?;
    let mut deserializer = serde_json::Deserializer::from_slice(model);
    deserializer.disable_recursion_limit();
    let value = serde_path_to_error::deserialize(&mut deserializer).map_err(|error| {
        let (path, inner) = (error.path().to_string(), error.into_inner());
        let (kind, line, column) = (inner.classify(), inner.line(), inner.column());
        failed(&format!("the model does not deserialize at {path}: a {kind:?} error at line {line}, column {column}"))
    })?;
    deserializer.end().map_err(|_| failed("the model has more text after its value"))?;
    Ok(value)
}

fn unsupported(message: &str) -> WorkerError {
    WorkerError::UnsupportedFormat { message: message.to_string() }
}

fn parse_format(name: &str) -> Result<omnidoc::Format, WorkerError> {
    // Each refusal of a name is an unsupported format, whatever kind omnidoc gives it (an unknown word is not one).
    omnidoc::Format::parse(name).map_err(|error| unsupported(&error.to_string()))
}

fn from_omnidoc(error: &omnidoc::Error) -> WorkerError {
    match error.kind() {
        omnidoc::ErrorKind::UnsupportedFormat => unsupported(&error.to_string()),
        // The text of the error alone can be only the step ("read CSV"); its sources name the limit.
        omnidoc::ErrorKind::TooLarge => WorkerError::TooLarge { message: with_sources(error) },
        _ => failed(&error.to_string()),
    }
}

/// The text of `error` and of each of its sources, joined with `: `. The answer cuts it to `MAX_ANSWER_TEXT`.
fn with_sources(error: &dyn std::error::Error) -> String {
    let mut text = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        text.push_str(": ");
        text.push_str(&cause.to_string());
        source = cause.source();
    }
    text
}

/// The cells of the sheet budget for each MiB of `convert.memoryMb`. A laid-out cell takes about 4.6 KiB (measured on
/// Linux), so 128 cells a MiB use about 60 % of the memory limit for the cells.
pub const SHEET_CELLS_PER_MIB: u64 = 128;

/// The most cells that the sheets of an input may hold in one conversion, summed over the sheets, for a worker with a
/// memory limit of `memory_mb`: `memory_mb` x `SHEET_CELLS_PER_MIB`, at most omnidoc's own cap
/// `omnidoc_xlsx::MAX_GRID_CELLS` (8,388,608). At the default 1,024 MiB it is 131,072 cells (about 645 MiB at the
/// peak). It is omnidoc's `OpenOptions::sheet_cell_budget` for an XLSX, XLS, CSV or TSV input, and the bound of the
/// dense grid of an xlsx model (`read`). With omnidoc's cap, an 11 KB hostile .xls of 310,284 cells took 1.5 GiB.
pub fn sheet_cell_budget(memory_mb: u64) -> usize {
    let cells = usize::try_from(memory_mb.saturating_mul(SHEET_CELLS_PER_MIB)).unwrap_or(usize::MAX);
    cells.min(omnidoc_xlsx::MAX_GRID_CELLS)
}

/// `error` as the error of the worker: `TooLarge` when the error or one of its sources is a size limit of the docx,
/// xlsx or zip crates of omnidoc, else `Failed`.
fn model_failure(error: &(dyn std::error::Error + 'static)) -> WorkerError {
    let mut cause = Some(error);
    while let Some(current) = cause {
        let too_large = matches!(current.downcast_ref(), Some(omnidoc_zip::Error::TooLarge))
            || matches!(current.downcast_ref(), Some(omnidoc_docx::Error::TooLarge(_)))
            || matches!(current.downcast_ref(), Some(omnidoc_xlsx::Error::GridTooLarge { .. }));
        if too_large {
            return WorkerError::TooLarge { message: with_sources(error) };
        }
        cause = current.source();
    }
    failed(&error.to_string())
}

/// One conversion of bytes to bytes. A format that omnidoc does not know, or a pair that it does not convert, is
/// `UnsupportedFormat`; a file over a size limit of omnidoc (such as the sheet budget `sheet_cells`) is `TooLarge`;
/// each other failure, and an output over `MAX_OUTPUT_BYTES`, is `Failed`.
fn convert_bytes(from: &str, to: &str, input: &[u8], sheet_cells: usize) -> Result<Vec<u8>, WorkerError> {
    let from = parse_format(from)?;
    let to = parse_format(to)?;
    omnidoc::can_convert(from, to).map_err(|error| from_omnidoc(&error))?;
    let mut out = BoundedOutput { bytes: Vec::new(), limit: MAX_OUTPUT_BYTES };
    let mut open = omnidoc::OpenOptions::default().sheet_cell_budget(sheet_cells);
    // HTML to PDF is a print: pages (816 x 1056 pt when `@page` gives no size: US Letter, 4/3 too large, omnidoc issue
    // 218) and `@media print`.
    if from == omnidoc::Format::Html && to == omnidoc::Format::Pdf {
        open = open.default_paged().print_media();
    }
    let options = omnidoc::ConvertOptions { from, to, open, ..Default::default() };
    omnidoc::convert(input, &mut out, &options).map_err(|error| from_omnidoc(&error))?;
    Ok(out.bytes)
}

/// An output that refuses bytes past its limit, so that a hostile file cannot make the worker hold more.
struct BoundedOutput {
    bytes: Vec<u8>,
    limit: u64,
}

impl Write for BoundedOutput {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if (self.bytes.len() + buf.len()) as u64 > self.limit {
            return Err(std::io::Error::other("the output is over the limit"));
        }
        self.bytes.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// The operations that pass a limit on purpose. A product build has none of them.
#[cfg(feature = "test-support")]
mod test_ops {
    use super::{WorkerError, failed};
    use crate::request::Op;

    pub(super) fn run(op: Op) -> Result<Vec<u8>, WorkerError> {
        match op {
            Op::TestAlloc { bytes } => alloc(bytes),
            Op::TestSpin => spin(),
            Op::TestHang => hang(),
            Op::TestFds => fds(),
            Op::TestEnv => env_names(),
            Op::TestLimits => limits(),
            Op::TestConnect { port } => connect(port),
            Op::TestGate => gate(),
            Op::TestTmpdir => tmpdir(),
            Op::TestBadFrame { header, length, body } => bad_frame(header.as_deref(), length, body),
            Op::TestAnswer { header, data } => raw_answer(&header, data.as_deref()),
            Op::TestRead { path } => read(&path),
            Op::TestCrash => std::process::abort(),
            Op::TestKill { pid } => kill(pid),
            Op::TestPgid => pgid(),
            _ => Err(failed("not a test operation")),
        }
    }

    /// The conversion of `file`, then the kind of its error (or null) and the peak resident set size of this process.
    pub(super) fn peak(from: &str, to: &str, input: &[u8], sheet_cells: usize) -> Result<Vec<u8>, WorkerError> {
        let (error, message) = match super::convert_bytes(from, to, input, sheet_cells) {
            Ok(_) => (None, None),
            Err(WorkerError::UnsupportedFormat { message }) => (Some("unsupported_format"), Some(message)),
            Err(WorkerError::TooLarge { message }) => (Some("too_large"), Some(message)),
            Err(WorkerError::Failed { message }) => (Some("failed"), Some(message)),
        };
        let report = serde_json::json!({ "error": error, "message": message, "peakBytes": peak_resident_bytes()? });
        serde_json::to_vec(&report).map_err(|error| failed(&error.to_string()))
    }

    /// The highest resident set size of this process since its exec, in bytes: `VmHWM` of `/proc/self/status` (the
    /// read limit lets test-support read it). Not `ru_maxrss`: on Linux it keeps the peak of the parent's memory across
    /// the spawn, so a large test process looks like a large worker.
    #[cfg(target_os = "linux")]
    fn peak_resident_bytes() -> Result<u64, WorkerError> {
        let status = std::fs::read_to_string("/proc/self/status").map_err(|error| failed(&error.to_string()))?;
        high_water_bytes(&status).ok_or_else(|| failed("/proc/self/status has no VmHWM line"))
    }

    /// The `VmHWM` line of a `/proc/<pid>/status` text (`VmHWM:\t  1234 kB`), in bytes.
    #[cfg(any(test, target_os = "linux"))]
    fn high_water_bytes(status: &str) -> Option<u64> {
        let value = status.lines().find_map(|line| line.strip_prefix("VmHWM:"))?;
        let kib = value.trim().strip_suffix("kB")?.trim_end().parse::<u64>().ok()?;
        kib.checked_mul(1024)
    }

    /// The highest resident set size of this process, in bytes (`ru_maxrss`: bytes on macOS, KiB on the other systems).
    /// No test reads it as a bound here: these systems do not enforce the memory limit.
    #[cfg(all(unix, not(target_os = "linux")))]
    fn peak_resident_bytes() -> Result<u64, WorkerError> {
        use nix::sys::resource::{UsageWho, getrusage};
        let usage = getrusage(UsageWho::RUSAGE_SELF).map_err(|error| failed(&error.to_string()))?;
        let raw = u64::try_from(usage.max_rss()).map_err(|_| failed("the peak is negative"))?;
        Ok(if cfg!(target_os = "macos") { raw } else { raw.saturating_mul(1024) })
    }

    #[cfg(not(unix))]
    fn peak_resident_bytes() -> Result<u64, WorkerError> {
        Err(failed("no peak on this system"))
    }

    /// Wait for one byte on stdin, which the service writes when the test opens its gate.
    fn gate() -> Result<Vec<u8>, WorkerError> {
        use std::io::Read;
        let mut byte = [0u8; 1];
        std::io::stdin().lock().read_exact(&mut byte).map_err(|error| failed(&error.to_string()))?;
        Ok(b"gate".to_vec())
    }

    /// An answer of the test's own: the header frame and the data frame as given. The process exits here.
    fn raw_answer(header: &str, data: Option<&str>) -> Result<Vec<u8>, WorkerError> {
        use std::io::Write;
        let mut out = std::io::stdout().lock();
        let mut written = super::write_frame(&mut out, header.as_bytes());
        if let Some(data) = data {
            written = written.and_then(|()| super::write_frame(&mut out, data.as_bytes()));
        }
        let flushed = written.is_ok() && out.flush().is_ok();
        std::process::exit(i32::from(!flushed))
    }

    /// The path of `TMPDIR`, the permission bits of that directory, and the current directory.
    #[cfg(unix)]
    fn tmpdir() -> Result<Vec<u8>, WorkerError> {
        use std::os::unix::fs::PermissionsExt;
        let path = std::env::var_os("TMPDIR").ok_or_else(|| failed("TMPDIR is not set"))?;
        let mode = std::fs::metadata(&path).map_err(|error| failed(&error.to_string()))?.permissions().mode() & 0o7777;
        let current = std::env::current_dir().map_err(|error| failed(&error.to_string()))?;
        let report = serde_json::json!({
            "path": std::path::Path::new(&path).to_string_lossy(),
            "mode": mode,
            "current": current.to_string_lossy(),
        });
        serde_json::to_vec(&report).map_err(|error| failed(&error.to_string()))
    }

    #[cfg(not(unix))]
    fn tmpdir() -> Result<Vec<u8>, WorkerError> {
        Err(failed("no modes on this system"))
    }

    /// A hostile answer: the frame of `header` when it is given, then a frame length, `body` bytes, and no valid
    /// answer. The process exits here.
    fn bad_frame(header: Option<&str>, length: u64, body: u64) -> Result<Vec<u8>, WorkerError> {
        use std::io::{Read, Write};
        let mut out = std::io::stdout().lock();
        let header = header.map_or(Ok(()), |header| super::write_frame(&mut out, header.as_bytes()).map_err(std::io::Error::other));
        let written = header
            .and_then(|()| out.write_all(&length.to_be_bytes()))
            .and_then(|()| std::io::copy(&mut std::io::repeat(b'x').take(body), &mut out).map(|_| ()))
            .and_then(|()| out.flush());
        std::process::exit(i32::from(written.is_err()))
    }

    /// Allocate and touch each byte, so that the pages are really mapped. A refused allocation is an answer.
    fn alloc(bytes: u64) -> Result<Vec<u8>, WorkerError> {
        let length = usize::try_from(bytes).map_err(|_| failed("the size does not fit"))?;
        let mut block: Vec<u8> = Vec::new();
        block.try_reserve_exact(length).map_err(|error| failed(&format!("the allocation was refused: {error}")))?;
        block.resize(length, 1);
        Ok(std::hint::black_box(block).len().to_string().into_bytes())
    }

    /// The names of the environment variables (a count would hide a variable that the system adds, as macOS does).
    fn env_names() -> Result<Vec<u8>, WorkerError> {
        let names: Vec<String> = std::env::vars_os().map(|(name, _)| name.to_string_lossy().into_owned()).collect();
        serde_json::to_vec(&names).map_err(|error| failed(&error.to_string()))
    }

    /// One connect to the loopback address. The answer is the error kind and the raw OS error, or `connected`.
    fn connect(port: u16) -> Result<Vec<u8>, WorkerError> {
        let report = match std::net::TcpStream::connect(("127.0.0.1", port)) {
            Ok(_) => serde_json::json!({ "connected": true }),
            Err(error) => serde_json::json!({
                "connected": false,
                "kind": format!("{:?}", error.kind()),
                "os": error.raw_os_error(),
            }),
        };
        serde_json::to_vec(&report).map_err(|error| failed(&error.to_string()))
    }

    /// One read of the file `path`. A refusal (`EACCES`, the read limit) is a WARN event too, so that it is in the
    /// degradations of the answer with its path.
    fn read(path: &str) -> Result<Vec<u8>, WorkerError> {
        let report = match std::fs::read(path) {
            Ok(bytes) => serde_json::json!({ "read": true, "bytes": bytes.len() }),
            Err(error) => {
                if error.kind() == std::io::ErrorKind::PermissionDenied {
                    tracing::warn!("the read limit refused a read of {path}");
                }
                serde_json::json!({ "read": false, "kind": format!("{:?}", error.kind()), "os": error.raw_os_error() })
            }
        };
        serde_json::to_vec(&report).map_err(|error| failed(&error.to_string()))
    }

    fn spin() -> Result<Vec<u8>, WorkerError> {
        let mut counter = 0u64;
        loop {
            counter = std::hint::black_box(counter.wrapping_add(1));
        }
    }

    fn hang() -> Result<Vec<u8>, WorkerError> {
        std::io::copy(&mut std::io::stdin().lock(), &mut std::io::sink()).map_err(|error| failed(&error.to_string()))?;
        Ok(Vec::new())
    }

    /// The open descriptors, without the one that the listing itself holds. That one is the only entry that is a
    /// directory when it is followed (`/proc/self/fd/N` and `/dev/fd/N`).
    fn fds() -> Result<Vec<u8>, WorkerError> {
        let dir = ["/proc/self/fd", "/dev/fd"]
            .into_iter()
            .find(|dir| std::path::Path::new(dir).is_dir())
            .ok_or_else(|| failed("no descriptor list"))?;
        let mut numbers = Vec::new();
        for entry in std::fs::read_dir(dir).map_err(|error| failed(&error.to_string()))? {
            let entry = entry.map_err(|error| failed(&error.to_string()))?;
            let Some(number) = entry.file_name().to_str().and_then(|name| name.parse::<u64>().ok()) else { continue };
            if std::fs::metadata(entry.path()).is_ok_and(|meta| meta.is_dir()) {
                continue;
            }
            numbers.push(number);
        }
        numbers.sort_unstable();
        serde_json::to_vec(&numbers).map_err(|error| failed(&error.to_string()))
    }

    #[cfg(unix)]
    fn limits() -> Result<Vec<u8>, WorkerError> {
        use nix::sys::resource::{Resource, getrlimit};
        let soft = |resource| getrlimit(resource).map(|(soft, _)| soft).map_err(|error| failed(&error.to_string()));
        let report = serde_json::json!({
            "as": soft(Resource::RLIMIT_AS)?,
            "cpu": soft(Resource::RLIMIT_CPU)?,
            "fsize": soft(Resource::RLIMIT_FSIZE)?,
            "core": soft(Resource::RLIMIT_CORE)?,
        });
        serde_json::to_vec(&report).map_err(|error| failed(&error.to_string()))
    }

    #[cfg(not(unix))]
    fn limits() -> Result<Vec<u8>, WorkerError> {
        Err(failed("no limits on this system"))
    }

    /// `kill(pid, 0)`: the kernel checks the signal and sends none. The answer is the errno, 0 when the call passed. With
    /// the filter on Linux, another pid gives `EPERM` (ruling 22).
    #[cfg(unix)]
    fn kill(pid: Option<i32>) -> Result<Vec<u8>, WorkerError> {
        use nix::sys::signal::kill;
        use nix::unistd::{Pid, getpid};
        let target = pid.map_or_else(getpid, Pid::from_raw);
        let errno = match kill(target, None) {
            Ok(()) => 0,
            Err(errno) => errno as i32,
        };
        serde_json::to_vec(&serde_json::json!({ "errno": errno })).map_err(|error| failed(&error.to_string()))
    }

    #[cfg(not(unix))]
    fn kill(_pid: Option<i32>) -> Result<Vec<u8>, WorkerError> {
        Err(failed("no signals on this system"))
    }

    /// The pid and the process group of this process.
    #[cfg(unix)]
    fn pgid() -> Result<Vec<u8>, WorkerError> {
        use nix::unistd::{getpgrp, getpid};
        let report = serde_json::json!({ "pid": getpid().as_raw(), "pgid": getpgrp().as_raw() });
        serde_json::to_vec(&report).map_err(|error| failed(&error.to_string()))
    }

    #[cfg(not(unix))]
    fn pgid() -> Result<Vec<u8>, WorkerError> {
        Err(failed("no process groups on this system"))
    }

    #[cfg(test)]
    mod tests {
        use super::high_water_bytes;

        #[test]
        fn the_peak_is_the_vm_hwm_line() {
            let status = "Name:\tferrobase\nVmPeak:\t  900000 kB\nVmHWM:\t   28672 kB\nVmRSS:\t   20000 kB\n";
            assert_eq!(high_water_bytes(status), Some(28_672 * 1024));
            // The twins: no line, or a line with no unit, is no peak.
            assert_eq!(high_water_bytes("VmRSS:\t 1 kB\n"), None);
            assert_eq!(high_water_bytes("VmHWM:\t 1\n"), None);
        }
    }
}

/// The subscriber of the worker: `collector` gets the WARN and ERROR events only. The level filter turns each more
/// verbose event of omnidoc off at its callsite, so the worker does not record it. The filter is global (a layer of
/// its own), not a filter of the collector: the `enabled` of a subscriber with only a per-layer filter is true for a
/// filtered level, so the answer for a callsite would depend on the other dispatchers of the process.
fn subscriber(collector: Collector) -> impl Subscriber + Send + Sync {
    tracing_subscriber::registry().with(LevelFilter::WARN).with(collector)
}

/// The WARN and ERROR events of the conversion, which are its degradations (ruling 11).
#[derive(Clone, Default)]
struct Collector(Arc<Mutex<Collected>>);

#[derive(Default)]
struct Collected {
    items: Vec<Degradation>,
    more: u64,
}

impl Collector {
    /// The degradations so far, with the count of those over the bound as a last entry.
    fn take(&self) -> Vec<Degradation> {
        let mut collected = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let mut items = std::mem::take(&mut collected.items);
        if collected.more > 0 {
            items.push(Degradation { target: "ferrobase_convert".to_string(), message: format!("{} more", collected.more) });
        }
        items
    }
}

impl<S: Subscriber> Layer<S> for Collector {
    fn on_event(&self, event: &Event<'_>, _ctx: Context<'_, S>) {
        // The level filter of `subscriber` gives this layer the WARN and ERROR events only.
        let mut message = MessageVisitor::default();
        event.record(&mut message);
        let mut collected = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if collected.items.len() >= MAX_DEGRADATIONS {
            collected.more += 1;
            return;
        }
        // Each text is cut, so that the most degradations fit the answer header (`MAX_HEADER_BYTES`).
        let target = cut(event.metadata().target().to_string());
        collected.items.push(Degradation { target, message: cut(message.0) });
    }
}

#[derive(Default)]
struct MessageVisitor(String);

impl Visit for MessageVisitor {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        if field.name() == "message" {
            self.0 = format!("{value:?}");
        }
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        if field.name() == "message" {
            self.0 = value.to_string();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A `write` request with a source: the header frame, then a model frame of `model` bytes and a source frame of
    /// `source` bytes.
    fn write_request(model: usize, source: usize) -> Vec<u8> {
        let mut bytes = Vec::new();
        write_frame(&mut bytes, br#"{"op":{"write":{"format":"xlsx","hasSource":true}}}"#).unwrap();
        write_frame(&mut bytes, &vec![b'm'; model]).unwrap();
        write_frame(&mut bytes, &vec![b's'; source]).unwrap();
        bytes
    }

    // Each frame is under the limit, but the two together are over it.
    #[test]
    fn the_data_frames_share_one_input_limit() {
        let over = read_request(&mut std::io::Cursor::new(write_request(6, 6)), 10);
        assert!(matches!(over, Err(WorkerError::Failed { .. })), "result: {over:?}");
        // The twin: frames that fill the limit together pass.
        let (request, data) = read_request(&mut std::io::Cursor::new(write_request(5, 5)), 10).expect("the request is read");
        assert_eq!(request.op, Op::Write { format: ModelFormat::Xlsx, has_source: true });
        assert_eq!(data, [vec![b'm'; 5], vec![b's'; 5]]);
    }

    #[test]
    fn a_written_file_over_the_output_limit_is_refused() {
        let over = within_output(vec![0; 11], 10);
        assert!(matches!(over, Err(WorkerError::Failed { .. })), "result: {over:?}");
        // The twin: a file at the limit passes.
        assert_eq!(within_output(vec![0; 10], 10).expect("the file is at the limit").len(), 10);
    }

    // G139: HTML to PDF is a print layout on pages. The margin box comes from `@page`, `@media print` applies, and the
    // header row of a table repeats on each page of the table.
    #[test]
    fn html_to_pdf_uses_page_rules_and_print_media() {
        let rows: String = (0..80).map(|row| format!("<tr><td>row {row}</td></tr>")).collect();
        let html = format!(
            "<!DOCTYPE html><html><head><style>@page {{ size: A5; margin: 20mm; @top-center {{ content: \"HEAD\" }} }} \
             @media print {{ .screen {{ display: none }} }}</style></head><body><p class=\"screen\">SCREEN</p>\
             <table><thead><tr><th>COLUMN</th></tr></thead><tbody>{rows}</tbody></table>\
             <h2 style=\"break-before: page\">NEXT</h2></body></html>"
        );
        let pdf = convert_bytes("html", "pdf", html.as_bytes(), sheet_cell_budget(1024)).expect("the html converts");
        let document = omnidoc::Document::open_bytes(pdf.clone(), omnidoc::OpenOptions::default()).expect("the pdf opens");
        let pages = document.page_count();
        assert!(pages >= 3, "pages: {pages}");
        let text = convert_bytes("pdf", "text", &pdf, sheet_cell_budget(1024)).expect("the pdf gives its text");
        let text = String::from_utf8(text).expect("the text is UTF-8");
        assert!(!text.contains("SCREEN"), "the screen text is in the print: {text}");
        assert_eq!(text.matches("HEAD").count(), pages, "the margin box is on each page: {text}");
        // Each page but the last, which the heading starts, is a page of the table.
        assert_eq!(text.matches("COLUMN").count(), pages - 1, "the header row is on each table page: {text}");
    }

    #[test]
    fn the_bounded_output_refuses_bytes_past_its_limit() {
        let mut out = BoundedOutput { bytes: Vec::new(), limit: 10 };
        out.write_all(&[1; 6]).expect("the first part fits");
        assert!(out.write_all(&[2; 5]).is_err(), "one byte over the limit is refused");
        assert_eq!(out.bytes, [1; 6]);
        // The twin: the bytes that fill the limit exactly pass.
        out.write_all(&[3; 4]).expect("the output is at the limit");
        assert_eq!(out.bytes.len(), 10);
    }

    #[test]
    fn a_text_of_the_answer_is_cut_on_a_character_boundary() {
        let at = "é".repeat(MAX_ANSWER_TEXT);
        assert_eq!(cut(at.clone()), at, "a text at the limit is kept whole");
        let over = cut("é".repeat(MAX_ANSWER_TEXT + 1));
        assert_eq!(over.chars().count(), MAX_ANSWER_TEXT);
        assert_eq!(over, format!("{}...", "é".repeat(MAX_ANSWER_TEXT - 3)));
    }

    /// The degradations of `count` WARN events of `message`, collected as the worker collects them.
    fn collected(count: usize, message: &str) -> Vec<Degradation> {
        let collector = Collector::default();
        tracing::subscriber::with_default(subscriber(collector.clone()), || {
            for _ in 0..count {
                tracing::warn!("{message}");
            }
            tracing::info!("not a degradation");
        });
        collector.take()
    }

    // The level filter: an event more verbose than WARN is off at its callsite, and WARN and ERROR are on. A second
    // live dispatcher that takes each event (as the subscriber of another test on another thread) makes the interest
    // of a new callsite "sometimes", so the answer then comes from `enabled` of the worker's subscriber, not only from
    // the interest.
    #[test]
    fn the_subscriber_takes_warn_and_error_only() {
        let collector = Collector::default();
        let _other = tracing::Dispatch::new(tracing_subscriber::registry());
        tracing::subscriber::with_default(subscriber(collector.clone()), || {
            assert!(!tracing::enabled!(tracing::Level::INFO), "INFO is off");
            assert!(!tracing::enabled!(tracing::Level::DEBUG), "DEBUG is off");
            assert!(tracing::enabled!(tracing::Level::WARN) && tracing::enabled!(tracing::Level::ERROR), "the twin: WARN and ERROR are on");
            tracing::info!("info");
            tracing::error!("error");
        });
        let messages: Vec<String> = collector.take().into_iter().map(|item| item.message).collect();
        assert_eq!(messages, ["error"]);
    }

    #[test]
    fn the_degradations_are_bounded_in_count() {
        let at = collected(MAX_DEGRADATIONS, "lost");
        assert_eq!(at.len(), MAX_DEGRADATIONS, "the bound itself has no count entry");
        assert!(at.iter().all(|item| item.message == "lost"));
        let over = collected(MAX_DEGRADATIONS + 2, "lost");
        assert_eq!(over.len(), MAX_DEGRADATIONS + 1);
        assert_eq!(over[MAX_DEGRADATIONS], Degradation { target: "ferrobase_convert".to_string(), message: "2 more".to_string() });
    }

    #[test]
    fn a_degradation_message_is_cut() {
        let at = collected(1, &"x".repeat(MAX_ANSWER_TEXT));
        assert_eq!(at[0].message, "x".repeat(MAX_ANSWER_TEXT));
        let over = collected(1, &"x".repeat(MAX_ANSWER_TEXT + 1));
        assert_eq!(over[0].message, format!("{}...", "x".repeat(MAX_ANSWER_TEXT - 3)));
    }

    // The largest answer header that the worker writes: the most degradations, each with long texts of characters that
    // JSON writes as `\u0001`, the count entry, and a long error. The service reads it with `MAX_HEADER_BYTES`.
    #[test]
    fn the_largest_answer_header_fits_its_frame() {
        let worst = "\u{1}".repeat(4 * MAX_ANSWER_TEXT);
        let warnings = collected(MAX_DEGRADATIONS + 1, &worst);
        let mut out = Vec::new();
        write_answer(&mut out, Err(unsupported(&worst)), warnings).expect("the answer is written");
        let header = read_frame(&mut out.as_slice(), MAX_HEADER_BYTES);
        assert!(header.is_ok(), "the header is over MAX_HEADER_BYTES: {header:?}");
        let header = header.expect("checked above");
        let answer: Answer = serde_json::from_slice(&header).expect("the header is an answer");
        assert_eq!(answer.warnings.len(), MAX_DEGRADATIONS + 1);
        assert!(matches!(answer.error, Some(WorkerError::UnsupportedFormat { message }) if message.chars().count() == MAX_ANSWER_TEXT));
    }

    /// `levels` nested arrays around one number, as JSON text.
    fn nested_arrays(levels: usize) -> Vec<u8> {
        let mut text = vec![b'['; levels];
        text.push(b'1');
        text.extend(std::iter::repeat_n(b']', levels));
        text
    }

    // The scan of the worker: a model over the depth limit is refused before the parse, which has no recursion limit.
    #[test]
    fn a_model_over_the_depth_limit_is_refused_before_the_parse() {
        let over = model_of::<serde_json::Value>(&nested_arrays(MAX_MODEL_DEPTH + 1));
        assert!(matches!(&over, Err(WorkerError::Failed { message }) if message.contains("nested deeper")), "result: {over:?}");
        // The twin: a model at the limit is parsed, past the recursion limit of serde_json (128).
        let at = model_of::<serde_json::Value>(&nested_arrays(MAX_MODEL_DEPTH));
        assert!(at.is_ok(), "result: {:?}", at.map(|_| ()));
    }

    /// The error of omnidoc for the CSV `a,b` / `1,2` (four cells) under a cell budget of `budget`.
    fn csv_error(budget: usize) -> Option<omnidoc::Error> {
        let open = omnidoc::OpenOptions::default().sheet_cell_budget(budget);
        let options = omnidoc::ConvertOptions { from: omnidoc::Format::Csv, to: omnidoc::Format::Text, open, ..Default::default() };
        omnidoc::convert(&b"a,b\n1,2\n"[..], &mut Vec::new(), &options).err()
    }

    // A file that passes a size limit of omnidoc (`ErrorKind::TooLarge`) is `TooLarge`, not `Failed`.
    #[test]
    fn a_size_limit_of_omnidoc_is_too_large() {
        let error = csv_error(3).expect("four cells are over a budget of three");
        assert_eq!(error.kind(), omnidoc::ErrorKind::TooLarge, "error: {error}");
        let mapped = from_omnidoc(&error);
        // The text names the limit (from the source of the error), not only the step.
        assert!(
            matches!(&mapped, WorkerError::TooLarge { message } if message.contains("read CSV: ") && message.contains('3')),
            "mapped: {mapped:?}"
        );
        // The twins: the same CSV converts under a budget of four, and an error of another kind stays `Failed`.
        assert!(csv_error(4).is_none(), "four cells fit a budget of four");
        let other = convert_bytes("xlsx", "text", b"not a zip", sheet_cell_budget(1024));
        assert!(matches!(other, Err(WorkerError::Failed { .. })), "result: {other:?}");
    }

    /// A small CSV whose padded table has `rows` x `widest` cells: one row of `widest` fields, then `rows - 1` rows of
    /// one field. omnidoc counts the padded table against the budget before it pads.
    fn ragged_csv(rows: usize, widest: usize) -> Vec<u8> {
        let mut csv = vec![b','; widest.saturating_sub(1)];
        csv.push(b'\n');
        for _ in 1..rows {
            csv.extend_from_slice(b"a\n");
        }
        csv
    }

    // The worker opens each input with its sheet budget, well below omnidoc's default (owner order, Task 10a).
    #[test]
    fn the_worker_has_its_own_sheet_cell_budget() {
        let budget = sheet_cell_budget(1024);
        let widest = 1024;
        let over = ragged_csv(budget / widest + 1, widest);
        assert!(over.len() < 8 << 10, "the CSV is small: {} bytes", over.len());
        let result = convert_bytes("csv", "text", &over, budget);
        assert!(matches!(&result, Err(WorkerError::TooLarge { .. })), "result: {:?}", result.map(|text| text.len()));
        // The twin: a CSV of a few cells converts.
        let small = ragged_csv(3, 4);
        assert!(convert_bytes("csv", "text", &small, budget).is_ok(), "the small CSV converts");
    }

    // The budget follows `convert.memoryMb` (128 cells a MiB), up to omnidoc's own cap.
    #[test]
    fn the_sheet_budget_follows_the_memory_limit() {
        assert_eq!(sheet_cell_budget(64), 8_192);
        assert_eq!(sheet_cell_budget(1024), 131_072);
        assert_eq!(sheet_cell_budget(65_536), omnidoc_xlsx::MAX_GRID_CELLS);
        assert_eq!(sheet_cell_budget(u64::MAX), omnidoc_xlsx::MAX_GRID_CELLS, "the cap holds past the range of the key");
        let args = ["--memory-mb", "256", "--cpu-ms", "1000", "--tmpdir", "/tmp"].map(OsString::from);
        let parsed = parse_args(args.into_iter()).expect("the arguments parse");
        assert_eq!(parsed.sheet_cells, 32_768, "the worker takes the budget from --memory-mb");
    }

    /// An xlsx file whose one sheet has a value in `rows` x `cols`, so that its range is that size; and the cells of
    /// the range as the reader gives it.
    fn workbook_of(rows: i64, cols: i64) -> (Vec<u8>, usize) {
        let mut file = omnidoc_xlsx::File::new();
        let mut sheet = file.sheet("Sheet1").expect("the blank workbook has Sheet1");
        sheet.set_string(1, 1, "first").expect("a string is set");
        sheet.set_string(rows, cols, "far").expect("a string is set");
        drop(sheet);
        let bytes = file.save().expect("the workbook is written");
        let workbook = omnidoc_xlsx::Workbook::open_bytes(&bytes).expect("the workbook is read");
        let cells = workbook.sheets.iter().map(|sheet| sheet.cells.rows() * sheet.cells.cols()).sum();
        (bytes, cells)
    }

    // The model of an xlsx `read` writes each place of the range of each sheet, so the sheet budget bounds it too.
    #[test]
    fn an_xlsx_model_over_the_sheet_budget_is_too_large() {
        let (bytes, cells) = workbook_of(40, 5);
        assert_eq!(cells, 200, "the range is 40 x 5");
        let over = read_model(ModelFormat::Xlsx, &bytes, cells - 1);
        let shown = over.as_ref().map(Vec::len);
        assert!(matches!(&over, Err(WorkerError::TooLarge { message }) if message.contains("200")), "result: {shown:?}");
        // The twin: a budget of the cells exactly reads the model.
        let at = read_model(ModelFormat::Xlsx, &bytes, cells);
        assert!(at.is_ok_and(|model| model.starts_with(b"{")), "the model at the budget is read");
    }

    // A size error of the zip, docx or xlsx crates of omnidoc, also under another error, is `TooLarge`.
    #[test]
    fn a_size_error_of_a_model_crate_is_too_large() {
        let zip = omnidoc_zip::Error::TooLarge;
        let docx = omnidoc_docx::Error::TooLarge(omnidoc_zip::Error::TooLarge);
        let xlsx = omnidoc_xlsx::Error::Zip { op: "write", name: "xl/workbook.xml".to_string(), source: omnidoc_zip::Error::TooLarge };
        let grid = omnidoc_xlsx::Error::GridTooLarge { rows: 2, cols: 2, limit: 3 };
        for (name, error) in
            [("zip", &zip as &(dyn std::error::Error + 'static)), ("docx", &docx), ("xlsx zip", &xlsx), ("xlsx grid", &grid)]
        {
            let mapped = model_failure(error);
            assert!(matches!(mapped, WorkerError::TooLarge { .. }), "{name}: {mapped:?}");
        }
        // The twins: another error of the same crates stays `Failed`.
        let corrupt = omnidoc_xlsx::Error::Zip { op: "write", name: "x".to_string(), source: omnidoc_zip::Error::Corrupt };
        assert!(matches!(model_failure(&corrupt), WorkerError::Failed { .. }));
        assert!(matches!(model_failure(&omnidoc_docx::Error::TooDeeplyNested), WorkerError::Failed { .. }));
    }
}
