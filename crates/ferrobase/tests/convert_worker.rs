//! The hidden `ferrobase convert-worker` command: its limits, its three descriptors, its empty environment, and one
//! conversion for each kind of operation. Each test starts the binary of this crate and speaks the frames of the pipe.
#[cfg(target_os = "linux")]
use crate::fonts;

use ferrobase_convert::frame::{MAX_HEADER_BYTES, MAX_INPUT_BYTES, MAX_OUTPUT_BYTES, read_frame, write_frame};
use ferrobase_convert::request::{Answer, Degradation, Op, Request, WorkerError};
use ferrobase_sync::test_support::HANG_GUARD;
use std::io::{Cursor, Write};
use std::process::{ExitStatus, Stdio};

const DEFAULT_ARGS: [&str; 4] = ["--memory-mb", "1024", "--cpu-ms", "60000"];

/// What one worker run left: how it ended, and the answer when it wrote one.
struct Run {
    status: ExitStatus,
    answer: Option<Answer>,
    data: Option<Vec<u8>>,
}

impl Run {
    fn ok(&self) -> bool {
        self.answer.as_ref().is_some_and(|answer| answer.ok)
    }

    fn data(&self) -> &[u8] {
        self.data.as_deref().expect("the answer holds a data frame")
    }

    fn error(&self) -> &WorkerError {
        self.answer.as_ref().and_then(|answer| answer.error.as_ref()).expect("the answer holds an error")
    }

    fn warnings(&self) -> &[Degradation] {
        &self.answer.as_ref().expect("the worker answered").warnings
    }
}

/// Start the worker with an empty environment, the given arguments and a new private directory as `--tmpdir`, send the
/// raw bytes, close stdin, and read what the worker wrote.
fn run_raw(args: &[&str], stdin_bytes: &[u8]) -> Run {
    let tmpdir = ferrobase_testlog::private_tempdir();
    run_in(tmpdir.path(), args, stdin_bytes)
}

/// [`run_raw`] with the private directory `tmpdir`.
fn run_in(tmpdir: &std::path::Path, args: &[&str], stdin_bytes: &[u8]) -> Run {
    let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_ferrobase"));
    command.arg("convert-worker").args(args).arg("--tmpdir").arg(tmpdir);
    run_command(command, stdin_bytes)
}

/// [`run_raw`] with the arguments as they are: no `--tmpdir` is added.
fn run_exact(args: &[&str], stdin_bytes: &[u8]) -> Run {
    let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_ferrobase"));
    command.arg("convert-worker").args(args);
    run_command(command, stdin_bytes)
}

/// Run `command` as a worker. The wait is on another thread, bounded by `HANG_GUARD`: a worker that ought to have
/// ended (a limit is missing) is killed at the guard and the test fails, so a missing limit never blocks CI.
fn run_command(mut command: std::process::Command, stdin_bytes: &[u8]) -> Run {
    let mut child =
        command.env_clear().stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().expect("the worker starts");
    let pid = child.id();
    let mut stdin = child.stdin.take().expect("stdin is piped");
    // A worker that ends before it reads (a bad argument) closes the pipe; its exit status is then the assertion.
    let _ = stdin.write_all(stdin_bytes);
    drop(stdin);
    let (sender, receiver) = std::sync::mpsc::channel();
    ferrobase_log::spawn_thread(move || {
        let _ = sender.send(child.wait_with_output());
    });
    let output = match receiver.recv_timeout(HANG_GUARD) {
        Ok(output) => output.expect("the worker ends"),
        Err(_) => {
            // `kill` ends the worker, and so the thread that waits for it.
            let pid = nix::unistd::Pid::from_raw(i32::try_from(pid).expect("a process id fits in i32"));
            let _ = nix::sys::signal::kill(pid, nix::sys::signal::Signal::SIGKILL);
            panic!("the worker did not end within {HANG_GUARD:?}: a limit is missing");
        }
    };
    let mut stdout = Cursor::new(output.stdout);
    let answer = read_frame(&mut stdout, MAX_HEADER_BYTES * 16)
        .ok()
        .map(|header| serde_json::from_slice::<Answer>(&header).expect("the answer header is valid"));
    let data = answer
        .as_ref()
        .filter(|answer| answer.has_data)
        .map(|_| read_frame(&mut stdout, MAX_OUTPUT_BYTES).expect("the data frame is whole"));
    Run { status: output.status, answer, data }
}

fn request_bytes(op: Op, data: Option<&[u8]>) -> Vec<u8> {
    let mut bytes = Vec::new();
    write_frame(&mut bytes, &serde_json::to_vec(&Request { op }).expect("the request is JSON")).expect("a Vec takes a frame");
    if let Some(data) = data {
        write_frame(&mut bytes, data).expect("a Vec takes a frame");
    }
    bytes
}

fn run_with(args: &[&str], op: Op, data: Option<&[u8]>) -> Run {
    run_raw(args, &request_bytes(op, data))
}

fn run_op(op: Op, data: Option<&[u8]>) -> Run {
    run_with(&DEFAULT_ARGS, op, data)
}

fn file_op(from: &str, to: &str) -> Op {
    Op::File { from: from.to_string(), to: to.to_string() }
}

fn hello_docx() -> Vec<u8> {
    use omnidoc_docx::{Block, Document, ParaChild, Paragraph, Run, RunContent};
    let run = Run { props: Default::default(), content: RunContent::Text("Hello".to_string()), kept: None };
    let paragraph = Paragraph { props: Default::default(), content: vec![ParaChild::Run(run)], kept: None };
    let document = Document { body: vec![Block::Paragraph(paragraph)], ..Document::default() };
    document.to_bytes().expect("the document is written")
}

#[test]
fn a_docx_converts_to_pdf() {
    let run = run_op(file_op("docx", "pdf"), Some(&hello_docx()));
    assert!(run.ok(), "answer: {:?}", run.answer);
    assert!(run.status.success());
    assert!(run.data().starts_with(b"%PDF-"));
}

#[test]
fn text_of_a_docx() {
    let run = run_op(Op::Text { format: "docx".to_string() }, Some(&hello_docx()));
    assert!(run.ok(), "answer: {:?}", run.answer);
    let text = String::from_utf8(run.data().to_vec()).expect("the text is UTF-8");
    assert!(text.contains("Hello"), "text: {text:?}");
}

#[test]
fn an_unknown_format_is_unsupported() {
    let docx = hello_docx();
    for (from, to) in [("abc", "pdf"), ("docx", "abc"), ("docx", "xls")] {
        let run = run_op(file_op(from, to), Some(&docx));
        assert!(!run.ok(), "{from} to {to}");
        assert!(matches!(run.error(), WorkerError::UnsupportedFormat { .. }), "{from} to {to}: {:?}", run.error());
        assert!(run.status.success(), "a refusal is an answer, and the exit code is 0");
    }
    // The twin: a supported pair passes.
    assert!(run_op(file_op("docx", "pdf"), Some(&docx)).ok());
}

#[test]
fn a_degradation_comes_back() {
    let with_text = b"<table><tr><td>1</td></tr></table><p>text outside a table</p>";
    let run = run_op(file_op("html", "xlsx"), Some(with_text));
    assert!(run.ok(), "answer: {:?}", run.answer);
    assert!(!run.warnings().is_empty());
    assert!(run.warnings().iter().any(|degradation| degradation.message.contains("non-table")), "warnings: {:?}", run.warnings());
    assert!(run.warnings().iter().all(|degradation| degradation.target.starts_with("omnidoc")), "warnings: {:?}", run.warnings());
    // The twin: a document with tables only loses nothing.
    let tables_only = run_op(file_op("html", "xlsx"), Some(b"<table><tr><td>1</td></tr></table>"));
    assert!(tables_only.ok(), "answer: {:?}", tables_only.answer);
    assert!(tables_only.warnings().is_empty(), "warnings: {:?}", tables_only.warnings());
}

#[test]
fn a_model_operation_on_a_bad_input_is_failed() {
    use ferrobase_convert::request::ModelFormat;
    // The models of docx and xlsx exist, so a file that is not of the format, or a model that is not one, is a failure,
    // not an unsupported format.
    for format in [ModelFormat::Docx, ModelFormat::Xlsx] {
        let read = run_op(Op::Read { format }, Some(b"x"));
        assert!(matches!(read.error(), WorkerError::Failed { .. }), "{format:?}: {:?}", read.error());
        let write = run_op(Op::Write { format, has_source: false }, Some(b"{}"));
        assert!(matches!(write.error(), WorkerError::Failed { .. }), "{format:?}: {:?}", write.error());
    }
}

#[test]
fn an_overlong_frame_is_refused_before_it_is_read() {
    let mut header = (MAX_HEADER_BYTES + 1).to_be_bytes().to_vec();
    header.extend_from_slice(b"{}");
    let run = run_raw(&DEFAULT_ARGS, &header);
    assert!(matches!(run.error(), WorkerError::Failed { .. }));
    let mut data = request_bytes(file_op("docx", "pdf"), None);
    data.extend_from_slice(&(MAX_INPUT_BYTES + 1).to_be_bytes());
    let run = run_raw(&DEFAULT_ARGS, &data);
    assert!(matches!(run.error(), WorkerError::Failed { .. }));
    // The twin: a frame of the right length passes.
    assert!(run_op(file_op("docx", "pdf"), Some(&hello_docx())).ok());
}

fn limits_of(args: &[&str]) -> serde_json::Value {
    let run = run_with(args, Op::TestLimits, None);
    assert!(run.ok(), "answer: {:?}", run.answer);
    serde_json::from_slice(run.data()).expect("the limits are JSON")
}

#[test]
fn the_worker_reports_its_limits() {
    let limits = limits_of(&DEFAULT_ARGS);
    // macOS refuses a finite address-space limit, so the worker leaves it as it was (fact B3).
    if cfg!(target_os = "macos") {
        assert!(limits["as"].as_u64().is_some_and(|bytes| bytes > 1 << 40), "as: {}", limits["as"]);
    } else {
        assert_eq!(limits["as"], 1_073_741_824u64);
    }
    assert_eq!(limits["cpu"], 60);
    assert_eq!(limits["fsize"], MAX_OUTPUT_BYTES);
    // No core file: the core of a killed worker would hold the document.
    assert_eq!(limits["core"], 0);
    // A part of a second is a whole second (ruling 10).
    assert_eq!(limits_of(&["--memory-mb", "1024", "--cpu-ms", "1"])["cpu"], 1);
    assert_eq!(limits_of(&["--memory-mb", "1024", "--cpu-ms", "1001"])["cpu"], 2);
}

#[cfg(target_os = "linux")]
#[test]
fn the_memory_limit_ends_an_allocation() {
    // The debug image and the stack of the worker count against the limit too, so the limit has a margin over them.
    let args = ["--memory-mb", "512", "--cpu-ms", "60000"];
    const MIB: u64 = 1024 * 1024;
    let big = run_with(&args, Op::TestAlloc { bytes: 2048 * MIB }, None);
    assert!(!big.ok(), "the allocation of 2 GiB passed a limit of 512 MiB: {:?}", big.answer);
    // The twin: a small allocation passes under the same limit.
    let small = run_with(&args, Op::TestAlloc { bytes: 64 * MIB }, None);
    assert!(small.ok(), "answer: {:?}, status: {:?}", small.answer, small.status);
}

#[test]
fn the_cpu_limit_ends_a_loop() {
    use std::os::unix::process::ExitStatusExt;
    let run = run_with(&["--memory-mb", "1024", "--cpu-ms", "1000"], Op::TestSpin, None);
    assert!(run.answer.is_none());
    // SIGXCPU at the soft limit, SIGKILL at the hard limit (the kernel sends the second when both are the same).
    let signal = run.status.signal();
    assert!(signal == Some(SIGXCPU) || signal == Some(SIGKILL), "status: {:?}", run.status);
}

/// The numbers of the two signals, the same on Linux and on macOS.
const SIGKILL: i32 = 9;
const SIGXCPU: i32 = 24;

#[test]
fn a_bad_argument_is_exit_2() {
    let bad: [&[&str]; 8] = [
        &[],
        &["--memory-mb", "1024"],
        &["--cpu-ms", "1000"],
        &["--memory-mb", "0", "--cpu-ms", "1000"],
        &["--memory-mb", "many", "--cpu-ms", "1000"],
        &["--memory-mb", "1024", "--cpu-ms", "1000", "--memory-mb", "2048"],
        &["--memory-mb", "1024", "--cpu-ms", "1000", "--other"],
        &["--memory-mb", "18446744073709551615", "--cpu-ms", "1000"],
    ];
    for args in bad {
        let run = run_with(args, Op::File { from: "docx".to_string(), to: "pdf".to_string() }, Some(&hello_docx()));
        assert_eq!(run.status.code(), Some(2), "args: {args:?}");
        assert!(run.answer.is_none(), "args: {args:?}");
    }
    // The paths of the read limit: `--tmpdir` once and absolute, each `--read-dir` absolute, `--landlock-optional` once.
    // These have no `--tmpdir` added.
    let bad_paths: [&[&str]; 7] = [
        &["--memory-mb", "1024", "--cpu-ms", "1000"],
        &["--memory-mb", "1024", "--cpu-ms", "1000", "--tmpdir", "relative"],
        &["--memory-mb", "1024", "--cpu-ms", "1000", "--tmpdir"],
        &["--memory-mb", "1024", "--cpu-ms", "1000", "--tmpdir", "/a", "--tmpdir", "/b"],
        &["--memory-mb", "1024", "--cpu-ms", "1000", "--tmpdir", "/a", "--read-dir", "relative"],
        &["--memory-mb", "1024", "--cpu-ms", "1000", "--tmpdir", "/a", "--read-dir"],
        &["--memory-mb", "1024", "--cpu-ms", "1000", "--tmpdir", "/a", "--landlock-optional", "--landlock-optional"],
    ];
    let request = request_bytes(Op::TestEnv, None);
    for args in bad_paths {
        let run = run_exact(args, &request);
        assert_eq!(run.status.code(), Some(2), "args: {args:?}");
        assert!(run.answer.is_none(), "args: {args:?}");
    }
    // The twin: the same paths, each once and absolute, pass.
    let tmpdir = ferrobase_testlog::private_tempdir();
    let tmpdir = tmpdir.path().to_str().expect("the path is UTF-8");
    let args = ["--memory-mb", "1024", "--cpu-ms", "1000", "--tmpdir", tmpdir, "--read-dir", "/", "--landlock-optional"];
    let run = run_exact(&args, &request);
    assert!(run.ok(), "answer: {:?}, status: {:?}", run.answer, run.status);
    // The twin: the order of the two flags does not matter.
    let run = run_with(&["--cpu-ms", "60000", "--memory-mb", "1024"], Op::TestEnv, None);
    assert!(run.ok(), "answer: {:?}", run.answer);
}

// The worker is a hidden command: `--help` does not list it.
#[test]
fn the_help_does_not_list_the_worker() {
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_ferrobase")).arg("--help").output().expect("the binary runs");
    assert!(output.status.success(), "status: {:?}", output.status);
    let help = String::from_utf8_lossy(&output.stdout);
    assert!(!help.contains("convert-worker"), "{help}");
    // The twin: the help lists the commands that are not hidden.
    assert!(help.contains("serve") && help.contains("seed"), "{help}");
}

#[test]
fn the_worker_has_three_descriptors_and_no_env() {
    let fds = run_op(Op::TestFds, None);
    assert!(fds.ok(), "answer: {:?}", fds.answer);
    let listed: Vec<u64> = serde_json::from_slice(fds.data()).expect("the descriptors are a JSON list");
    assert_eq!(listed, [0, 1, 2]);
    let env = run_op(Op::TestEnv, None);
    assert!(env.ok(), "answer: {:?}", env.answer);
    let names: Vec<String> = serde_json::from_slice(env.data()).expect("the names are a JSON list");
    // The system, not the service, adds this one to each macOS process that links CoreFoundation.
    let own: Vec<&String> =
        names.iter().filter(|name| !(cfg!(target_os = "macos") && name.as_str() == "__CF_USER_TEXT_ENCODING")).collect();
    assert!(own.is_empty(), "variables: {names:?}");
}

// The twin of L4: a worker that inherits a descriptor above 2 closes it before it reads a request. The shell opens
// descriptor 99 with no close-on-exec, and the exec gives it to the worker. Bash, because dash takes one-digit
// descriptors only, and the tests that run at the same time hold the low numbers.
#[test]
fn an_inherited_descriptor_is_closed() {
    let tmpdir = ferrobase_testlog::private_tempdir();
    let mut command = std::process::Command::new("/bin/bash");
    let script = "exec 99</dev/null && exec \"$0\" convert-worker --memory-mb 1024 --cpu-ms 60000 --tmpdir \"$1\"";
    command.args(["-c", script, env!("CARGO_BIN_EXE_ferrobase")]).arg(tmpdir.path());
    let run = run_command(command, &request_bytes(Op::TestFds, None));
    assert!(run.ok(), "answer: {:?}, status: {:?}", run.answer, run.status);
    let listed: Vec<u64> = serde_json::from_slice(run.data()).expect("the descriptors are a JSON list");
    assert_eq!(listed, [0, 1, 2]);
    // The twin: the shell gives descriptor 99 to a program that keeps it.
    let output = std::process::Command::new("/bin/bash")
        .args(["-c", "exec 99</dev/null && ls /dev/fd/"])
        .env_clear()
        .output()
        .expect("the shell runs");
    let listed = String::from_utf8_lossy(&output.stdout);
    assert!(listed.split_whitespace().any(|name| name == "99"), "the shell did not open 99: {listed}");
}

#[test]
fn a_limit_that_cannot_be_set_is_exit_3() {
    // The limit of 10 s (soft and hard) is below the 60 s that the worker asks for, and a process cannot raise a hard
    // limit. The test assumes a user who is not root (root can raise it); the CI runners are not root. The `&&` stops
    // the exec when the `ulimit` fails, so the worker never runs with no limit.
    let tmpdir = ferrobase_testlog::private_tempdir();
    let mut command = std::process::Command::new("/bin/sh");
    let script = "ulimit -t 10 && exec \"$0\" convert-worker --memory-mb 1024 --cpu-ms 60000 --tmpdir \"$1\"";
    command.args(["-c", script, env!("CARGO_BIN_EXE_ferrobase")]).arg(tmpdir.path());
    let run = run_command(command, &request_bytes(Op::TestEnv, None));
    assert_eq!(run.status.code(), Some(3), "status: {:?}", run.status);
    assert!(run.answer.is_none(), "no request is read: {:?}", run.answer);
    // The twin: the same request, with no hard limit under it, is answered.
    assert!(run_op(Op::TestEnv, None).ok());
}

// N1 runs on Linux only: the filter is a Linux feature (ruling 6). The conversion tests above are its twin (N3): a
// conversion uses no denied call, so each of them passes with the filter.
#[cfg(target_os = "linux")]
#[test]
fn the_worker_cannot_connect() {
    // The listener is the check that nothing connected: when the filter is missing, the connect finishes in the
    // backlog and the `accept` below sees it.
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).expect("the listener binds");
    listener.set_nonblocking(true).expect("the listener is non-blocking");
    let port = listener.local_addr().expect("the listener has an address").port();
    let run = run_op(Op::TestConnect { port }, None);
    assert!(run.ok(), "answer: {:?}", run.answer);
    assert!(run.status.success());
    let report: serde_json::Value = serde_json::from_slice(run.data()).expect("the report is JSON");
    assert_eq!(report["connected"], false, "report: {report}");
    assert_eq!(report["os"], 1, "EPERM expected, report: {report}");
    assert_eq!(report["kind"], "PermissionDenied", "report: {report}");
    // The worker has ended, so a connection that it made would wait in the backlog.
    let accepted = listener.accept();
    assert!(
        accepted.as_ref().is_err_and(|error| error.kind() == std::io::ErrorKind::WouldBlock),
        "the listener saw a connection: {accepted:?}"
    );
}

/// The errno of a `test.kill` of `pid` (the worker's own pid for `None`).
fn kill_errno(pid: Option<i32>) -> serde_json::Value {
    let run = run_op(Op::TestKill { pid }, None);
    assert!(run.ok() && run.status.success(), "answer: {:?}, status: {:?}", run.answer, run.status);
    let report: serde_json::Value = serde_json::from_slice(run.data()).expect("the report is JSON");
    report["errno"].clone()
}

// CV3 (ruling 22) runs on Linux only: the filter is a Linux feature. A worker cannot signal another process (here the
// test process, which the same user runs, so with no filter the kernel would allow it); a signal to itself passes, and
// `abort()` still ends the worker with `SIGABRT` (glibc sends it with `tgkill` on its own pid).
#[cfg(target_os = "linux")]
#[test]
fn a_worker_cannot_signal_another_process() {
    use std::os::unix::process::ExitStatusExt;
    let test_pid = i32::try_from(std::process::id()).expect("a process id fits in i32");
    assert_eq!(kill_errno(Some(test_pid)), serde_json::json!(nix::errno::Errno::EPERM as i32), "a signal to the test process");
    // The twin: the own pid passes the filter.
    assert_eq!(kill_errno(None), serde_json::json!(0), "a signal to the worker itself");
    let crash = run_op(Op::TestCrash, None);
    assert_eq!(crash.status.signal(), Some(nix::sys::signal::Signal::SIGABRT as i32), "status: {:?}", crash.status);
}

// The twin of CV3 on another system: there is no filter there (ruling 6), so the same `test.kill` of the test process
// passes. It shows that the `EPERM` of CV3 comes from the filter, not from the test operation.
#[cfg(not(target_os = "linux"))]
#[test]
fn with_no_filter_a_worker_can_signal_the_test_process() {
    let test_pid = i32::try_from(std::process::id()).expect("a process id fits in i32");
    assert_eq!(kill_errno(Some(test_pid)), serde_json::json!(0), "a signal to the test process");
    assert_eq!(kill_errno(None), serde_json::json!(0), "a signal to the worker itself");
}

// The twin of L4 for the fallback of the close: `--test-close-by-listing` makes the worker close its descriptors by the
// listing of `/proc/self/fd`, as on a kernel with no `close_range` (ENOSYS) or a seccomp profile that refuses it (EPERM).
#[cfg(target_os = "linux")]
#[test]
fn an_inherited_descriptor_is_closed_by_the_listing() {
    let tmpdir = ferrobase_testlog::private_tempdir();
    let mut command = std::process::Command::new("/bin/bash");
    let script = "exec 99</dev/null && exec \"$0\" convert-worker --memory-mb 1024 --cpu-ms 60000 --tmpdir \"$1\" --test-close-by-listing";
    command.args(["-c", script, env!("CARGO_BIN_EXE_ferrobase")]).arg(tmpdir.path());
    let run = run_command(command, &request_bytes(Op::TestFds, None));
    assert!(run.ok(), "answer: {:?}, status: {:?}", run.answer, run.status);
    let listed: Vec<u64> = serde_json::from_slice(run.data()).expect("the descriptors are a JSON list");
    assert_eq!(listed, [0, 1, 2]);
}

/// The arguments of a worker that acts as on a kernel with no Landlock, and runs with no read limit.
#[cfg(target_os = "linux")]
const NO_LANDLOCK: [&str; 2] = ["--test-landlock-unsupported", "--landlock-optional"];

/// The report of a `test.read` of `path` by a worker with the private directory `tmpdir` and the arguments `args`.
#[cfg(target_os = "linux")]
fn read_report(tmpdir: &std::path::Path, args: &[&str], path: &std::path::Path) -> (serde_json::Value, Vec<Degradation>) {
    let path = path.to_str().expect("the path is UTF-8").to_string();
    let run = run_in(tmpdir, args, &request_bytes(Op::TestRead { path }, None));
    assert!(run.ok(), "answer: {:?}, status: {:?}", run.answer, run.status);
    (serde_json::from_slice(run.data()).expect("the report is JSON"), run.warnings().to_vec())
}

/// The arguments of a worker: the limits of the other tests, and `--read-dir` for each of `dirs`.
#[cfg(target_os = "linux")]
fn with_read_dirs(dirs: &[std::path::PathBuf]) -> Vec<String> {
    let mut args: Vec<String> = DEFAULT_ARGS.iter().map(|arg| (*arg).to_string()).collect();
    for dir in dirs {
        args.push("--read-dir".to_string());
        args.push(dir.to_str().expect("the path is UTF-8").to_string());
    }
    args
}

// LL1. The test's own directory stands for the data directory of the server: the worker cannot read a file there.
#[cfg(target_os = "linux")]
#[test]
fn the_worker_cannot_read_outside_its_paths() {
    let tmpdir = ferrobase_testlog::private_tempdir();
    let inside = tmpdir.path().join("inside.txt");
    std::fs::write(&inside, b"inside").expect("the file is written");
    let data = ferrobase_testlog::private_tempdir();
    let outside = data.path().join("data.db");
    std::fs::write(&outside, b"a secret of the server").expect("the file is written");
    let (refused, warnings) = read_report(tmpdir.path(), &DEFAULT_ARGS, &outside);
    assert_eq!(refused, serde_json::json!({ "read": false, "kind": "PermissionDenied", "os": 13 }), "EACCES expected");
    let path = outside.display().to_string();
    assert!(warnings.iter().any(|warning| warning.message.contains(&path)), "the refusal is logged with its path: {warnings:?}");
    // The twin: a file inside the private directory is read.
    let (allowed, warnings) = read_report(tmpdir.path(), &DEFAULT_ARGS, &inside);
    assert_eq!(allowed, serde_json::json!({ "read": true, "bytes": 6 }));
    assert!(warnings.is_empty(), "warnings: {warnings:?}");
    // The twin: with no read limit, the same file outside is read, so the refusal above is the limit's.
    let args: Vec<&str> = DEFAULT_ARGS.iter().chain(&NO_LANDLOCK).copied().collect();
    let (unlimited, _) = read_report(tmpdir.path(), &args, &outside);
    assert_eq!(unlimited, serde_json::json!({ "read": true, "bytes": 22 }));
}

/// A docx of one paragraph "Hello" in the font family `family`.
#[cfg(target_os = "linux")]
fn docx_in(family: &str) -> Vec<u8> {
    use omnidoc_docx::{Block, Document, ParaChild, Paragraph, Run, RunContent, RunProps};
    let props = RunProps { family: Some(family.to_string()), ..RunProps::default() };
    let run = Run { props, content: RunContent::Text("Hello".to_string()), kept: None };
    let paragraph = Paragraph { props: Default::default(), content: vec![ParaChild::Run(run)], kept: None };
    let document = Document { body: vec![Block::Paragraph(paragraph)], ..Document::default() };
    document.to_bytes().expect("the document is written")
}

/// The PDF of `input` (of the format `from`) by a worker with `args`, under the limit and with no limit, and the
/// degradations of each.
#[cfg(target_os = "linux")]
fn pdf_with_and_without_the_limit(args: &[&str], from: &str, input: &[u8]) -> [(Vec<u8>, Vec<Degradation>); 2] {
    let tmpdir = ferrobase_testlog::private_tempdir();
    let request = request_bytes(file_op(from, "pdf"), Some(input));
    let unlimited_args: Vec<&str> = args.iter().copied().chain(NO_LANDLOCK).collect();
    [args, &unlimited_args].map(|args| {
        let run = run_in(tmpdir.path(), args, &request);
        assert!(run.ok(), "{from}, args {args:?}: answer: {:?}, status: {:?}", run.answer, run.status);
        assert!(run.data().starts_with(b"%PDF-"));
        (run.data().to_vec(), run.warnings().to_vec())
    })
}

// LL2. The service gives the font folders that omnidoc reads (`read_limit::worker_read_dirs`). A conversion that renders
// text in an installed font gives the same PDF and the same degradations under the limit as with no limit: the limit
// refuses no read that the conversion needs. A font file under the fallback folder of omnidoc is read under the limit.
#[cfg(target_os = "linux")]
#[test]
fn a_font_read_works_under_the_limit() {
    let dirs = ferrobase_convert::read_limit::worker_read_dirs();
    assert!(!dirs.is_empty(), "the service gives no read folder");
    let (font, family) = fonts::installed_font();
    let args = with_read_dirs(&dirs);
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    // The HTML path of omnidoc finds its fonts on the system (the docx path of this omnidoc uses its bundled fonts only).
    let html = format!(r#"<p style="font-family: '{family}'">Hello</p>"#);
    let [(limited, limited_warnings), (unlimited, unlimited_warnings)] = pdf_with_and_without_the_limit(&args, "html", html.as_bytes());
    assert!(unlimited_warnings.iter().all(|warning| !warning.message.contains("no face")), "{family}: {unlimited_warnings:?}");
    assert_eq!(limited_warnings, unlimited_warnings, "{family}");
    assert!(limited == unlimited, "{family}: the PDF under the limit differs from the PDF with no limit (with {dirs:?})");
    // A docx in that family converts under the limit too.
    let [(limited, _), (unlimited, _)] = pdf_with_and_without_the_limit(&args, "docx", &docx_in(&family));
    assert!(limited == unlimited, "{family}: the PDF of the docx under the limit differs from the PDF with no limit");
    let tmpdir = ferrobase_testlog::private_tempdir();
    let (read, warnings) = read_report(tmpdir.path(), &args, &font);
    assert_eq!(read["read"], true, "{} under the limit with {dirs:?}: {read}, {warnings:?}", font.display());
    // The twin: with no read folder, the same font is refused.
    let (refused, _) = read_report(tmpdir.path(), &DEFAULT_ARGS, &font);
    assert_eq!(refused["os"], 13, "{refused}");
}

// LL3. A kernel with no Landlock cannot be made in CI, so the test-support argument `--test-landlock-unsupported` makes
// the worker act as on one. With the read limit required (the default) the worker refuses to run: exit 3, and no
// request is read.
#[cfg(target_os = "linux")]
#[test]
fn a_kernel_without_landlock_fails_closed() {
    let request = request_bytes(file_op("docx", "pdf"), Some(&hello_docx()));
    let args: Vec<&str> = DEFAULT_ARGS.iter().copied().chain(["--test-landlock-unsupported"]).collect();
    let refused = run_raw(&args, &request);
    assert_eq!(refused.status.code(), Some(3), "status: {:?}", refused.status);
    assert!(refused.answer.is_none(), "no request is read: {:?}", refused.answer);
    // The twin: with `--landlock-optional` (`convert.requireLandlock` false) the conversion passes.
    let args: Vec<&str> = DEFAULT_ARGS.iter().chain(&NO_LANDLOCK).copied().collect();
    let optional = run_raw(&args, &request);
    assert!(optional.ok(), "answer: {:?}, status: {:?}", optional.answer, optional.status);
    assert!(optional.data().starts_with(b"%PDF-"));
}
