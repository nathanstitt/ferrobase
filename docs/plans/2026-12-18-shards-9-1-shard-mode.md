# Shards, part 9-1: The Passive Shard Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A new command `ferrobase shard` runs many orgs in one process. The shard is passive, as the tinycld hosting shard is: it holds no org list, routes no host name, holds no TLS key and has no idle timer. A supervisor (the router of parts 9-2 and 9-3, or a test) opens and closes each org over a private Unix socket, sends HTTP to a second socket with a trusted org header, and sends listener connections (mail) to a third socket with an org preamble. Each org has its own data directory, database, small JS pool, settings, logs, Sentry hub and counters. One org never sees another org's data, state or log lines.

**Architecture:** The start of `serve` (`serve_until` and `start`, facts G1-G7) splits into a value `Instance`: open, an `axum::Router`, the listener handles, read-only mode, and a close with a drain. `serve` becomes "one `Instance` plus a TCP bind, TLS, signals". `ferrobase shard` holds `Shard { orgs: HashMap<OrgName, OrgSlot> }` and serves three sockets: the config socket (`/shard/open`, `/shard/close`, `/shard/orgs`, `/shard/stats`, and per-org `/org/read-only`, `/org/snapshot`, `/org/events`), the HTTP socket (one `Ferrobase-Org` header, else 421) and the listener socket (one preamble line, then the bytes of the connection). New core features that a shard needs and a standalone server can use: per-app read-only mode, per-app log dispatch (its own log database and Sentry hub), spawn helpers that keep the app's dispatch, `Accept` over any stream, reader-pool sizes in `Options`, and `ferrobase build --data`. Core never names a router: the core text says "supervisor".

**Tech Stack:** Rust (edition 2024, toolchain 1.100.1), tokio, axum and hyper (workspace), `tracing` dispatch, the crates of `origin/main` plus `ferrobase-listen` from mail-1a. No new crate and no new dependency of crates.io.

**Spec:** `docs/specs/2026-11-30-ferrobase-design.md` section 2 (line 68) and section 12 (row 9, line 592; the owner rule of line 594). The owner answers of 2026-12-18 (summary in `docs/plans/2026-12-18-shards-9-0-isolation.md`, "Owner answers"): "we want the same behaviour" as tinycld hosting. The research report of that behaviour (`hosting-research.md` of the coordinator, sections 1-9; its file references are to `/Users/nas/code/tinycld/hosting`) is the design source. Parts: 9-0 (groundwork), 9-1 (this plan), 9-2 (`docs/plans/2026-12-18-shards-9-2-router.md`), 9-3 (`docs/plans/2026-12-18-shards-9-3-router-tls-mail-moves.md`).

## Rulings of this plan

Format: `Ruling: <what> — <why> — <cost if wrong>`.

1. Ruling: work in `/Users/nas/code/ferrobase-9-1` on the branch `shards-9-1`, from `origin/main` after 9-0 and mail-1a are merged (mail-1a gives `ferrobase-listen` and its `Accept` trait; 9-0 gives `EngineCounts` and the scan) — Tasks 1-7 need only 9-0; Task 8 needs mail-1a — Task 8 waits when mail-1a is late; the controller can run Tasks 1-7 first.
2. Ruling: **Q7 (server JS of each org): orgs in one shard may have different server JS**, under four conditions: (a) a shard serves one app directory (the app shell and its base package set, the master spec's "one store binary for each app"); orgs differ only by their operator packages (the rows of `_packages`, their npm store and their grants, all in the org's data directory, facts P23-P25, P34); (b) a shard never builds: each org opens with `prebuilt`, a build directory that the supervisor made with `ferrobase build --data <org data>` (Task 9) and keeps read-only; orgs with the same package set share one build directory; (c) a package operation from inside an org (`package.*` of the control socket, the live operation of fact P21) is refused in a shard with `package_ops_supervised`; the supervisor runs it offline (close, `ferrobase package … --data`, build, open; part 9-2); (d) each org's pool has the small fixed sizes of ruling 11. Why: the engine shares nothing between two `Pool` values (each has its own threads, runtimes, egress client and generation, facts P3-P6, P13, P14); no bytecode cache and no build cache is shared (P18, P27); each shared call loads the bundle text into a new runtime (P9), so a shared build would save disk, not memory; raw SQL cannot attach or vacuum into another file (P43-P46); grants are per app (P34); Rust packages are the same in each org because the binary is one, but each org chooses which compiled-in ones to install (P28-P31) — Cost: a package change of one org takes that org offline for the build and the reopen (seconds to minutes); the disk holds one build for each distinct package set; an org with a large bundle uses more of the runtime memory limit, so the measured org cap (Task 11) is an average, not a bound; Rust package code cannot differ between orgs of one shard (a different set needs another binary, so another shard).
3. Ruling: tinycld refuses the superuser in a shard because a PocketBase superuser edits hooks and raw settings. A Ferrobase superuser keeps its rights in a shard (they reach only its own org's data directory), except three refusals: a settings write of a shard-level key or of a key that the supervisor set (`shard_level_key`), a package operation (ruling 2c), and the first-run setup token, which a shard never prints (the supervisor makes the first superuser through the org's control socket, fact G49) — the shard holds no code that reaches another org, so the role has no cross-org power — an org's superuser can still use `ctx.admin.db` with full authority on its own data.
4. Ruling: an org name is `^[a-z0-9][a-z0-9-]{0,62}$` (a DNS label) — the router uses it as a host label — none.
5. Ruling: the three sockets are given as paths (`--config-socket`, `--http-socket`, `--listen-socket`), made by the shard in a directory that must exist with mode 0700 and the owner of the process (else a start error), each socket file 0600; the shard binds them before any org opens; the shard's `umask` and `HELD_ROOTS` stay process-wide (9-0 ruling 5) — tinycld research 1.2, 3 — none.
6. Ruling: the shard prints one JSON line `{"event":"ready","configSocket":…,"httpSocket":…,"listenSocket":…}` on stdout when the three sockets accept, as `serve` prints its ready line (fact G3) — the supervisor already reads stdout — none.
7. Ruling: `POST /shard/open` takes `{ org, appDir, data, prebuilt, set: {key: value}, envFile }`: `set` is the supervisor's settings (shard-level keys, plan limits, `http.publicUrl`), above all other layers; `envFile` is a 0600 file of secrets of the supervisor (the Sentry DSN, mail provider keys, the master key), read in place of the process env; the layers of an org are `set`, then `envFile`, then `<data>/.env`, then `<data>/ferrobase.toml`, then the app's `package.json` — never the process env (`FERROBASE_*` is per process; fact G28) — the research's `limits.json`/`syscfg.json`/`app.json` in one request — an operator secret that a standalone server reads only from the process env must move to `envFile` (Task 3 lists them).
8. Ruling: shard-level keys (refused in `set` of an org, in its files and in admin settings writes with `shard_level_key`): `http.port`, `http.trustedProxy`, `tls.*`, `listeners.bind`, `storage.walCeilingMb`, `log.sentry.*` of the process, and each `serverCode.*` size key (ruling 11) — research Q4 — a key that a later part adds must be classed too (Task 3 adds a registry flag `shard: Shard | Org` so a new key cannot be left unclassed).
9. Ruling: one open of an org at a time: concurrent opens of one org share one boot (a `Shared` future); a boot runs to its end when the caller drops; a panic in a boot fails that open only (`open_failed`) — research 1.3 step 8 — none.
10. Ruling: one writer for each database: the open takes the flock of `<data>/lock` (fact G6.3, a lock of the open file description, so a second open in the same process or in another process fails `data_dir_locked`); a close whose stop fails (`StopError`, fact G19) makes the shard exit with code 70 after it closes the other orgs, because "the data directory must not open again in the process" — research 1.6, 8.3 — the other orgs of the shard close too (their clients reconnect).
11. Ruling: each org's sizes in a shard: `writeRuntimes` 1, `sharedThreads` 1, `runtimeMemoryMb` 64, `sharedCallMemoryMb` 16, `sharedThreadMemoryMb` 64 (4 places), database readers 2 at open and 2 idle at most (new `Options::readers`, fact P41-P42); shard settings `shard.org.*` change them for all orgs of the shard — research: "JS pool 2, DB pools 4/4/2/2" — a heavy org is slow; the remedy is its own process (a one-org shard, part 9-2).
12. Ruling: shard ceilings: `shard.maxOrgs` (default from Task 11's measurement), `shard.maxKeptRuntimes` (32: the sum of the `EngineCounts` of all orgs; past it the shard closes all orgs and exits 70, as one `serve` stops at its own bound), and a memory check at open (the sum of the orgs' `memory.rs` needs, fact P40, plus the new one, against `shard.memoryMb`); a full shard answers the open with `shard_full` — research Q9 (the router then starts a new shard) — the memory check counts limits, not use.
13. Ruling: the close of an org: (1) mark closing: new HTTP gets 503 with `Retry-After: 1`, new listener connections are closed with no byte; (2) read-only mode (ruling 14); (3) wait up to `drain` (from the request, default 10 s, at most 60 s) for in-flight HTTP requests, not counting WebSockets and streams; (4) close the sockets of the hub with 1012 ("service restart") so clients reconnect at once; (5) stop the listeners with their grace; (6) the stop of fact G17 from step 7 on; (7) remove the slot; other orgs are not touched — research 1.4 — none.
14. Ruling: read-only mode is a value of the app (`ReadOnly`, owned by the `Database`): while it is on, every write of a user, of server code, of a job, of Yjs and of a Rust package is refused `read_only` (HTTP 503 with `Retry-After: 2`; a sync `write` gets the error `read_only` and the client keeps it in its queue); jobs and cron do not start new runs; the log database is still written. Entering waits for the writes in progress (the writer finishes its batch) and runs the `on_enter` hooks of the app (the Yjs rooms flush, 2d-3) before it answers. `/org/read-only` with `{on: true|false}` sets it; the answer has the database commit sequence — research section 6 — an app that writes in a hook during read-only gets `read_only`, which it must handle.
15. Ruling: `/org/snapshot {dir}` writes an online copy of each database of the org into `dir` (empty, 0700, on the same file system) with `ferrobase_backup::copy` (fact G31), only in read-only mode (else `not_read_only`), and answers with the sequence and the file list — the move of 9-3 needs a copy that matches the moment of the close — none.
16. Ruling: logs: each org gets its own `tracing::Dispatch`: a `Delivery` with its own log database (`<data>/db/logs.sqlite`, fact G22) and its own Sentry client from its `envFile` DSN (G23), plus a stderr layer whose lines carry `org`; each task, blocking task and thread of an instance runs with the instance's dispatch through new helpers `ferrobase_log::{spawn, spawn_blocking, thread}` (they capture the current default dispatch, as the pool does at fact G25), and clippy's `disallowed-methods` bans `tokio::spawn`, `tokio::task::spawn_blocking`, `std::thread::spawn` and `std::thread::Builder::spawn` in our crates outside those helpers; a line with no org dispatch goes to the shard's own stderr and Sentry — research Q5 — many call sites change (Task 4 lists them by `git grep`).
17. Ruling: the panic hook stays one hook of the process (9-0 ruling 8); it writes the panic as an `error` event to the current default dispatch of the panicking thread: while an org's task runs, that is the org's dispatch (set by the helpers of ruling 16), else the shard's — the research warns against "the thread's current span"; the default dispatch is not a guess: the helpers set it for the whole poll of the org's future — a panic in a thread that a dependency made with no helper goes to the shard's log.
18. Ruling: the HTTP socket: each request must have exactly one `Ferrobase-Org` header (any case) whose value is an open org, else 421 with no org detail; a closing org gives 503 with `Retry-After: 1`; the header is removed before the org's router sees the request; each request gets `ConnectInfo(127.0.0.1:0)` and each org's trusted proxies are `127.0.0.1/32` in a shard, so the auth layer reads the client address from `X-Forwarded-For` (fact G15) — research section 3 — the supervisor must always set `X-Forwarded-For` (part 9-2).
19. Ruling: the listener socket: the first line, read byte by byte with a 5 s limit on the clock and at most 256 bytes, is `FERROBASE-ORG <org> <listener> <peer address> <tls server name or ->\r\n`; the listener is a bound listener name of a Rust package of that org (`mail.imaps`); the shard gives the connection to that listener's `Accept` source with the peer address of the line and a `FrontTls { server_name }` that `Conn::tls()` reports (TLS ended at the supervisor); a bad line, an unknown org or listener, or a closing org closes the connection with no byte — research section 4 (the preamble carries the slug only; SPF and the throttle need the client address, so ours carries it) — the mail package must accept a `Conn` whose TLS ended in front of it (Task 8 tells the mail lane).
20. Ruling: in a shard an org binds no TCP or TLS socket: `listeners.bind` is shard-level and refused; a Rust package listener of an org is served only through the listener socket (its `Accept` source is a channel); a JS listener (3c-2) refuses the open with `listener_in_shard` — tinycld: a shard owns no public listener — an org with a JS listener needs its own `serve`.
21. Ruling: per-org counters: `requests`, `requestNanos` (HTTP requests that end, not WebSockets or streams), `sockets` (open sync sockets), `listenerConns` (open listener connections), `lastActivityMs` (the clock time of the last request, frame or listener byte); `GET /shard/orgs` gives them for each org, `GET /shard/stats` gives the shard totals and the ceilings of ruling 12 — research Q9 and 1.4 (the router decides the idle close from these) — none.
22. Ruling: `/org/events` is a long poll (the request waits up to 30 s on the clock for the next event) that gives the events an org sends to its supervisor: in 9-1 only `claim` and `release` of a name (`{kind: "mail-domain" | "hostname", value}`) through a new core seam `Supervisor` (a trait of `ferrobase-packages`, `PackageContext::supervisor()`, a no-op in `serve`) — the router needs each org's verified mail domains while the org is closed (research section 4: `org_mail_domains`); a package calls the seam when it verifies a domain — the mail package must call it (Task 8 tells the mail lane).
23. Ruling: the shard stops at SIGTERM or SIGINT: it stops accepting on the three sockets, closes each org in parallel with the drain of ruling 13 (10 s), then exits 0; an org stop that fails makes the exit code 70 — research 1.5 — none.
24. Ruling: core never names the router: the code and docs of 9-1 say "supervisor"; the router crate of 9-2 depends on core, never the other way (a test of 9-2 checks it) — the owner decision — none.

## Global Constraints

- Work in `/Users/nas/code/ferrobase-9-1` on the branch `shards-9-1` (ruling 1). Use absolute paths. Never write in `/Users/nas/code/tinycld`, `/Users/nas/code/ferrobase` or another worktree. Start no container.
- Edit files only with the Edit and Write tools, or `cargo fmt` (no `sed -i`, no `perl`, no `python`, no shell redirection into a file).
- Each Cargo command has the environment of the project: `CARGO_HOME=$HOME/code/vendor/cargo CARGO_PROFILE_DEV_DEBUG=line-tables-only CARGO_PROFILE_TEST_DEBUG=line-tables-only cargo …`. Do not set `RUSTFLAGS`. No task uses the network and no task adds a crate of crates.io.
- **Test first, with the red on an assertion.** A new name first gets a body that gives a wrong answer, the assertion fails, then the code is written. `todo!()` is not permitted. **Each refusal path and each limit is mutation-checked:** the implementer removes it, sees its test fail on the assertion, and puts it back (the commit body names each one).
- **Test rules.** No test sleeps. No test polls with a deadline. No test asserts an upper bound on elapsed time. The one permitted time bound is `HANG_GUARD` (60 s, `crates/ferrobase-sync/src/test_support.rs:189`, on a failure path only). A test waits on an event. The drain, the preamble limit and the long poll run on `TestClock` in tests. No fixed port. No random test input. No test sets an env variable of its own process. Temp directories are `tempfile::tempdir()` with mode 0700 set by the test; Unix socket paths are inside such a directory.
- A check that passes because a step did not run is a failed check. A test that reads a list asserts that it is not empty. A test of "X is refused" has a twin that sees X pass. Each "org A does not see B" assertion is made in both directions.
- A failing check is fixed at its root cause. Never a second run, a larger time bound, a serial run or a skip. Do not ask if a failure is older than the task.
- No `unwrap()`, no `expect()`, no `unreachable!()` and no `#[allow]` on a production path. No `unsafe`. Each public item has a doc comment. A lock that can be poisoned is taken with `unwrap_or_else(PoisonError::into_inner)`.
- **SQL text is never built from a variable, also in tests.**
- **No new process-wide state.** The shard's org table, counters and ceilings are fields of `Shard`. The 9-0 scan (`crates/ferrobase/tests/process_state.rs`) must pass after each task with no new allowlist entry, except the ones that a task names with a reason.
- **Partial stages compile.** Each task ends with the workspace building and every test target compiling.
- **Known-breakable files.** Each task names, in its step "Run", the existing test files that its change can turn red, and fixes each.
- No backward compatibility: the product is not live.
- **The last commands of each task, and each must pass:** `cargo test` for the crates and test targets that the task touched; `CARGO_HOME=$HOME/code/vendor/cargo cargo fmt --all --check`; `CARGO_BUILD_WARNINGS=deny cargo clippy --workspace --all-targets`; `CARGO_BUILD_WARNINGS=deny cargo clippy --workspace --lib --bins -- -D warnings`; the `test-support` clippy form of `.github/workflows/ci.yml` with each crate's `test-support` feature (the list of `docs/plans/2026-12-17-mail-1a.md`, with `ferrobase-listen/test-support`); `CARGO_BUILD_WARNINGS=deny cargo test --workspace --no-run`.
- **Full suites only at the end** (Task 12), run by the controller on the Linux machine.
- Documents, comments, messages and commit messages use ASD-STE100 Simplified Technical English. A commit message names no AI tool. One commit for each task at least. Do not push. An implementer dispatches no subagent.
- **Security review.** A task marked **[Security]** is reviewed on the strongest model after the task and before the next task starts. Org isolation is a security boundary (master spec line 592).

## Review Focus

1. **A request with two `Ferrobase-Org` headers, or with a header in another case, or for an org that closed a moment ago.** 421 (two or none or unknown), 503 (closing); the org's router never sees the header. [Task 7: H1-H4]
2. **The close of an org while one of its requests writes and one of its sockets is open.** The write ends or gets `read_only`; the socket gets 1012; the other org's socket and requests do not notice. [Task 6: C1-C4]
3. **A log line and a panic of org A's job.** They are in A's log database and A's Sentry test sink only; B's log database has no line of A. [Task 4: L1-L4]
4. **An org that names `http.port`, `listeners.bind` or `serverCode.writeRuntimes` in its own `ferrobase.toml`, or a superuser who writes it through admin settings.** `shard_level_key`; the twin with an org key passes. [Task 3: S2, S3]
5. **A preamble with an org that is open and a listener of another org, or a peer address that is not an address.** Closed with no byte; the listener of the right org gets nothing. [Task 8: M2, M3]
6. **The second open of one data directory in one shard, and an open while another process holds it.** `data_dir_locked`; the first app keeps serving. [Task 5: O3]

## File Map

| Task | Creates | Modifies |
|---|---|---|
| 1 | `crates/ferrobase/src/instance.rs`, `crates/ferrobase/tests/instance.rs` | `crates/ferrobase/src/{lib.rs (serve_until, start → Instance),backend.rs,tls_service.rs}` |
| 2 | `crates/ferrobase-data/src/read_only.rs`, `crates/ferrobase/tests/read_only.rs` | `crates/ferrobase-data/src/{lib.rs,database.rs,session.rs,tx.rs}`, `crates/ferrobase-js/src/{jobs.rs,cron.rs}`, `crates/ferrobase/src/{http.rs,instance.rs,routes_http.rs,files_http.rs}`, `crates/ferrobase-sync/src/server.rs` (the `read_only` error of `write`), `client/src/connection.ts` (keep a write that got `read_only`) |
| 3 | `crates/ferrobase/src/shard_settings.rs`, `crates/ferrobase/tests/shard_settings.rs` | `crates/ferrobase-config/src/{registry.rs,layers.rs}`, `crates/ferrobase/src/{serve_settings.rs,server_code_settings.rs,instance.rs}`, `crates/ferrobase-auth/src/{http/admin_routes.rs,setup.rs}`, `crates/ferrobase-data/src/database.rs` (`Options::readers`) |
| 4 | `crates/ferrobase-log/src/spawn.rs`, `crates/ferrobase/tests/org_logs.rs` | `crates/ferrobase-log/src/{lib.rs,layer.rs,sentry.rs}`, `clippy.toml`, each spawn site of our crates, `crates/ferrobase/src/{main.rs,instance.rs,log_service.rs}`, `crates/ferrobase/tests/process_state.rs` (the `Open` entries of 9-0 ruling 8 become `Nature` with the reason of ruling 17) |
| 5 | `crates/ferrobase/src/shard/{mod.rs,config.rs,slot.rs,protocol.rs}` (`protocol.rs`: the serde types of the three sockets, with no server code, for the supervisor of 9-2), `crates/ferrobase/tests/shard_open.rs` | `crates/ferrobase/src/{lib.rs,main.rs (the command `shard`)}` |
| 6 | `crates/ferrobase/src/shard/close.rs`, `crates/ferrobase/tests/shard_close.rs` | `crates/ferrobase/src/{shard/mod.rs,shard/slot.rs,instance.rs}`, `crates/ferrobase-sync/src/server.rs` (close code 1012) |
| 7 | `crates/ferrobase/src/shard/http.rs`, `crates/ferrobase/tests/shard_http.rs` | `crates/ferrobase/src/shard/mod.rs`, `crates/ferrobase-tls/src/public_serve.rs` (serve over a Unix stream) |
| 8 | `crates/ferrobase/src/shard/listen.rs`, `crates/ferrobase/tests/shard_listen.rs` | `crates/ferrobase-listen/src/{accept.rs,conn.rs,lib.rs}` (`Accept` over any stream; `FrontTls`), `crates/ferrobase-packages/src/{rust_package.rs,lib.rs}` (`Supervisor`), `crates/ferrobase-pkg-fbtest/src/lib.rs`, `crates/ferrobase/src/{rust_runtime.rs,shard/mod.rs}` |
| 9 | `crates/ferrobase/tests/build_data.rs` | `crates/ferrobase/src/{main.rs (build --data),build_command.rs or the build entry},operation/live.rs` (refuse in a shard), `crates/ferrobase-auth/src/control.rs` (refuse `package.*` in a shard) |
| 10 | `crates/ferrobase/tests/shard_isolation.rs` | — |
| 11 | `crates/ferrobase/tests/shard_measure.rs` (ignored test, a measurement) | `crates/ferrobase/src/shard_settings.rs` (the default of `shard.maxOrgs`) |
| 12 | — | `README.md`, `docs/specs/2026-11-30-ferrobase-design.md` (row 9, line 68), `docs/specs/2026-12-17-sync-2d-design.md` (line 23), this plan (B answers) |

## Names that the tasks share

| Name | Defined in | Used in |
|---|---|---|
| `Instance`, `InstanceSpec`, `Embedding::{Standalone, Supervised}`, `Instance::{open, router, listeners, read_only, close, counters, events}` | Task 1 | 2-10 |
| `ReadOnly`, `Database::{read_only, enter_read_only, leave_read_only}`, `WriteError::ReadOnly`, `ReadOnly::on_enter` | Task 2 | 6, 10 |
| `KeySpec::level: Level::{Shard, Org}`, `ShardSettings`, `OrgSizes`, `Options::readers` | Task 3 | 5, 11 |
| `ferrobase_log::{spawn, spawn_blocking, thread, OrgDispatch}` | Task 4 | 5-10 |
| `Shard`, `OrgName`, `OrgSlot`, `OpenRequest`, `ShardError` codes | Task 5 | 6-11, 9-2 |
| `FrontTls`, `Accept` (generic), `Supervisor`, `SupervisorEvent` | Task 8 | 9-2, 9-3, the mail lane |

## Facts of the built code

Checked at `7330ab6b` (`origin/main`) on 2026-12-18. A fact that turns out different is not a reason to guess: the implementer writes the difference below the item and reports the tasks that it changes.

- **G1.** `serve(app_dir, data, port, source_maps, prebuilt, settings)` calls `serve_with(Serve { …, auth: AuthServe::product() })` (`crates/ferrobase/src/lib.rs:930-939`); `serve_with` installs SIGTERM/SIGINT (`stop_signal`, `:2126-2139`) and calls `serve_until(serve, Ends { stop, kept, ready })` (`:975-984`).
- **G2.** `serve_until<S, K>(serve: Serve<'_>, ends: Ends<S, K>) -> anyhow::Result<()>` (`:1047-1050`); `Ends { stop, kept, ready }` (`:1029-1036`); `Ready = Box<dyn FnOnce(&Value) -> anyhow::Result<()> + Send>` (`:1039`); the ready value `{"event":"ready","url","seq","buildId",…}` (`:1139-1150`). `Serve { app_dir, data, port, source_maps, prebuilt, settings, auth: AuthServe }` (`:987-1002`); `AuthServe { timer, api, opened }` (`:1006-1013`).
- **G3.** `serve_until` takes `EARLY_HANGUPS` (`:1069-1073`) and races `start(...)` against stop and kept (`:1074-1115`).
- **G4.** The order of `start` (`:1524-2049`): `hook_timer`; `check_data_dir` (`secure_data_dir_as`, umask 077 at `:333`); `lock_data_dir` (flock of `<data>/lock`, `:718-740`); registry and layers; `auth_start`; the backup key; the log guard from `settings.delivery.take()`, `open_database`, `install_panic_hook` (`:1558-1565`); SMTP; the npm store; `App::load_in` (`:1584`); the base-set check; the listener settings check (`:1602-1603`); package settings; prebuilt load or `build_web` into `<data>/build` (`:1614-1656`); `BackendInputs`; seed; `backend::start_pool` (`:1679`); OTA; `live::Live::new` (`:1725`); `open_backend_checking` (`:1747`); `finish_backend` (`:1770-1786`); `log_service::start_sentry` (`:1826`); `BackupService::open` (`:1833-1844`); Rust packages and `listeners.bind` (`:1854-1874`); `ServerOps.install`; the backup schedule; `backend::start_control` (the Unix control socket, `:1976`); `TcpListener::bind(("127.0.0.1", port))` (`:1977-1978`); `tls_service::start_tls` (`:1985`); `Reloader` (`:1999-2022`).
- **G5.** After the start, `serve_until` builds `RouteService` (`:1209`), `routes_http::router` (`:1222`), `FileService` (`:1226-1238`), the push router (`:1240`), `TrimGuard` (`:1242`), help routes (`:1243`), the merge (`:1248`) and `http::app_router` (`:1257`; `crates/ferrobase/src/http.rs:58-82`, returns a `Router` with no bind; handlers need `ConnectInfo<SocketAddr>`, `http.rs:99-104`).
- **G6.** The stop order (`lib.rs:1271-1367`): `operations.stop()`, `backup.end()`, TLS `guard.end()`, `trim.end()`, `control.stop()`, `hub.close_all(CLOSE_GOING_AWAY 1001, …)` under `STOP_LIMIT` 30 s (`backend.rs:432`; `server.rs:450`), `rust.stop()`, `mail.close_mail()`, drops, `database.close()` (blocking), `pool.retire()`, `log.stop()`, the lock last. No HTTP graceful shutdown (`with_graceful_shutdown` only in `crates/ferrobase-auth/src/test_support.rs:516`). `Backend::stop_until(self, stop, limit)` (`backend.rs:492`, `pub(crate)`), `StopError` (`:436-449`; after a failed stop "the data directory must not open again in the process", `:433-434`).
- **G7.** `Hub::close_all` sets `stop`; new upgrades then get 503 (`crates/ferrobase-sync/src/server.rs:778-793, 1439-1441`). No read-only mode and no closing flag of an app exist (`operation/record.rs:28` is a read-only SQLite helper only).
- **G8.** HTTP: `axum::serve(listener, router.into_make_service_with_connect_info::<SocketAddr>())` (`crates/ferrobase/src/tls_service.rs:119-127`); `ferrobase_tls::public_serve::serve_connection<I: AsyncRead + AsyncWrite + Unpin + Send>(io, peer, router, limits)` (`crates/ferrobase-tls/src/public_serve.rs:148`) serves any stream; `serve_public` (`:173`).
- **G9.** No HTTP over a Unix socket exists; Unix sockets: the control socket (`crates/ferrobase-auth/src/control.rs:925-943`; client `reach_socket` `:1087`) and test hooks.
- **G10.** No `Host` allow-list. Trusted proxies: `http.trustedProxy` (`main.rs:162-165`); `PlainHttpPeers::LoopbackAndProxies` (`http.rs:89-91`); `X-Forwarded-For` only from trusted peers (`crates/ferrobase-auth/src/http/address.rs:24-40`; `guard.rs:193-194`). No `X-Forwarded-Proto` or `-Host` handling.
- **G11.** Logs: the global subscriber `init_tracing(...).init()` (`main.rs:1359-1369`); `Delivery` "the log delivery of one process" (`crates/ferrobase-log/src/layer.rs:82-86`; `new` `:220`; `open_database` writes `<data>/db/logs.sqlite` and refuses a second call, `:245-249`; the writer thread captures the default dispatch, `:268`); `Settings.delivery: Option<Delivery>` (`lib.rs:209`). Sentry: no `sentry::init`; `SentryClient::new` makes its own `Client` and `Hub` (`sentry.rs:259-285`); `Delivery::set_sentry` (`layer.rs:306`); the DSN from the auth secret store (`log_service.rs:132`). The panic hook (`sentry.rs:175-190`, `Once`). The pool captures `dispatcher::get_default` (`crates/ferrobase-js/src/pool.rs:685`) and re-enters it on its threads (`:488, 552, 759, 812`).
- **G12.** Settings layers: flags and `--set`, the process env (`FERROBASE_*`), `.env` (default `<data>/.env`), the config file (`<data>/ferrobase.toml`), the app `package.json` (not for `Place::Deployment`) (`crates/ferrobase-config/src/layers.rs:64-80, 272-299`; `serve_settings.rs:354-385`). `Place { Start, Deployment, Secret }` (`crates/ferrobase-config/src/registry.rs:7-14`); a `Secret` is env or `.env` only. The registry: `serve_settings.rs:33-91`.
- **G13.** Backups: `copy_database`/`run_steps` (`crates/ferrobase-backup/src/copy.rs:74-87, 139-160`); `BackupService::run_now` (`backup_service.rs:214`); restore `ferrobase_backup::restore::restore` (`crates/ferrobase-backup/src/restore.rs:132`).
- **G14.** CLI: `build`, `serve`, `test-server`, `dev`, `migrate`, `package`, `auth`, `config`, `logs`, `backup`, … (`main.rs:25-449`); dispatch in `run` (`main.rs:1643`); `build` takes `--app` and `--out`, no `--data` (`main.rs:38-62`).
- **G15.** JS pool (P1-P14 of the facts report): `PoolSettings` defaults (`crates/ferrobase-js/src/pool.rs:52-155`); each pool has its own OS threads and watchdog (`pool.rs:542-557, 723`); keys `serverCode.runtimeMemoryMb`, `sharedCallMemoryMb`, `sharedThreadMemoryMb`, `sharedIdleRuntimes`, `writeRuntimes`, `sharedThreads` (`crates/ferrobase/src/server_code_settings.rs:155-161`); each shared call loads the bundle text (`engine.rs:835-854`); no shared cache (P14, P27).
- **G16.** Packages (P23-P31): operator packages in `_packages` (`app.rs:427-432`), npm lock `_package_lock`, npm store `<data>/packages/store/…` (`crates/ferrobase-packages/src/npm/store.rs:22-23`); a live package operation builds into `<data>/packages/ops/<id>/` (`operation/live.rs:5-10, 1089`); Rust packages by feature (`crates/ferrobase/Cargo.toml:8-12`), chosen per app (`app.rs:523-543`), inactive per app (`rust_runtime.rs:222-224`).
- **G17.** Database: `READERS = 4` (`crates/ferrobase-data/src/database.rs:50, 5263`), `MAX_IDLE_READERS = 8` (`:52-54`), both `const`.
- **G18.** Raw SQL refuses `ATTACH`, `DETACH`, `PRAGMA`, `VACUUM`, `load_extension` (`crates/ferrobase-data/src/raw_sql.rs:6-12, 235, 587-588`); the Rust package scope too (`package_scope.rs:79-82`).
- **G19.** First-run setup: while no superuser exists, each start prints a setup token to stderr (`crates/ferrobase-auth/src/setup.rs:1-6`); the CLI path completes setup too (`ops.rs:555`, `"setup.completed", {"path": "cli"}`).
- **G20.** `ferrobase-listen` (mail-1a Task 4): `trait Accept { fn accept(&mut self) -> …io::Result<(TcpStream, SocketAddr)>…; fn local_addr(&self) }`, `Listener::serve_from(accepts, …)`, `Conn::tls() -> Option<&TlsInfo>` (`docs/plans/2026-12-17-mail-1a.md:286-326` on branch `plans-mail`).

## Facts to verify (Part B)

- **B1 (Task 1).** Each value that `start` makes is either owned by what `start` returns or dropped in the stop of G6; no task of `start` outlives the stop. When one does, the implementer names it and makes the `Instance` own its handle.
- **B2 (Task 3).** The list of keys whose value `serve` reads only from the process env (the master key of the auth secrets, `log.sentry.dsn` as a secret). Task 3 makes each readable from `envFile`.
- **B3 (Task 4).** The count of spawn sites (`git grep -n -E 'tokio::spawn|spawn_blocking|thread::spawn|Builder::new\(\)' crates/*/src`). When it is more than 150, the controller splits Task 4 into 4a (the helpers, the lint, `ferrobase-log` and `ferrobase-js`) and 4b (the other crates).
- **B4 (Task 8).** Which bound-listener values `rust_runtime.rs` gives a Rust package (`PackageContext::take_bound` of mail-1a) and where the binary makes the `Listener` of each, so that Task 8 can give a channel `Accept` in place of the sockets.
- **B5 (Task 9).** `ferrobase package add|remove` can run with no server on a data directory (or only through the control socket). When only through the socket, Task 9 adds `--offline` (open the database, run the operation, write the rows, build nothing).

### Answers of Part B (as built)

- **B1: confirmed, with bounded exceptions.** Each value that `open` makes is a field of `Instance` (ended in `close`) or a plain value of the ready line (`seq`, `buildId`, `updates`, `listeners`). `site`, `ota` and the auth state move into the router, which the instance owns. `close` ends and waits for the control socket, the trim, the backup schedule, the TLS guard, the operations, the writer (`database.close`), the pool (`retire`) and the log. These can outlive the stop: (1) hub connection tasks and Rust package services that miss `STOP_LIMIT` (30 s), with a `warn` line, as before; (2) standalone only: the connection tasks of `axum::serve`, which end with their connection; (3) test-support only: the stdin tasks of `--test-kill-writer` and `--test-hold-job-ends`; (4) detached blocking work: `pool.retire()` of a replaced `Live` generation, and the mail sender, which ends with its last holder; (5) a `writer_end()` future, which ends at `database.close`. Task 6 deals with items 1 and 3 for a shard (the close bounds the stop; exit 70 on `stop_failed`).
- **B2: no key is process-env only.** `serve` reads the process env in one place (`ferrobase_environment()`, called by `serve_settings::layers`) into `EnvValues`, whose `get` falls through to the `.env` file. The master key (`MasterKey::load`, `FERROBASE_SECRET_KEY`) accepts the `.env` file, else the key file of the data directory. `log.sentry.dsn` is a secret (env, `.env` or stored). Other process-env reads are of the process (`RUST_LOG`, `HOME`/`XDG_RUNTIME_DIR` for the control-socket directory). Task 3 reads `envFile` into the same `EnvValues` in place of the process env.
- **B3: 351 sites** (more than 150). The controller split Task 4 into 4a (the spawn helpers, the panic hook, `ferrobase-log` and `ferrobase-js`) and 4b (the other crates, then the `disallowed-methods` lint). The controller also replaced one dispatch for each org with one registry and a routing layer by the `org` span (Task 4a ruling C1).
- **B4.** `start_rust_packages` gives each package, per listener (`split_listeners`), either one plain `std::net::TcpListener` (`PackageContext::take_listener`, kind `None`) or a `BoundListener { sockets, mode, tls, throttle }` (`PackageContext::take_bound`), one time each. `listener_settings::bind` makes the sockets in `start`. The package, not the binary, makes the `Listener` (`Listener::serve(bound.sockets, …)`); `Listener::serve_from` takes `Vec<Box<dyn Accept>>` for a source that is not a socket. Task 8 gives a supervised org a `BoundListener` whose source is a channel `Accept`, and makes `Accept` return `Accepted { stream, peer, front_tls }`.
- **B5: no `--offline` is needed.** The commands are `install|upgrade|downgrade|uninstall` (there is no `add` or `remove`). With no server on the data directory, `control::reach` gives `Reach::Direct` and `operation::run_direct` runs the steps under the lock of the data directory. With a server, the command uses the control socket. Task 9 adds no flag: the supervisor runs `ferrobase package install … --data` with no server, then `ferrobase build --data`, then opens the org.

---

### Task 1: `Instance`: the start and the stop of one app as a value

**Files:** see the File Map.

**Interfaces:**
- Consumes: facts G1-G6, G8, B1.
- Produces:

```rust
// crates/ferrobase/src/instance.rs
/// How an instance meets the world: a standalone `serve` binds its port and TLS; a supervised instance binds nothing.
pub enum Embedding { Standalone { port: u16 }, Supervised { org: String } }
pub struct InstanceSpec<'a> { pub app_dir: &'a Path, pub data: &'a Path, pub prebuilt: Option<&'a Path>, pub source_maps: bool,
                              pub settings: Settings, pub auth: AuthServe, pub embedding: Embedding }
/// One app: database, hub, pool, services and its router. Dropping it without `close` is a defect (a debug assertion).
pub struct Instance { /* the values of G4 and G5 */ }
pub struct Opened { pub instance: Instance, pub ready: serde_json::Value }
impl Instance {
    pub async fn open(spec: InstanceSpec<'_>) -> anyhow::Result<Opened>;
    /// The full app router (G5), with `ConnectInfo` expected on each request.
    pub fn router(&self) -> axum::Router;
    /// Resolves when a pool's kept-runtime bound (9-0 `EngineCounts`) is full.
    pub fn kept_full(&self) -> impl Future<Output = ()> + Send + 'static;
    /// The stop of G6 (`close_code` for the hub's sockets). Err: a stop that failed (`StopError`).
    pub async fn close(self, close_code: u16) -> Result<(), StopError>;
}
```

**Rules:** `serve_until` becomes: `Instance::open` with `Standalone`, then the TCP bind, TLS and the reloader (G4 last three), the select of G3, then `close(1001)`. A `Supervised` instance binds no TCP socket, starts no TLS service, takes no SIGHUP, prints no ready line and no setup token; it keeps its control socket in its data directory. The behaviour of `serve` does not change.

- [ ] **Step 1: Write the failing tests** in `crates/ferrobase/tests/instance.rs`: **N1 `a_supervised_instance_answers_through_its_router`** (open with `Supervised`, the fixture app of `serve.rs`; a `oneshot` request to `/` with `ConnectInfo` gets the app; no TCP port is open: the ready value has no `url`). **N2 `close_ends_the_instance_and_frees_the_lock`** (after `close`, a second `open` of the same data directory succeeds; its twin before `close` fails `data_dir_locked`). **N3 `two_instances_in_one_process`** (two data directories; each router answers its own rows).
- [ ] **Step 2: Wrong bodies** (`router()` gives an empty `Router`); run `cargo test -p ferrobase --features test-support --test instance` — Expected: FAIL on N1, N3.
- [ ] **Step 3: Implement** (move code; no new behaviour for `Standalone`). Mutation-check N2.
- [ ] **Step 4: Run** the same and `cargo test -p ferrobase --features test-support --test serve --test settings` — Expected: PASS. Known-breakable: `serve.rs` tests that read the order of the ready line. Then the last commands.
- [ ] **Step 5: Commit**

```bash
git add crates/ferrobase
git commit -m "server: one app is a value Instance; serve is an instance with a port"
```

### Task 2: Read-only mode of an app **[Security]**

**Files:** see the File Map.

**Interfaces:**
- Consumes: Task 1; ruling 14.
- Produces:

```rust
// crates/ferrobase-data/src/read_only.rs
#[derive(Clone)] pub struct ReadOnly { /* watch::Sender<bool>, the on_enter hooks */ }
impl ReadOnly { pub fn is_on(&self) -> bool; pub fn watch(&self) -> watch::Receiver<bool>;
                pub fn on_enter(&self, hook: Box<dyn Fn() -> BoxFuture<'static, ()> + Send + Sync>); }
impl Database { pub fn read_only(&self) -> ReadOnly;
                /// Waits for the writer's batch in progress, sets the mode, runs the hooks; gives the commit sequence.
                pub async fn enter_read_only(&self) -> Result<u64, StoreError>;
                pub fn leave_read_only(&self); }
// WriteError::ReadOnly (code "read_only"); HTTP 503 + Retry-After: 2; the sync write error "read_only"
```

**Rules:** the writer refuses each write command while the mode is on, except the log database (another file) and the commit of a batch that began before the mode; jobs and cron start no run; a job that runs gets `read_only` at its write and is retried later by the job rules (its attempt is not counted). The client keeps a write that got `read_only` and sends it again after the next `ready`.

- [ ] **Step 1: Write the failing tests** in `crates/ferrobase/tests/read_only.rs`: **R1 `writes_are_refused_with_503`** (a route write, a sync `write`, a `db.transaction` in server code, a Rust package write; reads still pass). **R2 `enter_waits_for_the_batch_in_progress`** (a batch held by a test gate; `enter` resolves only after the gate; the batch committed). **R3 `jobs_do_not_start`** (a job enqueued before is `waiting` until `leave`). **R4 `leave_restores_writes`**. **R5 `the_sequence_does_not_move_while_on`**. In `client/tests/connection.test.ts`: **R6** a `read_only` write stays in the queue and goes again after `ready`.
- [ ] **Step 2: Wrong bodies**; run `cargo test -p ferrobase --features test-support --test read_only`, `pnpm --dir client exec vitest run tests/connection.test.ts` — Expected: FAIL.
- [ ] **Step 3: Implement.** Mutation-check R1 (each write path), R2, R3.
- [ ] **Step 4: Run** the same and `cargo test -p ferrobase-data --features test-support` — Expected: PASS. Known-breakable: tests that list the write errors or the writer commands. Then the last commands.
- [ ] **Step 5: Commit**

```bash
git add crates client
git commit -m "data: a read-only mode of an app that refuses each write with read_only"
```

### Task 3: Shard settings, org layers and the classes of keys **[Security]**

**Files:** see the File Map.

**Interfaces:**
- Consumes: Task 1; facts G12, G15, G17, G19, B2; rulings 3, 7, 8, 11, 12.
- Produces: `KeySpec::level: Level { Shard, Org }` for each key (a test fails on a key with no level); `pub struct OrgLayers { set: BTreeMap<String, String>, env_file: PathBuf }` used by `Supervised` instances in place of flags and the process env; `ShardSettings { max_orgs, max_kept_runtimes, memory_mb, org: OrgSizes }` (keys `shard.maxOrgs`, `shard.maxKeptRuntimes`, `shard.memoryMb`, `shard.org.writeRuntimes`, `shard.org.sharedThreads`, `shard.org.runtimeMemoryMb`, `shard.org.sharedCallMemoryMb`, `shard.org.sharedThreadMemoryMb`, `shard.org.readers`); `Options::readers: Readers { open, max_idle }` (defaults 4 and 8).

**Rules:** a `Supervised` instance refuses to open with `shard_level_key` (the key and the layer) when a shard-level key is in its `ferrobase.toml`, its `.env` or its `package.json`; `set` may hold shard-level keys (the shard puts the `OrgSizes` there). An admin settings write (`/admin/settings`, the control socket) of a shard-level key or of a key in `set` is `shard_level_key` in a supervised instance. A supervised instance prints no setup token (G19). The sizes of `OrgSizes` go to `PoolSettings` and `Options::readers`.

- [ ] **Step 1: Write the failing tests** in `crates/ferrobase/tests/shard_settings.rs`: **S1 `each_key_has_a_level`**. **S2 `a_shard_level_key_in_org_files_refuses_the_open`** (one case for each layer; twin: an org key passes). **S3 `an_admin_write_of_a_supervisor_key_is_refused`** (twin: an org key that the supervisor did not set passes). **S4 `the_process_env_is_not_read`** (a child process with `FERROBASE_SYNC_…` set; the supervised instance does not see it; a standalone serve does). **S5 `env_file_gives_secrets`** (the Sentry DSN and the master key, B2). **S6 `org_sizes_reach_the_pool_and_readers`**. **S7 `no_setup_token_is_printed`**.
- [ ] **Step 2: Wrong bodies**; run `cargo test -p ferrobase --features test-support --test shard_settings` — Expected: FAIL.
- [ ] **Step 3: Implement.** Mutation-check S2, S3, S4, S7.
- [ ] **Step 4: Run** the same, `cargo test -p ferrobase-config`, `cargo test -p ferrobase --features test-support --test settings` — Expected: PASS. Then the last commands.
- [ ] **Step 5: Commit**

```bash
git add crates
git commit -m "config: shard and org levels of keys; a supervised app reads its supervisor's settings, never the process env"
```

### Task 4: A log dispatch for each app, and spawn helpers **[Security]**

**Files:** see the File Map.

**Interfaces:**
- Consumes: facts G11, B3; rulings 16, 17.
- Produces:

```rust
// crates/ferrobase-log/src/spawn.rs
/// tokio::spawn with the current default dispatch.
pub fn spawn<F>(future: F) -> tokio::task::JoinHandle<F::Output> where F: Future + Send + 'static, F::Output: Send + 'static;
pub fn spawn_blocking<F, R>(work: F) -> tokio::task::JoinHandle<R> where F: FnOnce() -> R + Send + 'static, R: Send + 'static;
pub fn thread(name: &str) -> ThreadBuilder;   // std::thread::Builder that enters the dispatch in the thread
// crates/ferrobase-log/src/lib.rs
/// The dispatch of one app: its Delivery (log database, Sentry client) and a stderr layer that adds `org`.
pub struct OrgDispatch { pub dispatch: tracing::Dispatch, pub delivery: Delivery }
pub fn org_dispatch(org: Option<&str>, stderr: bool) -> OrgDispatch;
```

**Rules:** `clippy.toml` gets `disallowed-methods` entries for `tokio::spawn`, `tokio::task::spawn`, `tokio::task::spawn_blocking`, `std::thread::spawn`, `std::thread::Builder::spawn` with the reason "use ferrobase_log::spawn…, which keeps the app's log dispatch"; `spawn.rs` is the one place with `#[expect(clippy::disallowed_methods, reason = …)]`. `serve` keeps one global subscriber (as now). A supervised instance makes its `OrgDispatch` and runs its open, its tasks and its close inside it. The panic hook writes an `error` event (message, location, thread) to `tracing::dispatcher::get_default` (ruling 17).

- [ ] **Step 1: Write the failing tests** in `crates/ferrobase/tests/org_logs.rs` (two supervised instances in one process; a Sentry test sink for each): **L1 `a_line_of_a_job_goes_to_its_own_log_database`** (A's job logs `warn`; A's `logs.sqlite` has it; B's has no line with A's text; both directions). **L2 `a_panic_of_a_task_goes_to_its_org`** (a test route panics in a spawned task of A; A's Sentry sink has the event; B's has none). **L3 `a_blocking_task_and_a_js_thread_keep_the_dispatch`**. **L4 `a_line_with_no_org_goes_to_the_process`**. **L5 `the_lint_bans_tokio_spawn`** (a `trybuild`-free check: `clippy.toml` holds the five entries; the clippy run of the last commands proves the sites).
- [ ] **Step 2: Wrong bodies** (the helpers do not enter the dispatch); run `cargo test -p ferrobase --features test-support --test org_logs` — Expected: FAIL on L1-L3.
- [ ] **Step 3: Implement:** the helpers, `org_dispatch`, the panic hook change, then each site of B3. Mutation-check L1, L2 (remove the dispatch capture of `spawn`).
- [ ] **Step 4: Run** the same, `cargo test -p ferrobase-log`, `cargo test -p ferrobase-js --features test-support`, `--test process_state` — Expected: PASS. Then the last commands.
- [ ] **Step 5: Commit**

```bash
git add clippy.toml crates
git commit -m "log: each app has its own log dispatch; spawns keep it; panics go to the app that panicked"
```

### Task 5: The command `ferrobase shard`, the config socket and open **[Security]**

**Files:** see the File Map.

**Interfaces:**
- Consumes: Tasks 1-4; rulings 4-12, 21, 23.
- Produces:

```rust
// crates/ferrobase/src/shard/mod.rs
pub struct OrgName(String);                                // ruling 4
pub struct OpenRequest { pub org: OrgName, pub app_dir: PathBuf, pub data: PathBuf, pub prebuilt: PathBuf,
                         pub set: BTreeMap<String, String>, pub env_file: PathBuf }
pub struct Shard { /* Mutex<HashMap<OrgName, OrgSlot>>, opening: HashMap<OrgName, Shared<…>>, settings, counts, stopping */ }
pub enum OrgSlot { Open(Arc<OrgApp>), Closing(Arc<OrgApp>) }
pub struct OrgApp { /* Instance, OrgDispatch, counters, closing flag, in-flight count */ }
impl Shard { pub async fn open(&self, request: OpenRequest) -> Result<(), ShardError>; pub fn orgs(&self) -> Vec<OrgReport>; pub fn stats(&self) -> ShardReport; }
// codes: invalid_org, open_failed, data_dir_locked, shard_full, memory_full, shard_level_key, listener_in_shard, stopping, already_open
// main.rs: `ferrobase shard --config-socket <path> --http-socket <path> --listen-socket <path> [--set shard.*=…]`
// config socket: HTTP/1.1 over the Unix socket, JSON bodies: POST /shard/open, POST /shard/close (Task 6), GET /shard/orgs, GET /shard/stats
```

**Rules:** the start checks the socket directory (ruling 5), binds the three sockets, then prints the ready line (ruling 6). `open` checks the name, `already_open`, the ceilings (ruling 12), then boots an `Instance` with `Supervised` inside a new `OrgDispatch`, with `set` plus the `OrgSizes`; concurrent opens share one boot (ruling 9). An open of an org with a JS listener is `listener_in_shard`. SIGTERM/SIGINT stop the shard (ruling 23).

- [ ] **Step 1: Write the failing tests** in `crates/ferrobase/tests/shard_open.rs` (the shard in a child process, as `serve.rs` does; a small client over the config socket): **O1 `open_two_orgs_and_list_them`**. **O2 `concurrent_opens_share_one_boot`** (two requests; one boot count in the test log; both answer ok). **O3 `the_second_open_of_a_data_dir_is_locked`** (another org name, the same data; and a data directory held by a `serve` child). **O4 `a_bad_org_name_is_invalid_org`**. **O5 `the_org_cap_is_shard_full`** (`shard.maxOrgs` 1). **O6 `a_js_listener_is_listener_in_shard`**. **O7 `a_socket_directory_that_others_can_read_stops_the_start`**. **O8 `sigterm_closes_each_org_and_exits_0`**.
- [ ] **Step 2: Wrong bodies** (`open` answers ok and opens nothing); run `cargo test -p ferrobase --features test-support --test shard_open` — Expected: FAIL.
- [ ] **Step 3: Implement.** Mutation-check O3, O4, O5, O6, O7.
- [ ] **Step 4: Run** the same — Expected: PASS. Then the last commands.
- [ ] **Step 5: Commit**

```bash
git add crates/ferrobase
git commit -m "shard: the shard command, its config socket and the open of an org"
```

### Task 6: The close of an org, read-only and snapshot over the socket

**Files:** see the File Map.

**Interfaces:**
- Consumes: Tasks 2, 5; rulings 10, 13-15.
- Produces: `POST /shard/close {org, drainMs}` → `{closed: true}` or the shard exits 70 (ruling 10); `POST /org/read-only {on}` and `POST /org/snapshot {dir}` with the header `Ferrobase-Org`; `CLOSE_SERVICE_RESTART = 1012` in `ferrobase-sync`.

- [ ] **Step 1: Write the failing tests** in `crates/ferrobase/tests/shard_close.rs`: **C1 `close_drains_in_flight_requests`** (a request held by a test gate; the close waits for it until the drain on the test clock, then goes on). **C2 `close_sends_1012_and_other_orgs_stay`** (A's socket gets 1012; B's socket answers a `ping` after it). **C3 `requests_during_close_get_503_retry_after_1`**. **C4 `a_write_after_read_only_is_refused`**. **C5 `snapshot_needs_read_only`** (twin: after read-only, the copy opens with the rows of the moment). **C6 `a_failed_stop_ends_the_shard_with_70`** (a stop fault hook of `test_hooks.rs`). **C7 `the_closed_org_opens_again`**.
- [ ] **Step 2: Wrong bodies**; run `cargo test -p ferrobase --features test-support --test shard_close` — Expected: FAIL.
- [ ] **Step 3: Implement.** Mutation-check C1, C3, C5, C6.
- [ ] **Step 4: Run** the same and `--test shard_open` — Expected: PASS. Then the last commands.
- [ ] **Step 5: Commit**

```bash
git add crates/ferrobase crates/ferrobase-sync
git commit -m "shard: close an org with a drain; read-only and snapshot over the config socket"
```

### Task 7: The HTTP socket and the org header **[Security]**

**Files:** see the File Map.

**Interfaces:**
- Consumes: Tasks 5, 6; fact G8, G10; ruling 18, 21.
- Produces: `shard/http.rs`: the accept loop of the HTTP socket; for each connection `serve_connection` (generalized for a Unix stream) with a dispatch service: count the `Ferrobase-Org` headers (any case), find the slot, 421 / 503 / the org's router (with the header removed, `ConnectInfo(127.0.0.1:0)`, the counters).

- [ ] **Step 1: Write the failing tests** in `crates/ferrobase/tests/shard_http.rs`: **H1 `one_header_reaches_its_org`** (each direction: a row of A is read only through `Ferrobase-Org: a`). **H2 `no_header_two_headers_or_an_unknown_org_is_421`**. **H3 `the_header_is_removed_before_the_app`** (a test route echoes the request headers). **H4 `a_closing_org_is_503`**. **H5 `a_websocket_upgrade_works_through_the_socket`** (the sync socket of A opens and gets `ready`). **H6 `x_forwarded_for_is_the_client_address`** (the auth throttle key of a request is the forwarded address). **H7 `the_counters_count_requests_not_sockets`**.
- [ ] **Step 2: Wrong bodies** (each request goes to the first org); run `cargo test -p ferrobase --features test-support --test shard_http` — Expected: FAIL on H1-H4.
- [ ] **Step 3: Implement.** Mutation-check H2 (each case), H3, H4.
- [ ] **Step 4: Run** the same and `cargo test -p ferrobase-tls --features test-support` — Expected: PASS. Then the last commands.
- [ ] **Step 5: Commit**

```bash
git add crates/ferrobase crates/ferrobase-tls
git commit -m "shard: HTTP over a Unix socket, routed by one trusted org header"
```

### Task 8: The listener socket, `FrontTls` and the supervisor seam **[Security]**

**Files:** see the File Map.

**Interfaces:**
- Consumes: Task 5; facts G20, B4; rulings 19, 20, 22.
- Produces:

```rust
// crates/ferrobase-listen: Accept yields any stream
pub trait Stream: AsyncRead + AsyncWrite + Unpin + Send + 'static {}
pub trait Accept: Send + 'static {
    fn accept(&mut self) -> Pin<Box<dyn Future<Output = io::Result<Accepted>> + Send + '_>>;
    fn local_addr(&self) -> io::Result<SocketAddr>;
}
pub struct Accepted { pub stream: Box<dyn Stream>, pub peer: SocketAddr, pub front_tls: Option<FrontTls> }
/// TLS that a front ended before the connection came here.
#[derive(Debug, Clone)] pub struct FrontTls { pub server_name: Option<String> }
// Conn::tls() reports TlsInfo { server_name, terminated_in_front: true, .. } for a front TLS connection
// crates/ferrobase-packages
pub enum SupervisorEvent { Claim { kind: String, value: String }, Release { kind: String, value: String } }
pub trait Supervisor: Send + Sync { fn send(&self, event: SupervisorEvent); }
// PackageContext::supervisor() -> Arc<dyn Supervisor> (a no-op in serve)
// shard: GET /org/events (long poll, 30 s on the clock) gives the events of one org in order, each once
```

**Rules (ruling 19):** the shard reads the preamble, checks the org, the listener (bound in that org), the address and the server name (a DNS name or `-`); else it closes with no byte. A `Supervised` instance makes each Rust package listener with `serve_from` and a channel `Accept` (B4), in `Plain` mode with `FrontTls`. `fbtest` gets a listener that echoes the peer address and the server name, and a test route that sends a `Claim`.

- [ ] **Step 1: Write the failing tests** in `crates/ferrobase/tests/shard_listen.rs`: **M1 `a_preamble_reaches_the_listener_of_its_org`** (the echo has the peer and the name). **M2 `another_orgs_listener_or_an_unknown_listener_closes_with_no_byte`**. **M3 `a_bad_line_closes_with_no_byte`** (too long, no CRLF, a bad address; the 5 s limit on the test clock). **M4 `a_closing_org_closes_new_connections`**. **M5 `events_reach_the_long_poll_once`** (a `Claim` from A's route; B's poll gets nothing). In `crates/ferrobase-listen/tests/plain.rs`: **M6** the existing tests pass with the generic `Accept`.
- [ ] **Step 2: Wrong bodies**; run `cargo test -p ferrobase --features test-support --test shard_listen`, `cargo test -p ferrobase-listen --features test-support` — Expected: FAIL on M1-M5.
- [ ] **Step 3: Implement.** Mutation-check M2, M3.
- [ ] **Step 4: Run** the same and `cargo test -p ferrobase-packages` — Expected: PASS. Then the last commands.
- [ ] **Step 5: Commit**

```bash
git add crates
git commit -m "shard: listener connections with an org preamble; TLS ended in front; supervisor events"
```

### Task 9: `ferrobase build --data` and supervised package operations

**Files:** see the File Map.

**Interfaces:**
- Consumes: facts G14, G16, B5; ruling 2.
- Produces: `ferrobase build --app <dir> --data <dir> --out <dir>` builds the app's base set plus the operator packages of the data directory (the same set that `serve` builds into `<data>/build`); `--offline` for `ferrobase package` when B5 needs it; `package_ops_supervised` for a live package operation (control op and route) in a supervised instance.

- [ ] **Step 1: Write the failing tests** in `crates/ferrobase/tests/build_data.rs`: **D1 `build_with_data_matches_the_serve_build`** (the `buildId` of `ferrobase build --data` equals the one that `serve` prints for the same app and data). **D2 `a_supervised_org_opens_with_the_prebuilt_build`** (no `<data>/build` is written). **D3 `two_orgs_with_different_packages_serve_their_own_code`** (org A has an operator package with a route `/a`, B has none: B answers 404 at `/a`; ruling 2). **D4 `a_package_operation_in_a_shard_is_refused`** (twin: in `serve` it runs). **D5 `an_offline_package_add_then_build_then_open`**.
- [ ] **Step 2: Wrong bodies**; run `cargo test -p ferrobase --features test-support --test build_data` — Expected: FAIL.
- [ ] **Step 3: Implement.** Mutation-check D3, D4.
- [ ] **Step 4: Run** the same and the package tests (`--test packages_live` or the name that `crates/ferrobase/tests/` holds) — Expected: PASS. Then the last commands.
- [ ] **Step 5: Commit**

```bash
git add crates/ferrobase crates/ferrobase-auth
git commit -m "build: build an org's package set from its data directory; package operations in a shard are the supervisor's"
```

### Task 10: Two orgs in one shard do not see each other **[Security]**

**Files:** `crates/ferrobase/tests/shard_isolation.rs`.

**Interfaces:**
- Consumes: Tasks 5-9; the 9-0 two-app test (`two_apps.rs`) as the model.

**Rules:** each assertion in both directions, each with a twin that sees the item in its own org.

- [ ] **Step 1: Write the tests** (through the shard's sockets only): **I1** rows; **I2** `kv`; **I3** jobs run only in their org's pool; **I4** a commit reaches only its org's sockets; **I5** the pool ids differ and no JS call of A runs in a runtime of B (the pool id of each call's log line); **I6** a kept runtime of A does not close B (A's bound fills; B answers); **I7** log lines and Sentry events (Task 4); **I8** listener connections (Task 8); **I9** a server-code `fetch` of A to the shard's sockets is refused (Unix paths cannot be fetched; loopback is refused); **I10** raw SQL of A with the `sql` grant cannot read B's file (`ATTACH`, `VACUUM INTO`, `readfile` style functions refused).
- [ ] **Step 2:** Run `cargo test -p ferrobase --features test-support --test shard_isolation`. A test that passes at once is mutation-checked (the implementer routes both org names to A's slot in a scratch change, sees the test fail, and puts it back). A test that fails shows org state that is shared: stop and report it.
- [ ] **Step 3: Run** the same — Expected: PASS. Then the last commands.
- [ ] **Step 4: Commit**

```bash
git add crates/ferrobase/tests/shard_isolation.rs
git commit -m "test: orgs of one shard do not see each other's data, runtimes, logs, sockets or connections"
```

### Task 11: The org cap of a shard (a measurement)

**Files:** `crates/ferrobase/tests/shard_measure.rs` (`#[ignore]`, run by hand), `crates/ferrobase/src/shard_settings.rs`.

- [ ] **Step 1:** Write the measurement: a release shard; open N orgs of the example app (N = 1, 10, 50, 100, 200) with prebuilt builds; after each step and one request to each org, read `VmRSS` and the thread count (`/proc/<pid>/status`); then the same with one shared build and with ten distinct builds (ruling 2).
- [ ] **Step 2:** The controller runs it on the Linux machine.
- [ ] **Step 3:** Set the default of `shard.maxOrgs` to the count at which RSS reaches 75% of the default `shard.memoryMb` (rounded down to a multiple of 10), and write the numbers (base RSS, RSS for each org, threads for each org, the effect of distinct builds) in the README part of Task 12. A test of the default: **X1 `the_default_cap_is_the_measured_one`**.
- [ ] **Step 4: Run** `cargo test -p ferrobase --features test-support --test shard_settings` — Expected: PASS. Then the last commands.
- [ ] **Step 5: Commit**

```bash
git add crates/ferrobase
git commit -m "shard: the default org cap from a measurement"
```

### Task 12: Docs and the full suites

- [ ] **Step 1:** `README.md`: "Shard mode" (what a shard is and is not; the three sockets; open, close, read-only, snapshot, events; the header and the preamble; the levels of keys; per-org sizes and the ceilings; per-org logs; the Q7 rule of server JS; the measured numbers of Task 11).
- [ ] **Step 2:** `docs/specs/2026-11-30-ferrobase-design.md`: row 9 ("the server chooses the org of each request by its host name" becomes "a supervisor outside the core (the router, 9-2) chooses the org of each connection and names it with a trusted header or preamble"; "9-1 built"); line 68 gains the Q7 rule. `docs/specs/2026-12-17-sync-2d-design.md` line 23: "Shards: one process with many orgs (sub-project 9); work across processes is not planned".
- [ ] **Step 3:** This plan: the answers of B1-B5.
- [ ] **Step 4: Run** the full suites on the Linux machine (the controller) with each `test-support` feature, the client tests and the last commands. Expected: PASS.
- [ ] **Step 5: Commit**

```bash
git add README.md docs
git commit -m "docs: shard mode (9-1)"
```

## Self-review

- **Coverage of the owner decisions:** passive shard (no org list, host routing, TLS, idle timers): Tasks 5, 7, 8; open/close over a private config socket: Tasks 5, 6; trusted org header with 421: Task 7; close = 503, read-only, drain, cut connections, other orgs untouched: Tasks 2, 6; the move's read-only and snapshot: Tasks 2, 6 (the move itself: 9-3); one writer for each database: Task 5 O3, Task 6 C6; per-org small JS pools, no shared runtime: Task 3, Task 10 I5; shard limits plus per-org counters: Tasks 3, 5, 7, 11 (the cgroup and plan limits: 9-2); per-org logs and Sentry: Task 4; mail with an org preamble: Task 8 (the routing: 9-3); core never names the router: ruling 24; Q7: ruling 2, Task 9 D3.
- **Placeholders:** none. Task 9 names the package test file by what it is; the implementer reads `crates/ferrobase/tests/` for its name.
- **Type consistency:** `Instance`, `Embedding`, `OrgApp`, `OrgSlot`, `OpenRequest` are used with the same fields in Tasks 1-10; `FrontTls`, `Accepted`, `Supervisor`, `SupervisorEvent` (Task 8) are the names 9-2 and 9-3 use.
- **Cross-lane items:** the mail lane must accept a `Conn` with `FrontTls` and must call `Supervisor::send(Claim { kind: "mail-domain" })` when it verifies a domain (rulings 19, 22); `Accept` changes its return type (Task 8), which breaks mail-1a's tests until they use `Accepted`.
