# Services Part 1e-4: Log Delivery Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** `serve` keeps its log lines in a second SQLite file, `<data>/db/logs.sqlite`, sends warnings, errors and panics to Sentry when the secret `log.sentry.dsn` is set, and `ferrobase logs` reads the file, also while the server runs.

**Architecture:** A new crate `ferrobase-log` holds the line of an event (its fields, spans and request id), the delivery layer of `tracing` with its own reloadable filter, the log database (a bounded queue, one writer thread, batches, the trim), the reader, and the Sentry client (our own conversion of a line to a Sentry event, an allow list of fields, `before_send`, one hub for each client, the panic hook). The binary puts the delivery layer on its subscriber at its first step with the filter off; the start of `serve` opens the log database after the lock and the settings, and starts Sentry after the auth service opened (the DSN is a secret). A task of `serve` watches the secrets and makes a new Sentry client when the DSN changes.

**Tech Stack:** Rust (edition 2024, workspace `rust-version` 1.97), `tracing` 0.1, `tracing-subscriber` 0.3.23 (`reload`, per-layer filters), `tracing-log` 0.2.0, `rusqlite` 0.37 (bundled SQLite), `sentry` =0.49.6 (new, `default-features = false`, features `backtrace`, `contexts`, `panic`, `reqwest`, `rustls`), the workspace `reqwest` =0.13.5, `zeroize`, `axum` 0.8 (the test Sentry server).

**Spec:** `docs/specs/2026-12-12-services-1e-design.md`, section 8 (binding). An executor also reads sections 3, 5.8, 6.5 and 7.1 (the build changes of 1e-1, 1e-2 and 1e-3), 12 (rulings 23 and 24), 13 and 14 (the `sentry` line). 3a spec section 12.2 (`docs/specs/2026-12-06-js-runtime-3-design.md`) gives the events and fields. Facts: `docs/plans/2026-12-14-services-1e-logs-facts.md` (cited as "fact F<n>" and "fact B<n>"). The model of form: `docs/plans/2026-12-13-services-1e-email.md`.

## Rulings of this plan

Format: `Ruling: <what> — <why> — <cost if wrong>`. Spec rulings 23 and 24 apply; these add the details of the plan.

1. Ruling: a new crate `ferrobase-log` holds the line, the layer and its filter, the log database, the reader, the Sentry client and (feature `test-support`) the recording transport and the test Sentry server. Of the workspace it depends on `ferrobase-data` only (the one opener of connections, fact F1, and `Clock`). The binary holds the keys (`log_settings.rs`), the watch of the DSN (`log_service.rs`) and `ferrobase logs` (`logs_command.rs`) — the binary crate is large and slow to build; the log code has its own fast tests — one more crate.
2. Ruling: the log database is `<data>/db/logs.sqlite`, WAL, `synchronous = NORMAL`, with the one table `logs (id INTEGER PRIMARY KEY, at INTEGER NOT NULL, level TEXT NOT NULL, target TEXT NOT NULL, message TEXT NOT NULL, fields TEXT NOT NULL, spans TEXT NOT NULL, request_id TEXT) STRICT`, the index `logs_at (at)` and the partial index `logs_request (request_id) WHERE request_id IS NOT NULL`, and `PRAGMA user_version = 1`. `at` is milliseconds since the Unix epoch (UTC) on the clock of the delivery; `level` is `error`, `warn`, `info`, `debug` or `trace`; `fields` is the JSON text of an object (a number and a bool as JSON, each other value as text); `spans` is the JSON text of an array of `{"name": …, "fields": {…}}`, the outermost first. A file whose `user_version` is not 0 or 1, or that is not a database, is removed with its `-wal` and `-shm` files and made again, with one `warn` line `log_database_replaced` — the spec's columns; no upgrade path (the product is not live) — a stored format (see "For the owner").
3. Ruling: the open makes `<data>/db/` with mode 0700 when it does not exist and makes the file with `create_new` (O_EXCL: no link is followed) and mode 0600. An existing `db/` or file that is a link, or that is not a directory or a regular file, or that another user owns, stops the start with the path and the rule. An existing file of this user with group or other bits gets mode 0600, with one `warn` line. SQLite gives the `-wal` and `-shm` files the mode of the database file — the file holds what server code logs (`extra` is the app's choice, fact F17) — none.
4. Ruling: the layer sends a line to a `std::sync::mpsc::sync_channel` of `CHANNEL_LINES` = 10 000 with `try_send`; a full or closed queue drops the line and adds one to a counter. One thread `ferrobase-log-writer` takes the first line with `recv`, then at most `BATCH_LINES` - 1 = 499 more with `try_recv`, and writes them in one transaction. After a batch, when lines were dropped and no report was made in the last `DROP_REPORT_MS` = 60 000 ms of the clock, the writer writes one row `log_lines_dropped` with `count` and emits the same `warn` line through `tracing`. A line that the writer thread itself emits is never queued (a thread-local mark), so the report cannot loop. A batch that fails to write adds its lines to the counter — the spec's numbers; the caller never waits — at most one report a minute hides the exact time of a drop.
5. Ruling: the trim deletes the rows whose `at` is older than `log.keepDays` × 86 400 000 ms, at the open and after the first batch that comes `TRIM_EVERY_MS` = 3 600 000 ms of the clock after the last trim, in steps of at most 10 000 rows (one transaction each) — the trim never holds the writer for long — a line can live up to one hour more than `keepDays`.
6. Ruling: the Sentry part uses `sentry` =0.49.6 with `default-features = false` and the features `backtrace`, `contexts`, `panic`, `reqwest`, `rustls`. Not `tracing`: its layers capture on the hub of the current thread, which a new client does not reach (fact F5), and its converter sends the field `message` of server code as the message of the event (fact F11); the crate converts a line to a Sentry event itself. `sentry::init` and `apply_defaults` are never called: they read `SENTRY_DSN`, the proxy names and `SSL_VERIFY` from the env (fact F4). The options are built by hand: the DSN, `release` = `ferrobase@<CARGO_PKG_VERSION>`, `environment`, `sample_rate`, `max_breadcrumbs` = 50, `send_default_pii` = false, `attach_stacktrace` = false, `default_integrations` = false, the integrations `ContextIntegration::new().add_os(true).add_rust(true).add_device(false)` and `sentry::integrations::backtrace::ProcessStacktraceIntegration`, `before_send` and `before_breadcrumb` (ruling 8), and the transport (the reqwest transport of fact B3, or the test's) — one owner of what is sent; no env name outside the registry — the spec names the `tracing` feature (section 14), so this is a change of section 14 (see "For the owner").
7. Ruling: each `SentryClient` has its own `sentry::Hub` (`Hub::new(Some(client), Arc::new(Scope::default()))`). The delivery holds the current client in a `RwLock<Option<SentryClient>>`; the layer calls `hub.capture_event` and `hub.add_breadcrumb` on it directly, from each thread. `set_sentry` swaps it; the old client is closed (`Client::close(Some(2 s))`) on the thread that called `set_sentry`, which is never an async worker — a new DSN reaches each thread at once (fact F5) — the breadcrumbs of one hub are those of the whole process, not of one request.
8. Ruling: what an envelope holds. An event at `warn` or `error` is a Sentry event: `level`, `logger` = the target, `message` = the static call site `<target> <file>:<line>` with the level, never the text of the line's message (changed in the build, Task 4 ruling; the full text stays in the log database, linked by `request_id`; a dependency event sends no field; server code's `context` goes only with the shape `^[a-z][a-z0-9_.-]{0,63}$`), the tag `request_id` when the line has one, the context `fields` and the context `spans` (the innermost span of each name). In these contexts a number and a bool stay as they are; a text stays (cut at 256 bytes) only when its field name is in `SENTRY_TEXT_FIELDS` (`event`, `code`, `kind`, `collection`, `operation`, `job`, `job.id`, `package`, `context`, `outcome`, `route`, `method`, `limit`, `build_id`, `request_id`, `user.id`, `transport`, `signal`, `platform`, `channel`; `stack`, `reason` and `header` were removed in the build, because they hold free text); each other text is `[in the log database]`. An event at `info` is a breadcrumb with the same rules (category = target). `debug` and `trace` never go. `before_send` applies the rules again and removes `request`, `user`, `extra`, `modules`, each context but `fields`, `spans`, `os`, `rust`, and each tag but `request_id`; `before_breadcrumb` does the same for a breadcrumb. A panic event (ruling 13) keeps its place in the code and a fixed text, never the payload of the panic (changed in the build, Task 5). `server_name` (the host name of fact F10) stays — spec section 8 ("keeps only the fields … names, ids, counts and codes"); the thrown message of a route (`error`), the `detail` of a hook and `extra` can hold the value of a record field (fact F19) — an operator reads those in the log database, with the request id of the Sentry event.
9. Ruling: the filter of the delivery is our own `DeliveryFilter { sqlite: LevelFilter, sentry: bool }`, a per-layer filter inside a `tracing_subscriber::reload::Layer`, OFF at the first step of `main`. It lets an event pass at or above the larger of `sqlite` and (`INFO` when `sentry`), a span pass when its target starts with `ferrobase` and the delivery is on (so a line gets the fields of its spans, fact F18), and an event or span of the target `rustls` only at `INFO` and above (the cap of 1e-3, fact F12). The text format's `EnvFilter` becomes a per-layer filter of the stderr layer, as in the JSON format (fact F12): a global filter would keep a `debug` line from the log database when `RUST_LOG` is `info` — each output has its own level — the stderr output must stay byte for byte the same (Task 7, test M1).
10. Ruling: the order of `serve`. At the first step of `main` (`init_tracing`) the stderr layer and the delivery layer (filter OFF) go on the subscriber. In `start`, after `lock_data_dir` and `auth_start` and before the app loads, the log database opens, synchronously (the start holds the lock, as for the migrations, fact F30) — so each line of the build and the migrations is in it. After `finish_backend` and `warn_at_start`, Sentry starts (its DSN is a secret, read through `Secrets::get`, fact F25) and the watch task starts. At the stop, after the database closed, `Delivery::stop` runs in `spawn_blocking`: it writes the lines that wait, ends the writer and closes the Sentry client with its 2 s flush. `dev`, `test-server`, `ferrobase-test` and each other command have no delivery — the spec ("the lines of the early start go to stderr only"); a dev run logs to its terminal — a `dev` run has no log database (see "For the owner").
11. Ruling: a DSN is accepted only with the scheme `https`, or `http` for the host `localhost`, an IPv4 address in `127.0.0.0/8` or `::1` (no DNS lookup). A DSN that does not parse or breaks the rule is a `warn` line `sentry_dsn_refused` with a fixed reason (`not_a_dsn`, `plain_http`), Sentry stays off, and the server runs. No error, log line or `Debug` text holds the DSN or its key — the DSN holds the key of the project; a plain DSN would send the envelopes in clear — a test Sentry server must be on a loopback address.
12. Ruling: the watch of the DSN is a task of `serve` (`log_service::watch_dsn`) on `Secrets::changes()`. At each new generation it reads the DSN with `Secrets::get` in `spawn_blocking`, compares the SHA-256 of the text with that of the current client, and when it differs it makes the new client (or none for a removed secret) and calls `set_sentry` in the same `spawn_blocking`. Each change is one `info` line `sentry_client_changed` with `on` (a bool), never the DSN. The first read at the start is synchronous (the model of `warn_at_start`, fact F25). The task ends at the stop (an abort guard) — spec section 5.5 ("a service that holds a client … makes its client again") — none.
13. Ruling: the panic hook is installed once, at the start of `serve` with a delivery, before Sentry starts. It chains to the hook that was there (the default hook still prints the panic). When a client is bound it captures `PanicIntegration::new().event_from_panic_info(info)` on its hub and flushes for at most 2 s; it takes the lock of the client with `try_read`, so a panic while the lock is held does not deadlock. With no client it does nothing more — spec section 8 ("A panic goes to Sentry through the `panic` integration") — a panic that happens while the lock is held is not sent.
14. Ruling: `log.sentry.sampleRate` is a decimal text from 0 to 1 (`0`, `0.25`, `1.0`). The configuration file reader of 1e-1 accepts a TOML float and reads it as its text (`toml::Value::Float(f)` with `f.is_finite()`; a NaN or an infinity is refused as "a float that is not finite"), as it does for an integer and a bool (fact F28) — the spec names the key `sampleRate` with the default 1.0; an operator writes `sampleRate = 0.25` — a float for an integer key is now refused by the key's own parse (it names the key and the source), not by the reader.
15. Ruling: the keys and their values. `log.sqliteLevel`: `off`, `error`, `warn`, `info` (default), `debug`, `trace`; `off` makes no log database. `log.keepDays`: 1 to 3 650, default 14. `log.sentry.dsn`: a secret key. `log.sentry.environment`: 1 to 64 characters of `A-Z a-z 0-9 _ . -`, default `production`. `log.sentry.sampleRate`: default 1.0. Each is a deployment key with no flag. `dev` ignores their env names. A bad value stops the start with the key and its source, never the value of the DSN — the spec's keys; `off` lets an operator turn the file off — the values are public (see "For the owner").
16. Ruling: `ferrobase logs --data <dir> [--level <level>] [--since <time>] [--grep <text>] [--limit <n>] [--json]`. `--level` is the lowest level shown (default `trace`: each stored line). `--since` is `<n>s`, `<n>m`, `<n>h`, `<n>d` before now, or an RFC 3339 time that SQLite's `unixepoch(?1, 'subsec')` reads (fact B7). `--grep` is a plain text, found with `instr` in the message or in the JSON text of the fields (case-sensitive). `--limit` is 1 to 100 000, default 1 000: the newest `n` lines that match, printed oldest first. Text: one line `<at> <LEVEL> <target>: <message> <name>=<JSON value>… [request_id=<id>]` for each row, through `printable_lines` (fact F33), and `(more lines match: use --limit or --since)` on stderr when the limit cut the list. `--json`: one object `{"lines": [{"id", "at", "level", "target", "message", "fields", "spans", "requestId"}], "more": bool}`. The command makes and changes no file: the read-only open of fact F32, moved to `ferrobase_data::connection::open_unchanged(file)` and used by both `config secret list` and `logs`. It refuses a `db/` or file that is a link, that another user owns, or whose mode lets the group or others read or write it. The reader connection has `trusted_schema = OFF` and `SQLITE_DBCONFIG_DEFENSIVE`. A missing file is exit 1 with "no log database at <path>" — spec section 8 ("reads the file with a read-only connection, also while the server runs"); a print of all lines of 14 days would hold the whole file in memory (`Outcome`, fact F33) — the flags and the shapes are public (see "For the owner").
17. Ruling: the size of a line. The message and each text value are cut at `MAX_TEXT_BYTES` = 8 KiB (on a character boundary) and end with ` [cut]`; at most `MAX_FIELDS` = 64 fields (the first 64) and `MAX_SPANS` = 16 spans (the innermost 16) are kept; a line that lost text or fields gets the field `log.cut = true`. The four fields of the `log` bridge (`log.target`, `log.module_path`, `log.file`, `log.line`) are not kept, and the target is the real target (fact F15) — the queue of 10 000 lines has a bound in bytes too — none.
18. Ruling: an event on a thread named `sentry-transport` (fact F8) is never captured by Sentry, and an event on `ferrobase-log-writer` is never queued for the database — no loop through the delivery itself — a failure of the transport is seen only on stderr and in the database.

## For the owner

These decisions are hard to reverse and the spec does not settle them. Each is decided above; the owner can veto.

1. Ruling 2: the stored format of `logs.sqlite` (the column types, lower-case level names, `at` in milliseconds, the JSON shapes of `fields` and `spans`, `user_version` 1) and the replace of a file of another version.
2. Rulings 6 and 8: Sentry gets our own conversion, not the `tracing` layer of `sentry` (spec ruling 24 and section 14 name it), and an allow list of text fields: the thrown message of a route, the `detail` of a hook, server code's `message` and `extra`, and each other text field not on the list arrive as `[in the log database]`.
3. Ruling 15: the values of the keys: `log.sqliteLevel = off` (new), the default environment `production`, the env names `FERROBASE_LOG_SQLITE_LEVEL`, `FERROBASE_LOG_KEEP_DAYS`, `FERROBASE_LOG_SENTRY_DSN`, `FERROBASE_LOG_SENTRY_ENVIRONMENT`, `FERROBASE_LOG_SENTRY_SAMPLE_RATE`, and the release name `ferrobase@<version>`.
4. Ruling 16: the command `ferrobase logs`: the new flag `--limit` (default 1 000), the forms of `--since`, a plain-text `--grep`, the text line and the `--json` shape.
5. Ruling 10: `dev` and `test-server` have no log database and no Sentry.

## Global Constraints

- Work in `/Users/nas/code/ferrobase-1e4`, branch `services-1e-logs`. Use absolute paths. Never write in `/Users/nas/code/tinycld`, `/Users/nas/code/ferrobase` or another worktree. Start no container: the test Sentry server and the recording transport run in the process of the test.
- Edit files only with the Edit and Write tools (no `sed -i`, no `perl`, no `python`, no shell redirection into a file).
- Each Cargo command has the environment of the project: `CARGO_HOME=$HOME/code/vendor/cargo CARGO_PROFILE_DEV_DEBUG=line-tables-only CARGO_PROFILE_TEST_DEBUG=line-tables-only cargo …`. Do not set `RUSTFLAGS`. A command below that shows `cargo …` alone runs with this environment.
- **Test first, with the red on an assertion.** Each task writes its failing tests and runs them. The expected failure is an assertion that fails, not only a compile error: when a new name does not exist yet, the task first adds the name with a body that gives a wrong answer (an empty value, an error, `false` or `None`; `todo!()` is not permitted), sees the assertion fail, and then writes the code.
- **Test rules, for each task.** No test sleeps. No test polls with a deadline. No test asserts an upper bound on elapsed time. The one permitted time bound is `HANG_GUARD` (a wait that fails the test after 60 s, on a failure path only; fact F22). A test waits on an event: a channel message, `Delivery::flush`, a watch value, a count of the test Sentry server, an answer, a stderr line, a process exit. Time moves only on a `TestClock` that the test moves (the drop report, the trim). No random test: no proptest and no random input; a sample rate is tested at 0 and 1 only. The test Sentry server binds `127.0.0.1:0` and keeps its listener for its life. No test sets an env variable of its own process (`set_var` is `unsafe` in edition 2024): a child process gets its env with `Command::env`. Each task states these rules again in its line "Test rules".
- **Log captures in tests.** A global subscriber leaks between the parallel tests of one binary (fact F21). A test of the layer builds its own subscriber and runs its work with `tracing::subscriber::with_default` on one thread, after `ferrobase_testlog::keep_call_sites_open()` (fact F20); each test uses its own marker text and its own data directory, and asserts only lines with its marker. The panic hook is process-wide: its test is the one test of its own test binary (Task 5) or a child process (Task 8). A test of a child process reads its files after the orderly stop (`Server` drop and `wait_guarded`).
- **Private directories in tests.** A data directory, a `db/` directory or a CA directory of a test is a `tempfile::tempdir()` with mode 0700 set by the test (`std::fs::set_permissions(dir, Permissions::from_mode(0o700))`): the umask of the Linux build machine is 002.
- A check that passes because a step did not run is a failed check. A test that reads a list asserts that it is not empty. A test of "X never happens" has a twin that sees X happen without the fault.
- A failing check is fixed at its root cause. Never get a pass by a second run, a larger time bound, a serial run or a skip. Do not ask if a failure is older than the task.
- No `unwrap()`, no `expect()` and no `#[allow]` on a production path (tests may use them). No `unsafe`: the workspace has `unsafe_code = "forbid"`. Each public item has a doc comment. A lock that can be poisoned is taken with `unwrap_or_else(PoisonError::into_inner)`.
- **SQL text is never built from a variable.** Each statement of the log database and of the reader is a static text with bound values (`?1`, …): the level filter is a static `CASE`, the grep is `instr(…, ?n)`, the time is `unixepoch(?n, 'subsec')`.
- **No value of a record field, an address, a token, a password, a DSN or a secret in a log line, a Sentry envelope, an error message or a `Debug` text.** `Debug` of each type that holds a DSN (`SentryConfig`, `SentryClient`) or a line (`Line`) is hand-written and prints no value. The log database may hold what server code logs (`extra`, fact F17); Sentry never gets it (ruling 8).
- **Bounded work everywhere.** Blocking work (a SQLite write or read, `Secrets::get`, the close of a Sentry client, the join of the writer) never runs on an async worker: it runs on the writer thread or in `spawn_blocking`. A start step that writes keeps the data-directory lock: the open of the log database stays synchronous in `start`, never in `spawn_blocking`. The caller of a log line never waits (ruling 4). Each queue has a bound: 10 000 lines, 8 KiB a text, the transport queue of `sentry`.
- **Known-breakable files.** Each task names, in its step "Run", the existing test files that its change can turn red: the counts of keys (`crates/ferrobase/tests/serve_settings.rs` `s3`, `crates/ferrobase/tests/config_cli.rs` `x1`), the reads of `<data>/db/` (`crates/ferrobase/tests/auth_cli.rs`, `crates/ferrobase/tests/config_secret_cli.rs`, fact F34), the start of `serve` and `dev` (`crates/ferrobase/tests/serve.rs`, `crates/ferrobase/tests/dev_backend.rs` with its lock checks), the log tests (`crates/ferrobase/tests/text_log.rs`, `test_log_dispatch.rs`, `reload.rs`, `settings.rs`, `stack_traces.rs`, the unit test `rustls_is_held_at_info`), and the 1e-3 tests with a global subscriber (`crates/ferrobase/tests/mail_serve.rs`, `crates/ferrobase/tests/mail_smtp.rs`, fact F21).
- No backward compatibility and no upgrade path: the product is not live (ruling 2).
- **The last commands of each task, and each must pass:** `cargo test` for the crates and test targets that the task touched (named in its step "Run"; never the whole workspace); `CARGO_HOME=$HOME/code/vendor/cargo cargo fmt --all --check`; `cargo clippy --workspace --all-targets -- -D warnings`; `cargo clippy --workspace --all-targets --features ferrobase-js/test-support,ferrobase/test-support,ferrobase-auth/test-support,ferrobase-config/test-support,ferrobase-mail/test-support,ferrobase-log/test-support -- -D warnings`; `CARGO_BUILD_WARNINGS=deny cargo clippy --workspace --lib --bins -- -D warnings`.
- **Full suites only at the end of the plan** (Task 9), run by the controller on the Linux machine. A task runs its targeted tests.
- Documents, comments, messages and commit messages use ASD-STE100 Simplified Technical English.
- A commit message names no AI tool. One commit for each task at least. Do not push. An implementer dispatches no subagent.
- **Security review.** A task marked **[Security]** is reviewed (on the strongest model) after the task and before the next task starts. The implementer lists in the commit message body each check of the task that stops an attack or a leak, with the test that holds it.
- A task that finds an interface of an earlier task wrong stops and reports. It does not change the interface alone.

## Review Focus

1. **A burst of lines larger than the queue while the writer is slow.** The caller never waits; the drop count is exact; one `log_lines_dropped` a minute; the report does not loop through the queue. [Task 2, test D3]
2. **Text of server code that holds the value of a record field** (in `extra`, in server code's `message`, in a thrown error of a route, in the `detail` of a hook). It reaches the log database and never an envelope. [Task 4, test S2; Task 8, test V3]
3. **A DSN that changes while the server runs, on a thread that logged before the change.** The next event of that thread goes to the new project; a removed DSN sends nothing. [Task 4, test S8; Task 8, test V4]
4. **`ferrobase logs` on a file that is a link, that others can read, or of another user, and a message with terminal escape bytes.** Refused with the path; the escapes are printed escaped. [Task 3, tests R4 and C1]
5. **A line that the delivery makes about itself** (the drop report on the writer thread, an event of the `sentry-transport` thread, a `rustls` debug record with a host name). No loop, no leak. [Task 2, tests D3 and D10; Task 4, test S9]

## File Map

| Task | Creates | Modifies |
|---|---|---|
| 1 | `crates/ferrobase-log/{Cargo.toml,src/lib.rs,src/line.rs,src/test_support.rs,tests/facts_1e4.rs,tests/line.rs}` | `Cargo.toml` (`sentry`), `Cargo.lock`, the facts file (part B) |
| 2 | `crates/ferrobase-log/src/{filter.rs,layer.rs,database.rs}`, `crates/ferrobase-log/tests/database.rs` | `crates/ferrobase-log/src/{lib.rs,test_support.rs}` |
| 3 | `crates/ferrobase-log/src/read.rs`, `crates/ferrobase-log/tests/read.rs`, `crates/ferrobase/src/logs_command.rs`, `crates/ferrobase/tests/logs_cli.rs` | `crates/ferrobase-data/src/connection.rs` (`open_unchanged`), `crates/ferrobase-auth/src/config_secrets.rs`, `crates/ferrobase/src/{main.rs,lib.rs}`, `crates/ferrobase/Cargo.toml` |
| 4 | `crates/ferrobase-log/src/sentry.rs`, `crates/ferrobase-log/tests/sentry.rs` | `crates/ferrobase-log/src/{lib.rs,layer.rs,test_support.rs}` |
| 5 | `crates/ferrobase-log/tests/{sentry_server.rs,panic_hook.rs}` | `crates/ferrobase-log/src/{sentry.rs,test_support.rs}`, `crates/ferrobase-log/Cargo.toml` |
| 6 | `crates/ferrobase/src/log_settings.rs` | `crates/ferrobase/src/{serve_settings.rs,config_command.rs,lib.rs,main.rs,test_server.rs}`, `crates/ferrobase-config/src/file.rs`, `crates/ferrobase-config/tests/file.rs`, `crates/ferrobase/tests/{serve_settings.rs,config_cli.rs,config_secret_cli.rs}` |
| 7 | | `crates/ferrobase/src/{main.rs,lib.rs}` |
| 8 | `crates/ferrobase/src/log_service.rs`, `crates/ferrobase/tests/log_serve.rs` | `crates/ferrobase/src/lib.rs` (`start`, `Started`, `serve_until`) |
| 9 | | `README.md`, `crates/ferrobase/tests/readme.rs`, `docs/specs/2026-12-12-services-1e-design.md`, `docs/specs/2026-11-30-ferrobase-design.md`, `.github/workflows/ci.yml` (the feature list of clippy, if it names the features) |

## Names that the tasks share

| Name | Defined in | Used in |
|---|---|---|
| `ferrobase_log::line::{Line, SpanFields, MAX_TEXT_BYTES, MAX_FIELDS, MAX_SPANS, level_name, parse_level}` | Task 1 | 2, 3, 4, 6 |
| `ferrobase_log::test_support::lines_of` (feature `test-support`) | Task 1 | 2 |
| `ferrobase_log::filter::DeliveryFilter`, `ferrobase_log::layer::{Delivery, DeliveryLayer, DeliveryParts}`, `Delivery::{new, open_database, flush, stop, dropped}`, `Delivery::hold_writer` (test-support), `WriterHold` | Task 2 | 3, 4, 5, 7, 8 |
| `ferrobase_log::database::{DatabaseConfig, LOG_FILE, log_file, CHANNEL_LINES, BATCH_LINES, DROP_REPORT_MS, TRIM_EVERY_MS, LogError}` | Task 2 | 3, 8 |
| `ferrobase_log::read::{Query, Since, ReadLine, read, check_file_as}`, `ferrobase_data::connection::open_unchanged` | Task 3 | 8 |
| `ferrobase_log::sentry::{SentryConfig, SentryClient, SentryError, SENTRY_TEXT_FIELDS, REMOVED, event_of, breadcrumb_of, scrub_event, scrub_breadcrumb, release}`, `Delivery::set_sentry`, `test_support::RecordingTransport` | Task 4 | 5, 8 |
| `ferrobase_log::sentry::{install_panic_hook, default_transport}`, `test_support::SentryServer` | Task 5 | 8 |
| `ferrobase::log_settings::LogSettings`, `LogSettings::KEYS`, `LogSettings::resolve`, `Settings::log`, `Settings::delivery` | Task 6 | 7, 8 |
| `ferrobase::log_service::{DSN_KEY, start_sentry, SentryWatch}` | Task 8 | 8 |

---

## Stage A: the crate `ferrobase-log`

### Task 1: The facts, the crate, and the line of an event

**Files:**
- Create: `crates/ferrobase-log/Cargo.toml`, `crates/ferrobase-log/src/lib.rs`, `crates/ferrobase-log/src/line.rs`, `crates/ferrobase-log/src/test_support.rs`, `crates/ferrobase-log/tests/facts_1e4.rs`, `crates/ferrobase-log/tests/line.rs`
- Modify: `Cargo.toml` (one line of `[workspace.dependencies]`), `Cargo.lock`, `docs/plans/2026-12-14-services-1e-logs-facts.md` (the answers of part B)

**Interfaces:**
- Consumes: facts F1 to F3, F12, F15 to F18, F20, F22.
- Produces:

```rust
// crates/ferrobase-log/src/line.rs
/// The longest message or text value of a line (ruling 17).
pub const MAX_TEXT_BYTES: usize = 8 * 1024;
/// The most fields of a line.
pub const MAX_FIELDS: usize = 64;
/// The most spans of a line (the innermost are kept).
pub const MAX_SPANS: usize = 16;

/// One span of a line: its name and its fields (also the fields that it recorded after its start).
#[derive(Clone, PartialEq)]
pub struct SpanFields { pub name: String, pub fields: serde_json::Map<String, serde_json::Value> }   // Debug: name and field names

/// One event as the delivery keeps it (ruling 2 and 17). `Debug` prints the level, the target and the field names only.
#[derive(Clone, PartialEq)]
pub struct Line {
    pub at_ms: i64,
    pub level: tracing::Level,
    /// The real target, also for a record of the `log` bridge (fact F15).
    pub target: String,
    pub message: String,
    pub fields: serde_json::Map<String, serde_json::Value>,
    /// The outermost first.
    pub spans: Vec<SpanFields>,
    /// The field `request_id` of the event, else of its innermost span that has one.
    pub request_id: Option<String>,
}
/// `error`, `warn`, `info`, `debug`, `trace`.
pub fn level_name(level: tracing::Level) -> &'static str;
/// `off`, `error`, `warn`, `info`, `debug`, `trace` (lower case only); none for each other text.
pub fn parse_level(text: &str) -> Option<tracing::level_filters::LevelFilter>;

/// The span extension that keeps the fields of a span for its lines; the layer of Task 2 and `lines_of` use it.
pub(crate) struct SpanStore;
impl SpanStore {
    pub(crate) fn on_new_span<S: tracing::Subscriber + for<'a> tracing_subscriber::registry::LookupSpan<'a>>(attrs: &tracing::span::Attributes<'_>, id: &tracing::span::Id, ctx: &tracing_subscriber::layer::Context<'_, S>);
    pub(crate) fn on_record<S: …>(id: &tracing::span::Id, values: &tracing::span::Record<'_>, ctx: &tracing_subscriber::layer::Context<'_, S>);
}
/// The line of `event` at `at_ms`.
pub(crate) fn line_of<S: …>(event: &tracing::Event<'_>, ctx: &tracing_subscriber::layer::Context<'_, S>, at_ms: i64) -> Line;

// crates/ferrobase-log/src/test_support.rs (feature `test-support`)
/// Runs `work` on this thread with a subscriber whose one layer makes a line of each event (at each level) with the
/// clock `clock`, and gives the lines. It calls `ferrobase_testlog::keep_call_sites_open()` first (fact F20).
pub fn lines_of(clock: std::sync::Arc<dyn ferrobase_data::Clock>, work: impl FnOnce()) -> Vec<Line>;
```

**Rules:**
- `Cargo.toml` gets, with a comment that names part 1e-4 and rulings 6 and 18 of the plan: `sentry = { version = "=0.49.6", default-features = false, features = ["backtrace", "contexts", "panic", "reqwest", "rustls"] }`.
- `crates/ferrobase-log/Cargo.toml`: `publish = false`, `[lints] workspace = true`; dependencies `tracing`, `tracing-subscriber` (workspace line; it needs `registry` and `std`, which are default features), `tracing-log = "0.2"` (in `Cargo.lock` already), `serde_json`, `rusqlite`, `thiserror`, `zeroize`, `serde` (the `Serialize` of `ReadLine`), `sentry`, `ferrobase-data = { path = "../ferrobase-data" }`; dev-dependencies `tempfile`, `ferrobase-testlog`, `ferrobase-data` with `test-support`, `ferrobase-log` itself with `test-support`. The feature `test-support` = `["ferrobase-data/test-support", "dep:ferrobase-testlog"]` in this task (Task 5 adds `axum` and `tokio`); `ferrobase-testlog` is also an optional dependency.
- `lib.rs`: a crate doc comment (what the crate does, rulings 1 and 2), `pub mod line;` and `#[cfg(feature = "test-support")] pub mod test_support;`.
- The visitor: `record_str` → a JSON string; `record_i64`, `record_u64` → a JSON number; `record_bool` → a bool; `record_f64` → a number when finite, else its text; `record_error` → the text of the error and its sources joined with `: ` (the form of `log_format.rs`, fact F16); `record_debug` → the `Debug` text. The field `message` is the line's message (both `record_str` and `record_debug` forms), never a field. The four `log.*` fields are left out; the target comes from `tracing_log::NormalizeEvent::normalized_metadata()` when it is `Some` (fact B5). The cuts of ruling 17: a cut text keeps the most bytes at most `MAX_TEXT_BYTES - 6` on a character boundary and adds ` [cut]`; any cut sets the field `log.cut = true` (it is not counted in `MAX_FIELDS`).
- `SpanStore` keeps a `SpanFields` in the span's `extensions_mut()`: `on_new_span` records the attributes, `on_record` adds or replaces fields. `line_of` reads `ctx.event_scope(event)` from the root, keeps the innermost `MAX_SPANS`, and takes `request_id` from the event's fields, else from the innermost span with a `request_id` field whose value is a text.

Test rules: no sleep, no poll with a deadline, no upper bound on time, no random input; the clock is a `TestClock`; each test uses `lines_of` on its own thread.

- [ ] **Step 1: The facts.** Add the workspace line and the crate (`lib.rs`, `line.rs` with the names above; `line_of` gives a `Line` with an empty message, no fields, no spans and no request id; `lines_of` with its real subscriber). Run `CARGO_HOME=$HOME/code/vendor/cargo cargo fetch` (it needs the network one time, fact F2; when the network is not there, stop and report). Write `tests/facts_1e4.rs` with the tests `b4_a_filter_turned_on_later_sees_an_old_call_site`, `b5_a_log_record_has_its_real_target`, `b6_a_reader_sees_the_rows_of_a_live_writer` (two connections of `ferrobase_data::connection` on one WAL file in a 0700 tempdir; the reader is opened by a copy of `open_for_listing`, fact F32) and `b7_unixepoch_reads_rfc3339`, each printing and asserting what it finds (for B4, a minimal `Filter` with an `AtomicBool`; Task 2 replaces it). Run `cargo test -p ferrobase-log --features test-support --test facts_1e4 -- --nocapture`, run `cargo tree -p ferrobase-log -e features -i reqwest` and `grep -c 'name = "native-tls"\|name = "openssl"\|name = "sentry-tracing"' Cargo.lock`, and run `cargo build -p ferrobase` (the feature `blocking` of `reqwest` joins the build of the binary). Answer B1 to B7 in the facts file (B3 by reading the source of `sentry` in the vendored registry), and adjust the asserts to the answers. If an answer differs from the expectation of a later task, write which task it changes.

- [ ] **Step 2: Write the failing tests** `crates/ferrobase-log/tests/line.rs` (each with `TestClock::at(1_765_000_000_000)` and `lines_of`):
  - **L1 `the_types_of_the_fields`:** `tracing::info!(text = "a", small = -3i64, big = u64::MAX, flag = true, half = 0.5f64, shown = %"d", dbg = ?vec![1], "fixed text")` gives one line with `message == "fixed text"`, `level == Level::INFO`, `at_ms == 1_765_000_000_000`, and the fields `{"text": "a", "small": -3, "big": 18446744073709551615, "flag": true, "half": 0.5, "shown": "d", "dbg": "[1]"}` (in this order of names, as a `serde_json::Map` compares).
  - **L2 `the_message_of_server_code_is_the_message`:** `tracing::warn!(target: "ferrobase::server_code", context = "notes.check", message = "app text", extra = "{\"t\":1}")` gives `message == "app text"`, `target == "ferrobase::server_code"`, and the fields `context` and `extra` only.
  - **L3 `the_request_id`:** an event inside `let span = tracing::info_span!("write", request_id = tracing::field::Empty); span.record("request_id", "01REQ");` gives `request_id == Some("01REQ")` and the span `write` with `{"request_id": "01REQ"}`; an event with its own `request_id = "01EV"` inside that span gives `Some("01EV")`; an event outside each span gives `None`.
  - **L4 `spans_outermost_first`:** `connection` > `ferrobase.route` (with `route = "/x"`) > event: `spans` names are `["connection", "ferrobase.route"]`.
  - **L5 `the_cuts`:** a message of `MAX_TEXT_BYTES + 1` bytes of `é` and `a` (a two-byte character on the boundary) is cut on a character boundary, ends with ` [cut]`, is at most `MAX_TEXT_BYTES` bytes, and the field `log.cut` is `true`; a field value of the same size likewise; an event with 65 fields keeps 64 (the first 64 by the order of the call site) and `log.cut`; 17 nested spans keep the innermost 16. The twin: a message of exactly `MAX_TEXT_BYTES` bytes is not cut and has no `log.cut`.
  - **L6 `a_record_of_the_log_bridge`:** a `log` record of the target `rustls::client::hs` at `info` (through `tracing_log::format_trace`, fact B5) gives `target == "rustls::client::hs"` and no field whose name starts with `log.`.
  - **L7 `level_names`:** `level_name` of each level, and `parse_level` of `off`, `error`, `warn`, `info`, `debug`, `trace` (`Some`) and of `INFO`, `verbose`, `""` (`None`).
  - **L8 `debug_holds_no_value`:** the `Debug` text of a `Line` with the message `msg-marker-l8` and a field `title = "val-marker-l8"` holds `title` and neither marker.

- [ ] **Step 3: Run** `cargo test -p ferrobase-log --features test-support --test line` — Expected: FAIL on the assertions (the stub gives an empty line).

- [ ] **Step 4: Implement** `line.rs` by the rules.

- [ ] **Step 5: Run** `cargo test -p ferrobase-log --features test-support` and `cargo build -p ferrobase` — Expected: PASS. Then the last commands of the Global Constraints.

- [ ] **Step 6: Commit:**

```bash
git add Cargo.toml Cargo.lock crates/ferrobase-log docs/plans/2026-12-14-services-1e-logs-facts.md
git commit -m "log: the crate ferrobase-log and the line of an event"
```

### Task 2: The log database and the delivery layer **[Security]**

**Files:**
- Create: `crates/ferrobase-log/src/filter.rs`, `crates/ferrobase-log/src/layer.rs`, `crates/ferrobase-log/src/database.rs`, `crates/ferrobase-log/tests/database.rs`
- Modify: `crates/ferrobase-log/src/lib.rs`, `crates/ferrobase-log/src/test_support.rs`

**Interfaces:**
- Consumes: Task 1; facts F1, F22, F29, B4.
- Produces:

```rust
// crates/ferrobase-log/src/filter.rs
/// The per-layer filter of the delivery (ruling 9). `Default` is off.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DeliveryFilter { pub sqlite: tracing::level_filters::LevelFilter, pub sentry: bool }
impl DeliveryFilter { pub const OFF: DeliveryFilter; pub fn is_on(&self) -> bool; }
impl<S> tracing_subscriber::layer::Filter<S> for DeliveryFilter { /* enabled, callsite_enabled (always or never by `enabled`), max_level_hint */ }

// crates/ferrobase-log/src/database.rs
pub const LOG_FILE: &str = "logs.sqlite";
pub const CHANNEL_LINES: usize = 10_000;
pub const BATCH_LINES: usize = 500;
pub const DROP_REPORT_MS: i64 = 60_000;
pub const TRIM_EVERY_MS: i64 = 3_600_000;
/// `<data>/db/logs.sqlite`.
pub fn log_file(data: &std::path::Path) -> std::path::PathBuf;
/// The settings of the log database: its lowest level (never `OFF` here) and the days that a line is kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DatabaseConfig { pub level: tracing::level_filters::LevelFilter, pub keep_days: u32 }
/// An error of the log database: a fixed text and the path, never a line.
#[derive(Debug, thiserror::Error)]
pub enum LogError {
    #[error("{path}: {rule}")] File { path: std::path::PathBuf, rule: &'static str },
    #[error("the log database {path} cannot be used: {message}")] Sqlite { path: std::path::PathBuf, message: String },
    #[error("no log database at {0}: serve writes it when log.sqliteLevel is not off")] Missing(std::path::PathBuf),
    #[error("{0}")] Query(&'static str),
}

// crates/ferrobase-log/src/layer.rs
/// The layer that the binary puts first on its registry (fact F12): the delivery layer with its reloadable filter.
pub type DeliveryParts = tracing_subscriber::filter::Filtered<
    DeliveryLayer,
    tracing_subscriber::reload::Layer<DeliveryFilter, tracing_subscriber::Registry>,
    tracing_subscriber::Registry,
>;
/// The log delivery of one process: the queue, the writer and (Task 4) the Sentry client. Clone shares it. `Debug`
/// prints the state (on or off, the count of dropped lines) only.
#[derive(Clone)]
pub struct Delivery { /* Arc<Shared> */ }
/// The layer: it makes a line of each event that its filter lets through and sends it on (ruling 4).
pub struct DeliveryLayer { /* Arc<Shared> */ }
impl Delivery {
    /// A delivery that is off, and its layer with the filter OFF.
    pub fn new(clock: std::sync::Arc<dyn ferrobase_data::Clock>) -> (Delivery, DeliveryParts);
    /// Opens or makes the log database of `data` (rulings 2 and 3), trims it, starts the writer, and turns the
    /// filter on at `config.level`. Synchronous: the caller holds the data-directory lock.
    pub fn open_database(&self, data: &std::path::Path, config: DatabaseConfig) -> Result<(), LogError>;
    /// Returns when each line that was queued before the call is written (or dropped). With no database: at once.
    pub fn flush(&self);
    /// Writes the lines that wait, writes a last drop report, and ends the writer; the filter goes off for the
    /// database. Blocking. A second call does nothing.
    pub fn stop(&self);
    /// The lines dropped so far (a full or closed queue, or a failed batch).
    pub fn dropped(&self) -> u64;
    /// (feature `test-support`) The writer stops before its next batch, with the line that it took in its hand,
    /// until the hold is released or dropped.
    #[cfg(feature = "test-support")]
    pub fn hold_writer(&self) -> WriterHold;
}
#[cfg(feature = "test-support")]
pub struct WriterHold { /* … */ }
#[cfg(feature = "test-support")]
impl WriterHold {
    /// Returns when the writer waits at the hold with one line in its hand.
    pub fn reached(&self);
    pub fn release(self);
}
```

**Rules:**
- The layer implements `on_new_span` and `on_record` (Task 1's `SpanStore`) and `on_event`: when the database part is open and the event's level is at or above its level and the current thread is not the writer (ruling 18), it makes the line (`line_of` with the clock's `now_ms`) and `try_send`s it; a failure adds one to the counter. `Delivery::new` builds the reload layer with `DeliveryFilter::OFF`; `open_database` calls `handle.modify(|filter| filter.sqlite = config.level)` (and `tracing::callsite::rebuild_interest_cache()` when fact B4 says so). `DeliveryFilter::enabled`: a span when `is_on()` and its target starts with `ferrobase`; an event of a target that starts with `rustls` only at `INFO` and above; an event at or above `max(sqlite, if sentry { INFO } else { OFF })`.
- The open (rulings 2 and 3): `db/` by `symlink_metadata` (missing: `DirBuilder` mode 0700; a link, not a directory, another owner: `LogError::File`), the file likewise (missing: `OpenOptions::new().write(true).create_new(true).mode(0o600)`; a link, not a regular file, another owner: `LogError::File`; group or other bits: set 0600 and one `warn` line `log_file_mode_fixed`). The owner check takes the effective user id from `std::fs::metadata` of the data directory's own owner compared with the owner of `db/` and the file (the data directory was checked by `secure_data_dir`, fact F29), so the crate needs no `nix`. Then `ferrobase_data::connection::open`, `PRAGMA user_version` (not 0 or 1, or the error "not a database": remove the three files, make the file again, one `warn` line `log_database_replaced`), the pragmas and the schema of ruling 2 in one `execute_batch` of static text, the trim, the writer thread `ferrobase-log-writer`.
- The writer (ruling 4 and 5): `recv` one message (`Line`, `Flush(Sender<()>)` or `Stop`), with the test hold before the batch, `try_recv` up to `BATCH_LINES` lines, one transaction of `INSERT INTO logs (at, level, target, message, fields, spans, request_id) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)` with a cached statement; then the drop report (the row and the `warn` line `log_lines_dropped` with `count`, target `ferrobase::log`), then the trim when due; then answer each `Flush` that was in the batch. `Stop` writes what is queued, writes the last report, closes the connection (`PRAGMA wal_checkpoint(TRUNCATE)` first) and ends. `Delivery::stop` sends `Stop` with a blocking `send`, joins the thread, and turns the filter's `sqlite` to `OFF`.
- No `Debug` of a line or of a field value in an error: a failed batch is one `warn` line `log_write_failed` with the SQLite error code (`rusqlite::Error::sqlite_error_code` as its `Debug` name), at most once in each `DROP_REPORT_MS`, and its lines count as dropped.

Test rules: no sleep, no poll with a deadline, no upper bound on time, no random input; the clock is a `TestClock`; a wait on the writer is `Delivery::flush` or `WriterHold::reached` (each in a thread joined with a `HANG_GUARD` channel wait); each test has its own 0700 data directory and its own subscriber (`tracing::subscriber::with_default` over `registry().with(parts)`, after `keep_call_sites_open()`).

- [ ] **Step 1: Write the failing tests** `crates/ferrobase-log/tests/database.rs` (a helper `rows(data) -> Vec<(i64, String, String, String, String, String, Option<String>)>` reads `logs` with its own read-only connection):
  - **D1 `a_line_at_each_level_reaches_the_file_or_not`:** for each of `warn`, `info`, `debug`: a new data directory, `open_database` at that level, one event at each of the five levels with the marker of the test, `flush`: the stored levels are exactly those at or above the setting (`warn` → `error`, `warn`; `debug` → each but `trace`). A `Delivery` whose database is never opened (the `off` case) makes no `db/` directory.
  - **D2 `the_columns`:** one `warn` event with `request_id = "01REQ"`, a field `n = 3` and a span `ferrobase.job` with `job = "j"`: the row has `at` = the clock's ms, `level` = `"warn"`, the target, the message, `fields` = `{"request_id":"01REQ","n":3}`, `spans` = `[{"name":"ferrobase.job","fields":{"job":"j"}}]`, `request_id` = `Some("01REQ")`; `PRAGMA user_version` is 1.
  - **D3 `a_full_queue_drops_and_counts`:** `hold_writer`; one line; `reached()`; then `CHANNEL_LINES + 5` lines: `dropped()` is 5 and the call that logged returned each time (the test thread is the caller). `release`; `flush`: the table has `1 + CHANNEL_LINES` lines of the marker and exactly one row `log_lines_dropped` whose fields hold `"count":5`. Then a second hold and 3 more drops inside the same minute (the clock did not move): after `flush`, still one report row; `advance(60 s)`; one more line and `flush`: a second report row with `"count":3`. The twin: with no hold, `CHANNEL_LINES` lines sent from one thread with a flush after each 1 000 give `dropped() == 0` and no report row.
  - **D4 `the_trim`:** `keep_days` 14; one line at the clock's start; `advance(13 days)`, one line, `flush`: both rows stay. `advance(2 days)` (15 days after the first line, more than `TRIM_EVERY_MS` after the open), one line, `flush`: the first row is gone, the other two stay. A second `open_database` on the same directory after `stop` trims at the open: a row older than 14 days that the test inserted with its own connection is gone.
  - **D5 `the_file_modes`:** after the first `flush` and while the writer runs: `db/` is 0700, `logs.sqlite`, `logs.sqlite-wal` and `logs.sqlite-shm` are 0600 (each exists). After `stop`: the `-wal` file is empty or absent.
  - **D6 `a_link_or_another_kind_of_file_is_refused`:** `db/logs.sqlite` a symbolic link to a file in another 0700 directory: `open_database` is `Err(LogError::File { .. })` whose text names `logs.sqlite` and "link", and the target file is unchanged (its bytes); a directory at `db/logs.sqlite`: `Err(File)`; `db` a link to a directory: `Err(File)`. A file of mode 0644: `Ok`, the mode is 0600, and one `warn` `log_file_mode_fixed` is in the capture (`ferrobase_testlog::capture`).
  - **D7 `another_version_or_no_database_is_replaced`:** a database file with `user_version = 7` and a table `x`: `open_database` is `Ok`, the file has the table `logs`, no table `x`, and one `warn` `log_database_replaced`; a file of the bytes `not a database, a long text to fill one page of SQLite` likewise. The twin: a file of version 1 with one row keeps the row.
  - **D8 `stop_writes_what_waits`:** `hold_writer`, 50 lines, release on another thread after `reached()`, `stop()` on the test thread: 50 rows. A line after `stop` is not written, adds to `dropped()`, and does not panic.
  - **D9 `request_id_from_a_debug_span`:** level `info`; an `info` event inside `debug_span!(target: "ferrobase_sync::server", "write", request_id = Empty)` that recorded `"01W"`: the row's `request_id` is `Some("01W")` (the span passed the filter although its level is below `info`). The twin: with a span of the target `other`, the row's `request_id` is `None`.
  - **D10 `rustls_is_capped`:** level `trace`; `tracing::debug!(target: "rustls::client::hs", "host-marker-d10")` and `tracing::info!(target: "rustls::client::hs", "info-marker-d10")`: only the `info` row is stored. The twin: `tracing::debug!(target: "other", "other-marker-d10")` is stored.

- [ ] **Step 2: Add the names; `open_database` gives `Ok(())` and does nothing**, run `cargo test -p ferrobase-log --features test-support --test database` — Expected: FAIL on the assertions.

- [ ] **Step 3: Implement** by the rules.

- [ ] **Step 4: Run** `cargo test -p ferrobase-log --features test-support` — Expected: PASS. Then the last commands.

- [ ] **Step 5: Commit** with the security checks in the body (D5, D6: modes and no link; D3: the caller never waits and the drop is counted; D3, D10: no loop and no host name of `rustls`):

```bash
git add crates/ferrobase-log
git commit -m "log: the log database with a bounded queue, batches and the trim"
```

### Task 3: The reader and `ferrobase logs` **[Security]**

**Files:**
- Create: `crates/ferrobase-log/src/read.rs`, `crates/ferrobase-log/tests/read.rs`, `crates/ferrobase/src/logs_command.rs`, `crates/ferrobase/tests/logs_cli.rs`
- Modify: `crates/ferrobase-data/src/connection.rs` (`open_unchanged`), `crates/ferrobase-auth/src/config_secrets.rs` (`open_for_listing` calls `open_unchanged`), `crates/ferrobase/src/main.rs` (`Command::Logs`, `json()`, `default_log_filter`), `crates/ferrobase/src/lib.rs` (`pub mod logs_command;`), `crates/ferrobase/Cargo.toml` (`ferrobase-log` with its `test-support` dev line)

**Interfaces:**
- Consumes: Tasks 1 and 2; facts F29, F32, F33, B6, B7.
- Produces:

```rust
// crates/ferrobase-data/src/connection.rs
/// A connection that reads `file` and changes nothing on disk (the rules of 1e-1 ruling 38): `immutable` with no
/// `-wal` file; else read-write with no create, `query_only`, no checkpoint at close, and an exclusive lock with the
/// index in the heap when there is no `-shm` file. It sets `trusted_schema = OFF` and `SQLITE_DBCONFIG_DEFENSIVE`.
pub fn open_unchanged(file: &std::path::Path) -> rusqlite::Result<rusqlite::Connection>;

// crates/ferrobase-log/src/read.rs
/// Where a read starts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Since { Ago(i64), Time(String) }
impl Since { /// `30s`, `15m`, `2h`, `7d` (1 to 9 digits), else an RFC 3339 text as given. Empty: error.
    pub fn parse(text: &str) -> Result<Since, LogError>; }
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Query { pub min_level: tracing::Level, pub since: Option<Since>, pub grep: Option<String>, pub limit: u32 }
/// One row, for print.
#[derive(Clone, PartialEq, serde::Serialize)] #[serde(rename_all = "camelCase")]
pub struct ReadLine { pub id: i64, pub at: String, pub level: String, pub target: String, pub message: String, pub fields: serde_json::Value, pub spans: serde_json::Value, pub request_id: Option<String> }   // Debug: id and level
/// The rule of ruling 16 for the effective user `euid`: `db/` and the file are no link, of `euid`, and the file is a
/// regular file with no group or other bits.
pub fn check_file_as(data: &std::path::Path, euid: u32) -> Result<std::path::PathBuf, LogError>;
/// The newest `limit` rows that match, oldest first, and whether more rows match. `now_ms` is the time of `Since::Ago`.
pub fn read(file: &std::path::Path, query: &Query, now_ms: i64) -> Result<(Vec<ReadLine>, bool), LogError>;

// crates/ferrobase/src/logs_command.rs
#[derive(Debug, Clone, clap::Args)]
pub struct LogsArgs { pub data: PathBuf, pub level: Option<String>, pub since: Option<String>, pub grep: Option<String>, pub limit: u32, pub json: bool }
/// `ferrobase logs` (ruling 16).
pub fn run(args: &LogsArgs) -> crate::migrate::Outcome;
```

**Rules:**
- `open_unchanged` is the body of `open_for_listing` (fact F32) plus the two settings; `config_secrets.rs` calls it (its tests stay green, which shows the move kept the behaviour).
- `read`: `SELECT id, strftime('%Y-%m-%dT%H:%M:%S', at / 1000, 'unixepoch') || printf('.%03dZ', at % 1000), level, target, message, fields, spans, request_id FROM logs WHERE (CASE level WHEN 'error' THEN 1 WHEN 'warn' THEN 2 WHEN 'info' THEN 3 WHEN 'debug' THEN 4 ELSE 5 END) <= ?1 AND at >= ?2 AND (?3 IS NULL OR instr(message, ?3) > 0 OR instr(fields, ?3) > 0) ORDER BY id DESC LIMIT ?4` with `?4` = `limit + 1`; the result is reversed. `Since::Time` is read first with `SELECT CAST(unixepoch(?1, 'subsec') * 1000 AS INTEGER)`: NULL is `LogError::Query("--since is not a time: give 30s, 15m, 2h, 7d or an RFC 3339 time")`. No `since` is `i64::MIN`. `fields` and `spans` are parsed back to JSON (a text that does not parse is a JSON string of it).
- `run`: `--level` through `parse_level` (`off` is refused: "--level takes error, warn, info, debug or trace"); `--limit` 1 to 100 000 (clap `value_parser!(u32).range(1..=100_000)`, default 1 000); `check_file_as(data, nix::unistd::geteuid().as_raw())` (a missing `db/logs.sqlite` is `LogError::Missing`); `read`; text or JSON by ruling 16. The text of each line goes through `build_command::printable_lines`; a field value is its JSON text. Exit 0 with the lines (also none); exit 1 with `error: <message>` on stderr, and with `--json` `{"ok": false, "error": {"code": "logs_failed", "message": …}}` on stdout (the form of `config`). It never makes `<data>` or `db/`.
- `main.rs`: `Command::Logs(LogsArgs)` with the doc comment of the command (what it reads, the flags, the exit codes); `json()` is the args' `json`; `default_log_filter` is `"warn"`.

Test rules: no sleep, no poll with a deadline, no upper bound on time, no random input; a log database of a test is made by Task 2's `Delivery` with a `TestClock` in a 0700 data directory and stopped before the read; the CLI is the built binary (`env!("CARGO_BIN_EXE_ferrobase")`).

- [ ] **Step 1: Write the failing tests.** `crates/ferrobase-log/tests/read.rs` (a helper fills a data directory: the clock at `T = 1_765_000_000_000`; lines `a1` (info, at T), `a2` (warn, T + 60 s, field `title = "grep-me"`), `a3` (error, T + 120 s), `a4` (debug, T + 180 s); `stop`):
  - **R1 `filters_and_order`:** `min_level: Warn` gives `a2`, `a3` in this order; `grep: "grep-me"` gives `a2` (found in the fields); `grep: "a3"` gives `a3`; `since: Ago(90_000)` with `now_ms = T + 180_000` gives `a3`, `a4`; `since: Time("<RFC 3339 of T + 60 s>")` gives `a2`, `a3`, `a4`; `limit: 2` gives `a3`, `a4` and `more == true`; `limit: 4` gives all four and `more == false`. Each `at` is the RFC 3339 text with milliseconds.
  - **R2 `beside_a_live_writer`:** a `Delivery` that is not stopped, two lines, `flush`: `read` gives both; then one more line, `flush`, `read` again gives three. The directory `db/` lists the same names before and after each read.
  - **R3 `a_read_changes_nothing`:** after `stop` (no `-wal` file): the bytes of `logs.sqlite` and the list of `db/` are the same before and after `read`, and no `-wal` or `-shm` file was made.
  - **R4 `the_checks_of_the_file`:** `check_file_as(data, own euid)` is `Ok`; with `euid + 1` it is `Err(File)` that names the owner rule; mode 0640 is `Err(File)` ("the group or others can read or write it") and the mode stays 0640 (the reader fixes nothing); a link at `db/logs.sqlite` to a good log file is `Err(File)` with "link"; a missing file is `Err(Missing)`.
  - **R5 `since_forms`:** `Since::parse` of `30s`, `15m`, `2h`, `7d` gives `Ago(30 000)`, `Ago(900 000)`, `Ago(7 200 000)`, `Ago(604 800 000)`; `2026-12-13T10:00:00Z` gives `Time(..)`; `read` with `Time("junk")` is `Err(Query(..))`; `Since::parse("")` is an error; `Since::parse("10x")` is `Time("10x")`, and its read is `Err(Query(..))`.
  In `crates/ferrobase/tests/logs_cli.rs`:
  - **C1 `text_with_escapes`:** a line whose message is `"esc-\u{1b}[31m-marker\nsecond"` and a field `t = "x\u{7}y"`: `ferrobase logs --data <dir>` exits 0; stdout holds `esc-` and `marker` and no byte `0x1b` and no byte `0x07`, and the message is on one printed line.
  - **C2 `json_shape`:** `--json --limit 2` gives one object with `lines` (2 objects with the keys `id`, `at`, `level`, `target`, `message`, `fields`, `spans`, `requestId`) and `more: true`.
  - **C3 `no_log_database`:** a data directory with no `db/`: exit 1, stderr holds `no log database at` and the path, and `db/` does not exist after the command. A data directory that does not exist: exit 1, and it still does not exist.
  - **C4 `the_flags`:** `--level warn --grep grep-me --since 7d` gives exactly the line `a2` (the times of the helper are near now: the helper of this file uses the system clock); `--level off` exits 2 or 1 with the message of the rule; `--limit 0` exits 2.
  - **C5 `a_file_that_others_can_read`:** mode 0644 on `logs.sqlite`: exit 1, the message names the file, and no line of the file is printed (the marker of a line is not in stdout).

- [ ] **Step 2: Add the names; `read` gives `Ok((vec![], false))`, `run` exits 0 with no output**, run `cargo test -p ferrobase-log --features test-support --test read` and `cargo test -p ferrobase --features test-support --test logs_cli` — Expected: FAIL on the assertions.

- [ ] **Step 3: Implement** by the rules.

- [ ] **Step 4: Run** `cargo test -p ferrobase-log --features test-support`, `cargo test -p ferrobase-data --lib connection`, `cargo test -p ferrobase-auth --features test-support --test config_secrets` (the test file of `config_secrets.rs`; find it with `grep -l list_offline crates/ferrobase-auth/tests`), `cargo test -p ferrobase --features test-support --test logs_cli --test config_secret_cli --test config_cli` — Expected: PASS. Then the last commands.

- [ ] **Step 5: Commit** with the security checks in the body (R3, C3: a read makes and changes nothing; R4, C5: the checks of the file; C1: no terminal escape is printed raw; all SQL text static):

```bash
git add crates/ferrobase-log crates/ferrobase-data crates/ferrobase-auth crates/ferrobase
git commit -m "log: ferrobase logs reads the log database with no change"
```

### Task 4: Sentry: the conversion, the allow list and the client **[Security]**

**Files:**
- Create: `crates/ferrobase-log/src/sentry.rs`, `crates/ferrobase-log/tests/sentry.rs`
- Modify: `crates/ferrobase-log/src/lib.rs`, `crates/ferrobase-log/src/layer.rs` (`set_sentry`, the Sentry branch of `on_event`), `crates/ferrobase-log/src/test_support.rs` (`RecordingTransport`)

**Interfaces:**
- Consumes: Tasks 1 and 2; facts F4 to F11, F17, F19.
- Produces:

```rust
// crates/ferrobase-log/src/sentry.rs
/// The text field names whose values go to Sentry (ruling 8).
pub const SENTRY_TEXT_FIELDS: &[&str] = &["event", "code", "kind", "collection", "operation", "job", "job.id", "package", "context", "outcome", "reason", "route", "method", "limit", "build_id", "request_id", "user.id", "stack", "transport", "signal", "platform", "channel", "header"];
/// The value of a text field that is not on the list.
pub const REMOVED: &str = "[in the log database]";
/// `ferrobase@<CARGO_PKG_VERSION>`.
pub fn release() -> String;
/// What a client needs. `Debug` prints the environment and the rate, never the DSN.
#[derive(Clone)]
pub struct SentryConfig { pub dsn: zeroize::Zeroizing<String>, pub environment: String, pub sample_rate: f32, pub transport: std::sync::Arc<dyn sentry::TransportFactory> }
/// Why a DSN or a rate is refused (ruling 11). The text is fixed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum SentryError { #[error("not_a_dsn")] NotADsn, #[error("plain_http")] PlainHttp, #[error("sample_rate")] SampleRate }
/// One client with its own hub (ruling 7). `Debug` prints nothing of the DSN.
pub struct SentryClient { /* hub: Arc<sentry::Hub>, client: Arc<sentry::Client> */ }
impl SentryClient {
    pub fn new(config: SentryConfig) -> Result<SentryClient, SentryError>;
    /// Sends what waits, for at most 2 s, and ends the client. Blocking.
    pub fn close(&self);
}
/// The Sentry event of a line at `warn` or `error` (ruling 8).
pub fn event_of(line: &crate::line::Line) -> sentry::protocol::Event<'static>;
/// The breadcrumb of a line at `info`.
pub fn breadcrumb_of(line: &crate::line::Line) -> sentry::protocol::Breadcrumb;
/// `before_send`: the rules of ruling 8 again.
pub fn scrub_event(event: sentry::protocol::Event<'static>) -> Option<sentry::protocol::Event<'static>>;
/// `before_breadcrumb`.
pub fn scrub_breadcrumb(crumb: sentry::protocol::Breadcrumb) -> Option<sentry::protocol::Breadcrumb>;

// crates/ferrobase-log/src/layer.rs
impl Delivery {
    /// Binds `client` (or none), turns the filter's `sentry` on or off, and closes the old client. Blocking: never on
    /// an async worker.
    pub fn set_sentry(&self, client: Option<SentryClient>);
}

// crates/ferrobase-log/src/test_support.rs
/// A transport that keeps each envelope; `Arc<RecordingTransport>` is a `TransportFactory` (fact F7).
pub struct RecordingTransport { /* Mutex<Vec<Envelope>>, watch of the count */ }
impl RecordingTransport {
    pub fn new() -> std::sync::Arc<RecordingTransport>;
    pub fn envelopes(&self) -> Vec<sentry::Envelope>;
    /// The bytes of each envelope as `to_writer` writes them, for a search of a marker.
    pub fn bytes(&self) -> Vec<Vec<u8>>;
    /// Returns when at least `n` envelopes came.
    pub fn reach(&self, n: usize);
}
```

**Rules:**
- `SentryClient::new` by ruling 6: `config.dsn.parse::<sentry::types::Dsn>()` (else `NotADsn`); the scheme `https`, or `http` with a loopback host (a small `is_loopback_host` in this module: `localhost`, a literal in `127.0.0.0/8`, `::1` or `[::1]`; else `PlainHttp`); `sample_rate` finite and in `0.0..=1.0` (else `SampleRate`) before `ClientOptions::sample_rate` (it panics, fact F6). The `ClientOptions` struct is filled field by field with `..ClientOptions::default()` and never through `apply_defaults` or `sentry::init` (fact F4). No error and no log line holds `config.dsn`; the `Dsn` value is never formatted.
- `event_of`: `level` from the line's level; `logger` = target; `message` by ruling 8 (for `ferrobase::server_code`: `server code: ` and the text of the field `context`, cut at 256 bytes, or `server code` when there is none); `tags`: `request_id` when the line has one; `contexts`: `fields` (each field of the line by the allow list) and `spans` (for each span name, the innermost span's fields by the same list); `timestamp` from `at_ms`. `breadcrumb_of`: `category` = target, `level`, `message` (the same rule), `data` = the fields by the list. A text of an allowed name is cut at 256 bytes.
- `scrub_event` (also set as `before_send`): `request`, `user` = none; `extra`, `modules` cleared; `contexts` kept only for `fields`, `spans`, `os`, `rust`, and in `fields` and `spans` each text of a name that is not on the list is replaced by `REMOVED`; `tags` kept only for `request_id`; each breadcrumb through `scrub_breadcrumb`. Exceptions stay (a panic, ruling 13).
- The layer (ruling 7, 8, 18): when a client is bound and the thread's name is not `sentry-transport`: an event at `warn` or `error` → `hub.capture_event(event_of(&line))`; at `info` → `hub.add_breadcrumb(breadcrumb_of(&line))`. The line is made once for both parts. `set_sentry` takes the write lock, swaps, releases, then closes the old client outside the lock.

Test rules: no sleep, no poll with a deadline, no upper bound on time, no random input; the transport is a `RecordingTransport` (a wait is `reach(n)` in a thread joined with a `HANG_GUARD` channel wait); each test has its own `Delivery`, its own subscriber on one thread and its own markers; a rate is 0 or 1 only.

- [ ] **Step 1: Write the failing tests** `crates/ferrobase-log/tests/sentry.rs` (a helper `delivery_with(transport) -> (Delivery, DeliveryParts)` with `SentryConfig { dsn: "https://pubkey@o.example/1", environment: "test-env", sample_rate: 1.0, transport }` and `set_sentry(Some(..))`; no database):
  - **S1 `warn_is_an_event_and_info_a_breadcrumb`:** `info!(n = 1, "first-s1")`, `debug!("debug-s1")`, `warn!(request_id = "01S1", "second-s1")`: one envelope; its event has `level` warning, `logger` the target of the test, `message` `second-s1`, the tag `request_id` = `01S1`, `release` = `release()`, `environment` = `test-env`, and one breadcrumb `first-s1` with `data` `{"n": 1}`; no text `debug-s1` in the bytes.
  - **S2 `no_value_of_a_record_field`:** `warn!(target: "ferrobase::server_code", context = "notes.check", message = "msg-rec-7f2", extra = "{\"title\":\"rec-7f2\"}")`, then `error!(error = "rec-7f2 was bad", stack = "at server/x.ts:3:9", event = "route_failed", "route_failed: the route threw")`, then `error!(detail = %"rec-7f2", collection = "notes/notes", kind = "before", "a hook failed; its batch fails")`: three envelopes; no envelope's bytes hold `rec-7f2`; the first event's message is `server code: notes.check` and its `fields` context has `context` = `notes.check`, `message` = `[in the log database]`, `extra` = `[in the log database]`; the second has `stack` = `at server/x.ts:3:9`, `event` = `route_failed`, `error` = `[in the log database]`; the third has `collection` and `kind` and `detail` = `[in the log database]`. The twin: `lines_of` on the same three events gives lines that hold `rec-7f2` (the database keeps them).
  - **S3 `before_send_scrubs`:** an `Event` built by hand with `request` (a URL with `?t=tok-s3`), `user` (`email` `u@s3.example`), `extra` (`k` = `x-s3`), `modules`, a context `device`, a context `fields` with `title = "title-s3"` and `code = "c1"`, tags `request_id` and `email`: `scrub_event` leaves no `request`, no `user`, empty `extra` and `modules`, no context `device`, `fields` with `code` = `c1` and `title` = `[in the log database]`, and only the tag `request_id`.
  - **S4 `before_breadcrumb_scrubs`:** a breadcrumb with `data` `{"title": "t-s4", "count": 2, "event": "e"}`: `title` is `[in the log database]`, `count` 2, `event` `e`.
  - **S5 `the_rate`:** rate 0.0: a `warn` gives no envelope after `close()` (the twin is S1 at 1.0); rate 1.5 and NaN: `Err(SampleRate)`.
  - **S6 `the_rules_of_a_dsn`:** `https://k6@o.example/1` `Ok`; `http://k6@o.example/1` `Err(PlainHttp)`; `http://k6@127.0.0.1:9/1`, `http://k6@localhost:9/1` and `http://k6@[::1]:9/1` `Ok`; `junk-k6` `Err(NotADsn)`; `http://k6@127.0.0.1.example/1` `Err(PlainHttp)`. No `Display` or `Debug` of an error, and no `Debug` of the `SentryConfig` or of a `SentryClient`, holds `k6`.
  - **S7 `no_env_and_our_options`:** the `ClientOptions` that `SentryClient::new` uses (a `#[cfg(feature = "test-support")]` accessor `options_for_tests(&self) -> &sentry::ClientOptions`) have `send_default_pii == false`, `accept_invalid_certs == false`, `http_proxy` and `https_proxy` none, `default_integrations == false`, `max_breadcrumbs == 50`, and the integrations `contexts` and `process-stacktrace` by name.
  - **S8 `a_new_client_reaches_a_thread_that_logged_before`:** a thread A with the subscriber logs one `warn` (client 1 gets it: `reach(1)`); `set_sentry(Some(client 2))` from the test thread; the same thread A logs one more `warn`: transport 2 has 1 envelope, transport 1 still 1. `set_sentry(None)`: one more `warn` of thread A reaches neither.
  - **S9 `the_transport_thread_is_not_captured`:** a thread named `sentry-transport` (`std::thread::Builder::new().name(..)`) with the subscriber logs one `warn`: no envelope; the twin: a thread named `other` gives one.

- [ ] **Step 2: Add the names; `event_of` gives an empty event and the layer captures nothing**, run `cargo test -p ferrobase-log --features test-support --test sentry` — Expected: FAIL on the assertions (S6 may pass in part; it holds the rule).

- [ ] **Step 3: Implement** by the rules.

- [ ] **Step 4: Run** `cargo test -p ferrobase-log --features test-support` — Expected: PASS. Then the last commands.

- [ ] **Step 5: Commit** with the security checks in the body (S2, S3, S4: no value of a record field and no request data; S6, S7: the DSN rules, no DSN in a text, no env read and the certificate check on; S9: no loop):

```bash
git add crates/ferrobase-log
git commit -m "log: Sentry events with an allow list of fields and one hub for each client"
```

### Task 5: The Sentry transport, the test Sentry server and the panic hook **[Security]**

**Files:**
- Create: `crates/ferrobase-log/tests/sentry_server.rs`, `crates/ferrobase-log/tests/panic_hook.rs`
- Modify: `crates/ferrobase-log/src/sentry.rs` (`default_transport`, `install_panic_hook`), `crates/ferrobase-log/src/test_support.rs` (`SentryServer`), `crates/ferrobase-log/Cargo.toml` (`axum`, `tokio` for `test-support`)

**Interfaces:**
- Consumes: Task 4; facts F7 to F9, B3.
- Produces:

```rust
// crates/ferrobase-log/src/sentry.rs
/// The transport of `serve`: `sentry`'s reqwest transport (fact B3).
pub fn default_transport() -> std::sync::Arc<dyn sentry::TransportFactory>;
/// Installs the panic hook of ruling 13 once for the process; the hook reads the client of `delivery`.
pub fn install_panic_hook(delivery: &crate::layer::Delivery);

// crates/ferrobase-log/src/test_support.rs
/// An HTTP server on 127.0.0.1:0 that takes `POST /api/<project>/envelope/` and keeps each body (spec section 8: "a
/// test Sentry transport records each envelope"). It answers 200 `{}`.
pub struct SentryServer { /* runtime of its own, listener, Mutex<Vec<Vec<u8>>>, watch of the count, header seen */ }
impl SentryServer {
    pub fn start() -> SentryServer;
    /// `http://<key>@127.0.0.1:<port>/<project>`; `key` is the marker of the test.
    pub fn dsn(&self, key: &str) -> String;
    pub fn bodies(&self) -> Vec<Vec<u8>>;
    pub fn envelopes(&self) -> Vec<sentry::Envelope>;
    /// Returns when at least `n` bodies came.
    pub fn reach(&self, n: usize);
    /// True when each request had a header `X-Sentry-Auth`.
    pub fn each_had_auth(&self) -> bool;
}
```

**Rules:**
- `SentryServer` owns a tokio runtime with one worker thread (the model of the SMTP sink of 1e-3), so it works from a plain test and from a child-process test; its drop ends the runtime. The route is `axum` with a body limit of 1 MiB.
- `install_panic_hook`: a `std::sync::Once`; `std::panic::take_hook()` is the next hook; the new hook does: when `delivery`'s client lock gives `try_read` and a client is bound, `hub.capture_event(PanicIntegration::new().event_from_panic_info(info))` and `client.flush(Some(Duration::from_secs(2)))`; then the next hook. The hook holds a `Delivery` clone (an `Arc`).

Test rules: no sleep, no poll with a deadline, no upper bound on time, no random input; a wait is `SentryServer::reach` or `RecordingTransport::reach`, in a thread joined with a `HANG_GUARD` channel wait; `panic_hook.rs` has exactly one test (the hook is process-wide).

- [ ] **Step 1: Write the failing tests.** `crates/ferrobase-log/tests/sentry_server.rs`:
  - **G1 `the_reqwest_transport_reaches_the_server`:** a `SentryServer`; a client with `dsn("key-g1")`, `default_transport()`; one `warn` of a test subscriber; `reach(1)`: `envelopes()[0].event()` has the message of the test, and `each_had_auth()`.
  - **G2 `close_sends_what_waits`:** three `warn` lines, then `close()` at once: after `close()` returns, `bodies().len() == 3` (no `reach`: `close` flushed them).
  - **G3 `no_key_in_the_log_of_the_transport`:** inside `ferrobase_testlog::capture` around G1's work (with a key `key-g3`): no captured event holds `key-g3` (the transport logs nothing of its DSN at `info` and above).
  `crates/ferrobase-log/tests/panic_hook.rs`:
  - **G4 `a_panic_is_an_event_and_the_old_hook_runs`:** a hook that counts its calls is installed first (`std::panic::set_hook`); a `Delivery` with a `RecordingTransport` client; `install_panic_hook(&delivery)` two times (the second does nothing); `std::thread::spawn(|| panic!("panic-marker-g4")).join()` is `Err`; `reach(1)`: one envelope whose event has an exception of type `panic` whose value holds `panic-marker-g4`; the counting hook ran one time. Then `set_sentry(None)` and a second panic in a thread: no second envelope (after the join, `envelopes().len()` is still 1) and the counting hook ran two times.

- [ ] **Step 2: Add the names; `default_transport` gives a factory whose transport drops each envelope, the hook does nothing**, run `cargo test -p ferrobase-log --features test-support --test sentry_server --test panic_hook` — Expected: FAIL on the assertions.

- [ ] **Step 3: Implement** by the rules.

- [ ] **Step 4: Run** `cargo test -p ferrobase-log --features test-support` — Expected: PASS. Then the last commands.

- [ ] **Step 5: Commit** with the security checks in the body (G3: no key in a log line; G4: the panic hook chains and sends only with a client):

```bash
git add crates/ferrobase-log Cargo.lock
git commit -m "log: the Sentry transport, a test Sentry server and the panic hook"
```

## Stage B: the binary

### Task 6: The keys `log.*` **[Security]**

**Files:**
- Create: `crates/ferrobase/src/log_settings.rs`
- Modify: `crates/ferrobase/src/serve_settings.rs` (`registry_with`, `dev_registry`), `crates/ferrobase/src/config_command.rs` (`Defaults::log`, `default_of`), `crates/ferrobase/src/lib.rs` (`pub mod log_settings;`, `Settings::log`, `Settings::delivery`), `crates/ferrobase/src/main.rs` (the resolve for `serve`, the `Settings` literal), `crates/ferrobase/src/test_server.rs` (the `Settings` literal), `crates/ferrobase-config/src/file.rs` (a float as text, ruling 14), `crates/ferrobase-config/tests/file.rs`, `crates/ferrobase/tests/{serve_settings.rs,config_cli.rs,config_secret_cli.rs}`

**Interfaces:**
- Consumes: Task 1 (`parse_level`), Task 2 (`DatabaseConfig`, `Delivery`); facts F26 to F28, F31.
- Produces:

```rust
// crates/ferrobase/src/log_settings.rs
/// The settings of the log (ruling 15). `Debug` is derived: no field holds a secret.
#[derive(Debug, Clone, PartialEq)]
pub struct LogSettings {
    pub sqlite_level: tracing::level_filters::LevelFilter,
    pub keep_days: u32,
    pub sentry_environment: String,
    pub sentry_sample_rate: f32,
}
impl Default for LogSettings { /* INFO, 14, "production", 1.0 */ }
impl LogSettings {
    /// `log.sqliteLevel`, `log.keepDays`, `log.sentry.environment`, `log.sentry.sampleRate` (Place::Deployment) and
    /// `log.sentry.dsn` (Place::Secret).
    pub const KEYS: &'static [ferrobase_config::KeySpec];
    pub fn resolve(layers: &ferrobase_config::Layers, registry: &ferrobase_config::Registry) -> anyhow::Result<LogSettings>;
    /// The database part, or none for `off`.
    pub fn database(&self) -> Option<ferrobase_log::database::DatabaseConfig>;
}
// crates/ferrobase/src/lib.rs
pub struct Settings { /* …, */ pub log: log_settings::LogSettings, pub delivery: Option<ferrobase_log::layer::Delivery> }
```

**Rules:**
- Values by ruling 15; a refusal names the key and `Source::describe` and the rule (the form of `mail_settings.rs`, fact F26). `sampleRate`: the text parses as `f32`, is finite, and is in 0 to 1 ("must be a decimal from 0 to 1").
- `file.rs` (ruling 14): `toml::Value::Float(f) if f.is_finite() => FileValue::Text(f.to_string())`, else `wrong_type(path, &key, "a float that is not finite")`. In `crates/ferrobase-config/tests/file.rs`, `c10` keeps its three refused cases with the float case replaced by a date (`"{marker}" = 1979-05-27`, "a date"), and a new case `c12_a_float_is_read_as_its_text`: `ConfigFile::read` of `[probe]\nhost = 0.25\n` gives the key `probe.host` the text `0.25` (the reader keeps texts; the typed parse is the owner's, spec section 5.4), and of `[probe]\nhost = nan\n` is refused with "a float that is not finite" and the path.
- `registry_with` chains `LogSettings::KEYS`; `dev_registry` ignores their env names; `serve` (`main.rs`) and `config show` resolve them; `Settings` gets `log` (default in `dev`, `test-server` and the literals of fact F31) and `delivery: None` (Task 7 sets it for `serve`). `config_command.rs` `default_of`: `log.sqliteLevel` → `"info"`, `log.keepDays` → 14, `log.sentry.environment` → `"production"`, `log.sentry.sampleRate` → `1.0`.

Test rules: no sleep, no poll with a deadline, no upper bound on time, no random input.

- [ ] **Step 1: Write the failing tests.** In `crates/ferrobase/tests/serve_settings.rs`:

```rust
#[test]
fn s11_the_keys_of_the_log() {
    let dir = tempfile::tempdir().unwrap();
    let start = config(dir.path(), "[log]\nsqliteLevel = \"debug\"\nkeepDays = 30\n[log.sentry]\nenvironment = \"staging-2\"\nsampleRate = 0.25\n");
    let registry = serve_settings::registry().unwrap();
    let layers = serve_settings::layers(dir.path(), None, None, &start).unwrap();
    layers.check(&registry).unwrap();
    let log = ferrobase::log_settings::LogSettings::resolve(&layers, &registry).unwrap();
    assert_eq!(log.sqlite_level, tracing::level_filters::LevelFilter::DEBUG);
    assert_eq!((log.keep_days, log.sentry_environment.as_str(), log.sentry_sample_rate), (30, "staging-2", 0.25));
    let defaults = ferrobase::log_settings::LogSettings::resolve(&ferrobase_config::Layers::default(), &registry).unwrap();
    assert_eq!(defaults, ferrobase::log_settings::LogSettings::default());
    assert!(defaults.database().is_some());
}
```

  and **s12 `log_refusals`**: each of these files stops `resolve` with a message that holds the key and `ferrobase.toml`: `sqliteLevel = "verbose"`, `sqliteLevel = "INFO"`, `keepDays = 0`, `keepDays = 3651`, `[log.sentry] sampleRate = 1.5`, `sampleRate = "x"`, `sampleRate = -0.1`, `environment = "a b"`, an environment of 65 characters. `sqliteLevel = "off"` resolves and `database()` is `None`. A file with `[log.sentry] dsn = "https://mk-dsn-12@o.example/1"` stops `serve_settings::check` with the 1c refusal (it names `log.sentry.dsn`, `FERROBASE_LOG_SENTRY_DSN` and `ferrobase config secret set`) and its message does not hold `mk-dsn-12`. `dev_registry()` with the env `FERROBASE_LOG_SQLITE_LEVEL` passes `check`.
  Change `s3_the_registry_holds_each_flag_of_serve_once` to `keys.len() == 44 + 26 + 8 + 9 + 5 + 11 + 5`, with `assert_eq!(keys.iter().filter(|key| key.starts_with("log.")).count(), 5)`, and `registry.secret_keys()` is `vec!["log.sentry.dsn", "mail.smtp.password"]` (its message: "the shipped registry has the secret keys of the log and of mail").
  In `crates/ferrobase/tests/config_cli.rs`: `x1` counts 106 lines with ` = ` (102 and the four keys of the log that are not secret) and holds the line `log.sentry.dsn: not set` and `log.sqliteLevel = "info"  # the default`; a new **x6 `the_dsn_is_named_never_shown`**: `show` with the env `FERROBASE_LOG_SENTRY_DSN=https://mk-x6@o.example/1` prints `log.sentry.dsn: secret  # FERROBASE_LOG_SENTRY_DSN of the process environment`, and stdout and stderr hold no `mk-x6`.
  In `crates/ferrobase/tests/config_secret_cli.rs`, **X8 `the_shipped_binary_stores_the_dsn`**: `ferrobase config secret set log.sentry.dsn --value-stdin --public-url <URL> --json` with the value `https://mk-x8@o.example/1` on a new 0700 data directory exits 0; `list` shows the key with the source `database`; no output holds `mk-x8`; no file of `db/` holds `mk-x8` (the read of fact F34).
  In `crates/ferrobase-config/tests/file.rs`: the change of `c10` and the new `c12` of the rules.

- [ ] **Step 2: Add `LogSettings` with `KEYS` empty and `resolve` that gives the default**, run `cargo test -p ferrobase --features test-support --test serve_settings --test config_cli --test config_secret_cli` and `cargo test -p ferrobase-config --features test-support --test file` — Expected: FAIL on the assertions.

- [ ] **Step 3: Implement** by the rules.

- [ ] **Step 4: Run** `cargo test -p ferrobase --features test-support --test serve_settings --test config_cli --test config_secret_cli --test serve --test dev_backend`, `cargo test -p ferrobase-config --features test-support` — Expected: PASS. Then the last commands.

- [ ] **Step 5: Commit** with the security checks in the body (s12: a DSN in the file is refused with no value; x6 and X8: the DSN is never shown and never stored in clear):

```bash
git add crates/ferrobase crates/ferrobase-config
git commit -m "ferrobase: the keys of the log"
```

### Task 7: The subscriber of the binary with the delivery layer

**Files:**
- Modify: `crates/ferrobase/src/main.rs` (`init_tracing`, `run`, the `Serve` arm), `crates/ferrobase/src/lib.rs` (nothing more than Task 6 when the `Settings` field is there; a doc line on `Settings::delivery`)

**Interfaces:**
- Consumes: Tasks 2 and 6; facts F12 to F14, B4.
- Produces:

```rust
// crates/ferrobase/src/main.rs (private)
/// The subscriber of `format` with the stderr filter `filter` and, when given, the delivery layer under it (ruling 9).
/// `writer` is stderr in `main` and a buffer in the tests.
fn subscriber_of<W>(filter: tracing_subscriber::EnvFilter, format: ferrobase::LogFormat, writer: W, delivery: Option<ferrobase_log::layer::DeliveryParts>) -> Box<dyn tracing::Subscriber + Send + Sync>
where W: for<'w> tracing_subscriber::fmt::MakeWriter<'w> + Send + Sync + 'static;
/// `init_tracing` makes the delivery for `serve` and gives it back for the settings.
fn init_tracing(default: &str, format: ferrobase::LogFormat, deliver: bool) -> Option<ferrobase_log::layer::Delivery>;
```

**Rules:**
- `subscriber_of`: `tracing_subscriber::registry()`, then the delivery parts (when given) as the first layer, then the stderr layer with the filter `capped(filter)` as a PER-LAYER filter in both formats (text: `fmt::layer().with_writer(writer).log_internal_errors(false).with_ansi(..).fmt_fields(LogFields).with_span_events(FmtSpan::CLOSE).with_filter(capped)`; JSON: as today, `with_filter(capped.or(filter_fn(is_span)))`). The ANSI choice stays `std::io::stderr().is_terminal()` in `main` and `false` in tests (a parameter of the helper, if needed).
- `init_tracing(default, format, deliver)`: when `deliver`, `Delivery::new(Arc::new(ferrobase_data::SystemClock))`; the subscriber of `subscriber_of`; `SubscriberInitExt::init` on the box (a `Box<dyn Subscriber + Send + Sync>` is a subscriber and turns into a `Dispatch`) installs it and the `log` bridge, as today (fact F12). `main` calls it with `deliver = matches!(cli.command, Command::Serve { .. })`, and `run` gets the delivery; the `Serve` arm puts it in `Settings::delivery`. No other command gets one.
- No behaviour of `serve` changes yet: the filter of the delivery stays OFF until Task 8 opens the database.

Test rules: no sleep, no poll with a deadline, no upper bound on time, no random input; each test builds its own subscriber with `subscriber_of` and a buffer, and runs on one thread with `tracing::subscriber::with_default` after `ferrobase_testlog::keep_call_sites_open()` (add `ferrobase-testlog` as a dev-dependency if the unit tests of `main.rs` cannot see it; it is one already, fact F20).

- [ ] **Step 1: Write the failing tests** in the `tests` module of `main.rs`:
  - **M1 `the_stderr_text_is_the_same`:** the bytes that the old text subscriber (built in the test exactly as `init_tracing` builds it today, with the GLOBAL filter `capped(EnvFilter::new("info"))`) writes for a fixed sequence (an `info` event with `n = 1` inside an `info_span!("ferrobase.job", job = "j")` that records `outcome = "ok"` before it closes, a `debug` event, a `warn` event with `message = "q\"x"` of the target `ferrobase::server_code`) equal the bytes that `subscriber_of(EnvFilter::new("info"), Text, buffer, Some(parts))` writes for the same sequence with the delivery OFF. The span timing field: the test sets `with_span_events` the same and compares the lines with the `time.busy` and `time.idle` values replaced by `X` (they hold elapsed times).
  - **M2 `json_keeps_its_spans`:** with `Json` and `RUST_LOG`-like filter `warn`: a `warn` event inside a `debug_span!(target: "ferrobase.x", "ferrobase.route", route = "/r")` gives one JSON object whose `spans` list holds `ferrobase.route` (as today, fact F12).
  - **M3 `the_delivery_sees_its_own_level`:** `subscriber_of(EnvFilter::new("info"), Text, buffer, Some(parts))`; `delivery.open_database(data, DatabaseConfig { level: DEBUG, keep_days: 14 })` in a 0700 directory; a `debug` event with the marker `dbg-m3` and an `info` event `inf-m3`; `delivery.flush()`: the log database holds both, and the buffer (stderr) holds `inf-m3` and not `dbg-m3`. The twin: the reverse, `EnvFilter::new("debug")` with `DatabaseConfig { level: WARN, .. }`: the buffer holds both, the database neither.
  - **M4 `rustls_debug_reaches_no_output`:** `EnvFilter::new("debug")` and the database at `TRACE`: a `rustls` debug record (`tracing::debug!(target: "rustls::client::hs", "host-m4")`) is in neither the buffer nor the database; the `info` record of the same target is in both.
  - `rustls_is_held_at_info` stays as it is and passes.

- [ ] **Step 2: Add `subscriber_of` that builds today's subscriber and ignores the delivery**, run `cargo test -p ferrobase --features test-support --bin ferrobase` — Expected: FAIL on M3 (and M1 passes: it holds the rule).

- [ ] **Step 3: Implement** by the rules.

- [ ] **Step 4: Run** `cargo test -p ferrobase --features test-support --bin ferrobase`, `cargo test -p ferrobase --features test-support --test text_log --test test_log_dispatch --test reload --test settings --test stack_traces --test serve --test mail_serve --test mail_smtp` — Expected: PASS. Then the last commands.

- [ ] **Step 5: Commit:**

```bash
git add crates/ferrobase
git commit -m "ferrobase: the delivery layer joins the subscriber of serve, off until the start"
```

### Task 8: Log delivery in `serve` **[Security]**

**Files:**
- Create: `crates/ferrobase/src/log_service.rs`, `crates/ferrobase/tests/log_serve.rs`
- Modify: `crates/ferrobase/src/lib.rs` (`pub mod log_service;`; `start`: the open of the database, Sentry, the panic hook; `Started::log`; `serve_until`: the stop)

**Interfaces:**
- Consumes: Tasks 2 to 7; facts F19, F23 to F25, F29, F30.
- Produces:

```rust
// crates/ferrobase/src/log_service.rs
/// The secret key of the DSN.
pub const DSN_KEY: &str = "log.sentry.dsn";
/// The watch of the DSN (ruling 12); its drop ends the task.
pub struct SentryWatch { /* tokio::task::JoinHandle<()> */ }
/// Reads the DSN once (synchronously: the start holds the lock), binds a client or none, and starts the watch.
pub fn start_sentry(delivery: &ferrobase_log::layer::Delivery, auth: &std::sync::Arc<ferrobase_auth::Auth>, settings: &crate::log_settings::LogSettings) -> SentryWatch;
```

**Rules:**
- In `start` (fact F30), right after `auth_start` and before `App::load`: when `settings.delivery` is some and `settings.log.database()` is some, `delivery.open_database(data, config)` synchronously; its error stops the start (`LogError`'s text). Then one `info` line `log_database_open` with the level. Then `ferrobase_log::sentry::install_panic_hook(delivery)`. The lines before the open (`data directory locked`, `master key loaded`) are on stderr only (spec section 8).
- After `mail_service::warn_at_start`: `log_service::start_sentry(...)`; `Started` gets `log: Option<(Delivery, SentryWatch)>`.
- In `serve_until`, after the line `listening` and before `ready(&line)`: `delivery.flush()` in `spawn_blocking`, awaited. So each line of the start is in the log database when the ready line comes (one batch; test V8).
- `start_sentry`: `Secrets::get(&auth, DSN_KEY)`: none → no client; a value → `SentryClient::new(SentryConfig { dsn, environment, sample_rate, transport: default_transport() })`; `Err(e)` → `warn` `sentry_dsn_refused` with `reason = %e` (the fixed name of `SentryError`) and no client; a failed read → `warn` `sentry_dsn_unread` and no client. `set_sentry` (blocking: the start is synchronous here). The watch task: `changes.changed().await`; then `spawn_blocking` (holding a `Weak<Auth>` and the delivery) runs the read, the compare of SHA-256 (ruling 12) and `set_sentry`, and logs `sentry_client_changed` with `on`. The task ends when `changed()` fails or at the drop of `SentryWatch`.
- The stop in `serve_until` (fact F30): after `database.close()`, `drop` of the watch, then `tokio::task::spawn_blocking(move || delivery.stop())` awaited; the `_lock` is still held. On each other exit of the function (an error after the start) the watch is dropped and the delivery stops in the same way (a guard whose drop does `stop` on a plain thread: the drop of a guard cannot await).

Test rules: no sleep, no poll with a deadline, no upper bound on time, no random input; a child process is waited for on its ready line, a stderr line (read through a channel, the form of fact F23) and its exit, with `HANG_GUARD` on the failure path; the `SentryServer` holds its port while the child uses it; each data directory is a 0700 tempdir; the files of a stopped server are read after `wait_guarded`.

- [ ] **Step 1: Write the failing tests** `crates/ferrobase/tests/log_serve.rs` (read `crates/ferrobase/tests/mail_serve.rs` for `start_with_stderr`, `a_route_sends_a_mail` and the form of a route of the app; a helper `log_route(app)` writes `server/log_route.ts` with three public routes and imports it: `POST /log/info` → `log.info('t.info', 'info-marker-v')`; `POST /log/warn` → `log.warn('t.warn', 'warn-marker-v')`; `POST /log/record` → it makes a user and a note with the title `rec-marker-v8` with `ctx.admin.db.create` (fact F23), reads the note back with `ctx.admin.db.get`, calls `log.warn('notes.check', 'checked a note', { title: note.title })` and then `throw new Error(note.title)`; a helper `rows(data)` reads `logs` with `ferrobase_log::read::read`):
  - **V1 `early_lines_go_to_stderr_only`:** `serve` with the defaults; the ready line; `POST /log/info`; stop: stderr holds `data directory locked` and `listening`; the log database holds a row with `listening` and a row with `info-marker-v`, and no row with `data directory locked`.
  - **V2 `the_level_of_the_file`:** `FERROBASE_LOG_SQLITE_LEVEL=warn`: after `/log/info` and `/log/warn` and the stop, the database holds `warn-marker-v` and not `info-marker-v`. `FERROBASE_LOG_SQLITE_LEVEL=off`: `<data>/db/logs.sqlite` does not exist after the stop (and `<data>/db/data.sqlite` does).
  - **V3 `no_record_value_in_an_envelope`:** a `SentryServer`; `FERROBASE_LOG_SENTRY_DSN=<dsn("key-v3")>`; `POST /log/record` answers 500; `reach(2)` (the `warn` of server code and the `route_failed` error); stop. No body of the server holds `rec-marker-v8`; one event has the message `server code: notes.check` and the other `route_failed: the route threw` with `error` = `[in the log database]` and a `stack` that names `server/log_route.ts`. The twin: the log database holds `rec-marker-v8` (in the `extra` field of the warn row and in the `error` field of the `route_failed` row). Stderr holds no `key-v3`.
  - **V4 `a_new_dsn_through_the_socket`:** two `SentryServer`s A and B; `serve` with no DSN; `ferrobase config secret set log.sentry.dsn --value-stdin --data <data> --json` with `dsn("key-a")` (through the control socket); the stderr line `sentry_client_changed` with `on=true`; `POST /log/warn`; `A.reach(1)`. The same with `dsn("key-b")`: the line, `POST /log/warn`, `B.reach(1)`, and A still has 1 body after the stop. `ferrobase config secret remove log.sentry.dsn`: the line with `on=false`; `POST /log/warn`; after the stop, A has 1 and B has 1 body.
  - **V5 `a_panic_reaches_sentry`:** a `SentryServer`; `serve --test-kill-writer` (fact F24) with the DSN; after the ready line, one line on stdin; the process exits with a failure status; the server has an envelope whose event has an exception of type `panic` (the writer's panic).
  - **V6 `no_secret_on_disk_or_in_the_log`:** after V4's steps in a new data directory with the DSN `dsn("key-v6")` set through the socket, and the stop: no file of `<data>/db/` holds `key-v6` (fact F34: `data.sqlite` holds the sealed value only), stderr holds no `key-v6`, and the database's rows do not hold the setup token that stderr shows (the line of `setup_token_line`, fact F19: the test reads the token from stderr and searches the rows for it).
  - **V7 `a_refused_dsn_does_not_stop_the_server`:** `FERROBASE_LOG_SENTRY_DSN=http://key-v7@a.example/1`: the server is ready; stderr holds `sentry_dsn_refused` and `plain_http` and no `key-v7`.
  - **V8 `logs_beside_a_running_server`:** `serve`; after the ready line and while the server runs, `ferrobase logs --data <data> --grep listening` exits 0 and prints the line `listening` (the start flushes the delivery before the ready line, by the rules). The names of `db/` are the same before and after the run of `logs`. The twin: `--grep no-such-marker-v8` exits 0 and prints no line.

- [ ] **Step 2: Add `log_service.rs` whose `start_sentry` binds nothing, and do not open the database yet**, run `cargo test -p ferrobase --features test-support --test log_serve` — Expected: FAIL on the assertions.

- [ ] **Step 3: Implement** by the rules.

- [ ] **Step 4: Run** `cargo test -p ferrobase --features test-support --test log_serve --test serve --test dev_backend --test auth_cli --test config_secret_cli --test mail_serve --test mail_smtp --test files_serve --test stack_traces --test logs_cli` and `cargo test -p ferrobase-log --features test-support` — Expected: PASS. Then the last commands.

- [ ] **Step 5: Commit** with the security checks in the body (V3: no record value in an envelope; V4: a new DSN has effect at once and a removed one sends nothing; V6: no DSN on disk or in a log, no setup token in the database; V7: a plain DSN to another host is refused; V5: a panic is reported):

```bash
git add crates/ferrobase
git commit -m "ferrobase: serve keeps its log in logs.sqlite and sends warnings and panics to Sentry"
```

## Stage C: the end

### Task 9: The documents and the full suites

**Files:**
- Modify: `README.md` (a section "Logs": the log database and its keys with an example `ferrobase.toml`, `ferrobase config secret set log.sentry.dsn`, what Sentry gets and the text `[in the log database]`, the rule of a plain DSN, `ferrobase logs` with its flags and an example, the order of the start (early lines on stderr only), the drop count, the trim, and that `dev` has no log database), `crates/ferrobase/tests/readme.rs` (`the_readme_has_a_logs_section`: the section exists, names each key of `LogSettings::KEYS` in a row, and names `ferrobase logs`, `--grep` and `[in the log database]`), `docs/specs/2026-12-12-services-1e-design.md` (status: 1e-4 built and its plan and facts; a section "8.1 Changes made during the build" that lists, one line each, the rulings of this plan that changed or settled the text of section 8 and of section 14: rulings 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 14, 15, 16, 17 and the `sentry` features with no `tracing`; and "the build changed these points" lines that the implementers of Tasks 1 to 8 report), `docs/specs/2026-11-30-ferrobase-design.md` (the 1e row of section 12 says "1e-1, 1e-2, 1e-3 and 1e-4 built" and names this plan; lines 307 and 532 point to spec section 8), `.github/workflows/ci.yml` (the feature list of the clippy and test steps gets `ferrobase-log/test-support` when the file lists the features of each crate)

**Interfaces:**
- Consumes: each task.
- Produces: no new name.

Test rules: no sleep, no poll with a deadline, no upper bound on time, no random input; `HANG_GUARD` only on a failure path.

- [ ] **Step 1: Write the failing README test** in `readme.rs`, run `cargo test -p ferrobase --test readme` — Expected: FAIL on the assertion. Write the README section and the spec changes. Run again — Expected: PASS.

- [ ] **Step 2: The full suites, one time (the controller, on the Linux machine).** `cargo test --workspace` and `cargo test --workspace --features ferrobase-js/test-support,ferrobase/test-support,ferrobase-auth/test-support,ferrobase-config/test-support,ferrobase-mail/test-support,ferrobase-log/test-support`, `pnpm --dir client test`, `pnpm --dir client typecheck`, then the three clippy commands and `cargo fmt --all --check` of the Global Constraints. Each must pass. A failure is fixed at its root cause (Global Constraints).

- [ ] **Step 3: Commit:**

```bash
git add README.md crates docs .github
git commit -m "docs: the log delivery of part 1e-4"
```

## After the last task

Report to the owner: what is proved (the tests of each task), the five items of "For the owner", and what is not proved: a send to the real Sentry service over HTTPS (the tests use a plain HTTP server on a loopback address), a disk that is full while the writer writes (a failed batch counts its lines as dropped; no test fills a disk), the delivery of a panic whose flush takes longer than 2 s, the lines of a process that is killed (SIGKILL) before the writer wrote them (at most one queue of 10 000 lines is lost), and the sample rates between 0 and 1 (random by nature; only 0 and 1 are tested).

## Self-review record

- Spec coverage (section 8): the second SQLite file `<data>/db/logs.sqlite` with its own writer thread, not the main database (Task 2; ruling 2, 3), the table and its columns (Task 2: D2), the layer at or above `log.sqliteLevel` default `info` (Tasks 2, 6, 8: D1, V2), the bounded channel of 10 000 lines that drops and counts with one `warn` a minute (Task 2: D3), batches (Task 2), the trim by `log.keepDays` default 14 (Task 2: D4), `ferrobase logs [--level] [--since] [--grep] [--json]` with a read-only connection while the server runs (Tasks 3, 8: R1 to R5, C1 to C5, V8), `sentry` with `warn` and above as events and `info` as breadcrumbs (Task 4: S1), the keys `log.sentry.dsn` (secret), `log.sentry.environment`, `log.sentry.sampleRate` default 1.0 (Task 6), the release is the binary's version (Task 4: S1), `send_default_pii` off and `before_send` that removes the request data and keeps only the fields of events (Task 4: S3, S7; ruling 8), the panic integration (Tasks 5, 8: G4, V5), the stderr layer first and the other layers through a `reload` handle after the settings and the secrets (Tasks 7, 8: M1, M3, V1), a new DSN through `secret set` makes a new client (Tasks 4, 8: S8, V4); the tests of section 8: the levels (D1), the full channel (D3), the test transport and no record value in an envelope (S2, V3), the trim (D4). Section 14: `sentry` =0.49.6 with the features of ruling 6 (no `tracing`, see "For the owner" item 2). Section 5.5: a service that holds a client watches `changes()` (Task 8, ruling 12).
- Names: the table "Names that the tasks share" was checked against each Interfaces block: `Delivery::new(Arc<dyn Clock>) -> (Delivery, DeliveryParts)`, `open_database(&Path, DatabaseConfig)`, `set_sentry(Option<SentryClient>)`, `SentryClient::new(SentryConfig)`, `read(&Path, &Query, i64)`, `check_file_as(&Path, u32)`, `LogSettings::database() -> Option<DatabaseConfig>`, `start_sentry(&Delivery, &Arc<Auth>, &LogSettings) -> SentryWatch`.
- The Review Focus lines each have a test: D3; S2/V3; S8/V4; R4/C1/C5; D3/D10/S9.
