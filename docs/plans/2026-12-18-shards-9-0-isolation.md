# Shards, part 9-0: No Process-Wide Org State Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Make the rule "no state, cache or lock is shared between orgs" true in the code on `main` and keep it true: remove each process-wide value that holds org state, put each one that is process-wide by nature on a checked list with its reason, add a test that fails on a new one, and prove with two apps in one process that one app does not see the data, the jobs, the sync traffic or the runtimes of the other.

**Architecture:** The master spec gives sub-project 9 one row (`docs/specs/2026-11-30-ferrobase-design.md:592`) and one rule (`:594`: "until sub-project 9 is built, new code adds no process-wide state"). There is no shard spec. This plan builds only what that text settles: an org object needs all org state on the app object, and "tests prove it". It does not build an org object, host routing, a shard mode, or limits across orgs: parts 9-1, 9-2 and 9-3 build those, from the owner's answers of 2026-12-18. The work is: a source scan test with an allowlist (`crates/ferrobase/tests/process_state.rs`); the engine counts of `ferrobase-js` (`ABANDONED`, `KEPT`, `FULL_LOGGED`, the `Notify` of `kept_runtimes_full`) move into a value `EngineCounts` that one start of `serve` owns; the request-id counters move into the services that use them; a two-app test runs two `serve_until` in one process.

**Tech Stack:** Rust (edition 2024, toolchain 1.100.1), tokio, the existing test helpers of `crates/ferrobase/tests/serve.rs`. No new crate and no new dependency.

**Spec:** `docs/specs/2026-11-30-ferrobase-design.md` section 2 (line 68: "Each org of a shard has its own data directory, databases, settings, JS packages, runtime pools, caches, sync state, job queues and locks. One org never sees the data, memory or state of another org") and section 12 (row 9 at line 592; the owner rule of 2026-12-15 at line 594).

## Rulings of this plan

Format: `Ruling: <what> — <why> — <cost if wrong>`.

1. Ruling: this plan is part 9-0, the groundwork of sub-project 9; the shard itself is planned in parts 9-1, 9-2 and 9-3 (see "Owner answers") — the groundwork is needed by each of them and has no open question — a later part can find that a value kept here as "process-wide by nature" must move too (a small change).
2. Ruling: work in a new worktree `/Users/nas/code/ferrobase-9-0` on the branch `shards-9-0`, made from the current `origin/main` (facts read at `7330ab6b`) — one PR for each plan — a moved fact is found by the implementer.
3. Ruling: the scan is a Rust integration test over the source text of `crates/*/src/**/*.rs`, with an allowlist in the test file (path, item name, reason, class `nature` or `test-only`), not a shell script — a Rust test runs in the normal CI parts with no new step, and it fails first on an assertion as each task must — a text scan can miss a static made by a macro of a dependency (the scan reads our source only).
4. Ruling: the scan finds, outside comments and string literals: an item `static` or `static mut` (any visibility), `thread_local!`, `OnceLock`/`LazyLock`/`OnceCell` in a `static`, `std::panic::set_hook`, `set_global_default`, `.init()` on a `tracing` subscriber builder, `umask(`, `std::env::set_var`/`remove_var`. A `static` whose type is a shared reference to immutable data with no interior mutability (`&[T]`, `&str`, `include_bytes!`) is listed as `nature` too, so a later change of its type is seen — the owner rule names "a `static`, a global cache, a process-wide lock" — a const-like table must be listed by hand once.
5. Ruling: process-wide by nature, kept and listed with the reason: the common-password list and its `LazyLock`s (`ferrobase-auth/src/password.rs:61,67,74`: immutable data), `REFUSED_RANGES` (`ferrobase-js/src/egress.rs:99`: immutable), `ROUTES` and `WRAPPED` (const-like tables), `COUNTER` of `ferrobase-build/src/output.rs:554` (names temp directories of a build; holds no org data), the panic hook of `ferrobase-react-compiler/src/guard.rs` (a build tool), the authorizer stack, the log re-entrancy flags and the migrate parser connection (thread locals with no org data: `authorizer.rs:33-39`, `ferrobase-log/src/layer.rs:30-35`, `ferrobase-migrate/src/sql.rs:79-82`), `EARLY_HANGUPS` (signals are per process), the `umask` of `secure_data_dir_as` (per process), and `HELD_ROOTS` (`ferrobase-backup/src/target.rs:277`: it excludes this process from a backup root because an `fcntl` record lock is per process; two orgs that name one root must exclude each other, so it is process-wide on purpose) — each holds no org data or guards a resource of the process — 9-1 keeps both (the shard binds its sockets before any org opens, as tinycld's shard does).
6. Ruling: the engine counts move into `ferrobase_js::EngineCounts` (`abandoned`, `kept`, the logged-once flag, the `Notify`), one value for each start of `serve`, shared by the pool of each generation and by the seed pools of that start; `MAX_KEPT_RUNTIMES` (8) becomes the bound of one `EngineCounts`; `kept_runtimes_full` becomes `EngineCounts::full()`; `serve_with` makes the value and gives it to `Serve` and to `Ends::kept` — the counts are org state (fact S1-S4: one org's engine defect would stop each org of a shard); one value for each start keeps the behavior of one org the same as now — a leaked runtime holds memory of the process, so 9-1 adds a shard ceiling above the per-org bound.
7. Ruling: the request-id counters move into their services: `NEXT_REQUEST` of `files_http.rs:66` into `FileService`, `NEXT_REQUEST` of `routes_http.rs:403` into `RouteService`; the fallback counters of `ferrobase-sync/src/server.rs:2128` (`request_id`) and `ferrobase-data/src/jobs.rs:369` (`new_job_id`) into the `Hub` and the `Database` — the owner rule; two orgs must not share a counter, even a harmless one, or the scan needs exceptions with no reason of nature — none.
8. Ruling: the panic hook of `ferrobase-log` (`sentry.rs:174-190`, fact S13) and the one global `tracing` subscriber with its one `Delivery` (fact S21) are org-shaped and are NOT changed here; they go on the allowlist with the class `open` and the note "plan 9-1, Task 4"; the two-app test does not assert log isolation — plan 9-1 gives each org its own log sink and Sentry hub — until 9-1, the logs of two in-process apps mix (only tests run two apps in one process today).
9. Ruling: the two-app test starts two `serve_until` in one test process (two temp data directories, port 0, the fixture app of `serve.rs`) and proves, in each direction: a row that A writes is not in B's snapshot; a `kv` value that A's server code sets is not seen by B's; a job that A enqueues runs in A's pool only (B's job table stays empty); a socket of B gets no frame of A's commit; the pool ids of A and B differ and each JS call reports the id of its own pool; a kept runtime counted in A's `EngineCounts` does not wake B's `Ends::kept` — the master spec: "One org never sees the data, memory or state of another org", "tests prove it" — log isolation is not covered (ruling 8).

### Owner answers (2026-12-18)

The owner answered the twelve questions of the first version of this plan: "we want the same behaviour" as tinycld hosting. The answers are the rulings of the next parts of sub-project 9: `docs/plans/2026-12-18-shards-9-1-shard-mode.md` (the passive shard in the `ferrobase` binary), `docs/plans/2026-12-18-shards-9-2-router.md` (the router: the org list, placement, open, close, park, the HTTP front) and `docs/plans/2026-12-18-shards-9-3-router-tls-mail-moves.md` (TLS and ACME, mail routing, moves and upgrades). In short: the shard is passive (no org list, no host routing, no TLS, no idle timers); a router outside the core opens, closes, parks and moves orgs over a private socket, routes each connection and names its org with a trusted header or a mail preamble; each org has its own small JS pool, its own logs and its own Sentry hub; "shard" means many orgs in one process. This plan (9-0) does not change with the answers: it is the groundwork of each of the next parts.

## Global Constraints

- Work in `/Users/nas/code/ferrobase-9-0` on the branch `shards-9-0` (ruling 2). Use absolute paths. Never write in `/Users/nas/code/tinycld`, `/Users/nas/code/ferrobase` or another worktree. Start no container.
- Edit files only with the Edit and Write tools, or `cargo fmt` (no `sed -i`, no `perl`, no `python`, no shell redirection into a file).
- Each Cargo command has the environment of the project: `CARGO_HOME=$HOME/code/vendor/cargo CARGO_PROFILE_DEV_DEBUG=line-tables-only CARGO_PROFILE_TEST_DEBUG=line-tables-only cargo …`. Do not set `RUSTFLAGS`. No task uses the network and no task adds a crate.
- **Test first, with the red on an assertion.** The expected failure is an assertion that fails, not a compile error. `todo!()` is not permitted. Each check is mutation-checked: the implementer removes it, sees its test fail on the assertion, and puts it back (the commit body names each one).
- **Test rules.** No test sleeps. No test polls with a deadline. No test asserts an upper bound on elapsed time. The one permitted time bound is `HANG_GUARD` (60 s, `crates/ferrobase-sync/src/test_support.rs:189`, on a failure path only). A test waits on an event. No fixed port. No random test input. No test sets an env variable of its own process. Temp directories are `tempfile::tempdir()` with mode 0700 set by the test.
- A check that passes because a step did not run is a failed check. A test that reads a list asserts that it is not empty. A test of "X is refused" has a twin that sees X pass.
- A failing check is fixed at its root cause. Never a second run, a larger time bound, a serial run or a skip.
- No `unwrap()`, no `expect()`, no `unreachable!()` and no `#[allow]` on a production path. No `unsafe`. Each public item has a doc comment. A lock that can be poisoned is taken with `unwrap_or_else(PoisonError::into_inner)`.
- **SQL text is never built from a variable, also in tests.**
- **No new process-wide state.** This plan removes some; it adds none.
- **Partial stages compile.** Each task ends with the workspace building and every test target compiling.
- **Known-breakable files.** Each task names, in its step "Run", the existing test files that its change can turn red, and fixes each.
- **The last commands of each task, and each must pass:** `cargo test` for the crates and test targets that the task touched; `CARGO_HOME=$HOME/code/vendor/cargo cargo fmt --all --check`; `CARGO_BUILD_WARNINGS=deny cargo clippy --workspace --all-targets`; `CARGO_BUILD_WARNINGS=deny cargo clippy --workspace --lib --bins -- -D warnings`; the third form of `.github/workflows/ci.yml` and of the 2d plans (`cargo clippy --workspace --all-targets --features <each crate>/test-support -- -D warnings`, the list of `docs/plans/2026-12-17-sync-2d-1-rpc.md`); `CARGO_BUILD_WARNINGS=deny cargo test --workspace --no-run`.
- Documents, comments, messages and commit messages use ASD-STE100 Simplified Technical English. A commit message names no AI tool. One commit for each task at least. Do not push. An implementer dispatches no subagent.
- **Security review.** Task 4 is marked **[Security]**: org isolation is a security boundary (master spec line 592). It is reviewed on the strongest model before the next task starts.

## Review Focus

1. **A new `static` in a file that a later plan adds.** The scan fails with the path and the item name; the message tells the author to put the value on the app object or to add an allowlist entry with a reason. [Task 1: P1, P2]
2. **A `static` inside a `#[cfg(test)]` module or behind `test-support`.** It is in the allowlist with the class `test-only`; a `test-only` entry whose file has no `cfg(test)` or `test-support` gate on the line above or on its module fails the scan. [Task 1: P4]
3. **An allowlist entry whose item is gone.** The scan fails ("stale entry"), so the list never grows old. [Task 1: P3]
4. **Two serves in one process where one runtime is kept aside.** Only that serve's `Ends::kept` resolves; the other keeps serving and answers a write. [Task 2: K3; Task 4: I6]
5. **Two serves where A's job and A's commit happen while B has a socket and a job runner.** B's socket gets no frame of A's commit and B's runner never runs A's job. [Task 4: I3, I4]

## File Map

| Task | Creates | Modifies |
|---|---|---|
| 1 | `crates/ferrobase/tests/process_state.rs` | — |
| 2 | — | `crates/ferrobase-js/src/{runtime.rs,lib.rs,pool.rs}`, `crates/ferrobase-js/tests/{engine.rs,engine_kept.rs}`, `crates/ferrobase/src/{lib.rs,app.rs,main.rs,test_main.rs}` (where `kept_runtimes_full` and `PoolSettings` are made), `crates/ferrobase/tests/serve.rs`, `crates/ferrobase/tests/process_state.rs` (remove four entries) |
| 3 | — | `crates/ferrobase/src/{files_http.rs,routes_http.rs}`, `crates/ferrobase-sync/src/server.rs`, `crates/ferrobase-data/src/{jobs.rs,database.rs}`, `crates/ferrobase/tests/process_state.rs` (remove four entries) |
| 4 | `crates/ferrobase/tests/two_apps.rs` | `crates/ferrobase/tests/fixtures/` (only when the fixture app lacks a job or a `kv` route; the implementer names the files) |
| 5 | — | `README.md` (the part on process state), `docs/specs/2026-11-30-ferrobase-design.md` (row 9: "9-0 built"), this plan (the answers of B1-B3) |

## Facts of the built code

Checked at `7330ab6b` (`origin/main`) on 2026-12-18.

- **A1.** `crates/ferrobase-js/src/runtime.rs`: `MAX_KEPT_RUNTIMES = 8` (:49); `static ABANDONED: AtomicUsize` (:59), `static KEPT` (:62), `static FULL_LOGGED: AtomicBool` (:65), `fn full_wakers()` with a function-local `static FULL: OnceLock<Notify>` (:67-71); `pub fn abandoned_threads()` (:78), `pub fn kept_runtimes()` (:84), `pub async fn kept_runtimes_full()` (:90); `pub(crate) fn note_kept(control, kind, obj_count)` (:102-122); `RuntimeSettings { memory_bytes, load_limit }` is `Copy` (:126-138); `Start { bundle, settings, kind, timer, stacks, package_config, seed }` (:157-173); `Control { stop, recreations, kept, loads, … }` (:178); `RuntimeThread::start` (:573), `start_with_timer` (:585), `start_kind` (:600), `start_mapped` (:611); `abandon` adds to `ABANDONED` (:815). Exported at `crates/ferrobase-js/src/lib.rs:92-93`.
- **A2.** `crates/ferrobase-js/src/pool.rs`: `PoolSettings` (:52; `runtime: RuntimeSettings` :58; `Default` :118-135); the pool starts its threads with `RuntimeThread::start_mapped` (:489); shared call runtimes get their own `RuntimeSettings` (:516).
- **A3.** `crates/ferrobase/src/lib.rs`: `serve_with` passes `Ends { stop, kept: ferrobase_js::kept_runtimes_full(), ready }` (:975-985); `pub struct Ends<S, K> { stop, kept, ready }` (:1029-1036); `serve_until` (:1041+); `pub struct Serve<'a> { app_dir, data, port, source_maps, prebuilt, settings, auth }` (:987-1004). `App::pool_settings()` (`crates/ferrobase/src/app.rs:903-910`) makes the `PoolSettings` of a start.
- **A4.** Tests of the counts: `crates/ferrobase-js/tests/engine.rs:547-559`, `:710-721` (`abandoned_threads()` before and after), `crates/ferrobase-js/tests/engine_kept.rs` (a child process; `kept_runtimes()`, `kept_runtimes_full()`, :150-191), `crates/ferrobase/tests/serve.rs:730-760` (an in-process `serve_until` with `kept: async move { woken.notified().await }`), `:1508`, `crates/ferrobase/tests/settings.rs:880`.
- **A5.** Counters: `static NEXT_REQUEST` and `request_id(route)` (`crates/ferrobase/src/files_http.rs:66-70`); `static NEXT_REQUEST` (`crates/ferrobase/src/routes_http.rs:403`); `fn request_id()` with a local `static NEXT` (`crates/ferrobase-sync/src/server.rs:2126-2135`); `new_job_id(now_ms, seed)` with a local `static NEXT` (`crates/ferrobase-data/src/jobs.rs:360-374`).
- **A6.** The other process-wide items of ruling 5 and ruling 8, with their lines: `ferrobase-auth/src/password.rs:61,67,74`; `ferrobase-js/src/egress.rs:99`; `ferrobase-auth/src/http/mod.rs:128`; `ferrobase-auth/src/secrets.rs:92`; `ferrobase-build/src/output.rs:554`; `ferrobase-react-compiler/src/guard.rs:17-29`; `ferrobase-data/src/authorizer.rs:33-39`; `ferrobase-log/src/layer.rs:30-35`; `ferrobase-migrate/src/sql.rs:79-82`; `ferrobase/src/lib.rs:1444` (`EARLY_HANGUPS`), `:316-333` (`umask`); `ferrobase-backup/src/target.rs:277` (`HELD_ROOTS`); `ferrobase-log/src/sentry.rs:174-190` (panic hook); `ferrobase/src/main.rs:1358-1366` (`init_tracing`), `test_main.rs:119` (`set_global_default`).
- **A7.** Test-only items (class `test-only`): `crates/ferrobase/src/serve_settings.rs:174`, `test_hooks.rs:22`, `test_log.rs:97-107`, `ferrobase-js/src/runtime.rs:496`, `:523`, `ferrobase-build/src/fixture_lock.rs:20`, `compiler_bounds.rs:8`, `module_order.rs:47`, `ota/store.rs:366,416,420`, `ota/http.rs:908`, `ferrobase-data/src/database.rs:7464`, `dev/site.rs:446`, `ferrobase-auth/src/test_support.rs:209`, `ferrobase-sync/src/test_support.rs:1462,1613`, `ferrobase-testlog/src/lib.rs:297`. The scan reads `src/` only; files under `tests/` are separate binaries and are not scanned.
- **A8.** The in-process serve tests (`serve.rs:740`, `:1508`, `settings.rs:880`) run in parallel threads of one test binary with their own data directories: two apps already run in one process in CI, with no assertion of isolation.

## Facts to verify (Part B)

- **B1 (Task 2).** Each pool of one start (each generation's pool and each seed pool) is made from `App::pool_settings()` or from a `PoolSettings` that a caller can give one `Arc<EngineCounts>`. Test K2. When a pool is made elsewhere with `PoolSettings::default()`, the implementer gives it the start's counts and names the place.
  - **Answer:** Done. Pools get the counts from `App::pool_settings(.., &counts)` (first generation; the value of `Serve::engine_counts`), `DirSettings::counts` (each new generation and its memory-need plans) and `SeedRun::counts` (the seed pools). `dev` uses one value for each session. No pool of a `serve` start uses `PoolSettings::default()`. Scratch pools (`check_load`, `migrate down`, the `seed` command, tests) get a new value. K2 proves the sharing.
- **B2 (Task 4).** The fixture app of `crates/ferrobase/tests/serve.rs` has server code with a job and a `kv` write that a test can start through a route or a write hook. When not, Task 4 adds one route and one job to its own fixture copy (`crates/ferrobase/tests/fixtures/two_apps/`).
  - **Answer:** No. The example has no job that writes a row and no route that reads `kv` without a write. Task 4 added the fixture `crates/ferrobase/tests/fixtures/two_apps/packages/notes/server/two-apps.ts` (a `kv` set route, a `kv` read route, an enqueue route, one job that writes a row), copied into a copy of the example.
- **B3 (Task 4).** A JS call can read the id of its pool (`Pool::id`, `pool.rs:654`). When no primitive gives it, the test reads `Pool::id` of each `Live` through the test hook that `serve.rs` uses, and asserts the two ids differ and each job span of the test log subscriber carries its own pool id.
  - **Answer:** No. `Pool::id` did not exist as written, and each start used pool id 0, so two apps shared one `PoolKey`. Fixed: a pool id is `PoolId {start, index}` with a random start id for each start, and the span `ferrobase.job` has a field `pool`. I5 reads that field of the job spans of A and B and asserts that they differ.

---

### Task 1: The scan of process-wide state

**Files:** `crates/ferrobase/tests/process_state.rs`.

**Interfaces:**
- Produces: the test binary `process_state` with `const ALLOWED: &[Allowed]`, where

```rust
/// One process-wide item that is permitted, and why.
struct Allowed {
    /// The path below the repository root, for example `crates/ferrobase-js/src/egress.rs`.
    path: &'static str,
    /// The name of the item (`REFUSED_RANGES`), or the call (`set_hook`, `umask`, `set_global_default`, `init`).
    item: &'static str,
    class: Class,
    /// One sentence: why the item holds no org state, or the owner question that it waits for.
    reason: &'static str,
}
enum Class { Nature, TestOnly, Open }
```

**Rules (ruling 3, ruling 4):**
- The test walks `crates/*/src/**/*.rs` from `env!("CARGO_MANIFEST_DIR")/../..`, sorted by path. It removes `//` comments, `/* */` comments and the text of string and raw string literals before it matches (a small lexer in the test; a `static` in a doc comment is not a finding).
- A finding is `(path, item)`. Patterns: a line that starts (after spaces and an optional `pub`, `pub(crate)`, `pub(super)`) with `static ` or `static mut `, the item is the next identifier; `thread_local!` (each item inside it); `set_hook(`, `set_global_default(`, `umask(`, `set_var(`, `remove_var(`; `.init()` in a file that names `tracing_subscriber`.
- The test fails with one line for each finding that `ALLOWED` lacks ("process-wide state: <path> <item>: put it on the app object, or add an entry with its reason"), and one line for each entry that no finding matches ("stale entry: <path> <item>").
- A `TestOnly` entry must be inside a `#[cfg(test)]` module or have `#[cfg(test)]` or `#[cfg(feature = "test-support")]` on its item or on its enclosing `mod` (the lexer tracks the attribute of the enclosing block); else the test fails ("not gated: <path> <item>").
- `ALLOWED` at the end of this task holds every item of facts A1, A5, A6 and A7: `Nature` for ruling 5, `Open` for ruling 8 and for the items that Tasks 2 and 3 remove (reason "Task 2 of plan 9-0" / "Task 3 of plan 9-0"), `TestOnly` for A7.

- [ ] **Step 1: Write the failing tests** in `process_state.rs`: **P1 `the_source_has_no_unlisted_process_state`** (the scan of the tree); **P2 `a_new_static_is_found`** (the scan function on a fixed text `"pub static X: AtomicU64 = AtomicU64::new(0);"` gives the finding `X`; the twin text `"/// pub static X"` and `"let s = \"static X\";"` give none); **P3 `a_stale_entry_is_reported`** (an allowlist with one entry and a text with no item gives "stale entry"); **P4 `a_test_only_entry_must_be_gated`** (a text with the item in `mod tests` under `#[cfg(test)]` passes; the same item with no attribute gives "not gated"); **P5 `thread_local_items_are_named`** (`thread_local! { static A: …; static B: … }` gives `A` and `B`).
- [ ] **Step 2: Wrong body** (the scan returns no finding; `ALLOWED` is empty); run `cargo test -p ferrobase --test process_state` — Expected: FAIL on P2, P4, P5 (no finding) and P3.
- [ ] **Step 3: Implement** the lexer, the patterns and the allowlist. Run P1: each finding that is not in A1, A5-A7 is a fact the plan missed: the implementer adds it with class `Open` and the reason "found by Task 1; not in the plan", and reports it. Mutation-check P2 (drop the `static` pattern) and P4 (drop the gate check).
- [ ] **Step 4: Run** `cargo test -p ferrobase --test process_state` — Expected: PASS. Then the last commands.
- [ ] **Step 5: Commit**

```bash
git add crates/ferrobase/tests/process_state.rs
git commit -m "test: a scan of process-wide state, with the permitted items and their reasons"
```

### Task 2: The engine counts belong to one start

**Files:** see the File Map.

**Interfaces:**
- Consumes: Task 1; facts A1-A4.
- Produces:

```rust
// crates/ferrobase-js/src/runtime.rs (exported from lib.rs; the free functions abandoned_threads, kept_runtimes and
// kept_runtimes_full are removed)
/// The counts of the runtime threads of one start of the server: the threads that the host abandoned and the runtimes
/// that it kept aside. Each pool of the start shares one value (ruling 6 of plan 9-0).
pub struct EngineCounts { /* abandoned: AtomicUsize, kept: AtomicUsize, full_logged: AtomicBool, full: tokio::sync::Notify */ }
impl EngineCounts {
    /// A new value with all counts at zero.
    #[must_use] pub fn new() -> Arc<EngineCounts>;
    /// The runtime threads that the host abandoned. It never goes down.
    #[must_use] pub fn abandoned(&self) -> usize;
    /// The runtimes kept aside.
    #[must_use] pub fn kept(&self) -> usize;
    /// Resolves when more than `MAX_KEPT_RUNTIMES` runtimes were kept; at once when that is so already.
    pub async fn full(self: Arc<Self>);
}
// Start gets `counts: Arc<EngineCounts>`; Control gets a clone (note_kept and abandon use it).
// PoolSettings gets `pub counts: Arc<EngineCounts>` (Default: EngineCounts::new()); RuntimeSettings stays Copy.
// RuntimeThread::start, start_with_timer and start_kind keep their signatures and use a new EngineCounts each;
// a new pub fn RuntimeThread::start_counted(bundle, settings, kind, timer, counts) gives the counts (tests use it).
// crates/ferrobase/src/lib.rs
// Serve gets `pub engine_counts: Arc<ferrobase_js::EngineCounts>`; serve_with makes it and passes
// `kept: counts.clone().full()`; start() gives it to App::pool_settings for each pool of the start.
```

**Rules:** the log events `runtime_kept`, `kept_runtimes_full` and `runtime_thread_abandoned` keep their names and fields; `kept` and `abandoned` are the counts of the value. The text "the process kept more runtimes aside" becomes "the server kept more runtimes aside".

- [ ] **Step 1: Write the failing tests:** in `crates/ferrobase-js/tests/engine.rs`, change the two tests of fact A4 to read `counts.abandoned()` of a value that they give with `start_counted`, and add **K1 `two_counts_do_not_meet`** (a thread abandoned under counts A leaves counts B at 0; the twin: A is 1). In `engine_kept.rs`, the child test reads `counts.kept()` and awaits `counts.clone().full()`; add **K2 `a_pool_of_the_start_shares_its_counts`** (two pools made with one `PoolSettings::counts`; a runtime kept in one shows in the count of the value; in B1's answer). In `crates/ferrobase/tests/serve.rs`, add **K3 `the_kept_bound_of_one_serve_does_not_stop_another`** (two `serve_until` with two values; the test notes past the bound in A's value through the test hook that `serve.rs:730-760` uses; A ends with `kept_runtimes_full`; B answers a write after that).
- [ ] **Step 2: Wrong bodies** (`EngineCounts` methods read the old statics); run `cargo test -p ferrobase-js --features test-support --test engine --test engine_kept` and `cargo test -p ferrobase --features test-support --test serve` — Expected: FAIL on K1, K2, K3.
- [ ] **Step 3: Implement** by the interface. Remove the four entries of `ABANDONED`, `KEPT`, `FULL_LOGGED`, `FULL` from `ALLOWED` (P1 fails while one stays). Mutation-check K1 (a shared static again) and K3.
- [ ] **Step 4: Run** the tests of Step 2, `cargo test -p ferrobase --test process_state`, `cargo test -p ferrobase-build --test step_modules`, `cargo test -p ferrobase --features test-support --test settings` — Expected: PASS. Known-breakable: each caller of the removed free functions (`git grep -n 'kept_runtimes\|abandoned_threads' crates`, including `crates/ferrobase-js/examples/`). Then the last commands.
- [ ] **Step 5: Commit**

```bash
git add crates/ferrobase-js crates/ferrobase crates/ferrobase-build
git commit -m "js: the engine counts belong to one start of the server, not to the process"
```

### Task 3: The request-id counters belong to their services

**Files:** see the File Map.

**Interfaces:**
- Consumes: Task 1; fact A5.
- Produces: `FileService` and `RouteService` get a field `next_request: AtomicU64` and a method `request_id(&self, route: &str) -> String` (the text form stays `"{route}-{n}"`); `Hub` gets `next_request: AtomicU64` and `request_id` becomes `Hub::request_id(&self) -> String` (the ULID form stays); `Database` gets `next_job: AtomicU64`, and `new_job_id(now_ms, seed, fallback: &AtomicU64)` takes it.

- [ ] **Step 1: Write the failing tests:** **C1** (unit test in `files_http.rs`): two `FileService` values each give `"upload-1"` for their first id. **C2** (unit test in `routes_http.rs`): the same for two `RouteService` values. **C3** (unit test in `jobs.rs`): with a fallback counter given, two counters each give the count 1 in bytes 2..10 of the random part (the test calls the counter path directly through a `pub(crate)` helper `fallback_random(&AtomicU64) -> [u8; 10]`). **C4** (unit test in `ferrobase-sync/src/server.rs`): the same helper form for the hub.
- [ ] **Step 2: Wrong bodies** (the new methods read the statics); run the four unit tests — Expected: FAIL (the second value gives 2).
- [ ] **Step 3: Implement.** Remove the four entries from `ALLOWED`. Mutation-check C1.
- [ ] **Step 4: Run** `cargo test -p ferrobase --features test-support --lib`, `cargo test -p ferrobase-sync --features test-support --lib`, `cargo test -p ferrobase-data --features test-support --lib jobs`, `cargo test -p ferrobase --test process_state` — Expected: PASS. Then the last commands.
- [ ] **Step 5: Commit**

```bash
git add crates/ferrobase crates/ferrobase-sync crates/ferrobase-data
git commit -m "server: request and job id counters belong to their services"
```

### Task 4: Two apps in one process do not see each other **[Security]**

**Files:** `crates/ferrobase/tests/two_apps.rs` (and a fixture copy, B2).

**Interfaces:**
- Consumes: Tasks 2, 3; the helpers of `crates/ferrobase/tests/serve.rs` (`connect_as`, `note`, the start with `serve_until`); facts A4, A8, B2, B3.

**Rules (ruling 9):** each assertion is made in both directions (A then B, B then A). Each "does not see" assertion has a twin in the same test that sees the item in its own app, so a test that never wrote cannot pass.

- [ ] **Step 1: Write the failing tests:** **I1 `a_row_of_one_app_is_not_in_the_other`** (A writes `n1`; A's snapshot has it; B's snapshot of the same collection is empty); **I2 `kv_is_per_app`** (A's server code sets `kv` key `k`; A's route reads it; B's route reads `null`); **I3 `a_job_runs_in_its_own_app`** (A enqueues a job that writes a row; the row shows in A; B's job table has no row and B's collection stays empty after a later probe write in B that B's socket sees); **I4 `a_commit_reaches_only_its_own_sockets`** (sockets of A and B subscribe to the same collection name; A writes; A's socket gets `commit`; B's socket gets `pong` to a later `ping` with no frame before it); **I5 `the_pools_differ`** (B3); **I6 `a_kept_bound_stops_one_app`** (as K3, from the side of B: B's `Ends::kept` future does not resolve when A's does, proved by a write to B after A ended).
- [ ] **Step 2:** Run `cargo test -p ferrobase --features test-support --test two_apps` before any fixture change. Expected: PASS for I1, I4, I6 is permitted here (the code may already isolate them); each test that passes at once is mutation-checked: the implementer makes the two apps share one data directory in the test helper, sees the test fail on its assertion, and puts it back. A test that fails reveals org state that the scan did not find: stop and report it (it is a defect for the controller, not a test to change).
- [ ] **Step 3:** Fixture changes of B2 only, when needed.
- [ ] **Step 4: Run** the test of Step 2 — Expected: PASS. Then the last commands.
- [ ] **Step 5: Commit**

```bash
git add crates/ferrobase/tests/two_apps.rs crates/ferrobase/tests/fixtures
git commit -m "test: two apps in one process do not see each other's rows, kv, jobs, commits or runtimes"
```

### Task 5: Docs and the full suites

- [ ] **Step 1:** `README.md`: a short part "Process-wide state" under the contributor rules: the owner rule; the scan test and how to add an allowlist entry (class and reason); the open items of ruling 8.
- [ ] **Step 2:** `docs/specs/2026-11-30-ferrobase-design.md` row 9: append "9-0 (no process-wide org state; the scan; the two-app test) built: plan `docs/plans/2026-12-18-shards-9-0-isolation.md`. The shard parts are planned in 9-1, 9-2 and 9-3."
- [ ] **Step 3:** This plan: the answers of B1-B3 below their items.
- [ ] **Step 4: Run** the full suites on the Linux machine (the controller): `CARGO_BUILD_WARNINGS=deny cargo test --workspace --features ferrobase/test-support,ferrobase-js/test-support,ferrobase-sync/test-support,ferrobase-data/test-support` and the last commands. Expected: PASS.
- [ ] **Step 5: Commit**

```bash
git add README.md docs/specs/2026-11-30-ferrobase-design.md docs/plans/2026-12-18-shards-9-0-isolation.md
git commit -m "docs: process-wide state and the shard groundwork (9-0)"
```

## Self-review

- **Spec coverage:** line 594 (no process-wide state; state on the app object): Tasks 1-3. Line 592 "no cache, static or lock is shared between orgs": Tasks 1-3 with the allowlist and its reasons (ruling 5); "tests prove it": Task 1 (the scan) and Task 4 (the two-app test). "No JS runtime serves two orgs": Task 4 I5 and Task 2 (the counts). "The server chooses the org of each request by its host name", the org object, budgets, logs per org: planned in 9-1 to 9-3 (ruling 1).
- **Placeholders:** none. Two test helpers are named by what they do (the serve start of `serve.rs`, the route of the fixture); B2 and B3 say what to do when a helper is missing.
- **Type consistency:** `EngineCounts` (Task 2) is the name in rulings 6 and 9 and in Tasks 4 and 5; `ALLOWED`, `Allowed`, `Class` are only in Task 1's file.
- **Review Focus:** each line has its test (P1-P4; P4; P3; K3, I6; I3, I4).
