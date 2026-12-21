# Sync Part 2d-4: The `convert` Service Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A small core service, `convert`, converts files with omnidoc in a limited process. Server code calls `convert.file`, `convert.read`, `convert.write` and `convert.text` from `ferrobase:server`; Rust code calls the same functions through `ferrobase_convert::Convert`, which the app object owns. Each conversion runs in a `ferrobase convert-worker` process that limits its own memory, CPU time and file size, has no network (seccomp on Linux), and is killed after a wall time. At most `convert.workers` processes run at once.

**Architecture:** A new crate `crates/ferrobase-convert` holds: the pipe frame format (`frame.rs`), the worker (`worker.rs`: limits first, then one request, omnidoc through its byte APIs only, the WARN events of omnidoc collected as the list of degradations), the seccomp filter (`sandbox.rs`, Linux only), and the service (`service.rs`: `Convert` with a semaphore of places, the wait, the empty environment, a private temp directory, the wall-time kill, the map of failures to `convert_failed`, `unsupported_format`, `server_busy`). The binary dispatches `convert-worker` as the first step of `main`, owns one `Convert` on the app object, and gets the five `convert.*` settings. `ferrobase-js` gets a trait `AppConvert` (as `AppMail`) and the `convert` module of `ferrobase:server` (side requests with bytes). Rust packages get `PackageContext::convert()`. The model functions (`read`, `write`) wait for omnidoc items O2 and O3; the docx patch waits for O1 (plan `docs/plans/2026-12-17-omnidoc-o1-o2.md`).

**Tech Stack:** Rust (edition 2024, toolchain 1.100.1), tokio (process, sync), nix 0.30.1 (`resource`, already in the workspace), `seccompiler` (new, Linux only), `tracing` and `tracing-subscriber` (workspace), omnidoc (`omnidoc`, `omnidoc-docx`, `omnidoc-xlsx`; git, pinned), rquickjs (through `ferrobase-js`), TypeScript (`client/src/server.d.ts`).

**Spec:** `docs/specs/2026-12-17-sync-2d-design.md` (approved, commit `867843c2`): sections 1 (the `convert` bullet), 2 (rows 26, 27), 3 (decision 10), 4 (the omnidoc table), 5 (`Converter process`, `Model`), 6 (row 2d-4 and the notes below it), 18 (all), 19 (`convert.*`), 22.4, 23 (rulings 40-43, 47, 48), 24 (`convert_failed`, `unsupported_format`), 25 (risks 3, 11, 12).

## Rulings of this plan

Format: `Ruling: <what> — <why> — <cost if wrong>`.

1. Ruling: work in a new worktree `/Users/nas/code/ferrobase-2d-4` on the branch `sync-2d-4`, made from `origin/main` (`6a95f738`) — the spec worktree is at `e74bbaa5` plus docs and the local `main` is older; the facts were read at `6a95f738` — a moved fact is found by the implementer.
2. Ruling: the omnidoc crates are workspace dependencies in the root `Cargo.toml`, `{ git = "https://github.com/nathanstitt/omnidoc", rev = "<pin>" }`, with `rev` the full commit (ruling 40 of the spec: `7ad27e80211d028bd6afd9856107b3643bc2aec1` now; moved by Task 7 and Task 8 to the merge commits of O2/O3 and O1). Only `ferrobase-convert` and the dev-dependencies of `ferrobase`'s tests name them — spec ruling 40 — a build needs GitHub or the cargo cache.
3. Ruling: the repository has no `cargo deny` configuration (no `deny.toml`, no CI step; fact A9), so "`cargo deny` must allow the git source" (spec ruling 40) needs no change now; the README part "Dependencies" names the git source — when a `deny.toml` comes later, it must list `https://github.com/nathanstitt/omnidoc` in `[sources] allow-git`.
4. Ruling: Task 1 and Task 3 use the network once each (the git fetch of omnidoc; the crate `seccompiler` from crates.io), into `CARGO_HOME=$HOME/code/vendor/cargo`. No other task uses the network — a new dependency must be fetched — an offline machine needs the cache filled first.
5. Ruling: the seccomp filter uses the crate `seccompiler` (Apache-2.0; the Firecracker project; a safe API over the filter install) on Linux only, with `apply_filter_all_threads` (TSYNC); the filter allows each syscall and returns `EPERM` for `socket`, `socketpair`, `connect`, `bind`, `listen`, `accept`, `accept4`, `sendto`, `sendmsg`, `sendmmsg` — the workspace forbids `unsafe` (fact A10), and no crate of the lock installs a filter; a deny list keeps the worker working on each libc — one new dependency; a syscall that is not on the list (for example `io_uring_setup`) is not refused (the list is in one constant, with a test for each entry).
6. Ruling: on macOS the worker sets the same limits, and has no network filter and no enforced address-space limit (macOS does not enforce `RLIMIT_AS`; fact B3) — the deployment target is Linux; spec 18.2 names seccomp "on Linux" — a conversion on a macOS development machine can use the network (omnidoc never calls it: byte APIs only) and more memory; the README says so.
7. Ruling: the worker is the first step of `main()`: `main` reads `std::env::args_os().nth(1)` and, for `convert-worker`, runs `ferrobase_convert::worker::run()` before it makes the tokio runtime, parses the other arguments or starts the log; clap has a hidden variant `ConvertWorker` so that `ferrobase --help` does not list it and a stray parse gives no error — the limits must be set before the worker reads a byte, with no other thread (spec 18.2) — none.
8. Ruling: the pipe format is a sequence of frames, each an 8-byte big-endian length then the bytes. A request is one JSON header frame (at most 64 KiB) then one or two data frames; an answer is one JSON header frame then zero or one data frame. Input data at most `MAX_INPUT_BYTES` (256 MiB), output data at most `MAX_OUTPUT_BYTES` (256 MiB); the reader refuses a longer length before it allocates — spec 18.2 "frames with a length"; a length prefix lets each side refuse early — a file over 256 MiB cannot be converted.
9. Ruling: the file-size limit of the worker (`RLIMIT_FSIZE`) is `MAX_OUTPUT_BYTES`; it bounds files that omnidoc writes in the temp directory; the pipe output is bounded by the service's reader (ruling 8), because `RLIMIT_FSIZE` does not apply to a pipe — spec 18.2 "file size (the output limit)" — none.
10. Ruling: `RLIMIT_CPU` takes seconds, so `convert.cpuMs` is rounded up to whole seconds (60,000 ms → 60 s; 1 ms → 1 s) — the kernel unit — a limit below 1 s is 1 s.
11. Ruling: the degradations are the WARN (and ERROR) events of the worker's `tracing` subscriber during the conversion, each as `{ target, message }`, at most 1,000 (the rest counted in a last entry `{ target: "ferrobase_convert", message: "<n> more" }`) — spec 18.3; a bound keeps the answer small — a document with many degradations shows a count.
12. Ruling: the map of failures: omnidoc `ErrorKind::UnsupportedFormat` and a format name that `Format::parse` refuses → `unsupported_format`; each other omnidoc error, a worker exit with no answer, a signal (memory, CPU, the wall-time kill), a bad answer frame → `convert_failed` with a fixed message and a log line (the exit status or the signal); no place within `convert.waitMs` → `server_busy` — spec 18.2 — none.
13. Ruling: the service starts the worker with `env_clear()`, `TMPDIR` set to a new private directory (mode 0700, deleted after the run), the current directory set to it, stdin and stdout piped and stderr null; Rust's standard library opens each other file with close-on-exec, so the worker gets only its three standard descriptors — spec 18.2 — none.
14. Ruling: `convert` is refused in a hook and in a transaction (`unavailable_here`, as `files.put`) — a conversion can take 120 s, and a hook or a transaction holds the writer — a package converts in a job, a route or a function.
15. Ruling: `convert.write` of xlsx with no `source` writes into `omnidoc_xlsx::File::new()`; with a `source` into `File::edit(source)`; both through `File::apply_workbook` of omnidoc item O3 (a new omnidoc item, under spec 18.5 "O3, …"), then `File::save` — the editor holds only the write API of xlsx; the map of a whole `Workbook` to editor calls is generic and belongs in omnidoc (spec 18.5, owner direction) — Task 7 waits for O3 too.
16. Ruling: `convert.write` of docx with no `source` is `Document::to_bytes`; with a `source` it is the editor of O1 (`omnidoc_docx::Editor::open(source)`, `set_document`, `save`) — spec ruling 42 — Task 8 waits for O1.
17. Ruling: the model formats are `docx` and `xlsx` only; another format in `read` or `write` is `unsupported_format` — spec 18.3 — none.
18. Ruling: the hidden worker has test operations (`test.alloc`, `test.spin`, `test.hang`, `test.connect`, `test.fds`, `test.crash`) only in a build with the feature `test-support` — a limit test needs a worker that passes the limit on purpose; a production binary has none — none.
19. Ruling: Rust packages get the service through `PackageContext::with_convert` and `PackageContext::convert()` in their own `impl` block, as dav-1a adds `with_auth` (shared file, see "Where the parts meet") — spec 18.3 "Rust code (core and Rust packages)" — `ferrobase-packages` depends on `ferrobase-convert` and so on omnidoc.
21. Ruling (controller; spec risk 12): 2d-4 does not ship before omnidoc item O4 (fuzz targets for each parser that the worker runs on hostile input) is merged in omnidoc and its first fuzz run found no open crash. Task 10 is the ship gate: it moves the pin to the merge commit that holds O4 and records the O4 result — the worker contains a crash or a hang, but a parser defect can still give a wrong document — 2d-4 waits for O4.
20. Ruling: the mail package's use of the worker (spec 18.2, last bullet) is not in 2d-4: no mail package exists on `main` — spec 18.2 says the mail package "uses it too" — the mail plan reuses `Convert` or the worker command.

### Owner questions

None open. Ruling 5 (a new dependency, `seccompiler`) and ruling 15 (omnidoc item O3) are visible to the owner in this plan and in the omnidoc plan.

## Global Constraints

- Work in `/Users/nas/code/ferrobase-2d-4` on the branch `sync-2d-4` (ruling 1). Use absolute paths. Never write in `/Users/nas/code/tinycld`, `/Users/nas/code/ferrobase`, `/Users/nas/code/ferrobase-2d`, `/Users/nas/code/omnidoc` or another worktree. Start no container.
- Edit files only with the Edit and Write tools, or `cargo fmt` (no `sed -i`, no `perl`, no `python`, no shell redirection into a file).
- Each Cargo command has the environment of the project: `CARGO_HOME=$HOME/code/vendor/cargo CARGO_PROFILE_DEV_DEBUG=line-tables-only CARGO_PROFILE_TEST_DEBUG=line-tables-only cargo …`. Do not set `RUSTFLAGS`. Only Task 1 and Task 3 use the network (ruling 4).
- **Test first, with the red on an assertion.** Each task writes its failing tests and runs them. The expected failure is an assertion that fails, not only a compile error: a new name first gets a body that gives a wrong answer, the assertion fails, then the code is written. `todo!()` is not permitted. **Each refusal path and each limit is mutation-checked:** the implementer removes the check or the limit, runs its test, sees it fail on the assertion, and puts it back (the commit body names each one so tested).
- **Test rules, for each task.** No test sleeps. No test polls with a deadline. No test asserts an upper bound on elapsed time. The one permitted time bound is `HANG_GUARD` (60 s, on a failure path only). A test waits on an event (a process exit, an answer, a gate). A wall-time test sets `convert.timeoutMs` small and uses a worker that never ends (`test.hang`), so the kill always comes first; it asserts the answer, not a time. No fixed port: a listener binds port 0. No random test input: each fixture file is made in the test by omnidoc's own writers from fixed values, or is a fixed byte string in the test. No test sets an env variable of its own process.
- **Private directories and files in tests.** Each temp directory is `tempfile::tempdir()` with mode 0700 set by the test.
- A check that passes because a step did not run is a failed check. A test that reads a list asserts that it is not empty. A test of "X is refused" has a twin that sees X pass.
- A failing check is fixed at its root cause. Never get a pass by a second run, a larger time bound, a serial run or a skip. Do not ask if a failure is older than the task.
- No `unwrap()`, no `expect()`, no `unreachable!()` and no `#[allow]` on a production path. No `unsafe`: `ferrobase-convert` inherits `unsafe_code = "forbid"`. Each public item has a doc comment. A lock that can be poisoned is taken with `unwrap_or_else(PoisonError::into_inner)`.
- **SQL text is never built from a variable, also in tests.** (This part writes no SQL.)
- **No new process-wide state.** `Convert` is a field of the app object; the semaphore of places is a field of `Convert`. The worker's `tracing` subscriber is the default of the worker process only (a separate process, started for one conversion).
- **Partial stages compile.** Each task ends with the workspace building and every test target compiling; a name that a later task fills has a body that gives a refusal (`unsupported_format`), never a `todo!()`.
- **Known-breakable files.** Each task names, in its step "Run", the existing test files that its change can turn red, and fixes each.
- No backward compatibility and no upgrade path: the product is not live.
- **The last commands of each task, and each must pass:** `cargo test` for the crates and test targets that the task touched (named in its step "Run"); `CARGO_HOME=$HOME/code/vendor/cargo cargo fmt --all --check`; `cargo clippy --workspace --all-targets -- -D warnings`; `cargo clippy --workspace --all-targets --features ferrobase/test-support,ferrobase-auth/test-support,ferrobase-backup/test-support,ferrobase-build/test-support,ferrobase-config/test-support,ferrobase-convert/test-support,ferrobase-data/test-support,ferrobase-js/test-support,ferrobase-log/test-support,ferrobase-mail/test-support,ferrobase-packages/test-support,ferrobase-push/test-support,ferrobase-react-compiler/test-support,ferrobase-s3/test-support,ferrobase-sync/test-support,ferrobase-tls/test-support -- -D warnings` (this part adds `ferrobase-convert/test-support` to the list); `CARGO_BUILD_WARNINGS=deny cargo clippy --workspace --lib --bins -- -D warnings`; `CARGO_BUILD_WARNINGS=deny cargo test --workspace --no-run`. A task that changes `client/` also runs `pnpm --dir client exec tsc --noEmit`.
- **The Linux machine.** Each test of seccomp and of the memory limit runs only on Linux (`#[cfg(target_os = "linux")]`, ruling 6). The controller runs each task's tests on the Linux machine as well as on the Mac before the task's review.
- **Full suites only at the end of the plan** (Task 10), run by the controller on the Linux machine.
- Documents, comments, messages and commit messages use ASD-STE100 Simplified Technical English.
- A commit message names no AI tool. One commit for each task at least. Do not push. An implementer dispatches no subagent and deletes each scratch directory that it makes.
- **Security review.** A task marked **[Security]** is reviewed on the strongest model after the task and before the next task starts. The implementer lists in the commit body each limit that contains a hostile file (the self-applied limits, the filter, the frame bounds, the kill, the empty environment, the closed descriptors) with the test that holds it.

## Review Focus

1. **A hostile xlsx that is a zip bomb, and a docx that makes omnidoc loop.** The first ends with `convert_failed` from the memory limit or omnidoc's own part limit, and the server keeps serving; the second is killed at `convert.timeoutMs` (or the CPU limit) with `convert_failed`, and its place is free for the next call. [Task 4: K1, K3; Task 2: L1, L2]
2. **A worker that tries to connect to a listener of the test, and that lists its open descriptors.** On Linux the connect fails with `EPERM` and the listener never accepts; the descriptors are 0, 1 and 2 only; the environment is empty. [Task 3: N1, N2; Task 2: L4]
3. **Three conversions at once with `convert.workers` 2 and a short `convert.waitMs`.** Two run; the third waits and gets `server_busy`; after one ends a new call runs. [Task 4: K2]
4. **A length frame that claims 2^63 bytes from a broken worker, and an answer header that is not JSON.** The service refuses before it allocates and gives `convert_failed`; nothing panics. [Task 1: F2; Task 4: K4]
5. **An xlsx patch that changes one cell of one sheet of a workbook with a chart and a theme.** Each part that the change does not touch is byte for byte the source's part; the changed sheet has the new value. [Task 7: X2]

## File Map

| Task | Creates | Modifies |
|---|---|---|
| 1 | `crates/ferrobase-convert/{Cargo.toml,src/lib.rs,src/frame.rs,src/request.rs}` | `Cargo.toml` (workspace dependencies: the three omnidoc crates, `ferrobase-convert`), `Cargo.lock` |
| 2 | `crates/ferrobase-convert/src/worker.rs`, `crates/ferrobase/tests/convert_worker.rs` | `crates/ferrobase-convert/src/lib.rs`, `crates/ferrobase/{Cargo.toml,src/main.rs}` (the dependency `ferrobase-convert`; the dev-dependencies `omnidoc-docx`, `omnidoc-xlsx`) |
| 3 | `crates/ferrobase-convert/src/sandbox.rs` | `crates/ferrobase-convert/{Cargo.toml,src/worker.rs}`, `Cargo.toml`, `Cargo.lock`, `crates/ferrobase/tests/convert_worker.rs` |
| 4 | `crates/ferrobase-convert/src/service.rs`, `crates/ferrobase/tests/convert.rs` | `crates/ferrobase-convert/src/lib.rs`, `Cargo.toml` (`omnidoc-zip` at the same `rev`), `crates/ferrobase/Cargo.toml` (the dev-dependency `omnidoc-zip`), `Cargo.lock` |
| 5 | `crates/ferrobase/src/convert_settings.rs` | `crates/ferrobase/src/{lib.rs,backend.rs,serve_settings.rs,config_command.rs,main.rs}` |
| 6 | `crates/ferrobase-js/src/convert.rs`, `crates/ferrobase-js/src/web/convert.js`, `crates/ferrobase-js/tests/convert.rs`, `crates/ferrobase/src/convert_bridge.rs` | `crates/ferrobase-js/src/{lib.rs,pool.rs,side.rs,shared.rs,server_module.js}`, `client/src/server.d.ts`, `crates/ferrobase/src/backend.rs`, `crates/ferrobase/tests/convert.rs` |
| 7 (after O2, O3) | — | `Cargo.toml` (`rev`), `Cargo.lock`, `crates/ferrobase-convert/{Cargo.toml,src/worker.rs,src/request.rs}`, `crates/ferrobase/tests/convert.rs` |
| 8 (after O1, O2) | — | `Cargo.toml` (`rev`), `Cargo.lock`, `crates/ferrobase-convert/src/worker.rs`, `crates/ferrobase/tests/convert.rs` |
| 9 | `crates/ferrobase-packages/src/package_convert.rs` | `crates/ferrobase-packages/{Cargo.toml,src/lib.rs,src/rust_package.rs}`, `crates/ferrobase/src/rust_runtime.rs`, `crates/ferrobase-packages/tests/rust_packages.rs` |
| 10 (after O4) | — | `Cargo.toml` (`rev`), `Cargo.lock`, `README.md` ("Limits and flags", the exports of `ferrobase:server`, a new part "Convert", "Dependencies"), `docs/specs/2026-12-17-sync-2d-design.md`, this plan |

## Where the parts meet

2d-1, 2d-2 and 2d-4 are built in parallel in separate worktrees. **2d-4 merges at any time**; it shares no line with 2d-1 or 2d-2 except adjacent rows (the full table is in `docs/plans/2026-12-17-sync-2d-1-rpc.md`, "Where the parts meet"):

- Root `Cargo.toml`: `[workspace.dependencies]` gets the omnidoc crates, `ferrobase-convert` and `seccompiler`. The members glob is `crates/*` (fact A9), so the new crate needs no member line. `Cargo.lock`: regenerated at the rebase by `cargo metadata`; a conflict there is solved by taking either side and running one `cargo check`.
- `crates/ferrobase-js/src/{lib.rs,pool.rs,server_module.js}`, `client/src/server.d.ts`: `convert` beside 2d-1's `rpc` and 2d-2's `channels`.
- `crates/ferrobase/src/{serve_settings.rs,config_command.rs,main.rs,lib.rs,backend.rs}`: `ConvertSettings` chained beside the others; the hidden command in `main.rs`.
- `README.md`: "Limits and flags", the exports, and a new part "Convert".
- `crates/ferrobase-packages/src/rust_package.rs` and `crates/ferrobase/src/rust_runtime.rs:399-406`: the dav parts (dav-1a, dav-1b, dav-1c, plans in `/Users/nas/code/ferrobase-dav/docs/plans/`) also add a field and a builder there; 2d-4 adds `convert: Option<PackageConvert>` after the last field and `with_convert`/`convert` in its own `impl` block at the end of the file, and one `.with_convert(…)` in the chain. A rebase is an adjacent-line merge.
- The omnidoc repository: items O1, O2, O3 and O4 merge there first (plan `docs/plans/2026-12-17-omnidoc-o1-o2.md`). Tasks 1-6 and 9 need none of them; Task 7 needs O2 and O3; Task 8 needs O1 and O2; Task 10, the ship gate, needs O4 (ruling 21). 2d-4 merges only after Task 10.
- 2d-1 (`RustPackage::functions`, `mod rpc;` in fbtest) and 2d-2 (`RustPackage::channels`, `with_channels`, `mod channels;`) also change `rust_package.rs`, `rust_runtime.rs` and `crates/ferrobase-pkg-fbtest/src/lib.rs`, each in its own block. When an item is late, Tasks 7 and 8 wait and the rest merges (the model functions then answer `unsupported_format`, which Task 6's tests pin until Task 7 changes them).

## Names that the tasks share

| Name | Defined in | Used in |
|---|---|---|
| `frame::{write_frame, read_frame, FrameError, MAX_HEADER_BYTES, MAX_INPUT_BYTES, MAX_OUTPUT_BYTES}`, `request::{Request, Op, Answer, Degradation, WorkerError, ModelFormat}` | Task 1 | 2-8 |
| `worker::run() -> ExitCode`, `worker::Limits { memory_bytes, cpu_seconds, file_bytes }`, `WORKER_ARG = "convert-worker"`, the env-free argument form `convert-worker --memory-mb N --cpu-ms N` | Task 2 | 3, 4 |
| `sandbox::deny_network()`, `DENIED_SYSCALLS` | Task 3 | 4 |
| `service::{Convert, ConvertSettings, WorkerCommand, Converted, ConvertedModel, ConvertedText, ConvertError}` | Task 4 | 5-9 |
| `convert_settings::{ConvertSettingsKeys, KEYS, FLAGS}` (binary) | Task 5 | 6, 10 |
| `ferrobase_js::convert::{AppConvert, ConvertCall, ConvertReply}`, `Pool::attach_convert`, `SideKind::{ConvertFile, ConvertRead, ConvertWrite, ConvertText}`, `convert_bridge::AppConvertService` | Task 6 | 7, 8 |
| `ferrobase_packages::package_convert::PackageConvert`, `PackageContext::{with_convert, convert}` | Task 9 | — |

## Facts of the built code

Checked at `6a95f738` (`origin/main`) and at omnidoc `7ad27e80` on 2026-12-17. A fact that turns out different is not a reason to guess: the implementer writes the difference below the item and reports the tasks that it changes.

- **A1.** omnidoc at `7ad27e80` (`https://github.com/nathanstitt/omnidoc`): crates `omnidoc` (`crates/omnidoc`), `omnidoc-docx` (`crates/docx`), `omnidoc-xlsx` (`crates/xlsx`), each version `0.0.0`, edition 2021, `publish = false`. `omnidoc::{Document, OpenOptions, Format, ConvertOptions, convert, Error, ErrorKind}`: `convert(input: impl Read, out: &mut dyn Write, opts: &ConvertOptions)` (`crates/omnidoc/src/convert.rs:67`); `ConvertOptions { from, to, open, pdf, docx, markdown, csv, xlsx, rtf, pptx, epub, html_out, image, svg, bundled_fonts }` (:17-52); `Document::open_bytes(data: Vec<u8>, opts)` and `open_bytes_as(format, data, opts)` (`document.rs:408`, `:416`); `Format::{Unknown, Pdf, Docx, Html, Markdown, Text, Csv, Tsv, Xlsx, Xls, Rtf, Pptx, Epub, Png, Jpeg, Heic, WebP, Svg}` and `Format::parse(&str)` (`format.rs:11`, `:105`); `can_convert(from, to)` (`format.rs:235`); `Error::kind() -> ErrorKind` with `ErrorKind::UnsupportedFormat` for an undetected input, an unsupported input or output (`error.rs:10-14`, `:220-231`, `:273`). Each conversion opens a `tracing` span `omnidoc.write` and logs degradations as WARN events (`write/xlsx.rs:29`).
- **A2.** `omnidoc-resource`'s default feature `http` brings `ureq` with `rustls` (`crates/resource/Cargo.toml:9-16`); the `omnidoc` facade depends on `omnidoc-resource` with default features. The worker never calls `open_url` (spec 18.2).
- **A3.** `omnidoc-xlsx`: `File::edit(data: Vec<u8>)` (`crates/xlsx/src/edit/mod.rs:63`), `File::new()` (:83), `File::save(&self) -> Result<Vec<u8>, Error>` (:157, writes each untouched part with its stored bytes), `SheetEdit::{set_string, set_number, set_bool, set_date, set_formula, clear_cell, cell, cells}` (`edit/sheet.rs:679-784`), `set_cell_style` (`edit/styles.rs:418`); the read model `Workbook::open_bytes(&[u8])` (`lib.rs:456`) with `Workbook { sheets, date1904, defined_names, default_font }`, `Sheet`, `Cell { text, value, formula, style_id, style: Arc<Style> }`, `Value::{Empty, String, Number, Bool, Date { serial, time }, Error}` (`lib.rs:231-350`). No `serde`.
- **A4.** `omnidoc-docx`: `Document::open_bytes(&[u8])`, `Document::to_bytes()` (`crates/docx/src/lib.rs:75-89`); unknown elements are dropped (:4-5); `MAX_NESTING` 64 (:70-73); the model types in `model.rs` (`Document`, `Block`, `Paragraph`, `ParaChild`, `Run`, `RunContent`, `Table`, … and `AlternateContent(pub(crate) String)` :321). No `serde`.
- **A5.** `crates/ferrobase/src/main.rs`: `fn main() -> ExitCode` (:1551) makes the tokio runtime first (:1555), then `catch_hangups`, then `Cli::parse()` (:1565), then `init_tracing` (:1580); `enum Command` (:25); hidden flags use `#[arg(…, hide = true)]` (:113, :231-275).
- **A6.** `crates/ferrobase/Cargo.toml`: `nix = { version = "=0.30.1", default-features = false, features = ["resource", "fs", "user"] }` under `[target.'cfg(unix)'.dependencies]` (:129-132; "a safe wrapper of `getrusage`, so that the workspace's `unsafe_code = "forbid"` holds"); the dev-dependency `ferrobase = { path = ".", features = ["test-support"] }` (:177), so `CARGO_BIN_EXE_ferrobase` in its tests is built with `test-support`.
- **A7.** `crates/ferrobase-js/src/web/files.js:45-46`: `checkTimers('files.put')` throws at the load, in a hook and in a transaction (the model of ruling 14); `P.requestBytes(JSON, bytes)` sends one buffer and resolves with `[text, buffer]` (`engine.rs:139-144`, `runtime.rs:711`, `:984`, `call.rs:179`). `crates/ferrobase-js/src/side.rs:20-67` `SideKind` (the model: `FilesPut`, `MailSend`); `crates/ferrobase-js/src/mail.rs` (the model of a service trait, `AppMail`, and its checks of each field again); `Pool::attach_mail` (`pool.rs:1249`); `crates/ferrobase/src/backend.rs:699` `pool.attach_mail(services.mail.clone())`.
- **A8.** `crates/ferrobase-packages/src/rust_package.rs`: `PackageContext { package, db, pool, settings, secrets, listeners }` (:99-106), `PackageContext::new` with six arguments (:111-120); `crates/ferrobase/src/rust_runtime.rs:399` builds it.
- **A9.** Root `Cargo.toml`: `[workspace.dependencies]` (:27), `tokio` with `full` (:29), `serde_json` with `preserve_order` and `arbitrary_precision` (:73), `tempfile` (:78), `tracing` (:92), `tracing-subscriber` with `env-filter` (:93), `rust-version = "1.97"` (:24), `[workspace.lints] unsafe_code = "forbid"` (:214); the members cover `crates/*`. No git dependency exists. No `deny.toml` exists and `.github/workflows/ci.yml` has no `cargo deny` step. `rust-toolchain.toml` pins 1.100.1 (omnidoc needs 1.92).
- **A10.** `crates/ferrobase-js/Cargo.toml:68-73`: the one crate with `unsafe_code = "deny"` (for one function). Each other crate inherits `forbid`.
- **A11.** The settings touch points: as fact A14 of `docs/plans/2026-12-17-sync-2d-1-rpc.md` (`serve_settings.rs` `SERVE_KEYS`, `SERVE_FLAGS`, `registry_with`, `dev_registry`, `flag_names`; `config_command.rs:548`; `main.rs:224`, `:1721-1783`; `lib.rs:124-165`; `backend.rs:756`). `crates/ferrobase/src/server_code_settings.rs` is the model of a settings file with its own `KEYS` and `FLAGS`.

## Facts to verify (Part B)

Each is answered by a test before the code that depends on it. The implementer writes the answer below the item.

- **B1 (Task 1).** The omnidoc crates resolve in the workspace lock with the workspace's pinned versions (`=` pins such as `rustls`, `tokio-rustls`) and no version conflict; `cargo tree -p ferrobase-convert -e normal` shows no second `ring` major and no native code other than `ring`. When a pin conflicts, the implementer stops and reports (an omnidoc item would move omnidoc's pin, or the `http` feature is turned off: `default-features = false` on the facade if omnidoc offers it).
- **B2 (Task 2).** `nix::sys::resource::setrlimit` with `Resource::RLIMIT_AS`, `RLIMIT_CPU` and `RLIMIT_FSIZE` is in nix 0.30.1 with the feature `resource` (no new feature). Test **L0 `the_worker_reports_its_limits`** (the worker's `test.limits` op answers what `getrlimit` reads).
- **B3 (Task 2).** macOS accepts `RLIMIT_AS` and does not enforce it; Linux enforces it. Test **L1** runs on Linux; on macOS the implementer records what `test.alloc` of 2 GiB does under a 1,024 MB limit (below this item), and the README states it (ruling 6).
- **B4 (Task 3).** `seccompiler`'s `apply_filter_all_threads` installs on Linux with no privilege (it sets `no_new_privs` first, or the implementer sets it with `nix::sys::prctl::set_no_new_privs` if nix 0.30.1 has it in reach without a new feature). Test **N1**.
- **B5 (Task 2).** `tracing-subscriber`'s `registry()` with a custom `Layer` sees the WARN events of omnidoc inside the `omnidoc.write` span, with the message field. Test **W1 `a_degradation_comes_back`** (an HTML table with content that the xlsx writer does not write, A1).
- **B6 (Task 6).** A side request of `ferrobase-js` can answer with one buffer (`[text, buffer]`) and take one buffer; `convert.write` with a `source` sends the model in the JSON text and the source in the buffer (no request carries two buffers). Test **J3**.

Answers (from the reports of Tasks 1-8):

- **B1: yes.** The omnidoc crates resolve with no conflict (at `370e465b`, and again at each later pin). `cargo tree -p ferrobase-convert -e normal` has one `ring` (0.17.14, through `rustls` 0.23.48, `ureq` and the `http` feature of `omnidoc-resource`). No `*-sys` crate and no `cc` or `cmake` in the normal tree: `ring` is the only native code. The lock versions of `ring`, `rustls`, `tokio-rustls` and `rustls-webpki` did not change.
- **B2: yes.** `setrlimit` and `getrlimit` of nix 0.30.1 with `RLIMIT_AS`, `RLIMIT_CPU` and `RLIMIT_FSIZE` need only the feature `resource`. L0 passes.
- **B3: different from the item.** macOS does not accept a finite `RLIMIT_AS`: `setrlimit` gives `EINVAL` (for 256 MB and 1,024 MB; `ulimit -v` also fails). The worker ignores that one error on macOS only. Under `--memory-mb 1024`, `test.alloc` of 2 GiB on macOS passes (data `2147483648`). Linux enforces the limit: L1 passes on Linux (CI and the Linux machine). The README states it (ruling 6).
- **B4: yes.** `seccompiler` 0.5.0 `apply_filter_all_threads` calls `prctl(PR_SET_NO_NEW_PRIVS, 1)` itself, then `seccomp(SET_MODE_FILTER, TSYNC)`. No privilege and no nix call is needed. N1 passes on Linux.
- **B5: yes.** A `registry()` with a custom `Layer` sees the WARN events of omnidoc with their message field. W1 gets "xlsxwrite: dropped 1 non-table block(s)..." for an HTML table and a paragraph, and no degradation for a table only.
- **B6: yes.** `P.requestBytes(text, view)` sends one buffer, and the reply is `[text, ArrayBuffer | null]`. `convert.write` with a source sends the model as JSON text and the source as the one buffer (`source: true`). J3 shows it (also from a subarray view); J1 and J3 show the output bytes as a `Uint8Array`.

---

### Task 1: The crate, the omnidoc pin and the pipe frames **[Security]**

**Files:** see the File Map.

**Interfaces:**
- Consumes: facts A1, A2, A9; B1.
- Produces:

```toml
# Cargo.toml [workspace.dependencies]
omnidoc = { git = "https://github.com/nathanstitt/omnidoc", rev = "7ad27e80211d028bd6afd9856107b3643bc2aec1" }
omnidoc-docx = { git = "https://github.com/nathanstitt/omnidoc", rev = "7ad27e80211d028bd6afd9856107b3643bc2aec1" }
omnidoc-xlsx = { git = "https://github.com/nathanstitt/omnidoc", rev = "7ad27e80211d028bd6afd9856107b3643bc2aec1" }
ferrobase-convert = { path = "crates/ferrobase-convert" }
# crates/ferrobase-convert/Cargo.toml: features { test-support = [] }; deps omnidoc*, serde, serde_json, tokio (process, io-util, sync, time),
# tempfile, tracing, tracing-subscriber (registry), thiserror if the workspace has it; [target.'cfg(unix)'.dependencies] nix "=0.30.1" (resource)
```

```rust
// crates/ferrobase-convert/src/frame.rs
pub const MAX_HEADER_BYTES: u64 = 64 * 1024;
pub const MAX_INPUT_BYTES: u64 = 256 * 1024 * 1024;
pub const MAX_OUTPUT_BYTES: u64 = 256 * 1024 * 1024;
#[derive(Debug, thiserror::Error)] pub enum FrameError { Io(std::io::Error), TooLong { length: u64, limit: u64 }, Closed }
pub fn write_frame(out: &mut impl std::io::Write, bytes: &[u8]) -> Result<(), FrameError>;
pub fn read_frame(input: &mut impl std::io::Read, limit: u64) -> Result<Vec<u8>, FrameError>;
pub async fn write_frame_async(out: &mut (impl tokio::io::AsyncWrite + Unpin), bytes: &[u8]) -> Result<(), FrameError>;
pub async fn read_frame_async(input: &mut (impl tokio::io::AsyncRead + Unpin), limit: u64) -> Result<Vec<u8>, FrameError>;
// crates/ferrobase-convert/src/request.rs (serde, camelCase, deny_unknown_fields)
pub enum ModelFormat { Docx, Xlsx }
pub enum Op { File { from: String, to: String }, Read { format: ModelFormat }, Write { format: ModelFormat, has_source: bool }, Text { format: String } /* + test ops under test-support */ }
pub struct Request { pub op: Op }
pub struct Degradation { pub target: String, pub message: String }
pub enum WorkerError { UnsupportedFormat { message: String }, Failed { message: String } }
pub struct Answer { pub ok: bool, pub warnings: Vec<Degradation>, pub error: Option<WorkerError>, pub has_data: bool }
```

**Rules:**
- `read_frame` reads the 8-byte length, refuses a length over `limit` before it allocates, then reads exactly that many bytes; an end of input inside a frame is `Closed`.
- The crate has no `pub` item that opens a file outside its temp directory.

- [ ] **Step 1: Write the failing tests** (unit tests in `frame.rs` and `request.rs`): **F1 `a_frame_round_trips`** (0 bytes, 1 byte, 70,000 bytes); **F2 `a_long_length_is_refused_before_reading`** (a reader that gives the length `u64::MAX` and then panics if read again: `TooLong`); **F3 `a_short_frame_is_closed`**; **F4 `a_request_has_the_documented_json`** (each op's exact JSON text; an unknown field is refused).
- [ ] **Step 2: Wrong bodies** (`read_frame` gives an empty vector); run `cargo test -p ferrobase-convert` — Expected: FAIL on the assertions.
- [ ] **Step 3: Implement.** Mutation-check F2.
- [ ] **Step 4: Run** `cargo test -p ferrobase-convert`, `cargo tree -p ferrobase-convert -e normal` (B1; the answer below B1) — Expected: PASS. Then the last commands.
- [ ] **Step 5: Commit**

```bash
git add Cargo.toml Cargo.lock crates/ferrobase-convert
git commit -m "convert: the crate, the omnidoc pin and the pipe frame format"
```

### Task 2: The `convert-worker` process and its own limits **[Security]**

**Files:** see the File Map.

**Interfaces:**
- Consumes: Task 1; facts A1, A5, A6; B2, B3, B5.
- Produces:

```rust
// crates/ferrobase-convert/src/worker.rs
pub const WORKER_ARG: &str = "convert-worker";
pub struct Limits { pub memory_bytes: u64, pub cpu_seconds: u64, pub file_bytes: u64 }
/// The worker: parse `--memory-mb` and `--cpu-ms` of argv, set the limits, then read one request from stdin and write
/// one answer to stdout. The exit code is 0 after an answer (also a failed one), 2 for a bad argument, 3 when a limit
/// cannot be set (no request is read).
pub fn run() -> std::process::ExitCode;
// crates/ferrobase/src/main.rs: the first statement of main() (ruling 7):
//   if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new(ferrobase_convert::worker::WORKER_ARG)) { return ferrobase_convert::worker::run(); }
// enum Command gets #[command(hide = true)] ConvertWorker (never reached; its arm returns ExitCode::from(2)).
```

**Rules:**
- The order (spec 18.2): limits (`RLIMIT_AS` = `memory_bytes`, `RLIMIT_CPU` = `cpu_seconds` (ruling 10), `RLIMIT_FSIZE` = `MAX_OUTPUT_BYTES`), then (Task 3) the filter, then the `tracing` subscriber that collects degradations (ruling 11), then the request.
- `Op::File`: `Format::parse(from)`, `Format::parse(to)` (refusal → `UnsupportedFormat`), `can_convert`, then `omnidoc::convert(&input[..], &mut out, &ConvertOptions { from, to, ..Default::default() })`; output over `MAX_OUTPUT_BYTES` → `Failed`.
- `Op::Text`: as `File` with `to: Format::Text`; the answer's data is the UTF-8 text.
- `Op::Read` and `Op::Write`: `UnsupportedFormat` until Task 7 and Task 8.
- Test ops (feature `test-support`, ruling 18): `test.alloc { bytes }` (allocate and touch), `test.spin` (a loop that reads a volatile counter), `test.hang` (read stdin until it ends), `test.fds` (list `/proc/self/fd` or `/dev/fd`), `test.env` (the count of env variables), `test.limits` (`getrlimit` of the three), `test.crash` (abort).
- No `unwrap` and no `panic` on the request path: each failure is an answer.

- [ ] **Step 1: Write the failing tests** in `crates/ferrobase/tests/convert_worker.rs` (each spawns `env!("CARGO_BIN_EXE_ferrobase")` with `convert-worker --memory-mb 1024 --cpu-ms 60000`, `env_clear()`, piped stdin/stdout, and writes frames):
  - **C1 `a_docx_converts_to_pdf`:** a docx made in the test by `omnidoc_docx` (`Document` with one paragraph "Hello", `to_bytes`) → `pdf`; the answer is ok, the data starts with `%PDF-`.
  - **C2 `text_of_a_docx`:** the same docx → `Op::Text`: the text holds `Hello`.
  - **C3 `an_unknown_format_is_unsupported`:** `from: "abc"` → `UnsupportedFormat`; `docx` → `xls` (not an output) → `UnsupportedFormat`; twin C1.
  - **W1 `a_degradation_comes_back`** (B5).
  - **L0 `the_worker_reports_its_limits`** (B2): `test.limits` gives 1,073,741,824, 60 and `MAX_OUTPUT_BYTES`; with `--cpu-ms 1`, 1 s.
  - **L1 `the_memory_limit_ends_an_allocation`** (Linux; B3): `--memory-mb 256`, `test.alloc` of 1 GiB: the worker ends with no ok answer (an abort or an answer `Failed`); twin: 64 MiB passes.
  - **L2 `the_cpu_limit_ends_a_loop`:** `--cpu-ms 1000`, `test.spin`: the worker ends by `SIGXCPU` or `SIGKILL` (the test reads the signal from the exit status).
  - **L3 `a_bad_argument_is_exit_2`.**
  - **L4 `the_worker_has_three_descriptors_and_no_env`:** spawned by the test with `env_clear()`, `test.fds` gives `[0, 1, 2]` (and the descriptor of the listing itself, which the op leaves out); `test.env` gives 0. (Task 4 proves the same for the service's own spawn.)
- [ ] **Step 2: Wrong bodies** (`run` answers `Failed` for each op); run `cargo test -p ferrobase --features test-support --test convert_worker` — Expected: FAIL on the assertions.
- [ ] **Step 3: Implement** by the rules. Mutation-check L1 (no `RLIMIT_AS`), L2 (no `RLIMIT_CPU`), C3.
- [ ] **Step 4: Run** `cargo test -p ferrobase --features test-support --test convert_worker` on the Mac and on the Linux machine, and `cargo test -p ferrobase --features test-support --test cli` (or the test that checks `ferrobase --help`; the implementer names it) — Expected: PASS. Known-breakable: tests of the `--help` text or of the command list. Then the last commands.
- [ ] **Step 5: Commit**

```bash
git add crates/ferrobase-convert crates/ferrobase
git commit -m "convert: the convert-worker command limits itself before it reads a byte"
```

### Task 3: No network in the worker on Linux **[Security]**

**Files:** see the File Map.

**Interfaces:**
- Consumes: Task 2; B4.
- Produces:

```rust
// crates/ferrobase-convert/src/sandbox.rs (cfg(target_os = "linux"); a no-op with a doc comment elsewhere, ruling 6)
pub const DENIED_SYSCALLS: &[&str] = &["socket", "socketpair", "connect", "bind", "listen", "accept", "accept4", "sendto", "sendmsg", "sendmmsg"];
/// Installs the filter on each thread of the process (ruling 5). An error ends the worker with exit 3.
pub fn deny_network() -> Result<(), SandboxError>;
// Cargo.toml: seccompiler under [target.'cfg(target_os = "linux")'.dependencies] (workspace dependency, the newest version that builds on 1.97)
```

**Rules:**
- `deny_network` runs right after the limits (Task 2's order). A failure to install is an exit with code 3 and no request read.
- Test op `test.connect { port }` (feature `test-support`): `std::net::TcpStream::connect(("127.0.0.1", port))`, answers the error kind and the raw OS error.

- [ ] **Step 1: Write the failing tests** in `crates/ferrobase/tests/convert_worker.rs` (Linux only): **N1 `the_worker_cannot_connect`** (the test binds `127.0.0.1:0`, gives the port to `test.connect`: the answer has raw OS error `EPERM` (1); then the test checks with a non-blocking `accept` that nothing connected, after the worker's exit); **N2 `each_denied_syscall_is_in_the_filter`** (a unit test in `sandbox.rs`: the built filter maps each name of `DENIED_SYSCALLS` to its number and to `EPERM`); **N3** the twin: C1 of Task 2 still passes with the filter (a conversion uses no denied call).
- [ ] **Step 2: Wrong body** (`deny_network` returns `Ok` and installs nothing); run the tests on the Linux machine — Expected: FAIL on N1.
- [ ] **Step 3: Implement.** Mutation-check N1 (remove `connect` from the list: N1 fails; `socket` stays, so the implementer removes both `socket` and `connect` for this check and writes it in the commit body).
- [ ] **Step 4: Run** `cargo test -p ferrobase-convert` and `cargo test -p ferrobase --features test-support --test convert_worker` on the Linux machine and on the Mac (the Mac runs C1-L4 and skips N1) — Expected: PASS. Then the last commands.
- [ ] **Step 5: Commit**

```bash
git add Cargo.toml Cargo.lock crates/ferrobase-convert crates/ferrobase/tests/convert_worker.rs
git commit -m "convert: a seccomp filter refuses the network in the worker on Linux"
```

### Task 4: The service: places, the wait, the kill and the map of failures **[Security]**

**Files:** see the File Map.

**Interfaces:**
- Consumes: Tasks 1-3.
- Produces:

```rust
// crates/ferrobase-convert/src/service.rs
/// The five settings of spec 19.
pub struct ConvertSettings { pub workers: usize, pub wait: Duration, pub memory_mb: u64, pub cpu_ms: u64, pub timeout: Duration }
impl Default for ConvertSettings { /* 2, 30 s, 1024, 60000, 120 s */ }
/// How to start a worker: the program and the arguments before the limits (the binary: current_exe(), ["convert-worker"]).
pub struct WorkerCommand { pub program: PathBuf, pub args: Vec<OsString> }
pub struct Converted { pub bytes: Vec<u8>, pub warnings: Vec<Degradation> }
pub struct ConvertedModel { pub model: serde_json::Value, pub warnings: Vec<Degradation> }
pub struct ConvertedText { pub text: String, pub warnings: Vec<Degradation> }
#[derive(Debug, thiserror::Error)] pub enum ConvertError { Failed, UnsupportedFormat(String), Busy, TooLarge }
impl ConvertError { pub fn code(&self) -> &'static str; /* convert_failed, unsupported_format, server_busy, convert_failed */ }
pub struct Convert { /* settings, command, Semaphore */ }
impl Convert {
    pub fn new(settings: ConvertSettings, command: WorkerCommand) -> Convert;
    pub async fn file(&self, bytes: Vec<u8>, from: &str, to: &str) -> Result<Converted, ConvertError>;
    pub async fn read(&self, bytes: Vec<u8>, format: ModelFormat) -> Result<ConvertedModel, ConvertError>;
    pub async fn write(&self, model: &serde_json::Value, format: ModelFormat, source: Option<Vec<u8>>) -> Result<Converted, ConvertError>;
    pub async fn text(&self, bytes: Vec<u8>, format: &str) -> Result<ConvertedText, ConvertError>;
}
```

**Rules:**
- A call takes a place with `tokio::time::timeout(settings.wait, semaphore.acquire())`; a timeout is `Busy` (spec 18.2).
- Input over `MAX_INPUT_BYTES` is `TooLarge` before a place is taken.
- The spawn (ruling 13): `tokio::process::Command::new(program).args(args).arg("--memory-mb").arg(n).arg("--cpu-ms").arg(n).env_clear().env("TMPDIR", dir).current_dir(dir).stdin(piped).stdout(piped).stderr(null).kill_on_drop(true)`; `dir` is a `tempfile::tempdir()` with mode 0700, dropped after the wait.
- The write of the request and the read of the answer run under `tokio::time::timeout(settings.timeout, …)`; at the timeout the service kills the child, waits for its exit and gives `Failed` with a log line (spec 18.2: a kill is the only stop).
- The answer header is read with `MAX_HEADER_BYTES`, the data with `MAX_OUTPUT_BYTES`; a frame error, a bad header, an exit with no answer → `Failed` with a log line that has the exit status or the signal (ruling 12).
- The place is held until the child exited (a killed child does not free a place before its exit).

- [ ] **Step 1: Write the failing tests** in `crates/ferrobase/tests/convert.rs` (a `Convert` with `WorkerCommand { program: env!("CARGO_BIN_EXE_ferrobase"), args: ["convert-worker"] }`; the test ops through a `test-support` method `Convert::run_test_op(op)` that has the same path as the four functions):
  - **K0 `file_and_text_through_the_service`** (C1 and C2 through `Convert`).
  - **K1 `a_zip_bomb_is_convert_failed`:** a docx whose `word/document.xml` is 1 GiB of a repeated fixed element, deflated (made in the test with omnidoc's own zip writer, `omnidoc-zip` at the same `rev`, as a dev-dependency of `ferrobase`; the workspace has no other zip writer); the answer is `Failed` (omnidoc's part limit or the memory limit); a later K0 call passes.
  - **K2 `three_calls_with_two_workers`:** `workers: 2`, `wait` small; two `test.hang` calls hold the places (the test proves both started with a test-support count of running workers); the third is `Busy`; after the test ends one hang (through its kill at `timeout` set small for that call's `Convert`, or by a gate op `test.gate` that waits for a byte on stdin, which the test sends; the implementer picks one and names it), a new call passes.
  - **K3 `a_hang_is_killed_at_the_wall_time`:** `timeout` small, `test.hang` → `Failed`; the child exited (no zombie: a test-support count of live children is 0).
  - **K4 `a_broken_answer_is_convert_failed`:** `test.crash` → `Failed`; a worker program that writes a length of `u64::MAX` (a test op `test.badframe`) → `Failed`, and no allocation of that size (the call returns).
  - **K5 `unsupported_format_keeps_its_code`.**
  - **K6 `the_service_spawn_has_no_env_and_three_descriptors`** (`test.env` and `test.fds` through the service; the environment of the test process has variables, so the twin is the test's own env count above 0).
  - **K7 `too_large_input_is_refused_early`.**
- [ ] **Step 2: Wrong bodies** (`Convert::file` gives `Failed`); run `cargo test -p ferrobase --features test-support --test convert` — Expected: FAIL on the assertions.
- [ ] **Step 3: Implement** by the rules. Mutation-check K2 (no semaphore), K3 (no timeout), K4 (read the answer header with `MAX_OUTPUT_BYTES` in place of `MAX_HEADER_BYTES`, and give `test.badframe` a header length of 1 MiB: K4 fails on its assertion that the header was refused), K6 (no `env_clear`).
- [ ] **Step 4: Run** `cargo test -p ferrobase-convert` and `cargo test -p ferrobase --features test-support --test convert --test convert_worker` on the Mac and on the Linux machine — Expected: PASS. Then the last commands.
- [ ] **Step 5: Commit**

```bash
git add Cargo.toml Cargo.lock crates/ferrobase-convert crates/ferrobase/tests/convert.rs crates/ferrobase/Cargo.toml
git commit -m "convert: the service with places, a wait, a wall-time kill and a map of failures"
```

### Task 5: The settings and `Convert` on the app object

**Files:** see the File Map.

**Interfaces:**
- Consumes: Task 4; fact A11.
- Produces:

```rust
// crates/ferrobase/src/convert_settings.rs (model: server_code_settings.rs)
pub(crate) const KEYS: [KeySpec; 5];   // convert.workers, convert.waitMs, convert.memoryMb, convert.cpuMs, convert.timeoutMs (Place::Deployment)
pub(crate) const FLAGS: [(&str, &str); 5]; // --convert-workers, --convert-wait-ms, --convert-memory-mb, --convert-cpu-ms, --convert-timeout-ms
pub(crate) fn resolve(values: &ServeValues) -> Result<ferrobase_convert::ConvertSettings, ConfigError>;
// the app object (backend.rs) owns Arc<Convert> built with WorkerCommand { program: std::env::current_exe()?, args: [WORKER_ARG] }
```

**Rules:**
- Ranges: `workers` 1 to 64 (default 2); `waitMs` 0 to 600,000 (30,000); `memoryMb` 64 to 65,536 (1,024); `cpuMs` 1,000 to 3,600,000 (60,000); `timeoutMs` 1,000 to 3,600,000 (120,000). A value outside is the config error of the other integer keys.
- The chain: `registry_with`, `dev_registry`'s list, `flag_names`, `config_command::default_of`, `main.rs` flags.
- `current_exe()` failing at start is a start error with a clear message (no fallback path).

- [ ] **Step 1: Write the failing tests:** in the settings tests (the implementer names the file of `server_code_settings`' tests) **S1 `the_convert_keys_have_their_defaults`** (`ferrobase config` lists the five keys and defaults); **S2 `a_value_out_of_range_is_refused`** (each key at both ends, and the twins in range); **S3 `the_app_object_owns_one_convert`** (a served app's test-support handle gives the settings it read from `--convert-workers 3`).
- [ ] **Step 2: Wrong bodies** (`resolve` gives the defaults); run — Expected: FAIL on S2, S3.
- [ ] **Step 3: Implement.** Mutation-check S2.
- [ ] **Step 4: Run** the settings, config and serve tests (as 2d-1 Task 5) — Expected: PASS. Known-breakable: tests that count flags or list keys; `readme.rs` if it runs `ferrobase config`. Then the last commands.
- [ ] **Step 5: Commit**

```bash
git add crates/ferrobase
git commit -m "serve: the convert settings and one Convert on the app object"
```

### Task 6: `convert` in `ferrobase:server` **[Security]**

**Files:** see the File Map.

**Interfaces:**
- Consumes: Tasks 4, 5; fact A7; B6.
- Produces:

```rust
// crates/ferrobase-js/src/convert.rs (model: mail.rs)
pub enum ConvertCall { File { from: String, to: String, bytes: Vec<u8> }, Read { format: String, bytes: Vec<u8> }, Write { format: String, model: serde_json::Value, source: Option<Vec<u8>> }, Text { format: String, bytes: Vec<u8> } }
pub struct ConvertReply { pub bytes: Option<Vec<u8>>, pub model: Option<serde_json::Value>, pub text: Option<String>, pub warnings: Vec<(String, String)> }
pub trait AppConvert: Send + Sync { fn convert(&self, call: ConvertCall) -> Pin<Box<dyn Future<Output = Result<ConvertReply, (&'static str, String)>> + Send>>; }
impl Pool { pub fn attach_convert(&self, convert: Arc<dyn AppConvert>); }
// SideKind gets ConvertFile, ConvertRead, ConvertWrite, ConvertText ("convert.file", "convert.read", "convert.write", "convert.text")
// crates/ferrobase/src/convert_bridge.rs: AppConvertService(Arc<Convert>) implements AppConvert; backend.rs attaches it to each pool.
```

```ts
// client/src/server.d.ts
export interface ConvertWarning { target: string; message: string }
export const convert: {
    file(bytes: Uint8Array, options: { from: string; to: string }): Promise<{ bytes: Uint8Array; warnings: ConvertWarning[] }>
    read(bytes: Uint8Array, options: { format: 'docx' | 'xlsx' }): Promise<{ model: unknown; warnings: ConvertWarning[] }>
    write(model: unknown, options: { format: 'docx' | 'xlsx'; source?: Uint8Array }): Promise<{ bytes: Uint8Array; warnings: ConvertWarning[] }>
    text(bytes: Uint8Array, options: { format: string }): Promise<{ text: string; warnings: ConvertWarning[] }>
}
```

**Rules:**
- The JS half (`web/convert.js`) calls `checkTimers('convert.<op>')` first (ruling 14), checks each option is a string, and sends one side request with `P.requestBytes` (B6). The Rust half checks again: a format name of 1 to 16 ASCII lowercase letters; bytes within `MAX_INPUT_BYTES`; a model JSON within `MAX_INPUT_BYTES` as text.
- A failure throws an error with the code (`convert_failed`, `unsupported_format`, `server_busy`) as the other services throw theirs. No input byte goes into a message or a log line.
- With no `AppConvert` attached: `unavailable_here`.

- [ ] **Step 1: Write the failing tests:** in `crates/ferrobase-js/tests/convert.rs` with a recording `AppConvert`: **J1 `each_function_reaches_the_service`** (the four calls with their fields); **J2 `refused_in_a_hook_and_a_transaction`** (twin: in a route); **J3 `write_with_a_source_sends_both`** (B6); **J4 `a_service_error_keeps_its_code`**; **J5 `no_service_is_unavailable_here`**; **J6 `a_bad_format_name_is_refused_in_rust`** (the JS half bypassed by a raw side request text through the test helper of `mail.rs`' tests). In `crates/ferrobase/tests/convert.rs`: **J7 `a_route_converts_a_docx_to_pdf`** (a served app's route calls `convert.file` on a docx that the test uploads in the body; the answer starts with `%PDF-`); **J8 `read_and_write_are_unsupported_until_the_model`** (pins `unsupported_format` until Task 7).
- [ ] **Step 2: Wrong bodies** (each side request answers `unavailable_here`); run `cargo test -p ferrobase-js --features test-support --test convert` and `cargo test -p ferrobase --features test-support --test convert` — Expected: FAIL on the assertions.
- [ ] **Step 3: Implement.** Mutation-check J2, J6.
- [ ] **Step 4: Run** the two test files, `cargo test -p ferrobase-js --features test-support` (side request tests), `pnpm --dir client exec tsc --noEmit`, `pnpm --dir client exec vitest run tests/server-types.test.ts` — Expected: PASS. Known-breakable: tests that list `SideKind` names or the exports of `ferrobase:server`. Then the last commands.
- [ ] **Step 5: Commit**

```bash
git add crates/ferrobase-js crates/ferrobase client/src/server.d.ts client/tests
git commit -m "js: convert.file, read, write and text in ferrobase:server"
```

### Task 7: The xlsx model: `read`, `write` and the patch of a source **[Security]** — needs omnidoc O2 and O3

**Files:** see the File Map.

**Gate:** start only when omnidoc items O2 (the `serde` feature of `omnidoc-xlsx`) and O3 (`File::apply_workbook`) are merged on omnidoc `main`. Move `rev` of the three omnidoc crates to that merge commit (ruling 2 of this plan; spec ruling 40) as the first step. When O2 or O3 is not merged, this task waits and Tasks 8-10 go on (Task 10 then records that `read` and `write` answer `unsupported_format`).

**Interfaces:**
- Consumes: Tasks 2, 4, 6; fact A3; the O2 and O3 APIs (`omnidoc_xlsx::Workbook: Serialize + Deserialize` under the feature `serde`; `omnidoc_xlsx::File::apply_workbook(&mut self, &Workbook) -> Result<(), Error>`).
- Produces: the worker's `Op::Read { format: Xlsx }` (`Workbook::open_bytes` → `serde_json::to_vec`) and `Op::Write { format: Xlsx, has_source }` (`serde_json::from_slice::<Workbook>` → `File::new()` or `File::edit(source)` → `apply_workbook` → `save`), ruling 15. `ferrobase-convert`'s `omnidoc-xlsx` dependency gets `features = ["serde"]`.

**Rules:**
- A model JSON that does not deserialize is `Failed` with the serde path in the log line, not in the answer (no model text in an error).
- The JSON form is omnidoc's (spec ruling 47); Ferrobase adds no field and no wrapper.

- [ ] **Step 1: Write the failing tests** in `crates/ferrobase/tests/convert.rs`: **X1 `xlsx_read_write_round_trips`** (a workbook made by `File::new()` with fixed strings, numbers, a formula, a date, a merge and a column width; `read` → `write` with no source → `read` again: the two models are equal); **X2 `the_patch_keeps_untouched_parts_byte_for_byte`** (a source with two sheets, a theme part and a chart part (the implementer makes the parts with `File::edit` on a fixture from omnidoc's own `testdata`, copied into `crates/ferrobase/tests/fixtures/convert/` with its licence line); the model of `read` with one cell of sheet 1 changed; `write` with the source: each zip entry other than `xl/worksheets/sheet1.xml` (and the parts that `apply_workbook` must change, which O3 documents: the shared strings and `calcChain`) has the same bytes as the source's; sheet 1 has the new value); **X3 `a_bad_model_is_convert_failed`**; **X4** J8 now passes `read` and `write` for xlsx (the pin of J8 changes to docx only).
- [ ] **Step 2: Wrong bodies** (the ops still answer `UnsupportedFormat`); run — Expected: FAIL on X1, X2.
- [ ] **Step 3: Implement.** Mutation-check X2 (write with `File::new()` in place of `File::edit(source)`: X2 fails).
- [ ] **Step 4: Run** `cargo test -p ferrobase --features test-support --test convert --test convert_worker` — Expected: PASS. Then the last commands.
- [ ] **Step 5: Commit**

```bash
git add Cargo.toml Cargo.lock crates/ferrobase-convert crates/ferrobase/tests
git commit -m "convert: the xlsx model and the in-place patch of a source workbook"
```

### Task 8: The docx model: `read`, `write` and the patch of a source **[Security]** — needs omnidoc O1 and O2

**Files:** see the File Map.

**Gate:** start only when omnidoc items O1 (`omnidoc_docx::Editor`) and O2 (the `serde` feature of `omnidoc-docx`) are merged on omnidoc `main`. Move `rev` to that merge commit as the first step. When O1 is late but O2 is merged, the implementer does `read` and `write` with no `source` and keeps `write` with a `source` as `UnsupportedFormat` (with a test that pins it), and reports.

**Interfaces:**
- Consumes: Task 7; fact A4; the O1 and O2 APIs (`omnidoc_docx::Document: Serialize + Deserialize` under `serde`; `Editor::open(&[u8]) -> Result<Editor, Error>`, `Editor::set_document(&mut self, Document)`, `Editor::save(&self) -> Result<Vec<u8>, Error>`).
- Produces: the worker's docx read (`Document::open_bytes` → JSON), write with no source (`Document::to_bytes`), write with a source (`Editor`), ruling 16.

- [ ] **Step 1: Write the failing tests** in `crates/ferrobase/tests/convert.rs`: **D1 `docx_read_write_round_trips`** (a document with fixed paragraphs, a table and a run style; `read` → `write` → `read`: equal models); **D2 `the_docx_patch_keeps_untouched_parts_and_unknown_xml`** (a source with a custom XML part, a header and an element that the model does not know inside the body (made by the test from fixed XML text in a zip that the test writes); change one paragraph's text in the model; `write` with the source: the custom part and the header are byte for byte the source's, and `word/document.xml` still holds the unknown element); **D3 `a_bad_docx_model_is_convert_failed`**.
- [ ] **Step 2: Wrong bodies;** run — Expected: FAIL on D1, D2.
- [ ] **Step 3: Implement.** Mutation-check D2 (write `to_bytes` in place of the editor: D2 fails).
- [ ] **Step 4: Run** as Task 7 — Expected: PASS. Then the last commands.
- [ ] **Step 5: Commit**

```bash
git add Cargo.toml Cargo.lock crates/ferrobase-convert crates/ferrobase/tests
git commit -m "convert: the docx model and the in-place patch of a source document"
```

### Task 9: `Convert` for Rust packages

**Files:** see the File Map.

**Interfaces:**
- Consumes: Tasks 4, 5; fact A8.
- Produces:

```rust
// crates/ferrobase-packages/src/package_convert.rs
/// The convert service of the app, as a Rust package sees it (ruling 19).
#[derive(Clone)] pub struct PackageConvert(Arc<ferrobase_convert::Convert>);
impl PackageConvert { pub fn new(convert: Arc<Convert>) -> PackageConvert; pub fn convert(&self) -> &Convert; }
// rust_package.rs: PackageContext gets `convert: Option<PackageConvert>` (after the last field); in its own impl block at the end:
//   pub fn with_convert(mut self, convert: PackageConvert) -> PackageContext; pub fn convert(&self) -> Option<&PackageConvert>;
// rust_runtime.rs:399: `.with_convert(PackageConvert::new(convert.clone()))` in the chain.
```

**Rules:**
- `PackageContext::new` keeps its arguments (no test that calls it changes).

- [ ] **Step 1: Write the failing test** in `crates/ferrobase-packages/tests/rust_packages.rs` (or the test of the context; the implementer names it): **R1 `a_rust_package_gets_the_convert_service`** (the context of a served app's Rust test package has `convert()` `Some`, and a `text` call on the docx fixture holds `Hello`).
- [ ] **Step 2: Wrong body** (`convert()` gives `None`); run — Expected: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** `cargo test -p ferrobase-packages --features test-support` and `cargo test -p ferrobase --features test-support --test rust_packages` — Expected: PASS. Then the last commands.
- [ ] **Step 5: Commit**

```bash
git add crates/ferrobase-packages crates/ferrobase/src/rust_runtime.rs
git commit -m "packages: Rust packages get the convert service"
```

### Task 10: The ship gate (omnidoc O4), docs, the spec and the full suites — needs omnidoc O4

**Files:** see the File Map.

**Gate (ruling 21; spec risk 12):** start only when omnidoc item O4 (fuzz targets for the docx, xlsx, xls, pptx, pdf, rtf, html, epub, csv, tsv, md, txt and image readers that the worker runs) is merged on omnidoc `main`, and the O4 PR body gives a fuzz run of each target with no open crash. 2d-4 does not ship (merge) before this task ends.

- [ ] **Step 0:** Move `rev` of the omnidoc crates to the merge commit that holds O4 (and O1-O3). Run `cargo test -p ferrobase-convert` and `cargo test -p ferrobase --features test-support --test convert --test convert_worker` on the Mac and on the Linux machine — Expected: PASS. Write the `rev` and the O4 result (the targets and the run length that the PR body gives) below this step. Commit:

```bash
git add Cargo.toml Cargo.lock docs/plans/2026-12-17-sync-2d-4-convert.md
git commit -m "convert: pin omnidoc at the commit with the parser fuzz targets (O4)"
```

  Done. `rev` = `95d2972411061d3ce15209ec3fba8be15a0b155b` (omnidoc `main`, the merge of #216), for the four entries `omnidoc`, `omnidoc-docx`, `omnidoc-xlsx` and `omnidoc-zip`. It holds O4 (PR #211, merge `4392c55e`), and after it #212 (`ErrorKind::TooLarge`), #213 (no `expect` on the production paths of xlsx), #214 (the pixel size of an image), #215 (PDF text runs) and #216 (emoji memory). It descends from O1-O3 (`370e465b`, `e730bc8f`). In the lock only omnidoc packages change, and `hayro-jbig2` (0.4 to 0.5) and `hayro-ccitt` (0.5 to 0.6) through omnidoc.

  The O4 result (PR #211 body, omnidoc `SECURITY.md` and `fuzz/README.md` at the pin): 25 cargo-fuzz targets, one for each parser that a host runs on untrusted files (`open_docx`, `open_xlsx`, `open_xls`, `open_pptx`, `open_pdf`, `open_rtf`, `open_html`, `open_svg`, `open_epub`, `open_md`, `open_txt`, `open_csv`, `open_tsv`, `open_png`, `open_jpeg`, `open_webp`, `open_heic`, `convert_write`, `docx_reader`, `docx_editor`, `xlsx_reader`, `xlsx_edit_save`, `xlsx_apply_workbook`, `xls_reader`, `html_parse`). The acceptance run found 20 defects, each fixed with a regression test. The run length is given as a count of executions, not as a time: 1,000,000 executions for each target, except `open_csv` 285,154, `open_html` 678,947, `open_md` 144,445, `open_rtf` 432,859, `open_tsv` 260,851, `open_txt` 379,202 (each under 50 executions a second), and `open_pdf` 100,004 and `convert_write` 100,008 on the final code (8 workers). The run time in hours is not stated. At the end of the run no target had a finding: no open crash. CI replays the seeds of each target once.

  At the new pin: `cargo test -p ferrobase-convert` and `cargo test -p ferrobase --features test-support --test convert --test convert_worker` pass on macOS (39, 19 and 13 tests) and on Linux x86_64 (44, 22 and 19 tests; the rest are Linux only).

- [ ] **Step 1:** `README.md`: a new part "Convert" (what it does, the four functions with their options and answers, the degradations list, the limits and what each does on Linux and on macOS (ruling 6), the failure codes, that a hook and a transaction cannot convert (ruling 14), the frame bounds of 256 MiB); "Limits and flags" (the five keys and flags); the exports of `ferrobase:server` (`convert`); "Dependencies" (the omnidoc git pin, `seccompiler`, ruling 3's note on a future `deny.toml`).
- [ ] **Step 2:** `docs/specs/2026-12-17-sync-2d-design.md`: under 22.4 "Built (plan `docs/plans/2026-12-17-sync-2d-4-convert.md`)", the final omnidoc `rev`, and rulings 2-21 of this plan in one short list (O3 and O4 named as omnidoc items of 18.5; risk 12 closed by O4). This plan: the answers of B1-B6.

  Added by the controller (binding for Task 10): the map of omnidoc's `ErrorKind::TooLarge` to `WorkerError::TooLarge` and `ConvertError::TooLarge` (code `convert_failed`, a fixed message; the input limit became `ConvertError::InputTooLarge`), and **Step 10a** (owner order): the worker opens each input with `OpenOptions::sheet_cell_budget(SHEET_CELL_BUDGET)`. Ruling: `SHEET_CELL_BUDGET` is 131,072 (1 << 17), not the start value 1 << 20 — measured on Linux x86_64, a laid-out cell takes about 4.6 KiB, so 1 << 20 cells take about 4.8 GB (over the default `convert.memoryMb` of 1,024), and the fuzz output `budget-bomb.xls` (11,264 bytes, 310,284 cells) passes 1 << 20 and peaks at 1.5 GiB; with 1 << 17 the bomb is `TooLarge` at a peak of 28 MiB under `memoryMb` 256, and a sheet that fills the budget converts at about 645 MiB — cost if wrong: a real sheet of more than 131,072 laid-out cells is `convert_failed`. No fixture of the tests is refused by the budget.

  Fix round 1 (controller ruling): the budget is `sheet_cell_budget(memory_mb)` = min(`convert.memoryMb` x 128, `omnidoc_xlsx::MAX_GRID_CELLS`), from the `--memory-mb` of the worker (no new key); 131,072 at the default 1,024 MiB, 32,768 at 256 MiB, the cap at 65,536 MiB. The budget also bounds the dense grid of an xlsx model of `read` (rows x cols summed over the sheets, checked before the JSON is written), and a size error of omnidoc's zip, docx or xlsx crates in `read` and `write` is `TooLarge`.
- [ ] **Step 3: Run** the full suites on the Linux machine (the controller): `CARGO_BUILD_WARNINGS=deny cargo test --workspace --features ferrobase/test-support,ferrobase-convert/test-support,ferrobase-js/test-support,ferrobase-packages/test-support`, `pnpm --dir client test`, and the last commands of the Global Constraints. Also the Mac: `cargo test -p ferrobase --features test-support --test convert --test convert_worker`. Expected: PASS.

  Done. Linux x86_64 (the Linux machine): the workspace suite with the four test-support features, each of its 534 test binaries run in its package folder (in groups of at most 10 minutes), and the doc tests (9): all pass. Two defects were found and fixed at their root: `the_subscriber_takes_warn_and_error_only` was red once in nine runs (the level filter of the worker was a per-layer filter, whose `enabled` depends on the other dispatchers of the process; it is now a global filter, with a test that is red with the old filter), and `s3_the_registry_holds_each_flag_of_serve_once` counted 5 `convert.*` keys (Task 9b added `convert.requireLandlock`; now 6). `pnpm --dir client test`: 108 files, 1,972 tests pass. The last commands (fmt, `tools/check-lint-table.sh`, the three clippy forms, `CARGO_BUILD_WARNINGS=deny cargo test --workspace --no-run`) pass. macOS: `convert` 19 and `convert_worker` 13 pass, and `cargo test -p ferrobase-convert` 42 (the Linux tests do not run there).
- [ ] **Step 4: Commit**

```bash
git add README.md docs/specs/2026-12-17-sync-2d-design.md docs/plans/2026-12-17-sync-2d-4-convert.md
git commit -m "docs: the convert service (2d-4)"
```

## Self-review

- **Spec coverage (sections 18, 19, 22.4, 24 for 2d-4):** the crate and the pin (Task 1, rulings 2-4); 18.2 the worker command, its self-applied limits, byte APIs only, the frames (Task 2); seccomp on Linux (Task 3); the places, the wait, the kill, `convert_failed`, `unsupported_format`, `server_busy` (Task 4); the settings and the app object (Task 5); 18.3 the four functions in `ferrobase:server` and the degradations list (Task 6); `read`/`write` and the xlsx patch (Task 7, O2 and O3); the docx patch (Task 8, O1 and O2); Rust code (Task 9). 22.4 tests: each function on small fixtures (K0, J7, X1, D1), memory, CPU and wall time (L1, L2, K3), a zip bomb (K1), no network (N1), the place limit (K2), the xlsx patch byte for byte (X2), the docx patch (D2). Spec risk 12: omnidoc item O4 (fuzz targets) is the ship gate of Task 10 (ruling 21). Not here: the mail package's use (ruling 20).
- **Placeholders:** none in the steps. Four choices are left to the implementer and named by what they do (the zip writer of K1, the gate op of K2, the settings test file, the Rust package test file).
- **Type consistency:** `ModelFormat`, `Degradation`, `ConvertError`, `Converted*`, `AppConvert`, `ConvertCall`, `ConvertReply`, `PackageConvert` are the same in each task.
- **Review Focus:** each line has its tests (K1, K3, L1, L2; N1, N2, L4, K6; K2; F2, K4; X2).
