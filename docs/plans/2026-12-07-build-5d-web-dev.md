# Build Pipeline 5d: Web Dev Mode Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** `ferrobase dev` serves an app for development: it watches the files, builds only what changed, and the open page shows the result with no manual reload (stage 1: full reload, stylesheet update, error overlay, backend restart; stage 2: React Fast Refresh).

**Architecture:** `crates/ferrobase-build` gets a dev build (`dev.rs`): the web plugin of part 5a in a dev mode, run by one `rolldown_dev::DevEngine` whose own watcher is off, with the output in memory, and a styles step with a digest. `crates/ferrobase` gets a dev session (`src/dev/`): one loop that takes a change batch from a change source (a trait: the file watcher in the product, a channel in a test), runs the web task, the styles step and the backend procedure, sends one frame to each page on a dev socket, and sends each event to a broadcast channel that the command prints as JSON lines. The backend (schemas, server bundle, `Database`, `Hub`) is one value that `serve` and `dev` make with the same function and that `dev` replaces in the process. Two plain JavaScript files are the dev client: a shell that the page loads first, and a runtime that is text inside the bundle.

**Tech Stack:** Rust 1.100.1, `rolldown` =1.3.2 (feature `experimental`), `rolldown_dev` =1.3.2 (feature `testing`), `rolldown_fs_watcher` =1.3.2, `rolldown_common` =1.3.2, `rolldown_utils` =1.3.2, Oxc 0.158.0, `rquickjs` =0.15.0, axum 0.8, tokio 1, One 2.24.0, React 19.3.0, `react-refresh` 0.14.2 (from the app), Playwright, pnpm 12, Node 25 (a test tool only).

**Spec:** `docs/specs/2026-12-07-build-5d-web-dev-design.md` (binding; commit 08a352a and the correction commit after this plan). Its sections are named "spec N" below. Facts file of this plan: `docs/plans/2026-12-07-build-5d-web-dev-facts.md`.

## Owner decisions that this plan assumes

The owner has not answered the rows with the mark `Owner` of spec 20. The plan uses the recommendation of spec 21 for each. If the owner decides otherwise, these tasks change.

| # | Assumed | Tasks that change if the owner decides otherwise |
|---|---|---|
| D16 | A change of a file with no component runs the component files that import it again | Task 28 (rule 5 of the walk becomes "reload" for a module that is no boundary; the QuickJS tests `a_change_below_a_boundary_runs_the_chain` and `no_boundary_asks_for_a_reload` change), Task 31 (browser test 3 expects a reload), Task 31 README table |
| D27 | Dev mode never writes or applies a schema change with no migration file | Task 24 (step 3 of the procedure would apply the schema; the `pending` state, the test `a_new_field_with_no_migration_is_pending` and the bar of the kind `schema` go), Task 22 (no `schema` bar), Task 18 (`BackendState::Pending` goes) |
| D28 | The listener is on `127.0.0.1` only; no `--host` flag | Task 25 (a flag and its tests), Task 19 (the Host and Origin lists take the bind address), Task 26 README |
| D29 | The Host check, the Origin check, the refusal of cross-site requests, no CORS header | Task 19 (`guard.rs` keeps only the Origin check of the dev socket), Task 23 (the router has no guard layer), Task 25 (three tests of the binary go) |
| D30 | `ferrobase dev` needs `--insecure-dev-auth` | Task 25 (the flag goes; `--dev-user` needs no second flag; the usage test changes), `e2e` helpers of Tasks 3 and 26 |
| D31 | The dev output can hold absolute paths (the ids of lazy routes) | Task 12 (the plugin must rewrite each lazy id to a path relative to the app, and map it back in `DevWeb::lazy`), Task 2 (a new fact: the engine accepts a rewritten id), Task 26 README |

## Global Constraints

- Work in the worktree `/Users/nas/code/ferrobase-5d`, branch `web-dev-5d`. Use absolute paths in each command: the working directory of the shell resets to another project. Do not write in `/Users/nas/code/ferrobase`, in another `/Users/nas/code/ferrobase-*` directory, or in `/Users/nas/code/tinycld`. Ignore the `CLAUDE.md` of TinyCld.
- **Heavy commands run on the Linux machine.** Each Cargo build, each Cargo test suite and each Playwright run uses `BURI="/Users/nas/code/vendor/bin/buri-run /Users/nas/code/ferrobase-5d --"`. Run `/Users/nas/code/vendor/bin/buri-setup /Users/nas/code/ferrobase-5d` one time first. The machine has Rust 1.100.1, Node 25 and pnpm 12. One time for each suite: `$BURI sh -c 'cd example && pnpm install --frozen-lockfile'`, `$BURI sh -c 'cd e2e && pnpm install --frozen-lockfile && pnpm exec playwright install --with-deps chromium'`. Playwright runs with `FERROBASE_E2E_PORT=4320`. The specs of this plan use the ports `base + 9` to `base + 12` (`base + 7` and `base + 8` belong to `e2e/react-compiler.spec.ts`).
- **The file watcher is also tested on macOS.** A local Mac run is allowed only for the watcher tests: `CARGO_HOME=$HOME/code/vendor/cargo CARGO_PROFILE_DEV_DEBUG=line-tables-only CARGO_PROFILE_TEST_DEBUG=line-tables-only cargo test --manifest-path /Users/nas/code/ferrobase-5d/Cargo.toml -p ferrobase --test dev_watcher`. Do not set `RUSTFLAGS`. CI runs them on macOS too.
- Tests are written first. Each task records the failure that the test gave before the code (the text of the failure, in the task report).
- A failing check is fixed at its root cause. Never get a pass by a second run, a skip, a longer time-out, a retry or a serial run. Do not ask if a failure is older than the task.
- **Tests wait on events, never on time.** No assertion on an upper bound of elapsed time. No poll with a deadline. No sleep. The seams are the change source (spec 6), the event stream (the JSON lines of spec 5) and the page (`ferrobase:dev` and the frames of the dev socket). A Rust test of the session gives whole batches to `ChannelSource` and receives events from the broadcast channel. A browser test makes its wait (`page.waitForEvent`, `page.evaluate` of a promise on `ferrobase:dev`, or a frame of the dev socket) before it changes the file. A test of a hang uses the guard that exists (`HANG_GUARD` of `ferrobase_sync::test_support`), which is a failure, not a wait.
- A check that passes because a step did not run is a failed check. Each test of a hot update asserts that the page did not reload (a value that the test put on `window` is still there). Each test of a build asserts a count or a text that only the build gives.
- Numbers (patch size, patch time, resident size) are printed by `#[ignore]` measurement tests. No test asserts a number of this kind.
- No `unwrap()` and no `expect()` on a production path (tests can use them). A lock that is poisoned is taken with `unwrap_or_else(PoisonError::into_inner)`, as the code does now. No `any` in TypeScript or in a JSDoc type to pass a type check.
- No backward compatibility: nothing is live. Replace a format outright.
- pnpm or npm only. Never Bun. No Docker. No Node, Bun or Deno in the build path or at run time of `ferrobase dev`: the two dev client files are plain JavaScript in the binary.
- Pin each new crate with `=`. `rolldown_dev`, `rolldown_fs_watcher`, `rolldown_utils`: `=1.3.2`, in `[workspace.dependencies]`.
- Workspace lints stay: `unsafe_code = "forbid"`, `missing_docs`, pedantic clippy. Each public item has a doc comment. Library crates return `thiserror` enums; `anyhow` only in `crates/ferrobase`.
- The dev server writes nothing into the app directory and nothing into `<data>/web`. It reads no `vite.config.*` and starts no process.
- An error names a file relative to the app. The one exception to "no absolute path in an output" is the dev output (D31); no event, no frame of the kind `error` and no log line holds an absolute path.
- Each new `BuildError` variant gets a code in `BuildError::code` and a row in the README table.
- Documents, comments and messages use ASD-STE100 Simplified Technical English.
- A commit message and each tracked text name no AI tool and have no attribution line. An agent does not push. One commit for each task, with the prefix of the repository (`Dev:`, `Build:`, `Sync:`, `Data:`, `Docs:`, `CI:`).
- An implementer dispatches no subagent.
- The last commands of each task: the tests of the crates that the task touched; `$BURI cargo fmt --all --check`; `$BURI env CARGO_BUILD_WARNINGS=deny cargo clippy --workspace --all-targets`. Each must pass. A task that changes a `.js` file of the dev client also runs `$BURI sh -c 'cd e2e && pnpm exec tsc --noEmit -p ../tools/dev-client'` (from Task 14).
- **Small PRs.** The line "PR group" after a task says that the branch can go to a PR there and merge when CI is green. Each group leaves `main` working. Before Task 25, `ferrobase dev` is absent. Task 25 adds it with a help text that starts with "Experimental:". Task 26 removes the word.

## Review Focus

Each line names an input or a failure that can hurt a user and that the proof list of spec 18 does not exercise as written. The task in brackets owns the code and has the test.

1. **An error, then its fix, at each place where an error can start.** A syntax error in a module, a CSS syntax error, a `package.json` that is not JSON (no engine can start), and a `server.ts` that throws at load: each must give the error, keep the last good state, and the fix must give a good state with no new start. [Task 12 `a_syntax_error_then_its_fix`; Task 13 `a_css_error_then_its_fix`; Task 23 `a_config_file_that_is_broken_then_fixed_gives_a_new_engine`; Task 24 `a_server_file_that_throws_then_its_fix`]
2. **A file that is deleted or renamed while a build runs.** A module that another module imports is deleted during a task; an editor saves by rename (delete, then create); a directory is renamed. The session must not stop, must not read a path that is gone as a panic, and the restore must build. [Task 15 `a_delete_then_a_create_is_an_update` and `a_create_then_a_delete_is_nothing`; Task 12 `a_module_deleted_under_an_importer_fails_and_its_restore_builds`; Task 23 `a_module_deleted_while_a_build_runs_fails_and_its_restore_builds`; Task 9 `a_rename_over_a_file_names_the_file`]
3. **Many saves in a burst.** 50 batches that wait while one task runs must be one task, with the union of the paths and the merged kinds, and the page gets one frame. [Task 23 `fifty_batches_that_wait_are_one_build_and_one_frame`]
4. **A change in `node_modules`, of the lock file, or of a config file.** A write under `node_modules` gives no batch; `pnpm-lock.yaml` gives a new engine and a reload; the key `ferrobase.reactCompiler` set to `false` turns the compiler off in the new engine; a `.env.local` secret never reaches the output. [Task 9 `a_write_under_node_modules_gives_no_batch`; Task 23 `the_lock_file_gives_a_new_engine_and_a_reload`, `the_react_compiler_key_is_read_again_by_the_new_engine`; Task 11 `a_secret_of_env_local_is_not_defined`]
5. **A browser tab that was asleep for many changes.** Its socket is lost and connects again with an old build number; or it holds a `seq` that is older than the server's; or it asks for a patch that the server dropped. Each must end in exactly one reload, never in a page with mixed code. [Task 22 `a_hello_with_an_old_build_gets_reload`, `a_hello_of_another_session_gets_reload`; Task 21 `the_65th_patch_drops_the_first`; Task 28 `a_seq_gap_asks_for_a_reload`, `a_patch_that_does_not_load_asks_for_a_reload`]

## File structure

| File | Responsibility |
|---|---|
| `crates/ferrobase-build/src/dev.rs` | `DevWeb`: the engine, its options, one task, the lazy compile, the clients |
| `crates/ferrobase-build/src/dev/styles.rs` | `DevStyles`: the stylesheet of dev mode and its digest |
| `crates/ferrobase-build/src/dev/html.rs` | The dev `index.html` and the shell page |
| `crates/ferrobase-build/src/dev/runtime.js` | The runtime part of the dev client (the `implement` text) |
| `crates/ferrobase-build/src/dev/preamble.rs` | The preamble module and the dev footer (stage 2) |
| `crates/ferrobase-build/src/web.rs`, `env.rs`, `assets.rs`, `react_compiler.rs`, `server_bundle.rs`, `schema_bundle.rs`, `tailwind.rs`, `uniwind.rs` | The dev mode of the web plugin, the env files and defines of development, the memory sink, `Build::WebDev`, the lists of files that a bundle read |
| `crates/ferrobase-build/tests/dev_facts.rs`, `dev_engine.rs`, `dev_styles.rs`, `dev_runtime.rs`, `dev_numbers.rs` | The kept facts, the engine tests, the styles tests, the runtime in QuickJS, the measurement tests |
| `crates/ferrobase-sync/src/server.rs` | `Hub::close_all`, `upgrade_on`, `origin_allowed` public |
| `crates/ferrobase-data/src/database.rs` | `Database::shutdown` |
| `crates/ferrobase/src/backend.rs` | The backend as one value, for `serve` and `dev` |
| `crates/ferrobase/src/dev/mod.rs` | `DevArgs`, `dev` |
| `crates/ferrobase/src/dev/change.rs`, `classify.rs`, `watcher.rs` | The change source, the merge, the classes, the watcher |
| `crates/ferrobase/src/dev/rules.rs`, `events.rs`, `frames.rs`, `guard.rs` | The table of spec 10, the JSON events, the frames, the request checks |
| `crates/ferrobase/src/dev/site.rs`, `clients.rs`, `session.rs`, `shell.js` | The site in memory, the dev sockets, the loop, the shell part of the dev client |
| `crates/ferrobase/tests/dev_watcher.rs`, `dev_session.rs`, `dev_backend.rs`, `dev_command.rs`, `dev_numbers.rs` | The tests of the watcher, the session, the backend, the binary, and the memory number |
| `tools/dev-client/tsconfig.json`, `tools/dev-client/types.d.ts` | The type check of the two JavaScript files |
| `e2e/dev.spec.ts`, `e2e/dev-server.ts`, `e2e/fixture-dev/` | The browser tests and their fixture app |
| `crates/ferrobase/examples/dev_spike.rs`, `e2e/spike/dev-spike.spec.ts`, `e2e/playwright.spike.config.ts` | The scratch server of Tasks 3 and 4 and its browser test; Task 14 deletes the three |

---

## Part A: spike tasks (facts U1 to U10)

Each spike task ends with one section in `docs/plans/2026-12-07-build-5d-web-dev-facts.md`, with this form:

```markdown
## U4: the web plugin of the product runs under the engine
State: Proved | Refuted | Changed
Evidence: <test name, file and line; or the output that was read>
Consequence: <the tasks that change, or "none">
```

Then the task changes the row of the fact in spec 22 to the same state, with the file and line. **STOP** means: commit the facts file, write the question for the owner in the task report, and do no later task until the owner answers. The facts whose false state stops the plan are U1, U4, U6, U7 and U9; the reason is in each task. U2, U3, U5, U8 and U10 have a fallback that does not change the product; the task records "Refuted", applies the fallback to the tasks that it names, and goes on.

The order: U4 and U3 decide if `rolldown_dev` can be used at all. U1, U2 and U5 decide if stage 2 exists. Then the facts of stage 1 that have a fallback.

### Task 1: Fact U4, the web plugin runs under the engine

**Files:**
- Modify: `Cargo.toml` (`rolldown_dev = { version = "=1.3.2", features = ["testing"] }`, `rolldown_fs_watcher = "=1.3.2"`, `rolldown_utils = "=1.3.2"`), `crates/ferrobase-build/Cargo.toml` (`rolldown_dev.workspace = true`; `rolldown = { workspace = true, features = ["experimental"] }` moves from `[dev-dependencies]` to `[dependencies]`), `crates/ferrobase-build/src/lib.rs` (`pub mod dev;`), `crates/ferrobase-build/src/web.rs`
- Create: `crates/ferrobase-build/src/dev.rs`, `crates/ferrobase-build/tests/dev_facts.rs`, `docs/plans/2026-12-07-build-5d-web-dev-facts.md`

**Interfaces:**
- Consumes (read in the registry source, `$HOME/code/vendor/cargo/registry/src/index.crates.io-*/`):
  - `rolldown_dev-1.3.2/src/dev_engine.rs`: `DevEngine::new(config: BundlerConfig, options: DevOptions) -> BuildResult<Self>` (:67), `async fn run(&self) -> BuildResult<()>` (:153), `#[cfg(feature = "testing")] async fn ensure_task_with_changed_files(&self, changed_files: FxIndexMap<PathBuf, WatcherChangeKind>)` (:495), `fn trigger_full_build(&self) -> BuildResult<()>` (:297), `async fn wait_for_ongoing_bundle(&self) -> BuildResult<()>` (:192), `async fn get_bundle_state(&self) -> BuildResult<BundleState>` (:222), `fn get_module_info(&self, module_id: &str) -> Option<Arc<ModuleInfo>>` (:145), `async fn register_client(&self, client_id: String)` (:316), `async fn close(&self) -> BuildResult<()>` (:459).
  - `rolldown_dev_common-1.3.2/src/types/dev_options.rs`: `DevOptions { on_hmr_updates: Option<OnHmrUpdatesCallback>, on_output: Option<OnOutputCallback>, on_additional_assets: Option<OnAdditionalAssetsCallback>, rebuild_strategy: Option<RebuildStrategy>, watch: Option<DevWatchOptions>, hot_update: Option<bool> }`; `OnHmrUpdatesCallback = Arc<dyn Fn(BuildResult<(Vec<ClientHmrUpdate>, Vec<String>)>) + Send + Sync>`; `OnOutputCallback = Arc<dyn Fn(BuildResult<BundleOutput>) + Send + Sync>`; `dev_watch_options.rs`: `DevWatchOptions { enabled: Option<bool>, skip_write: bool, watcher, include, exclude }`; `bundle_output.rs`: `BundleOutput { warnings: Vec<BuildDiagnostic>, assets: Vec<Output>, mangle_cache }`.
  - `rolldown_common-1.3.2/src/hmr/`: `ClientHmrUpdate { client_id: String, update: HmrUpdate }`, `HmrUpdate::{Patch(HmrPatch), FullReload { reason: String }, Noop}`, `HmrPatch { code, filename, sourcemap: Option<String>, sourcemap_filename: Option<String>, changed_ids: Vec<String>, seq: u32, carried }`; `inner_bundler_options/types/dev_mode_options.rs`: `DevModeOptions { host, port, implement: Option<String>, skip_common_runtime_injection, lazy: Option<bool>, hot_update }`.
  - `crates/ferrobase-build/src/web.rs`: `OneEntryPlugin`, `options(inputs, shim, route_chunks, defines) -> BundlerOptions`, `bundle`, `BuildInputs`.
- Produces (the names are final; Task 12 adds methods and removes `#[doc(hidden)]`):

```rust
// crates/ferrobase-build/src/dev.rs
/// The kind of a file change, as the engine and the session name it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ChangeKind { Create, Update, Delete }
/// One changed file: a canonical absolute path and its kind.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileChange { pub path: PathBuf, pub kind: ChangeKind }
/// The options of the dev build.
#[derive(Debug, Clone, Default)]
pub struct DevOptions { pub env: BuildEnv, pub fast_refresh: bool, pub react_compiler: ReactCompiler, pub cache: Option<PathBuf>, pub watch: CompileWatch }
/// What one task of the engine gave.
pub struct Task {
    /// The output of the whole app, or the errors of the task.
    pub build: Result<DevOutput, Vec<Diagnostic>>,
    /// One update for each registered client, in the order of the client ids.
    pub updates: Vec<ClientUpdate>,
    pub warnings: Vec<Diagnostic>,
    /// The counts of the modules that this task compiled.
    pub react_compiler: ReactCompilerReport,
    /// The modules for which the plugin's `transform` hook ran in this task, relative to the app, sorted.
    pub transformed: Vec<String>,
}
/// The files of one build, by the path that the site serves (`assets/entry.js`, `assets/entry.js.map`).
pub struct DevOutput { pub files: BTreeMap<String, Vec<u8>>, pub entry: String, pub css_files: Vec<PathBuf> }
pub enum ClientUpdate { Patch { client: String, patch: Patch }, FullReload { client: String, reason: String }, Noop { client: String } }
pub struct Patch { pub file: String, pub code: String, pub map: Option<String>, pub map_file: Option<String>, pub seq: u32, pub changed_ids: Vec<String> }
pub struct DevWeb { /* the engine, the plugin's shared state, the step */ }
impl DevWeb {
    /// Starts the engine for `app` and runs the first build. `Err` is a failure of the setup (the app directory, the
    /// React Compiler setting, the routes); a build error of the app is `Ok` with `Task::build` an `Err`.
    pub async fn start(app: &Path, options: DevOptions) -> Result<(DevWeb, Task), BuildError>;
    /// One task for `changes`. Waits until the task ended.
    pub async fn change(&self, changes: &[FileChange]) -> Task;
    /// Reads the routes again and builds everything in the same engine.
    pub async fn full_build(&self) -> Result<Task, BuildError>;
    pub async fn register_client(&self, client: &str);
    pub async fn close(self) -> Result<(), BuildError>;
}
```

In this task `DevWeb` is `#[doc(hidden)]`, `fast_refresh` is not read, and the `implement` text is the one line `globalThis.__rolldown_runtime__ ??= new (class extends DevRuntime { createModuleHotContext(id) { return {} } })("facts");`.

- [ ] **Step 1: Write the facts tests (they fail: `ferrobase_build::dev` does not exist).** `tests/dev_facts.rs`, with the helper `copy_app` of `tests/facts.rs` (copy the function; a test file is its own crate) on a copy of `tests/fixture-routes`:
  - `u4_the_first_build_has_the_entry_the_css_stub_and_an_asset`: `DevWeb::start` gives `Task::build` `Ok`; `files` has `assets/entry.js` and its `.map`; `entry` is `assets/entry.js`; the text of the entry holds `"/app/notes/[id].tsx"` (the route table) and `registerModule(`; the test adds `app/global.css` (the rule `.u4 { color: red }`) and the line `import './global.css'` to `app/_layout.tsx` of the copy, and `css_files` is then the canonical path of that file only; the test also adds `app/logo.png` (8 bytes) and `import logo from './logo.png'` to `app/index.tsx`, and `files` then has a key that starts with `assets/logo-`. No file appears in the app copy: the test lists the copy before and after, and the two lists are equal.
  - `u4_r3_a_changed_file_gives_a_patch_and_the_output`: register the client `c1`; write `app/index.tsx` with the marker `MARKER_HOME_PAGE` replaced by `U4_CHANGED`; `change(&[FileChange { path, kind: Update }])` gives `updates == [Patch { client: "c1", seq: 1, .. }]`, the patch code holds `U4_CHANGED` and `registerFactory(`, and `build` is `Ok`.
  - `u4_r4_the_same_bytes_give_noop`: write the same bytes again; `updates == [Noop { client: "c1" }]`.
  - `u4_r5_a_syntax_error_then_the_fix`: write `export default function (`; `build` is `Err` with one `Diagnostic { code: "syntax_error", file: Some("app/index.tsx"), line: Some(1), .. }`; write the good text; `build` is `Ok` and `updates` has a `Patch` with `seq: 2`.
  - `u4_the_env_report_is_of_each_task`: a file `lib/env.ts` with `process.env.NOT_PUBLIC` gives the warning `env_not_public` (the code that `EnvReport::warnings` gives now; read it in `env.rs` and use that code) in the task that first reads it, and no such warning in a later task that changes another file.
  - `u4_a_missing_export_of_a_dependency_is_shimmed_and_one_of_app_code_is_an_error`: the fixture's `node_modules` are the example's, which have missing exports in dependencies (the reason for the second bundle run of `build_web`): the first build is `Ok` and `warnings` has one or more `missing_export`; then `lib/x.ts` with `import { nope } from './y'` (and `lib/y.ts` with `export const yes = 1`), imported by `app/index.tsx`, gives `Err` with `code: "missing_export"` and `file: Some("lib/x.ts")`.
  - `u4_with_no_client_the_engine_gives_no_update`: with no registered client, a change gives `updates == []` and `build` `Ok`. (Spec 10 needs the action that a page would get; Task 12 registers an observer client when no page is connected. This test records why.)
  - `u4_a_full_build_in_the_same_engine_reads_a_new_route`: write `app/extra.tsx`; `full_build()` gives `Ok`, and the entry text holds `"/app/extra.tsx"`.
- [ ] **Step 2: Run; expect the compile error.** `$BURI cargo test -p ferrobase-build --test dev_facts`. Expected: `error[E0432]: unresolved import ferrobase_build::dev`.
- [ ] **Step 3: Implement `dev.rs` and the seams of `web.rs`.**
  - `web.rs`: add `pub(crate) enum Mode { Production, Dev { fast_refresh: bool } }` and a field `mode: Mode` to `BuildInputs` and to `OneEntryPlugin`. Move the body of `bundle` that makes the plugin into `pub(crate) fn plugin(inputs: &BuildInputs<'_>, state: &PluginState, step: Option<Arc<Step>>) -> OneEntryPlugin`, where `pub(crate) struct PluginState` holds the `Arc`s that `bundle` makes now (`assets`, `css_files`, `css_order`, `unsupported`, `refused`, `unresolved`, `env_report`) and two new ones for dev mode: `routes: Arc<Mutex<RouteState>>` (`entry_code`, `roots`; the plugin reads them in `load` and `build_end`, not from its own fields) and `transformed: Arc<Mutex<BTreeSet<String>>>` (the `transform` hook inserts `relative(app, id)` first). `bundle` calls `plugin` and behaves as before.
  - `web.rs`, `options`: in `Mode::Dev`, `shim_missing_exports: Some(true)`, `minify: Some(RawMinifyOptions::Bool(false))`, `sourcemap: Some(SourceMapType::File)`, `entry_filenames: Some("entry.js")`, `chunk_filenames` gives `chunk-[name].js`, `dir: Some(app.join(".ferrobase-dev").join("assets"))` (never written: `skip_write`), and `experimental: Some(ExperimentalOptions { incremental_build: Some(true), dev_mode: Some(DevModeOptions { implement: Some(text), lazy: Some(false), ..Default::default() }), ..Default::default() })`. `lazy` becomes `true` in Task 2.
  - `dev.rs`: `start` makes the `BuildInputs` as `build_web_in_span` does (canonical app, `setting`, `Cache::open`, `scan_routes`, `Tsconfig::load`, `PublicEnv::load`, `Uniwind::detect`), the plugin, and `DevEngine::new(BundlerConfig::new(options, vec![Arc::new(Pluginable::new(plugin))]), rolldown_dev::DevOptions { on_hmr_updates, on_output, on_additional_assets, rebuild_strategy: Some(RebuildStrategy::Always), watch: Some(DevWatchOptions { enabled: Some(false), skip_write: true, ..Default::default() }), hot_update: None })`. The three callbacks push into one `Arc<Mutex<Pending>>` (`output: Option<BuildResult<BundleOutput>>`, `updates: Vec<ClientHmrUpdate>`, `hmr_error`, `assets: Vec<Output>`). `engine.run().await`, then `take_task()`.
  - `change`: map each `FileChange` to `(path, WatcherChangeKind)` in an `FxIndexMap`, `engine.ensure_task_with_changed_files(map).await`, then `take_task()`.
  - `full_build`: scan the routes, replace `RouteState`, `engine.trigger_full_build()`, `engine.wait_for_ongoing_bundle().await`, then `take_task()`.
  - `take_task`: takes `Pending`; `build` is `Err` when the output is `Err`, when the HMR stage gave `Err`, or when one of the plugin's lists (`refused`, `unsupported`, `unresolved`, `env_report.error()`) is not empty (the same order as `bundle`); a missing export of a dependency (`is_dependency_missing_export`) and the kinds that `build_web_in_span` drops (`MODULE_LEVEL_DIRECTIVE`, `SHIMMED_EXPORT`, `SOURCEMAP_BROKEN`) are handled as there; an `UNRESOLVED_IMPORT` warning and a `MISSING_EXPORT` or `SHIMMED_EXPORT` warning whose importer is app code (`is_app_code`) are errors. `DevOutput::files` is each `Output` by `assets/<filename>`, with its map as `assets/<filename>.map`. The step's `finish()` gives `react_compiler` and its warnings. `transformed` is the taken set.
- [ ] **Step 4: Run; each test passes or names a part of U4 that is false.** `$BURI cargo test -p ferrobase-build --test dev_facts`. Expected: `test result: ok. 8 passed`.
- [ ] **Step 5: Write the facts file** (create it with the title `# Part 5d: facts that the spikes proved` and one section for U4 with the eight test names). If a test cannot pass:
  - The engine cannot run the plugin at all (the virtual entry, the hooks with a query, the callbacks): **STOP.** D3 and D4 fall; the alternative is our own loop over `Bundler` (spec 20, D3), which changes Tasks 1, 2, 5 to 8 and 12.
  - A missing export of app code is not found in a run with shims: **STOP.** The fallback of spec 22 makes it a warning in dev mode, which changes what the developer sees.
  - `u4_a_full_build_in_the_same_engine_reads_a_new_route` fails: record "Changed"; `full_build` closes the engine and starts a new one (as a Config change). No stop.
  - Another part (the CSS stub, the asset, the env report): record "Changed" with the change of the plugin that made it pass. No stop.
- [ ] **Step 6: All checks, then commit.** `git add Cargo.toml Cargo.lock crates/ferrobase-build docs/plans/2026-12-07-build-5d-web-dev-facts.md docs/specs/2026-12-07-build-5d-web-dev-design.md && git commit -m "Dev: fact U4, the web plugin runs under the dev engine"`.

**Corrections after Task 1 (as built; later tasks use these):**
- `rolldown_fs_watcher` is not in `[workspace.dependencies]` after Task 1: Cargo warns about a workspace dependency that no crate uses. Task 9 adds it, with its first user.
- `web::plugin(..)` returns `Result<OneEntryPlugin, BuildError>`: reading `<app>/packages` can fail. `OneEntryPlugin` has the field `mode` and a record of the resolutions (`PluginState::resolved`, filled in dev mode only).
- The entry chunk of dev mode holds only the virtual entry, which has no source, so it has no source map. The test checks the map of a route chunk (`assets/chunk-app.js.map`). Chunk names are `chunk-<module name>.js` (`chunk-app.js`, `chunk-_id_2.js`).
- The example's `node_modules` give no missing export with `tests/fixture-routes`. The tests add a package `thirdparty` that has one.
- The memory sink came forward from Task 11: `AssetSink::memory()` and `AssetSink::files()` (all files of the sink), and `take_task` puts the files into `DevOutput::files`.
- A missing export (Ruling D35 of the spec): with shims, Rolldown names only the exporter (`SHIMMED_EXPORT`). `dev/exports.rs` finds the importers in the engine's graph, parses each with Oxc (a cache by module text), and makes Rolldown's own `MISSING_EXPORT` and `IMPORT_IS_UNDEFINED` diagnostics, so dev mode gives the errors and warnings of `ferrobase build` with the same code, message, file, line and column. A shim of app code whose importer is not found is an error that names the exporter. Since fix round 1 of Task 1: the walk follows `export *` and `export * as` (with a cycle guard), reads `ns['name']`, uses Oxc's scope analysis (the crate's `oxc` has the feature `semantic`), and applies the rule of the first production run: when an importer is app code, every missing export (also of a dependency) is an error and no warning of the run is given; when all are library code, a namespace member gives no `IMPORT_IS_UNDEFINED`.
- The CSS order of `build_end` leaves out a CSS file that no static or dynamic import reaches (a removed import in an incremental build). The production output does not change.

### Task 2: Fact U3, lazy routes

**Files:**
- Modify: `crates/ferrobase-build/src/dev.rs`, `crates/ferrobase-build/src/web.rs`, `crates/ferrobase-build/tests/dev_facts.rs`, the facts file, spec 22

**Interfaces:**
- Consumes: `DevEngine::compile_lazy_entry(&self, proxy_module_id: String, client_id: String) -> BuildResult<HmrLazyChunkOutput>` (`dev_engine.rs:372`); `HmrLazyChunkOutput { code, filename, sourcemap, sourcemap_filename, carried }`; the proxy id has the suffix `?rolldown-lazy=1` (`rolldown-1.3.2/src/hmr/hmr_stage.rs:647`); the route table of `routes::route_table_module` (`() => import("./app/<file>")`).
- Produces:

```rust
pub struct LazyChunk { pub file: String, pub code: String, pub map: Option<String>, pub map_file: Option<String> }
#[derive(Debug)]
pub enum LazyError { /** No lazy route of the build has this id. */ Unknown, Failed(Vec<Diagnostic>) }
impl DevWeb {
    /// The lazy chunk of the proxy module `id` for the client `client`. Reads no file for an id that is no lazy route of the build.
    pub async fn lazy(&self, id: &str, client: &str) -> Result<LazyChunk, LazyError>;
    /// The proxy ids that `lazy` accepts: one for each route file, sorted.
    pub fn lazy_ids(&self) -> Vec<String>;
}
```

- [ ] **Step 1: Tests (they fail: `lazy` does not exist).**
  - `u3_the_entry_has_no_route_code_and_asks_for_it`: with `lazy: Some(true)`, the entry text has none of the five markers of `ROUTE_MARKERS` (copy the constant from `tests/facts.rs`) and holds `requestLazy(`.
  - `u3_a_lazy_route_is_factories_for_one_client`: `lazy(&id_of("app/notes/[id].tsx"), "c1")` gives code with `MARKER_NOTE_PAGE` and `registerFactory(`; `lazy_ids()` has one id for each route file, and each ends with `?rolldown-lazy=1`.
  - `u3_an_unknown_id_is_refused_and_no_file_is_read`: `lazy("/etc/passwd?rolldown-lazy=1", "c1")` and `lazy(&format!("{}/package.json?rolldown-lazy=1", app), "c1")` give `Err(LazyError::Unknown)`; the `transformed` set of the next task does not hold `package.json`.
  - `u3_a_json_and_a_text_import_work_in_a_lazy_chunk`: a route `app/data.tsx` that imports `../lib/data.json` (`{"u3":"U3_JSON"}`) and `../lib/note.txt` (`U3_TEXT`); its lazy chunk holds both texts.
  - `u3_a_changed_route_file_that_no_client_ran_is_in_the_next_lazy_chunk`: change `app/notes/index.tsx` (marker to `U3_CHANGED`) before any `lazy` call for it; the task is `Ok`; then `lazy` for it holds `U3_CHANGED`.
  - `u3_the_read_rule_judges_a_lazy_compile`: a route that imports `../.env` gives `Err(LazyError::Failed(_))` with `code: "file_refused"` (read the code of `BuildError::FileRefused` in `error.rs` and use it).
- [ ] **Step 2: Run; expect the compile error for `lazy`.** `$BURI cargo test -p ferrobase-build --test dev_facts u3_`.
- [ ] **Step 3: Implement.** `options`: `lazy: Some(true)` in `Mode::Dev`. `web.rs`, `load`: in `Mode::Dev`, a file whose extension is `json` gives `HookLoadOutput { code: format!("export default {text}"), module_type: Some(ModuleType::Js), .. }` after a parse with `serde_json` (a parse failure is the hook's error with the file, relative to the app), and a `txt` file gives `export default <json string of the text>`. `resolve_id` and `load` must accept an id with the query `rolldown-lazy=1` (`split_query` gives the file; the read rule and the server-code guard judge the file as now). `DevWeb::lazy`: `lazy_ids()` is `app.join(file)` + `?rolldown-lazy=1` for each file of `route_table_files`; an id that is not in the list is `Unknown`; else `engine.compile_lazy_entry(id, client)`, with a failure mapped by `Diagnostic::from_rolldown`.
- [ ] **Step 4: Run.** Expected: `6 passed` for `u3_`, and the eight `u4_` tests still pass.
- [ ] **Step 5: Facts file and spec 22.** If lazy compiles do not work with the plugin: record "Refuted"; no stop (D12 names the fallback). Then Tasks 12, 14, 21 and 26 change as follows: `lazy: Some(false)`; `route_table_module` gets a dev form with one static `import * as r<i> from "./app/<file>"` for each file and `() => Promise.resolve(r<i>)`; `DevWeb::lazy`, the path `/__ferrobase/dev/lazy` and browser test 9 are not built. Write these three lines into the facts file as the consequence.
- [ ] **Step 6: All checks, then commit.** `git commit -m "Dev: fact U3, lazy routes with the web plugin"`.

**Corrections after Task 2 (as built; later tasks use these):**
- `LazyChunk` has two more fields: `output: DevOutput` and `warnings: Vec<Diagnostic>`. A lazy compile links nothing, so it gives no `SHIMMED_EXPORT`. The engine queues a rebuild after each compile. `DevWeb::lazy` waits for it (`ensure_latest_bundle_output`) and takes it as a task: its errors are `LazyError::Failed` (rule D35 at the importer), and its output (the route's CSS files and assets) and warnings are in the chunk. The React Compiler counts and `transformed` of that rebuild are not given to the caller.
- `DevWeb::delivered(file)` exists from Task 2 (`notify_payload_delivered`). Task 12 keeps it and adds the rest.
- `DevWeb` has a `tokio::sync::Mutex` (`turn`) that `change`, `full_build` and `lazy` hold, because the engine's callbacks write into one `pending`.
- A route is not in the engine's graph until a page asks for it (or its file changes). Its errors, CSS and assets are unknown until then. A test that needs a route's modules in the graph calls `lazy` for the route (and `delivered` for the chunk), as a page does: the U4 tests do this now (`visit` in `tests/dev_facts.rs`). This applies to Task 6 (U6), Task 7 (U9), Task 8 (U8), Task 12 (`an_asset_that_a_changed_module_imports_is_in_the_task`, `a_module_deleted_under_an_importer_fails_and_its_restore_builds`, `with_no_page_the_task_says_what_a_page_would_get`), Task 13 (the CSS of a route) and Task 23.
- A patch that a page did not report as run is carried again by the next task (`u4_r4_the_same_bytes_give_noop` calls `delivered`).
- **Open for the owner, Task 12:** the observer client holds no route, so its update gives `PageChange::None` for a change of a route module that a page holds. Either the observer asks for each route at start (each route is compiled at start, about 0.4 s for each route of the app of 300 routes in this version), or `page_change` comes from the pages' own updates. Task 12 must not start before this is decided.
- **Task 23, the cost of a route visit (ruling (b) of Task 2, decided; the owner can veto):** `DevEngine::compile_lazy_entry` queues one rebuild of the app after each compile (`notify_module_changed`, `rolldown_dev-1.3.2/src/dev_engine.rs:447`), about 0.4 s of work for each route in the app of 300 routes (release build). `DevWeb::lazy` waits for it only on the first visit of a route, and on the first visit of the route after any `change` or `full_build`. Another visit (another page, or the same page again) of a route that a call judged, with no change since, gets that call's output and warnings and returns after the compile; the rebuild still runs, and the next call of `DevWeb` waits for it before its own work. So the latency of a repeat visit is the compile alone, and the work of the rebuild stays. The other choice for a first visit (not to wait, and give the missing export of the route in the next task) is not taken.
- **Fix round 1 of Task 2, item 3 (the reasons for ruling (b)):** to serve a route that is compiled and unchanged with no rebuild, `DevWeb` would have to skip `compile_lazy_entry`. It cannot do that and keep the engine's session of each client right. The chunk of a new client depends on what that client holds. The delivery that updates the client's ship map works only for a payload that `compile_lazy_entry` registered, and the stamp table and the pending payloads are private fields of `DevEngine`. A chunk served by `DevWeb` alone would leave the engine thinking the page holds none of the route's modules, so a later patch would not reach that page. The ways that work: (a) a patched copy of `rolldown_dev` 1.3.2 (`[patch.crates-io]`) in which `compile_lazy_entry` sends `ModuleChanged` only when the compile merged a module that the graph did not hold; (b) keep the rebuild but do not wait for it on a second visit of an unchanged route (the latency goes, the work stays); (c) accept the cost. The owner decides; Task 23 does not start before.
- **Fix round 1 of Task 2, as built:**
  - After each run of the engine, `DevWeb` clears Rolldown's load marks of the modules that the run loaded (`settle`). Else a module whose load failed, or that a failed scan dropped, is marked twice when a later scan loads it: a `debug_assert!` in debug, and a broken engine after it.
  - After a failed lazy compile, its proxy is marked as not asked for. Else Rolldown retries the proxy in each later scan and each route fails with the broken route's error.
  - Each call (`change`, `full_build`, `lazy`) starts by waiting for a running build and dropping what a dropped call left.
  - A route that a page holds and that is broken still fails the compile of another route until its fix: Rolldown retries each broken file that the graph needs. **Required of Tasks 12 and 23:** when `lazy` of a route fails with errors whose files are not reached from that route (the error is in another route that a page holds), the overlay says so: "The route <asked> cannot open while <file> has an error", with the errors of that file. A test of Task 23: a page holds the home page, a change breaks it, another page asks for `app/notes/[id].tsx`; the `error` frame of that page names `app/index.tsx` as the file with the error and says that it is another route.
- **Fix round 2 of Tasks 1 and 2, as built:** `settle` waits for a running build first, then clears the load marks of every module that a run can have loaded: the modules of the engine's graph (also a `data:` module and a helper of Oxc's runtime), the modules that our `load` hook saw, and each lazy proxy (the lazy plugin loads it, so our hook never sees it). The test of a dropped call waits on the event "a lazy compile ended" (`DevWeb::lazy_compile_ended`), not on a poll.
- The JSON module of dev mode exports each non-empty key except `default` (a string export name when the key is no identifier), as Rolldown does in production, so a named import of a key is no missing export in dev mode.

**PR group 1: Tasks 1 and 2.** The branch adds two crates and a hidden module with its kept tests. No command changes.

### Task 3: Fact U1, a hot update in a browser keeps state

**Files:**
- Create: `crates/ferrobase/examples/dev_spike.rs`, `e2e/spike/dev-spike.spec.ts`, `e2e/playwright.spike.config.ts` (`testDir: './spike'`, one worker, the reporters of `playwright.config.ts`, no `webServer`), `e2e/fixture-dev/` (`package.json` with the name `fixture-dev`; `app/_layout.tsx`; `app/index.tsx`; `app/Counter.tsx`; `lib/label.ts`), `crates/ferrobase-build/src/dev/runtime.js`
- Modify: `e2e/playwright.config.ts` and `e2e/playwright.prebuilt.config.ts` (`testIgnore: 'spike/**'`: CI builds no example, so the suites of CI do not run the spike), `crates/ferrobase-build/src/dev.rs` (the `implement` text is `include_str!("dev/runtime.js")`; `jsx.refresh` when `fast_refresh`), `crates/ferrobase-build/src/web.rs`, `crates/ferrobase-build/src/react_compiler.rs`, `crates/ferrobase/Cargo.toml` (`[[example]] name = "dev_spike"`), the facts file, spec 22

**Interfaces:**
- Consumes: Tasks 1 and 2; `oxc_transformer-0.158.0/src/jsx/options.rs:178-204` (`JsxOptions::refresh`, `ReactRefreshOptions { refresh_reg, refresh_sig, emit_full_signatures }`); `rolldown::JsxOptions` (`development`, `refresh`: read the two field names in `rolldown_common-1.3.2/src/inner_bundler_options/types/` and use them); `example/node_modules/react-refresh/cjs/react-refresh-runtime.development.js:645-656`; the reference walk `https://raw.githubusercontent.com/rolldown/rolldown/v1.3.2/crates/rolldown_testing/src/hmr-runtime.js` (MIT).
- Produces: the scratch server (not a product: its first comment line says "Scratch server of the spikes U1 and U2. Task 14 deletes it."); a first `runtime.js` that Task 14 replaces and Task 28 uses as its reference (in the git history); the footer, the preamble and the refresh option in `web.rs`, which stay (Task 27 moves them); and `pub(crate) fn is_source(app: &Path, packages: &BTreeMap<PathBuf, String>, id: &str) -> bool` in `react_compiler.rs`, the body of `Step::is_source`, which `Step` then calls.

The fixture (`e2e/fixture-dev`): `app/_layout.tsx` is the layout of `tests/fixture-react-compiler/app/_layout.tsx`. `app/index.tsx` exports default `Home`, which renders `<Counter />`. `app/Counter.tsx` exports only `Counter`: a `useState(0)`, a button with the test id `inc`, the text `count:<n>` with the test id `count`, and the text of `label()` from `lib/label.ts` with the test id `label`. `lib/label.ts` exports `label = () => 'LABEL_ONE'`.

- [ ] **Step 1: Write the browser test (it fails: no server).** `e2e/spike/dev-spike.spec.ts`, one test `u1 a changed component keeps its state`: start `target/release/examples/dev_spike --app <copy of e2e/fixture-dev with a link to example/node_modules> --port <base + 9>` (the helper `start` of `e2e/react-compiler.spec.ts`, with the program changed), wait for the line `{"event":"ready"`; open `/`; click `inc` three times; `expect(count).toHaveText('count:3')`; `await page.evaluate(() => { window.__stay = 1 })`; make the wait `const applied = page.evaluate(() => new Promise((resolve) => window.addEventListener('ferrobase:dev', (e) => resolve(e.detail), { once: true })))`; write `app/Counter.tsx` with `count:` replaced by `clicks:`; `expect(await applied).toEqual({ build: 2, result: 'refresh' })`; `expect(count).toHaveText('clicks:3')`; `expect(await page.evaluate(() => window.__stay)).toBe(1)`. Declare `__stay` in a `declare global` block of the spec (no `any`).
- [ ] **Step 2: Run; expect the failure "spawn …/dev_spike ENOENT".** `$BURI sh -c 'cd e2e && FERROBASE_E2E_PORT=4320 pnpm exec playwright test -c playwright.spike.config.ts'`. After Step 4 the command is `$BURI sh -c 'cargo build --release -p ferrobase --example dev_spike && cd e2e && FERROBASE_E2E_PORT=4320 pnpm exec playwright test -c playwright.spike.config.ts'`.
- [ ] **Step 3: The scratch server.** `examples/dev_spike.rs` (about 200 lines, `anyhow`, axum): `DevWeb::start` with `fast_refresh: true`; a `Mutex<DevOutput>`; `GET /` gives an HTML page with the globals of `web::HTML_HEAD`, then an inline script that makes `window.__ferrobase_dev__ = { client: crypto.randomUUID(), build: 1 }` and opens `ws://<host>/__ferrobase/dev/ws`, then `<script type="module" src="/assets/entry.js">`; `GET /assets/*` from the output; `GET /__ferrobase/dev/lazy?id=&client=` from `DevWeb::lazy`; `GET /__ferrobase/dev/payload/<file>` from a map of patches; the socket registers the client at its first text frame (`{"t":"hello","client":…}`) and, when a file of the app changes (one `rolldown_fs_watcher::FsWatcher` on the app copy, with `**/node_modules` ignored), runs `change` and sends `{"t":"update","build":n,"js":{"url","seq","changedIds"}}` to the client of each `Patch`. It prints `{"event":"ready","url":…}`.
- [ ] **Step 4: The first runtime.** `runtime.js`: a class that extends `DevRuntime` with `createModuleHotContext(id)` (an object with `accept`, `dispose`, `data`, `invalidate`, `ferrobaseEnd`), `loadLazyChunk(proxy)` (`import('/__ferrobase/dev/lazy?id=' + encodeURIComponent(proxy) + '&client=' + this.clientId)`), `payloadDelivered(file)` (the socket frame `{"t":"delivered","file"}`), and `applyUpdate({ url, seq, changedIds })`: import the patch, then for each changed id that `isExecuted`, when it is a component module (its last run called `$RefreshReg$` after `ferrobaseEnd`), `removeModuleCache(id)` and `initModule(id)`; else `location.reload()`; then `performReactRefresh()` and the DOM event `ferrobase:dev`. It sets `globalThis.__rolldown_runtime__`. `web.rs`: in `Mode::Dev { fast_refresh: true }` the `transform` hook adds `\n;import.meta.hot.ferrobaseEnd();` to the text of each module that `react_compiler::is_source` takes (the same test when the compiler is off), after the compiler step; the virtual entry text gets the first line `import "virtual:ferrobase-preamble"`, a virtual module with the text of spec 9 ("The dev footer and the preamble"); `transform.jsx` gets `development` and `refresh` on.
- [ ] **Step 5: Run the browser test.** Expected: `1 passed`.
- [ ] **Step 6: Facts file and spec 22.** If the component does not keep its state after the root cause was looked for in the runtime and in the footer rule: record "Refuted" with what the page did, and **STOP.** Stage 2 (Tasks 27 to 31) does not start; stage 1 is the result, and the owner decides (spec 22, U1).
- [ ] **Step 7: All checks, then commit.** `git commit -m "Dev: fact U1, a hot update in a browser keeps the state of a component"`.

**Corrections after Task 3 (as built; later tasks use these):**
- `rolldown_fs_watcher` is in `[workspace.dependencies]` since Task 3 (the scratch server uses it, as a dev-dependency of `ferrobase` with `rolldown_common` and `rolldown_utils`). Task 9 adds it to the `[dependencies]` of `ferrobase` only.
- The dev build has React's development defines since Task 3 (`dev::development_defines`: `process.env.NODE_ENV`, `__DEV__`, `import.meta.env.DEV`, `PROD`, `MODE`), because React's production builds have no Fast Refresh. Task 11 moves them into `env.rs` with `EnvMode` and removes the function.
- The JSX of dev mode is `development: true` in each dev build, and `refresh` when `fast_refresh` is on.
- `runtime.js` sets `$RefreshReg$` and `$RefreshSig$` to no-ops at the start of Rolldown's runtime module: the refresh transform runs on every module, also on a library module that can run before the preamble. Task 14's runtime keeps that.
- The scratch server registers a client at its first lazy request too (before its socket's `hello`), because the engine keeps a lazy payload only for a known client.
- Browser test 1 ran on the Mac only; the Linux machine did not answer. Task 4 runs both tests on Linux first.

### Task 4: Fact U2, the preamble runs before react-dom

**Files:**
- Modify: `e2e/spike/dev-spike.spec.ts`, `crates/ferrobase-build/tests/dev_facts.rs`, the facts file, spec 22

**Interfaces:**
- Consumes: the scratch server and the preamble of Task 3 (`injectIntoGlobalHook(window)`, then `window.__hookInjected = true`).

- [ ] **Step 1: Tests.**
  - Rust, `u2_the_preamble_is_the_first_import_of_the_entry`: in the entry text of a build with `fast_refresh: true`, the first index of `injectIntoGlobalHook` is less than the first index of the text `react-dom` in a `registerModule(` line (use the id that the output gives for `react-dom/client`; read it in the output and assert on the two indexes).
  - Browser, `u2 the hook exists before react-dom starts`: after the page shows `count:0`, `expect(await page.evaluate(() => window.__hookInjected)).toBe(true)` and `expect(await page.evaluate(() => window.__REACT_DEVTOOLS_GLOBAL_HOOK__.renderers.size)).toBeGreaterThan(0)` (declare the two globals in the spec's `declare global` block). `react-dom` puts its renderer into the hook only when the hook exists at the time it starts, so a renderer in the hook proves the order.
- [ ] **Step 2: Run both.** `$BURI cargo test -p ferrobase-build --test dev_facts u2_`; then the second command of Task 3, Step 2. Expected: both pass with the code of Task 3 (the fact is true), or the browser test fails with `renderers.size` 0.
- [ ] **Step 3: Facts file and spec 22.** If false: record "Refuted"; no stop. Then Task 27 builds the refresh runtime as a second, small `Bundler` run at engine start (one entry: the preamble; output in memory at `assets/refresh.js`), `dev/html.rs` loads it with a `script type="module"` before the entry, and the entry has no preamble import. Write this into the facts file as the consequence.
- [ ] **Step 4: Commit.** `git commit -m "Dev: fact U2, the refresh hook is in place before react-dom starts"`.

**Corrections after Task 4 (as built; later tasks use these):**
- U2 is Proved (macOS and Linux); the fallback is not necessary. U1's browser test passed on Linux in the same run.
- The preamble of Task 3 did not set `window.__hookInjected`; Task 4 adds `window.__hookInjected = true;` after `injectIntoGlobalHook(window)`. It is a mark for the spike test only: Task 27's preamble does not keep it (Task 14 deletes the spike).
- The page check of the browser test is `__rolldown_runtime__.refresh._getMountedRootCount() > 0`, not `__REACT_DEVTOOLS_GLOBAL_HOOK__.renderers.size > 0`. The hook that `react-refresh` 0.14.2 makes, when no DevTools are in the page, keeps nothing in `renderers` (its `inject` only returns the next id), so the size is 0 also in the correct order. The refresh runtime records a mounted root only for a renderer that its hook got.
- The Rust test finds the preamble's call `.injectIntoGlobalHook(window);` as well as the first `injectIntoGlobalHook` (that text is first in `react-refresh`'s own code). The id of `react-dom/client` in the dev output is the path of the file relative to the output directory (it ends with `/node_modules/react-dom/client.js`).

**Corrections after fix round 3 (as built; later tasks use these):**
- `DevWeb` holds its engine and state in an `Arc` (a private `Core`). `change`, `full_build` and `lazy` each run in a task of their own (`tokio::spawn`) that the caller only waits for: Rolldown runs the modules of a build in tasks of its own, so a call whose future is dropped (a page that went away, an axum handler that a disconnect drops) must not stop a build half way. A panic of the task is a panic of the call. `close` waits for the turn of a running call. Task 22 needs no task of its own for a page's `lazy`.
- A repeat visit (ruling (b)) gives the output and the warnings of the last build that built (`Core::current`, set by `take_task`), not those of its own first visit: a first visit of another route between them can add files and stylesheets.
- When the build after a lazy compile fails (a rule of ours, such as D35, on a build that Rolldown passed, or an error of Rolldown), the route leaves the build: its proxy is marked as not asked for and one full build of the engine runs (`Core::drop_route`). An incremental build keeps every module of the module table, also one that is no longer reached, so a task that only loads the proxy again does not drop it. Cost: one full build for each failed first visit. Consequence for Tasks 12 and 22: the failed route is not in the graph, so a fix of its files gives no update and no error for it; the page that got the error must ask for the route again after the next good task.
- `react-refresh` beside `react-native` is found from the real `node_modules/react-native/package.json` on disk (the nearest one up from the app), not through `ctx.resolve`, which follows the web alias to `react-native-web`.
- The tests of ruling (b) show "did not wait" by `lazy_waits`; `builds_ended` can now rise before the caller resumes.
- The scratch server acknowledges each `hello` and `delivered` frame (`{"t":"ack","of":…}`); its shell has `__ferrobase_dev__.settled()`, which the U1 test awaits before it changes the file. The spike tests have no raised time-out.

### Task 5: Fact U5, the size of the first patch of a shared component

**Files:**
- Create: `crates/ferrobase-build/tests/dev_numbers.rs`
- Modify: the facts file, spec 22

**Interfaces:**
- Consumes: `tests/support/generate_app.rs` (`Spec`, `generate_app(dir, &Spec)`, `link_node_modules(app, repo_root)`), as `crates/ferrobase/tests/build_numbers.rs` uses it (`#[path = "support/generate_app.rs"] mod generate_app;`).

- [ ] **Step 1: The measurement test.** `#[tokio::test] #[ignore = "a measurement: run with --ignored --nocapture"] async fn u5_the_first_patch_of_a_shared_component`: generate the app of 300 routes; `DevWeb::start` with `fast_refresh: true`; register `c1`; change the text of the first shared component file; print `patch_bytes=<n> carried_modules=<count of "registerFactory(">  task_ms=<n>`; then change it again and print the same three numbers for the second patch. Assert only: both updates are `Patch`, and the code holds the changed text.
- [ ] **Step 2: Run.** `$BURI cargo test --release -p ferrobase-build --test dev_numbers -- --ignored --nocapture u5_`.
- [ ] **Step 3: Facts file.** Record the six numbers. The owner's rule for "small enough" is not a number of this plan: record "Proved" when the first patch carries only the changed module and the modules that import it up to the route files; record "Refuted" when it carries each module of the app that reaches the file (the entry and all routes). If "Refuted": no stop (D14 names the fallback); Task 27 then adds `import.meta.hot.accept();` after the footer of each module in which an Oxc parse (`oxc::parser`, as `env::scan_env_uses` parses) finds an exported function or class whose name starts with an upper-case letter, and Task 28's rule 4 has only its second bullet.
- [ ] **Step 4: Commit.** `git commit -m "Dev: fact U5, the numbers of the first patch of a shared component"`.

**Corrections after Task 5 (as built; later tasks use these):**
- U5 is Proved. No static `accept` is necessary (no change to Tasks 27 and 28).
- The routes are lazy (U3), so a patch carries only modules that the page holds. The test measures two pages: one that opened only the home page, and one that opened every route. Each visit is reported as delivered. Each page registers `c1` and opens routes before the change.
- `dev_numbers.rs` exists since Task 5, with `u5_the_first_patch_of_a_shared_component` and `drop_route_the_cost_of_a_failed_first_visit`. Later number tests go into the same file.
- For Task 22: the first patch of each page also carries `\0virtual:one-entry` (about 75 to 95 KB in the app of 300 routes), because the engine has no record that the page holds the modules of the first build.
: Tasks 3 to 5.** The scratch server is an example of the crate, not a command.

### Task 6: Fact U6, the transform hook runs only for the changed modules

**Files:**
- Modify: `crates/ferrobase-build/tests/dev_facts.rs`, the facts file, spec 22

- [ ] **Step 1: Tests (the code exists from Task 1; the tests must pass or refute).**
  - `u6_a_task_transforms_only_the_changed_module`: after the first build (whose `transformed` holds `app/index.tsx`, `app/_layout.tsx` and more than 10 entries), a change of `lib/shared.ts` (a file that `app/index.tsx` imports; the test adds it before the start) gives `transformed == ["lib/shared.ts"]`.
  - `u6_the_compiler_counts_are_of_the_task`: on a copy of `tests/fixture-react-compiler` with `cache: Some(<temp>/cache)`: the first task has `react_compiler.compiled_files >= 1` and `cache_misses >= 1`; a change of the text inside `app/memo.tsx` gives `compiled_files == 1`, `cache_misses == 1`, `cache_hits == 0`, and exactly one new file below `<temp>/cache/react-compiler` (count the files before and after); a second `DevWeb::start` on the same cache directory gives `cache_hits >= 1` and `cache_misses == 0`.
- [ ] **Step 2: Run.** `$BURI cargo test -p ferrobase-build --test dev_facts u6_`. Expected: `2 passed`.
- [ ] **Step 3: Facts file and spec 22.** If the hook runs for more modules than the changed ones, or the step cannot give its tally for one task: record "Refuted" and **STOP.** The fallback removes `reactCompiler` from the `built` event (spec 5), which is a contract of the product.
- [ ] **Step 4: Commit.** `git commit -m "Dev: fact U6, a task transforms and compiles only the changed module"`.

**Corrections after Task 6 (as built; later tasks use these):**
- U6 is Changed, not Refuted: the `built` event keeps `reactCompiler`.
- The engine runs the hook two times on each changed module in one task (the HMR stage, then the rebuild). `Step::run_marked` counts a module that it reads again with the same text one time until `finish` (`STEP_VERSION` 12).
- With no cache, the compiler still runs two times for each changed file in a task. The dev session should give the engine a cache directory.
- The tests open their routes first (U3): the first build holds no route, so it compiles no app file. The changed file of the first test is `lib/u6.ts`, because `lib/shared.tsx` exists in `tests/fixture-routes`.
- The second engine in the compiler test gets its hit from a change back to the text that the first engine's visit compiled. A lazy visit gives no compiler counts to its caller.

**Corrections after fix round 4 (as built; later tasks use these):**
- A route that a visit gave to a page (`Core::held`) never leaves the build. When its build fails for another page, or for the same page asking again, the error stays an error for the pages that hold it, and its fix reaches them as a patch. Only a route that no page holds is taken out (`Core::drop_route`).
- After a failed compile, the proxy is still marked as not asked for. That takes no route out of the graph, so a held route stays there too. A test guards it.
- The Rust test of U2 checks that the preamble's call is a plain top-level statement before the registration of `react-dom/client`. It pins the text and the order. The browser test proves what runs.
- For Tasks 12 and 22: `dev_spike.rs` runs `change` in its watch-loop task, so a panic in a build ends that loop with no message, and the server stops building. The dev session must not do this:
  - it restarts the loop, or reports a dead loop as an error event and stops;
  - a test injects a panic in the middle of a build (a plugin hook that panics once) and shows the engine's state after it: the next batch builds, or the session reports the failure.
  - `DevWeb` resumes a task's panic in its caller (fix round 3), so the session's loop sees the panic.

### Task 7: Fact U9, the source map of a patch and of a lazy chunk

**Files:**
- Modify: `crates/ferrobase-build/tests/dev_facts.rs`, `crates/ferrobase-build/src/dev.rs`, the facts file, spec 22

**Interfaces:**
- Consumes: `oxc_sourcemap::SourceMap::from_json_string`, `lookup_table`/`lookup_source_view_token` as `react_compiler.rs` (tests, `the_steps_map_gives_the_place_of_the_source_or_no_source`, line 1191) uses them; `web::map_source_name`.

- [ ] **Step 1: Tests.** On the copy of `tests/fixture-react-compiler` (React Compiler on):
  - `u9_a_patch_maps_a_line_of_a_compiled_component_to_its_source_line`: change `app/memo.tsx` so that line 12 of the new text is `    throw new Error('U9_THROW')` inside a compiled component (the test writes the whole file, so the line number is known); in the patch code find the line and column of `U9_THROW`; the map of the patch (`Patch::map`) gives the source `app/memo.tsx`, line 12. No source name of the map is absolute or starts with `..`.
  - `u9_a_lazy_chunk_maps_the_same_way`: the same assertion for `LazyChunk::map` of the route `app/memo.tsx` before the change.
- [ ] **Step 2: Run; make the names right.** If the sources of a patch map are absolute, `dev.rs` renames them with `map_source_name(app, Path::new(""), source)` after it parses the map (a patch has no map directory). Expected after that: `2 passed`.
- [ ] **Step 3: Facts file and spec 22.** If a map gives a wrong line after the chain was read (the compiler's map, `HookTransformOutputMap`, the footer, the HMR finalizer): record "Refuted" and **STOP.** The fallback (no maps for patches, a README sentence) changes what a developer sees in the debugger.
- [ ] **Step 4: Commit.** `git commit -m "Dev: fact U9, the source maps of a patch and of a lazy chunk"`.

**Corrections after Task 7 (as built; later tasks use these):**
- U9 is Proved. The tests run with Fast Refresh on (the footer is in the chain). The throw is on line 12, inside an `if`, so it has 8 spaces before it.
- The dev footer of a module that the compiler did not change returns `map: null` (`HookTransformOutputMap::Null`), not an omitted map. Task 27 keeps this when it moves the footer to `preamble.rs`: an omitted map takes all mappings of the module.
- The names of a patch's map are already relative to the app, so `dev.rs` renames nothing.
- A third test, `u9_a_module_that_the_compiler_leaves_maps_the_same_way`, covers a module with no component.

### Task 8: Fact U8, the memory of a long session

**Files:**
- Create: `crates/ferrobase/tests/dev_numbers.rs`
- Modify: the facts file, spec 22

- [ ] **Step 1: The measurement test.** `#[tokio::test] #[ignore = "a measurement: run with --ignored --nocapture"] async fn u8_two_hundred_changes`: `DevWeb::start` on a copy of the example app (`common::example_copy()`); register `c1`; 200 times: write `app/index.tsx` with a counter in a comment and in a string of the component, `change`, assert `build` is `Ok` and the update is a `Patch` whose code holds the counter; print `ferrobase::memory::peak_resident_bytes()` after the tasks 1, 10, 50, 100 and 200 as `after=<n> peak_resident_bytes=<bytes>`.
  The memory sink of `DevWeb` (Task 1) keeps each asset of the session, also one that no module imports any more. To measure it, each change also writes `app/u8-<n>.png` (64 bytes, the counter in them) and makes `app/index.tsx` import that file in place of the one before; add to `DevWeb` the hidden `fn sink_size(&self) -> (usize, usize)` (the count of files and of bytes) and print `sink_files=<n> sink_bytes=<bytes>` on the same five lines. If `sink_files` grows with the count of tasks: record it in the facts file, and Task 12 gives `take_task` the rule "the sink keeps only the assets of the modules of the current graph" (a test: an asset whose import was removed is not in `DevOutput::files` after the next task).
- [ ] **Step 2: Run.** `$BURI cargo test --release -p ferrobase --test dev_numbers -- --ignored --nocapture u8_`.
- [ ] **Step 3: Facts file.** Record the five numbers and the growth for each task between 100 and 200. No stop. If the growth between task 100 and task 200 is more than the growth between task 10 and task 100 for each task (it does not level off): record "Refuted", and Task 23 adds the rule "a new engine after 500 tasks" to the loop (the constant `ENGINE_TASK_LIMIT: usize = 500` in `session.rs`, with the test `the_engine_is_made_again_after_its_task_limit` that sets the limit to 3 through `SessionOptions`).
- [ ] **Step 4: Commit.** `git commit -m "Dev: fact U8, the resident size after 200 changes"`.

**Corrections after Task 8 (as built; later tasks use these):**
- U8 is Proved. Task 23 adds no engine task limit.
- `DevWeb` has hidden `sink_size()` and `kept()`. `kept()` returns the engine's modules, the held routes, the importers and resolutions of the record, and the parsed modules of the importer search. Task 12 uses them in its tests of the stores.
- **Task 12:** the asset sink keeps one file for each asset that a task added, also after no module imports it (201 files after 200 tasks). Task 12 gives `take_task` the rule "the sink keeps only the assets of the modules of the current graph", with the brief's test.
- **Task 23:** the engine's module list keeps each module id that it held (+1 for each new file; 1,152 after 200 tasks that each added an image). Task 23 measures whether a full build empties it. If it does not, the session may start a new engine after many new module ids.
- **Routes are lazy:** the page opens the home page before the changes.
- **New controls:** `u8_two_hundred_changes_of_text_only` and `u8_a_thousand_changes_of_text_only` show the resident size when no store grows. The test reads the resident size now (`ps`) as well as the peak.

**Corrections after the group review of Tasks 5 to 8 (the fix round "Group 3 fixes"; later tasks use these):**
- **U5 is pinned** by `u5_a_patch_of_a_shared_component_carries_the_changed_module_and_then_only_it` (`tests/dev_facts.rs`, not ignored). The first patch carries the changed module and the virtual entry, and the next one carries the changed module only. With `DevWeb::delivered` as a no-op, the test fails.
- **A route is held by a client.** `Core::held` maps each client to its routes. `DevWeb::remove_client(id)` calls the engine's `remove_client`, and the page then holds no route. A route stays in the build after a failure only while some client holds it. Each page load is a new client, so a reload is a new client plus `remove_client` of the old one.
  - **Task 22 must call `remove_client` when a page's socket closes.** Else the routes of every page that closed stay held, and one broken route blocks each first visit of other routes until its fix.
  - A repeat visit (ruling (b)) records the route for the client that asks. So the insert on that path is necessary: it is not the redundant line that the review named.
- `Kept`, `kept()`, `sink_size()` and `AssetSink::size` exist only with the feature `test-support` (the test crates have it). `held_routes` counts each held route once, and two tests assert it.
- The plugin's other edits return `map: null`, never an omitted map. These edits are the uniwind config suffix, the patches of the web (`depfix`) and One's server-only module. One's import is replaced by a class padded to the same length, so no position moves. Tests: `u9_a_dependency_that_the_plugin_patches_keeps_its_mappings` and `u9_the_config_module_of_uniwind_keeps_its_mappings`.
- **Task 23 (memory on Linux):** the growth of the resident size on Linux comes from glibc's per-thread arenas. With `GLIBC_TUNABLES=glibc.malloc.arena_max=1`, it stays flat at about 360 MB over 1000 tasks. Task 23 sets a malloc arena limit for the server on Linux, or uses another allocator, then measures U8 again with `crates/ferrobase/tests/dev_numbers.rs`.

**PR group 3: Tasks 6 to 8.**

### Task 9: Fact U10, the watcher

**Files:**
- Create: `crates/ferrobase/src/dev/mod.rs`, `crates/ferrobase/src/dev/change.rs`, `crates/ferrobase/src/dev/watcher.rs`, `crates/ferrobase/tests/dev_watcher.rs`
- Modify: `Cargo.toml` (`rolldown_fs_watcher = "=1.3.2"` in `[workspace.dependencies]`: Task 1 left it out, because Cargo warns about a workspace dependency that no crate uses), `crates/ferrobase/Cargo.toml` (`rolldown_fs_watcher.workspace = true`, `rolldown_common.workspace = true`, `rolldown_utils.workspace = true`), `crates/ferrobase/src/lib.rs` (`pub mod dev;`), `.github/workflows/ci.yml`, the facts file, spec 22

**Interfaces:**
- Consumes: `rolldown_fs_watcher-1.3.2`: `FsWatcher::new<F: FsEventHandler>(event_handler: F, config: &FsWatcherConfig) -> BuildResult<Self>` (`watcher.rs:23`), `watch_paths<P: AsRef<Path>>(&mut self, paths: impl IntoIterator<Item = P>, is_wanted: impl FnMut(&Path) -> bool) -> BuildResult<()>` (:36), `trait FsEventHandler: Send + 'static { fn handle_events(&mut self, events: Vec<FsEvent>); }` (`event.rs:17`), `FsEvent { path: PathBuf, kind: WatcherChangeKind }`, `FsWatcherConfig { enabled, debounce_delay, poll_interval, compare_contents_for_polling, debounce_tick_rate, use_polling, use_debounce, ignored: Option<Vec<StringOrRegex>>, cwd }` (`config.rs:10`); `rolldown_utils::pattern_filter::StringOrRegex`; `ferrobase_build::dev::{ChangeKind, FileChange}`.
- Produces:

```rust
// crates/ferrobase/src/dev/change.rs
pub use ferrobase_build::dev::{ChangeKind, FileChange};
/// The batches that wait, oldest first. Never empty.
pub type Waiting = Vec<Vec<FileChange>>;
/// Where the session gets its changes.
pub trait ChangeSource: Send {
    /// The batches that wait now; when none waits, the next one. `None` when the source ended.
    fn next(&mut self) -> std::pin::Pin<Box<dyn Future<Output = Option<Waiting>> + Send + '_>>;
}
// crates/ferrobase/src/dev/watcher.rs
pub struct WatchRoots { pub app: PathBuf, pub linked: Vec<PathBuf>, pub ignored: Vec<PathBuf> }
/// The debounce of the watcher, inside the change source (spec 7).
pub const DEBOUNCE_MS: u64 = 20;
pub struct WatcherSource { /* the FsWatcher (kept alive), an unbounded receiver */ }
impl WatcherSource {
    /// Watches `roots.app` and each `roots.linked` directory with everything below. Not watched: `node_modules`, `.git`,
    /// each directory of `roots.ignored`, and each directory that holds a `CACHEDIR.TAG`.
    pub fn start(roots: &WatchRoots, poll: bool) -> anyhow::Result<WatcherSource>;
}
impl ChangeSource for WatcherSource { /* recv one, then try_recv the rest */ }
```

- [ ] **Step 1: Tests (they fail: no `dev` module).** `tests/dev_watcher.rs`. Each test makes a temporary directory, canonical, starts the source, and uses `async fn batch_with(source: &mut WatcherSource, path: &Path) -> Vec<FileChange>`, which calls `next()` until a batch names `path` and returns all changes seen until then (the hang guard is the test harness's own: `#[tokio::test]` with no time-out; a watcher that gives nothing is a hung test, which CI's job limit ends; no deadline in the test).
  - `a_file_write_names_the_file`: write `a.txt`; the changes have `a.txt` with `Create`; write it again; `Update`.
  - `a_rename_over_a_file_names_the_file`: write `b.tmp`, rename it to `a.txt` (which exists); a change names `a.txt`.
  - `a_delete_names_the_file`: `Delete` for `a.txt`.
  - `a_file_in_a_new_directory_names_the_file`: `create_dir_all("new/deep")`, write `new/deep/x.ts`; a change names it.
  - `a_write_under_node_modules_gives_no_batch`: write `node_modules/p/index.js`, then `after.txt`; the changes that `batch_with(after.txt)` returns hold no path with a `node_modules` component.
  - `a_write_under_a_tagged_directory_gives_no_batch`: `cache/CACHEDIR.TAG` exists before the start; write `cache/x`, then `after.txt`; no path below `cache`. Then make `late/CACHEDIR.TAG` and `late/y` after the start, then `after2.txt`: no path below `late` except `late/CACHEDIR.TAG` itself.
  - `a_write_in_an_ignored_directory_gives_no_batch`: `roots.ignored = [dir/data]`.
  - `the_poll_mode_names_a_file`: `start(roots, true)`; `a_file_write_names_the_file` again.
  - `a_linked_directory_is_watched`: `roots.linked = [other]`; a write in `other/schema.ts` is named.
  - Required by the review of Task 1 (a rename is one batch of a delete and a create, which this watcher gives): in `crates/ferrobase-build/tests/dev_facts.rs`, `a_rename_of_an_imported_module_is_as_production`, three cases on `tests/fixture-routes`, each compared with `ferrobase build` of the final state (code, message, file, line, column of each diagnostic). Start: `lib/y.ts` = `export const yes = 1\nexport const nope = 2\n`, `lib/x.ts` = `import { nope } from './y'\nexport const x = nope\n`, imported by `app/index.tsx`; the page opens the home page. (i3) One batch `[Delete lib/y.ts, Create lib/y.tsx]`, `lib/y.tsx` = `export const yes = 1\n`: production gives `missing_export` at `lib/x.ts:1:10` ("not exported by lib/y.tsx"). (i8) The same batch with `lib/y.tsx` = `export const yes = 1\nexport const nope = 2\n`, then a change of `app/_layout.tsx`, then a change of `lib/x.ts`: production builds after each step. (i9) The batch of i3, then two changes of `app/_layout.tsx`: production gives the error of i3 after each step. Dev mode at d9c4a30 gives `unresolved_entry` "Cannot resolve entry module lib/y.ts." for each of them. The test fails until `DevWeb` handles the batch (Task 12 owns the fix in `dev.rs`: for example a full build when a batch deletes a module that the graph holds); Task 9 adds the test and records the failure in its report, and Task 12 does not start its stage until the test passes.
- [ ] **Step 2: Run; expect the compile error.** `$BURI cargo test -p ferrobase --test dev_watcher`.
- [ ] **Step 3: Implement.** `FsWatcherConfig { enabled: true, use_debounce: true, debounce_delay: DEBOUNCE_MS, use_polling: poll, poll_interval: 100, ignored: Some(vec![StringOrRegex::String("**/node_modules".into()), StringOrRegex::String("**/.git".into())] + one absolute pattern for each ignored and each tagged directory found by a walk at start), cwd: roots.app.clone(), ..Default::default() }`. The handler maps each `FsEvent` to a `FileChange`, drops a change whose path has an ancestor inside the roots with a `CACHEDIR.TAG` (a `Path::exists` for each ancestor up to the root; the result for a directory is kept in a `HashMap` of the handler), and sends the batch when it is not empty. `next`: `recv().await`, then `try_recv()` until empty.
- [ ] **Step 4: Run on Linux and on the Mac.** `$BURI cargo test -p ferrobase --test dev_watcher`; then the Mac command of Global Constraints. Expected on both: `9 passed`.
- [ ] **Step 5: CI.** `ci.yml`, job `rust`: no change is needed for the part `rest` (it runs `-p ferrobase`); confirm by reading the `cargo test` step that `dev_watcher` is in the `rest` part on the three targets, and write that sentence into the facts file.
- [ ] **Step 6: Facts file and spec 22.** If the library watches `node_modules` on one target or misses a file in a new directory: record "Refuted"; no stop (D5 names the fallback): `watcher.rs` then uses the crate `rolldown-notify` (11.0.1, the version of `Cargo.lock`) with its recursive mode and our own map of event kinds to `ChangeKind`; the tests do not change.
- [ ] **Step 7: All checks, then commit.** `git commit -m "Dev: fact U10, the file watcher as a change source"`.

**Corrections after Task 9 (as built; later tasks use these):**
- U10 is Proved on Linux and macOS. The fallback (`rolldown-notify` directly) is not necessary.
- The patterns are `**/node_modules/**`, `**/.git/**`, and `<directory>/**` for each ignored and each tagged directory (a glob literal, with the glob syntax escaped). The library ignores a directory only when the glob matches every path below it: with `**/node_modules`, FSEvents reports the files below it.
- The handler keeps the set of the watched files that exist (a walk at the start, then each event). A `Create` of a file in the set is an `Update`: FSEvents keeps the flag "created" of a path, so on macOS a later write of a file that was created during the session came as `Create`, and the Routes class of spec 7 would give a full build and a reload for each save of a new route file. A rename over a file is an `Update` too.
- The handler checks for a `CACHEDIR.TAG` with `Path::is_file`, and an event of a tag file clears the kept answer of its directory (a tag made after the start).
- `walkdir` is a dependency of `ferrobase` (the walk at the start). `rolldown_fs_watcher`, `rolldown_common` and `rolldown_utils` moved from the dev-dependencies of `ferrobase` to its dependencies (the scratch server uses them from there).
- `WatcherSource::start` fails when the library did not watch a root (`FsWatcher::watch_paths` skips a path that it cannot watch and tries it again only at a next call).
- **The red test of Task 12.** `a_rename_of_an_imported_module_is_as_production` is in `crates/ferrobase-build/tests/dev_rename.rs`, not in `dev_facts.rs`: it fails (each case, at its first step, with `unresolved_entry`; the later steps of i8 and i9 give production's result). The fix is not in the change source: the batch is the delete and the create that the file system gave, and the merge of spec 7 joins kinds of one path only. `crates/ferrobase-build/Cargo.toml` declares the target with `test = false`, so `cargo test` (and CI) does not build or run it, and `cargo clippy --all-targets` does not check it. Run it with `cargo test -p ferrobase-build --test dev_rename`; check it with `cargo clippy -p ferrobase-build --test dev_rename`. **Task 12:** fix `DevWeb` so that the test passes, then move the test into `tests/dev_facts.rs`, delete `tests/dev_rename.rs` and its `[[test]]` table. Task 12 does not start its stage until the test passes.

### Task 10: Fact U7, the backend starts again in the process

**Files:**
- Modify: `crates/ferrobase-sync/src/server.rs`, `crates/ferrobase-sync/src/test_support.rs`, `crates/ferrobase-data/src/database.rs`, the facts file, spec 22
- Create: `crates/ferrobase-sync/tests/restart_in_process.rs`

**Interfaces:**
- Consumes: `Hub` (`server.rs:269`), `Feed { commits, _closer: oneshot::Sender<()> }` (:247), `dropped_by_hub` (:2860), `serve(socket, hub, id, _slot)` (:2923), `upgrade` (:702), `origin_allowed` (:774); `Database` (`database.rs:1406`, `writer_thread: Option<JoinHandle<()>>`, `impl Drop` :3134); `test_support::{start, Client, TestServer}`, `Client::connect_resuming(port, user, resume) -> (Client, Value)`, `Client::read_close() -> Option<(u16, String)>`.
- Produces:

```rust
// crates/ferrobase-sync/src/server.rs
/// The close code of a server that starts its backend again: the client connects again and resumes.
pub const CLOSE_SERVICE_RESTART: u16 = 1012;
impl Hub {
    /// Closes each socket with `code` and `reason`, takes no new `hello`, and returns when each connection task has ended.
    pub async fn close_all(&self, code: u16, reason: &'static str);
}
/// The upgrade of the sync socket for `hub`, for a router that chooses the hub for each request.
pub async fn upgrade_on(hub: Arc<Hub>, request: Request) -> Response;
/// (was private) True for an `http(s)` origin whose host is `localhost`, `127.0.0.1` or `[::1]`, with an optional port.
pub fn origin_allowed(origin: &str) -> bool;
// crates/ferrobase-data/src/database.rs
impl Database {
    /// Stops the writer thread and waits for its end. After it each write gives `WriterError::Stopped`; a read still works.
    /// The drop does the same. A second call does nothing.
    pub fn shutdown(&self);
}
```

- [ ] **Step 1: Tests (they fail: `close_all` and `shutdown` do not exist).** `tests/restart_in_process.rs`, with the feature `test-support`:
  - `close_all_closes_each_socket_with_1012_and_ends_each_task`: two clients after `hello`, one before `hello`; `hub.close_all(CLOSE_SERVICE_RESTART, "backend_restart").await`; each client's `read_close()` is `Some((1012, "backend_restart".into()))`; `hub.open_sockets() == 0` and `hub.connection_count() == 0` directly after the await (no wait).
  - `after_shutdown_the_same_directory_opens_and_a_client_resumes_with_deltas`: a client subscribes and gets a snapshot; a write commits; `close_all`; `database.shutdown()`; `Database::open` on the same directory with a new hub with the same schema version (`TestServer::serve_again` shows the calls; add `TestServer::restart_in_process(&mut self)` that does these steps on the same listener); the client connects again with `connect_resuming(port, user, Some(<session of the first ready>))`; its `ready` has `resumed: true`; a second write gives it a `delta`, not a `snapshot`.
  - `a_write_after_shutdown_is_stopped_and_a_read_works`: `database.write(..)` gives `Err(WriteError::…Stopped…)` (match the variant that `write` gives for a stopped writer; read it at `database.rs:3032`) and `database.seq()` is `Ok`.
  - `a_socket_that_upgrades_during_close_all_is_closed_too`: `hub.close_all` is awaited in a task while a third client connects raw; that client's `read_close()` is `Some((1012, _))` or its upgrade gets 503; never a `ready`.
- [ ] **Step 2: Run; expect the compile errors.** `$BURI cargo test -p ferrobase-sync --test restart_in_process`.
- [ ] **Step 3: Implement.** `Feed::_closer` becomes `closer: oneshot::Sender<(u16, &'static str)>`; `dropped_by_hub` returns `(u16, &'static str)`: the value that was sent, or `(CLOSE_TRY_AGAIN, "fell_behind")` when the sender was dropped (the behaviour of today). The hub gets `closing: AtomicBool` (set by `close_all`; `upgrade` then answers 503, and a `hello` closes with the code) and `tasks: Mutex<tokio::task::JoinSet<()>>`: `upgrade` spawns each connection task into the set, and each socket before `hello` also selects on a `tokio::sync::watch::Receiver<Option<(u16, &'static str)>>` of the hub. `close_all`: set `closing`, send the pair on the watch channel, drain `connections` and send the pair on each `closer`, then `while set.join_next().await.is_some() {}`. `upgrade_on` is the body of `upgrade` with the hub as a parameter; `upgrade` calls it. `Database`: `writer_thread: Mutex<Option<JoinHandle<()>>>`; `shutdown` sends `WriterCommand::Shutdown` and joins the taken handle; `Drop` calls `shutdown`.
- [ ] **Step 4: Run.** `$BURI cargo test -p ferrobase-sync -p ferrobase-data`. Expected: all pass, with the four new tests.
- [ ] **Step 5: Facts file and spec 22.** If a client cannot resume after the restart, or the writer thread does not end while a connection task lives: record "Refuted" and **STOP.** The fallback (a child process for the backend, with the listener in the parent) changes the process model of `ferrobase dev`, Tasks 20, 23, 24 and 25.
- [ ] **Step 6: All checks, then commit.** `git commit -m "Sync: fact U7, close each socket and stop the database for a restart in the process"`.

**Corrections after Task 10 (as built; later tasks use these):**
- U7 is Proved on Linux and macOS. The fallback (a child process for the backend) is not necessary.
- `main` (PR 19: the places come back before the close frame, `--max-closing-sockets`) was merged into the branch before the task. `close_all` closes each socket through that `close`.
- The hub has no `closing: AtomicBool`. The value of the watch channel `stop` is that state. `upgrade_on` checks it and spawns the task under the lock of the `JoinSet`. `register` (at `hello`) checks it under the lock of the connections, and a refused `hello` closes with the code of `close_all` and gets no `ready`. Each connection task selects on `stop`, also after `hello`.
- The test server serves each upgrade through `upgrade_on` with a cell of the current hub. `TestServer::restart_in_process` keeps the port. Its database opens with `Options::default()` hooks, as `TestServer::restart` does.
- `Hub::schema_version` is `pub(crate)` (the test server reads it for the new hub).
- For Task 20: a hub after `close_all` refuses every upgrade (503). The router of `dev` must give each upgrade to the new hub as soon as it is attached.

**PR group 4: Tasks 9 and 10.** `Hub::close_all`, `upgrade_on` and `Database::shutdown` have no caller in the product yet; `serve` does not change.

---

## Part B: stage 1 (the command, the watcher, the incremental rebuild, full reload, stylesheet update, the overlay, the backend procedure)

In stage 1 the session never sends an `update` with a `js` part: `SessionOptions::fast_refresh` is `false` until Task 30, so rule 5 of spec 10 turns each patch into `reload`.

### Task 11: The dev mode of the build: env files, defines, `Build::WebDev`

The memory sink is not part of this task: Task 1 made it (`AssetSink::memory()`, `AssetSink::files()`, the unit test `a_memory_sink_keeps_the_bytes_and_writes_no_file`), and `DevWeb` uses it. Do not create it again.

**Files:**
- Modify: `crates/ferrobase-build/src/env.rs`, `react_compiler.rs`, `react_compiler/cache.rs`, `web.rs`, `native/mod.rs` (the callers of `PublicEnv::load` and `client_defines`), `dev.rs`
- Test: unit tests in `env.rs`, `react_compiler.rs`

**Interfaces:**
- Consumes: `PublicEnv::load(app: &Path, process: &BuildEnv) -> Result<Self, BuildError>` (`env.rs:209`), `client_defines(target: ClientTarget, app_name: &str, public: &PublicEnv) -> Vec<(String, String)>` (:315), `react_compiler::Build::{Web, Native}` (:743), `cache::STEP_VERSION`.
- Produces:

```rust
// env.rs
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EnvMode { Production, Development }
impl PublicEnv { pub(crate) fn load(app: &Path, process: &BuildEnv, mode: EnvMode) -> Result<Self, BuildError>; }
pub(crate) fn client_defines(target: ClientTarget, app_name: &str, public: &PublicEnv, mode: EnvMode) -> Vec<(String, String)>;
// react_compiler.rs
pub(crate) enum Build { Web, Native, /** The web build of dev mode: the options of `Web`. */ WebDev }
```

- [ ] **Step 1: Tests (they fail to compile: `EnvMode` does not exist).**
  - `env.rs`, `the_development_files_are_read_and_a_later_file_wins`: files `.env` (`FERROBASE_PUBLIC_A=1`, `FERROBASE_PUBLIC_B=1`), `.env.development` (`B=2`, `C=2` with the prefix), `.env.local` (`C=3`), `.env.development.local` (`A=4`), `.env.production` (`FERROBASE_PUBLIC_D=9`): `Development` gives `A=4, B=2, C=3` and no `D`; the process environment `FERROBASE_PUBLIC_B=7` wins over each file; `Production` gives `A=1, B=1, D=9` (as today).
  - `a_secret_of_env_local_is_not_defined`: `.env.local` with `SECRET=abc123xyz` and `FERROBASE_PUBLIC_X=1`; no value of `client_defines(Web, "app", &public, Development)` holds `abc123xyz`.
  - `the_development_defines_have_the_mode`: `process.env.NODE_ENV` and `import.meta.env.MODE` are `"development"`, `__DEV__` and `import.meta.env.DEV` are `true`, `import.meta.env.PROD` is `false`; with `Production` the five values are those of today (the existing test `the_defines_are_sorted_and_hold_only_the_allow_list_and_the_public_values` still passes with `EnvMode::Production`).
  - `react_compiler.rs`, `the_dev_build_has_the_options_and_the_key_of_the_web_build`: `Build::WebDev.options() == Build::Web.options()`, `key_text` equal, `worklet_directives()` false.
- [ ] **Step 2: Run; expect the compile errors.** `$BURI cargo test -p ferrobase-build --lib env:: react_compiler::`.
- [ ] **Step 3: Implement.** `ENV_FILES` becomes a function of the mode: production `[".env.production", ".env"]` (first wins, as now); development reads `.env`, `.env.development`, `.env.local`, `.env.development.local` in this order and a later file replaces the value of an earlier one; the process environment wins in both. `client_defines`: the five fixed values and `NODE_ENV` of `one_client_env` follow the mode. `web.rs`: `Mode::Dev` uses `EnvMode::Development` and `Build::WebDev` (it uses `AssetSink::memory()` since Task 1). The test that records the hash of the step's files fails and names the new hash: add 1 to `STEP_VERSION` in `react_compiler/cache.rs` and record the hash as its failure text says.
- [ ] **Step 4: Run.** `$BURI cargo test -p ferrobase-build`. Expected: all pass; `dev_facts` `u4_the_first_build_has_the_entry_the_css_stub_and_an_asset` still finds its `assets/logo-` key.
- [ ] **Step 5: All checks, then commit.** `git commit -m "Build: the env files and the defines of dev mode"`.

**Corrections after Task 11 (as built; later tasks use these):**
- `env_files(mode)` lists the files from the lowest precedence to the highest, and a later file replaces an earlier value in both modes. Production is `[".env", ".env.production"]`, which gives the same values as the old "first wins" list `[".env.production", ".env"]`. The process environment is applied last and wins.
- `web::Mode` has `env_mode()` and `compiler_build()`: `Mode::Dev` gives `EnvMode::Development` and `Build::WebDev`. `dev::development_defines` is gone; `DevWeb::start` calls `client_defines(…, EnvMode::Development)`. Every form of `NODE_ENV` (`process.env`, `globalThis.process.env`, `global.process.env`, `import.meta.env`) follows the mode.
- `STEP_VERSION` is 13. The recorded build id of `fixture-routes` did not change.

**Corrections after the group review of Tasks 9 and 10 (the fix round "Group 4 fixes"; later tasks use these):**
- **Watcher:** a directory that goes (a delete, or a rename) gives one `Delete` of the directory only, on both systems. The handler now forgets every known file below it, so that a new file at one of their paths is a `Create`. The tests of the review's cases are in `crates/ferrobase/tests/dev_watcher.rs` (18 tests):
  - a deleted directory, and a renamed one;
  - a rename across directories;
  - a symlink;
  - many small writes;
  - a burst of saves;
  - `.git`;
  - a root that cannot be watched (missing, or under `node_modules`);
  - a root with mode 000: an error on Linux; a start on macOS, which spec 7 now states.
- **Task 15 (required):** the merge must expand the `Delete` of a directory to each path below it that the session knows (the modules of the engine, the files of the classes). Otherwise the engine keeps modules of a directory that is gone. Test: `rm -rf lib`, then the batch, gives a delete of each module under `lib`.
- **`DevWeb` holds a route only for a registered client.** `register_client` adds the client's entry, and `remove_client` removes it. A `lazy` call for a client that is not registered, or that went while the call ran, holds nothing. The test hook `hold_lazy_ends` (feature `test-support`) makes the race of the second case deterministic. Task 22 calls `register_client` before the first `lazy` of a page and `remove_client` when its socket closes.
- **`Database::shutdown`** stops the writer. Then it waits for each query that holds a reader, and closes every reader. A read after it still works, on a connection that closes with the read. `Database::open_connections()` (with `test-support`) is 0 after a restart in the process.
- **Tasks 20 and 23 (and part 3a):** when part 3a's mark of a clean stop merges, `Database::shutdown` must write it. A restart in the process is a clean stop of the old database.
- **`dev_rename`** keeps `test = false`, and CI's part `rest` now also runs `cargo clippy -p ferrobase-build --test dev_rename`. So the red test stays compiled and checked, and runs only on request. Task 12 removes that step with the target.

### Task 12: `DevWeb`, the engine of the product

**Files:**
- Modify: `crates/ferrobase-build/src/dev.rs`, `crates/ferrobase-build/src/lib.rs` (remove `#[doc(hidden)]`; export `dev`)
- Create: `crates/ferrobase-build/tests/dev_engine.rs`
- **Red test from Task 9 (first):** `crates/ferrobase-build/tests/dev_rename.rs`, `a_rename_of_an_imported_module_is_as_production`. It is kept out of `cargo test` by `test = false` in `crates/ferrobase-build/Cargo.toml`. Make it pass with `cargo test -p ferrobase-build --test dev_rename`, then move it into `tests/dev_facts.rs` and delete the file, its `[[test]]` table and the step `cargo clippy -p ferrobase-build --test dev_rename` of `.github/workflows/ci.yml` (see "Corrections after Task 9" and the Group 4 fixes).

**Interfaces:**
- Consumes: Tasks 1, 2, 11; `DevEngine::remove_client(&self, client_id: &str)` (`dev_engine.rs:328`), `notify_payload_delivered(&self, filename: &str)` (:342).
- Produces (added to Task 1's items):

```rust
/// What a page would get from this task: from the update of the observer client, which the engine always has.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PageChange { None, Code, Reload(String) }
pub struct Task { /* Task 1's fields, and: */ pub page_change: PageChange }
impl DevWeb {
    pub async fn remove_client(&self, client: &str);
    /// The page reports that the patch or lazy chunk `file` ran. A name that the engine did not make does nothing.
    pub async fn delivered(&self, file: &str);
    pub fn fast_refresh(&self) -> bool;
}
/// The client id of the observer. `Task::updates` never has it, and no page can use it.
pub const OBSERVER: &str = "ferrobase-observer";
```

A patch code and a lazy chunk code end with the statement `__rolldown_runtime__.payloadDelivered("<file>");` on its own line, before the `//# sourceMappingURL=` line when there is one (fact R10).

- [ ] **Step 1: Tests (`tests/dev_engine.rs`; they fail to compile: `Task::page_change`).** On a copy of `tests/fixture-routes`, client `c1` registered where a test needs updates:
  - `a_syntax_error_then_its_fix`: the error gives `build` `Err` with `code: "syntax_error"`, the file, a line and a column that are `Some`; the fix with new text gives `Patch`; then the same error again and a fix with **the bytes from before the error** gives a `Patch` too, not `Noop` (spec 10, the exception after a failed batch), and `page_change == PageChange::Code`.
  - `with_no_page_the_task_says_what_a_page_would_get`: no client; a change of a module gives `updates == []` and `page_change == PageChange::Code`; the same bytes give `PageChange::None`.
  - `the_observer_is_not_a_page`: `register_client(OBSERVER)` then a change: `updates` has no entry for `OBSERVER`; `lazy(id, OBSERVER)` gives `Err(LazyError::Unknown)`.
  - `a_patch_ends_with_the_delivery_statement_before_the_map_comment`: the last two lines of `Patch::code` are `__rolldown_runtime__.payloadDelivered("<Patch::file>");` and a line that starts with `//# sourceMappingURL=`; the same for a `LazyChunk`.
  - `a_removed_client_gets_no_update`, and `delivered` of the file name `"../x"` returns with no effect.
  - `an_asset_that_a_changed_module_imports_is_in_the_task`: a change adds `import logo from './new.png'`; `build` `Ok` has a key that starts with `assets/new-`.
  - `a_module_deleted_under_an_importer_fails_and_its_restore_builds`: delete `lib/shared.ts` (imported by `app/index.tsx`) with `ChangeKind::Delete`: `Err` with `code: "unresolved_import"` and `file: Some("app/index.tsx")`; write it again with `Create`: `Ok`.
  - `a_new_route_file_is_in_the_entry_after_a_full_build` and `a_deleted_route_file_is_gone_after_a_full_build`.
  - `two_changes_in_one_call_are_one_task`: `change(&[a, b])` gives one `Task` whose `transformed` is the two files.
- [ ] **Step 2: Run; expect the compile error.** `$BURI cargo test -p ferrobase-build --test dev_engine`.
- [ ] **Step 3: Implement.** `start` registers `OBSERVER` before `engine.run()`. `take_task` removes the observer's update from `updates`, maps it to `PageChange` (`Patch` → `Code`, `Noop` → `None`, `FullReload { reason }` → `Reload(reason)`; no update of the observer and `build` `Ok` after a `full_build` → `Reload("full build")`), and calls `engine.notify_payload_delivered(&patch.filename)` for the observer's patch so that its ship map follows. `lazy` refuses `OBSERVER`. The delivery statement is added by one function `with_delivery(code: &str, file: &str) -> String`.
- [ ] **Step 4: Run.** `$BURI cargo test -p ferrobase-build --test dev_engine --test dev_facts`. Expected: all pass.
- [ ] **Step 5: All checks, then commit.** `git commit -m "Build: DevWeb, one engine with its tasks, clients and lazy compiles"`.

**Corrections after Task 12 (as built; later tasks use these):**
- **`page_change`** is the strongest update of all the clients of the task (each page and the observer): a reload (its reason), then a patch (`Code`), else `Reload("full build")` after a full build that built with no update of the observer, else `None`. This is the ruling of Task 2 for Task 12 (the pages' own updates count), with the observer for the case of no page (spec 10). The observer holds the modules of the first build only, never a route, so with no page a change of a route module gives `None` (the cost that the ruling accepted). The test `with_no_page_the_task_says_what_a_page_would_get` changes a module of the first build (`react-refresh/runtime.js`, in a copy of the package, with Fast Refresh on) and asserts that a change of the home page with no page gives `None`. A change that gives the same output (a comment only) gives no patch to any client.
- `register_client(OBSERVER)` and `remove_client(OBSERVER)` do nothing; `lazy(_, OBSERVER)` is `LazyError::Unknown`. The observer's patch is reported as delivered in the task, so its next patch carries only what changed (test hook `observer_patch_modules`, feature `test-support`).
- `ClientUpdate::client()` gives the client id of an update.
- **A batch that deletes a module of the engine's graph** (also an editor rename or a `git checkout`: a delete and a create) runs the task, keeps the updates of its HMR stage, drops the result of its build, and runs one full build. The build after the HMR stage scans each changed file as an entry, and a deleted file has none ("Cannot resolve entry module"). The test of Task 9 now passes and is in `tests/dev_facts.rs`; `tests/dev_rename.rs`, its `[[test]]` table and its CI step are gone.
- `a_module_deleted_under_an_importer_fails_and_its_restore_builds` deletes `lib/shared.tsx` (the fixture has no `lib/shared.ts`), which `app/notes/index.tsx` imports; the error is at `app/notes/index.tsx`.
- **The asset sink keeps only the assets of the modules of the current graph** (correction after Task 8): the plugin's import of an asset records its module (`AssetSink::emit_module`), and `DevWeb` drops each file whose modules no module imports any more (`keep_live`) before it makes the output. A file that the CSS step or a stylesheet asked for stays (Task 13 decides on those).
- The counters and the test hooks of `DevWeb` (`lazy_waits`, `builds_ended`, `lazy_compile_ended`, `importer_parses`, `importers_of`, `observer_patch_modules`) exist only with the feature `test-support`. `DevWeb` and the module `dev` are no longer hidden.

**Corrections after the review of Task 12 (the fix round "Task 12 fixes"; later tasks use these; they replace the bullets above where they differ):**
- **A batch that deletes a module:** when the HMR stage of the task failed (an importer of the deleted module cannot resolve it), the task gives the HMR stage's errors (the plugin's finding first) and runs no full build. A full build that fails puts the engine in the state "full build failed", in which it runs the next change as a full build with no HMR stage, so the page would get nothing. Only when the HMR stage built does one full build run.
- **A task that builds with no update of the observer ran no HMR stage** (a `full_build`, the full build after a delete, or a change that the engine ran as a full build after a failed full build): each registered client with no update gets `FullReload { reason: "full build" }`, and `page_change` is `Reload("full build")`. The first build of `start` gives `PageChange::None`.
- **A dynamic `import()` of app code is a lazy proxy** (fact R13): `DevWeb::lazy` accepts each proxy that the engine made (its lazy entries), not only the routes. An id that no import made is still `Unknown`, and no file is read for it. Task 22 serves `/__ferrobase/dev/lazy` for these ids too.
- **The asset sink:** a module is live while it, or its lazy proxy, has an importer or a dynamic importer. `emit_module` takes the module id (with its query); a new name for a module (its file changed) drops the old file unless another module or another step holds it. A dynamic import that is removed keeps its asset until the next full build (the engine keeps the proxy's importer).
- Tests: the reviewer's probes p1 to p9 are tests of `tests/dev_engine.rs`.

### Task 13: The stylesheet of dev mode

**Files:**
- Create: `crates/ferrobase-build/src/dev/styles.rs`, `crates/ferrobase-build/tests/dev_styles.rs`, `crates/ferrobase-build/tests/fixture-dev-styles/` (a copy of the Tailwind fixture that `tests/tailwind.rs` uses with no uniwind: read its `fixture-*` path there and copy the smallest one that has `@import "tailwindcss"`)
- Modify: `crates/ferrobase-build/src/dev.rs`, `web.rs` (`tailwind_styles` becomes `pub(crate)`), `tailwind.rs`, `uniwind.rs`

**Interfaces:**
- Consumes: `web::tailwind_styles(app, css_files, uniwind, minify, marks) -> Result<(BTreeMap<PathBuf, String>, Vec<String>), BuildError>` (`web.rs:1145`), `css::bundle_css(app, files, compiled, marks, minify, source_map, sink) -> Result<Option<Stylesheet>, BuildError>` (`css.rs:382`), `css::UrlMarks::new()`, `assets::asset_file_name("app", "css", bytes)`, `tailwind::compile_entry` (`tailwind.rs:325`), `tailwind::Stylesheets::files()` (:148), `Uniwind::web_css` (`uniwind.rs:243`), `DevOutput::css_files`.
- Produces:

```rust
pub struct DevStylesheet {
    /// `app-<hash>.css`: the hash of the text.
    pub name: String,
    pub code: Vec<u8>,
    /// The name and the bytes of the map.
    pub map: Option<(String, Vec<u8>)>,
    /// The `url()` assets, by `assets/<name>`.
    pub assets: BTreeMap<String, Vec<u8>>,
    /// Each CSS file that the stylesheet read (`@import` targets too), canonical, sorted.
    pub read: Vec<PathBuf>,
    /// The directories whose files the class scan reads, canonical, sorted.
    pub scan_dirs: Vec<PathBuf>,
    pub warnings: Vec<Diagnostic>,
}
pub enum StyleStep { /** Equal digest: no work was done. */ Unchanged, Changed(Option<DevStylesheet>) }
#[derive(Default)]
pub struct DevStyles { /* the last digest */ }
impl DevStyles {
    /// The stylesheet for `css_files` (in import order), or `Unchanged`.
    pub async fn run(&mut self, app: &Path, css_files: &[PathBuf]) -> Result<StyleStep, BuildError>;
}
// tailwind.rs
/// The class candidates of the entry (sorted, each once), the files that the compile read, and the scan directories.
pub(crate) struct EntryScan { pub candidates: Vec<String>, pub read: Vec<PathBuf>, pub scan_dirs: Vec<PathBuf>, /* the compiler */ }
pub(crate) fn scan_entry(app, entry, overlay, marks, settings) -> Result<EntryScan, BuildError>;
impl EntryScan { pub(crate) fn build(self) -> String; }
```

The digest is a SHA-256 (with `output::put` for each field) over: the uniwind options text (`Uniwind::stringified_themes()`, or the empty text); for each file of `css_files` and each file of the last `read`, its path relative to the app and its bytes; for each Tailwind entry, its `candidates`.

- [ ] **Step 1: Tests (`tests/dev_styles.rs`; they fail to compile).**
  - `the_first_run_gives_a_named_stylesheet_that_is_not_minified`: `Changed(Some(sheet))`; `name` is `asset_file_name("app", "css", code)`'s form (`app-<16 hex>.css`); the code holds a line end inside a rule (not minified) and the rule of the fixture; `map` is `Some`.
  - `equal_inputs_give_unchanged`: a second `run` with no change is `Unchanged`.
  - `a_changed_rule_gives_a_new_name`: `.a { color: red }` to `blue`: `Changed`, another `name`, the code holds `blue`.
  - `a_new_class_in_a_component_gives_the_rule`: write `class="mt-[13px]"` into a `.tsx` under a scan directory: `Changed`, and the code holds `13px`; write the same file again with another text and the same classes: `Unchanged`.
  - `an_import_target_is_an_input`: `@import "./part.css"`; a change of `part.css` gives `Changed`; `read` holds `part.css`.
  - `a_css_error_then_its_fix`: `.a { color: }}` gives `Err(BuildError::Css { .. })` with the file and the line; a fix with new text gives `Changed`. Then the same error again, and a fix with the bytes from before the error: `Unchanged`, because only the digest of a good run is kept and the last good stylesheet is still the right one.
  - `no_css_file_gives_changed_none_once`: `run(app, &[])` gives `Changed(None)`, then `Unchanged`.
  - `a_missing_url_target_is_an_error`: `url(./nope.png)` gives `BuildError::Css`.
  - `a_uniwind_entry_runs_the_adapter_again_only_for_a_css_change` (on a copy of `tests/fixture-uniwind`, with its own `node_modules`, as `tests/tailwind.rs` uses it): a changed value of a theme variable in the CSS entry gives `Changed` and the code holds the new value; a new class in a component gives `Changed` with its rule; no change gives `Unchanged`. The test also asserts `sheet.warnings` is the list that `tailwind_entry_css` gives for the same entry.
- [ ] **Step 2: Run; expect the compile error.** `$BURI cargo test -p ferrobase-build --test dev_styles`.
- [ ] **Step 3: Implement.** Split `compile_entry` into `scan_entry` (all of it up to the sorted `candidates`, with `stylesheets.files()` as `read` and the base directories of the scan sources as `scan_dirs`) and `EntryScan::build`; `compile_entry` is `scan_entry(..)?.build()`. In `uniwind.rs`, read `UniwindRun::start`, `artifact` and `tailwind` (lines 286 to 400) and give `Uniwind` the function `pub(crate) async fn web_scan(&self, app, entry, marks) -> Result<(EntryScan, UniwindRun), BuildError>` that does `web_css` up to the Tailwind compile through `scan_entry`, and `web_css` the rest; `web_css` keeps its output (the tests of `tests/tailwind.rs` and `tests/uniwind*.rs` are the proof). `DevStyles::run`: make the scans, make the digest, return `Unchanged` when it is the last good digest; else `tailwind_styles`' steps with the scans, `bundle_css(app, css_files, &compiled, &marks, false, true, &AssetSink::memory())`, the name, the map with the comment `/*# sourceMappingURL=<name>.map */` (as `SourceMaps::Served`); keep the digest only after a good run.
- [ ] **Step 4: Run.** `$BURI cargo test -p ferrobase-build`. Expected: all pass (the Tailwind and uniwind expected-file tests too: the split changed no output).
- [ ] **Step 5: All checks, then commit.** `git commit -m "Build: the stylesheet of dev mode, with a digest of its inputs"`.

**Corrections after Task 13 (as built; later tasks use these):**
- `tests/tailwind.rs` has no plain Tailwind fixture directory (it makes one in code, `small_app`). `tests/fixture-dev-styles/` is a new small app in that form: `global.css` (`@import 'tailwindcss'`), `app/a.css` (`.a { color: red }`), a class in `app/index.tsx` and in `lib/a.ts`; the test links `tailwindcss` from `tests/fixture-uniwind/node_modules`. The `.a` rule is in a plain CSS file, so its errors are the CSS step's (`BuildError::Css`), not Tailwind's.
- The uniwind test copies uniwind into the app's `node_modules` (its build code reads its own files, which must be inside the app, as in `tests/tailwind.rs`) and links each other package.
- `web::tailwind_entries` gives the Tailwind entries of a list of CSS files (the rule of `tailwind_styles`, which uses it); `tailwind_styles` stays private. `Uniwind::web_css` is `web_scan` then `web_finish`; `UniwindRun::tailwind` is `scan(..).build()`. `css::Stylesheet::read` gives the files of the bundle.
- The digest that a good run keeps is made from the files that the run read (the CSS step's and the scans'), and a run compares the digest of the last run's files and its own scans' files: so equal inputs give `Unchanged` from the second run on, also when the CSS step read a file that no scan read.
- Lightning CSS gives the place of an error as it finds it: `.a { color: }}` is "Unexpected end of input" at line 2. A changed color must be one that Lightning CSS prints as written (`blue` prints as `#00f`).
- The future of `DevStyles::run` is `Send` (a test runs it in `tokio::spawn`).

**Corrections after the review of Task 13 and the watcher patches (the fix round "Review fixes"; later tasks use these; they replace the bullets above where they differ):**
- **The digest of the dev stylesheet is of the bytes that the step read**, never of the disk after the build: the scans' files (`EntryScan::inputs`, the entry too), the CSS step's files and each `url()` target (`css::Stylesheet::inputs`). `DevStylesheet::read` lists these files (`url()` targets too), so the session (Task 23) runs the styles step for a change of an image behind `url()`. A deleted `url()` target gives `BuildError::Css`. `css::Stylesheet::read`, `EntryScan::read` and `AssetSink::emit` are gone (`AssetSink::emit_read` gives the name and the bytes). Test hook: `DevStyles::on_built` (feature `test-support`).
- **Watcher, inotify:** a directory that is removed or moved away and made again at the same path is watched again (the second part of the patch of `third-party/rolldown-notify`; tests `w1_…`, `w2_…`).
- **Watcher, rescan:** `rolldown_fs_watcher`'s patch gives the rescans of a batch to `handle_rescan` after the other events of the batch (the debouncer puts a rescan first). The stamp of a known file has its device, inode and `ctime` too. Below a directory that the walk cannot read, the known files stay, with no `Delete`. CI's part `rest` runs `cargo test -p rolldown_fs_watcher --lib`.
- `missed` in `tests/dev_watcher.rs` counts only `Create` and `Update`.

### Task 14: The dev HTML, the runtime of stage 1, and the type check of the dev client

**Files:**
- Create: `crates/ferrobase-build/src/dev/html.rs`, `crates/ferrobase-build/tests/dev_runtime.rs`, `crates/ferrobase-build/tests/fixture-dev-plain/` (`main.js`, `a.js`, `b.js`, `leaf.js`, `cycle1.js`, `cycle2.js`, `lazy.js`), `tools/dev-client/tsconfig.json`, `tools/dev-client/types.d.ts`
- Modify: `crates/ferrobase-build/src/dev/runtime.js` (replace the file of Task 3), `crates/ferrobase-build/src/dev.rs`, `.github/workflows/ci.yml`, `e2e/playwright.config.ts` and `e2e/playwright.prebuilt.config.ts` (remove `testIgnore: 'spike/**'`), `crates/ferrobase/Cargo.toml` (remove the example)
- Delete: `crates/ferrobase/examples/dev_spike.rs`, `e2e/spike/`, `e2e/playwright.spike.config.ts` (the facts U1 and U2 are recorded; the new `runtime.js` has no `applyUpdate`, so the scratch page cannot work after this task)

**Interfaces:**
- Consumes: `web::HTML_HEAD` (`web.rs:542`); the class `DevRuntime` of `rolldown_plugin_hmr-1.3.2/src/runtime/runtime-extra-dev-common.js:54-399` (`clientId`, `registerGraph`, `registerFactory`, `registerModule`, `getImporters`, `isEntry`, `isExecuted`, `hasFactory`, `removeModuleCache`, `initModule`, `loadExports`, `requestLazy`, `loadLazyChunk`, `createModuleHotContext`, `hooks`); `rquickjs` =0.15.0 (`Runtime`, `Context::full`, `ctx.eval`, `Module::evaluate`), as `crates/ferrobase/src/lib.rs:398` uses it.
- Produces:

```rust
// dev/html.rs
/// The page of a good build: the globals of One, a `meta name="ferrobase-dev"` with `content="<session> <build>"`, the stylesheet
/// link (with the attribute `data-ferrobase-dev`), the shell script `/__ferrobase/dev/client.js`, then the entry.
pub fn dev_index_html(entry: &str, stylesheet: Option<&str>, session: &str, build: u64) -> String;
/// The page of a start with no good build: the `meta` and the shell script only.
pub fn dev_shell_html(session: &str, build: u64) -> String;
// dev.rs
/// The runtime part of the dev client: the `implement` text.
pub const DEV_RUNTIME: &str = include_str!("dev/runtime.js");
impl DevWeb {
    /// As `start`, with the plain file `entry` (relative to `dir`) as the only entry and no routes, for the tests of the runtime.
    #[doc(hidden)]
    pub async fn start_plain_for_tests(dir: &Path, entry: &str, options: DevOptions) -> Result<(DevWeb, Task), BuildError>;
}
```

The contract between the two parts of the dev client (`tools/dev-client/types.d.ts`; the shell of Task 22 makes it, the runtime reads it):

```ts
interface FerrobaseDevShell {
    /** The id of this page for the server. */
    client: string
    /** The build number of the page. */
    build: number
    /** Sends one frame on the dev socket. */
    send(frame: { t: 'delivered'; file: string } | { t: 'applied'; build: number; result: 'refresh' | 'css' | 'none' | 'reload' }): void
    /** Loads a script by its URL (a patch or a lazy chunk). */
    load(url: string): Promise<unknown>
    /** Reloads the page, except while a build error shows. */
    reload(reason: string): void
    /** Shows an error of the kind `update`. */
    showError(kind: 'update', errors: { code: string; message: string; file?: string; line?: number; column?: number }[]): void
    /** Stage 2: the runtime gives the shell the function that applies the `js` part of an update. */
    applyJs?: (js: { url: string; seq: number; changedIds: string[] }) => Promise<'refresh' | 'none' | 'reload'>
}
interface Window { __ferrobase_dev__: FerrobaseDevShell }
declare class DevRuntime { /* the members of the list above, with the types of the JSDoc of the common runtime */ }
```

- [ ] **Step 1: Tests.**
  - `dev/html.rs` unit tests: `the_shell_script_is_before_the_entry_and_the_meta_has_the_session_and_the_build`; `a_session_text_is_escaped` (`dev_index_html("assets/entry.js", None, "a\"><script>", 3)` holds no `<script>` that the argument made: the `content` attribute holds `&quot;&gt;&lt;script&gt;`); `the_shell_page_has_no_entry`.
  - `tests/dev_runtime.rs` (QuickJS; the harness evaluates `globalThis.__ferrobase_dev__ = { client: 'q', build: 1, frames: [], loads: [], reloads: [], errors: [], send(f) { this.frames.push(f) }, load(u) { this.loads.push(u); return Promise.resolve() }, reload(r) { this.reloads.push(r) }, showError(k, e) { this.errors.push([k, e]) } }`, then the entry chunk of `start_plain_for_tests(fixture-dev-plain, "main.js", ..)` as a module):
    - `the_entry_runs_and_each_module_is_registered`: `__rolldown_runtime__.isExecuted("main.js")` and `("a.js")` are `true`; `clientId` is `"q"`.
    - `a_patch_reports_its_delivery`: evaluate the code of a real patch (a change of `leaf.js`); `frames` ends with `{ t: 'delivered', file: <Patch::file> }`.
    - `a_lazy_request_asks_the_shell_for_the_chunk`: `main.js` has `export const later = () => import('./lazy.js')`; call it; `loads[0]` is `/__ferrobase/dev/lazy?id=<encodeURIComponent of the proxy id>&client=q`.
    - `a_hot_context_has_the_five_members`: `accept`, `dispose`, `data`, `invalidate` and `ferrobaseEnd` are there for `a.js` (the test reads `__rolldown_runtime__.contexts.get("a.js")`); `invalidate()` calls `reload("invalidate a.js")`; `ferrobaseEnd()` returns with no effect (a build with `fast_refresh: true` calls it in each module; Task 28 gives it its effect).
    - `the_runtime_text_names_no_window_no_document_and_no_import`: `DEV_RUNTIME` with its comments removed has none of the words `window`, `document`, `location`, `import `, `export ` (part 5e gives the runtime another shell; fact R7 needs one piece of text).
    - `a_build_with_fast_refresh_runs_with_this_runtime`: the entry of `start_plain_for_tests` with `fast_refresh: true` evaluates with no exception (the harness defines `globalThis.$RefreshReg$ = () => {}` and `$RefreshSig$ = () => () => {}`, as the preamble does in a page).
- [ ] **Step 2: Run; expect the compile error (`dev::html`, `start_plain_for_tests`).** `$BURI cargo test -p ferrobase-build --lib dev::html && $BURI cargo test -p ferrobase-build --test dev_runtime`.
- [ ] **Step 3: Implement.** `runtime.js` (JSDoc types, `// @ts-check`, no `window`, no `document`): `class FerrobaseDevRuntime extends DevRuntime` with `contexts = new Map()`, `createModuleHotContext(id)` (one object for each id, kept in `contexts`: `data = {}`, `accept(fn)` records the call, `dispose(fn)` records `fn`, `invalidate()`, `ferrobaseEnd()` with an empty body), `loadLazyChunk(proxy)` (`shell.load(...)`), `payloadDelivered(file)` (`shell.send`), and the last line `globalThis.__rolldown_runtime__ ??= new FerrobaseDevRuntime(globalThis.__ferrobase_dev__.client);`. The text has no import and no export (fact R7). `tools/dev-client/tsconfig.json`: `{ "compilerOptions": { "allowJs": true, "checkJs": true, "noEmit": true, "strict": true, "target": "es2022", "lib": ["es2022", "dom"], "module": "esnext" }, "files": ["types.d.ts", "../../crates/ferrobase-build/src/dev/runtime.js"] }` (Task 22 adds `shell.js`).
- [ ] **Step 4: Run.** The two commands of Step 2, then `$BURI sh -c 'cd e2e && pnpm exec tsc --noEmit -p ../tools/dev-client'`. Expected: all pass; `tsc` prints nothing.
- [ ] **Step 5: CI.** In the job that runs `pnpm exec tsc --noEmit` for the client and the example (`ci.yml`, lines 294 to 297), add `- run: pnpm exec tsc --noEmit -p ../tools/dev-client` with `working-directory: e2e` after `pnpm install --frozen-lockfile` in `e2e` (add that install step to the job if it has none).
- [ ] **Step 6: All checks, then commit.** `git commit -m "Build: the dev page, the runtime part of the dev client, and its type check"`.

**Corrections after Task 14 (as built; later tasks use these):**
- The dev output has a second chunk that the entry imports: `assets/chunk-rolldown-runtime.js` (Rolldown's runtime module, with `DevRuntime` and `runtime.js`). The site serves it as each file of `DevOutput::files`. The QuickJS harness of `tests/dev_runtime.rs` declares each chunk by its path (the runtime chunk first) and then runs the entry as a module. A dynamic import also gives a chunk (`assets/chunk-lazy.js`) that no page loads: a page gets the module through the lazy proxy.
- The module ids of the runtime are relative to the app (`main.js`, `a.js`); a lazy proxy id is the absolute path with `?rolldown-lazy=1` (D31). The test of the lazy request also gives the id that the runtime asked for to `DevWeb::lazy`, which accepts it.
- `start_plain_for_tests` runs the web plugin of dev mode with no routes and the plain file as the input (`./<entry>`), so the dev footer is in each module when `fast_refresh` is on. The harness uses a UUID as the client id (Task 22's rule), not `q`.
- The runtime keeps `refresh` and a `refreshRegister(type, name)` with no effect: the preamble of Task 3 calls them until Task 27 gives it `setRefresh`. Task 28 replaces both. Each hot context has `accepts` (one entry for each call of `accept`) and `disposers`; `loadLazyChunk` uses `clientId` (the id of the shell at the start). **Task 22:** the shell connects again with a new client id, so a page that connects again must reload, or the runtime must read the shell's current `client` in `loadLazyChunk`.
- `types.d.ts` also declares the globals (`__ferrobase_dev__`, `__rolldown_runtime__`, `$RefreshReg$`, `$RefreshSig$`) as `declare var`: a member of `interface Window` is not a member of `globalThis`, which the runtime reads.

**PR group 5: Tasks 11 to 14.** `ferrobase_build::dev` is public and complete for stage 1; no command uses it.

### Task 15: The merge of change batches and the channel source

**Files:**
- Modify: `crates/ferrobase/src/dev/change.rs`
- Test: unit tests in the file

**Interfaces:**
- Consumes: `ChangeKind`, `FileChange`, `Waiting`, `ChangeSource` (Task 9).
- Produces:

```rust
/// One batch from the batches that wait: each path once, with the kind of spec 7's table, sorted by path.
pub fn merge(waiting: Waiting) -> Vec<FileChange>;
/// A change source that a test drives: each message is the batches that wait at one moment.
pub struct ChannelSource(tokio::sync::mpsc::UnboundedReceiver<Waiting>);
impl ChannelSource { pub fn new() -> (tokio::sync::mpsc::UnboundedSender<Waiting>, ChannelSource); }
impl ChangeSource for ChannelSource { /* `recv` */ }
```

- [ ] **Step 1: Write the failing tests.**

```rust
#[cfg(test)]
mod tests {
    use super::*;
    use ChangeKind::{Create, Delete, Update};

    fn change(path: &str, kind: ChangeKind) -> FileChange {
        FileChange { path: path.into(), kind }
    }

    fn merged(kinds: &[ChangeKind]) -> Vec<ChangeKind> {
        merge(kinds.iter().map(|kind| vec![change("/a", *kind)]).collect()).into_iter().map(|c| c.kind).collect()
    }

    #[test]
    fn each_row_of_the_table() {
        assert_eq!(merged(&[Create, Update]), [Create]);
        assert_eq!(merged(&[Create, Delete]), []);
        assert_eq!(merged(&[Update, Update]), [Update]);
        assert_eq!(merged(&[Update, Delete]), [Delete]);
        assert_eq!(merged(&[Delete, Create]), [Update]);
    }

    #[test]
    fn a_delete_then_a_create_is_an_update() {
        // An editor that saves by rename, in one batch of the watcher.
        assert_eq!(merge(vec![vec![change("/a", Delete), change("/a", Create)]]), [change("/a", Update)]);
    }

    #[test]
    fn a_create_then_a_delete_is_nothing() {
        assert_eq!(merge(vec![vec![change("/a", Create)], vec![change("/b", Update)], vec![change("/a", Delete)]]), [change("/b", Update)]);
    }

    #[test]
    fn the_rows_that_the_table_does_not_name_keep_the_last_fact() {
        assert_eq!(merged(&[Create, Create]), [Create]);
        assert_eq!(merged(&[Delete, Delete]), [Delete]);
        assert_eq!(merged(&[Update, Create]), [Update]);
        assert_eq!(merged(&[Delete, Update]), [Update]);
        assert_eq!(merged(&[Create, Delete, Create]), [Create]);
        assert_eq!(merged(&[Update, Delete, Create, Update]), [Update]);
    }

    #[test]
    fn the_result_is_sorted_by_path_and_has_each_path_once() {
        let out = merge(vec![vec![change("/b", Update), change("/a", Update)], vec![change("/b", Update)]]);
        assert_eq!(out, [change("/a", Update), change("/b", Update)]);
    }

    #[tokio::test]
    async fn the_channel_source_gives_each_message_and_ends_with_its_sender() {
        let (sender, mut source) = ChannelSource::new();
        sender.send(vec![vec![change("/a", Update)], vec![change("/a", Update)]]).unwrap();
        assert_eq!(source.next().await.map(|w| w.len()), Some(2));
        drop(sender);
        assert_eq!(source.next().await, None);
    }
}
```

- [ ] **Step 2: Run; expect "cannot find function `merge`".** `$BURI cargo test -p ferrobase --lib dev::change`.
- [ ] **Step 3: Implement.** A `BTreeMap<PathBuf, Option<ChangeKind>>` folded in order with one `match (state, next)`: `(None-entry, k) → k`; `(Create, Update) → Create`; `(Create, Delete) → removed-as-nothing` (keep the key with `None` so that a later `Create` gives `Create`); `(Update, Delete) → Delete`; `(Delete, Create) → Update`; `(Delete, Update) → Update`; `(Update, Create) → Update`; equal kinds stay. Drop the `None` entries at the end.
- [ ] **Step 4: Run.** Expected: `6 passed`.
- [ ] **Step 5: All checks, then commit.** `git commit -m "Dev: the merge of the change batches that wait"`.

**Corrections after Task 15 (as built; later tasks use these):**
- `merge(waiting, known: &BTreeSet<PathBuf>)`: `known` is the set of paths that the session knows (the modules of the engine, the files of the classes; Task 23 makes it). A `Delete` of a path with known paths below it (the one `Delete` of a directory that the watcher gives) is a `Delete` of each of them and of each path below it that an earlier batch of the same merge named. The path itself keeps its `Delete` only when it is known, or when nothing is below it. Test: `the_delete_of_a_directory_is_a_delete_of_each_known_path_below_it` (7 tests, not 6). Task 23 calls `merge(waiting, &known)`.

### Task 16: The classes of a path

**Files:**
- Create: `crates/ferrobase/src/dev/classify.rs`
- Modify: `crates/ferrobase/src/dev/mod.rs`

**Interfaces:**
- Consumes: `FileChange`.
- Produces:

```rust
/// What the session knows about the app's files, for the classes.
#[derive(Debug, Clone, Default)]
pub struct Layout {
    /// The app directory, canonical.
    pub app: PathBuf,
    /// The real directory of each package that is a link to a place outside the app, with its name.
    pub linked: Vec<(PathBuf, String)>,
    /// Each file that the last schema bundles and the last server bundle read, canonical.
    pub server_read: BTreeSet<PathBuf>,
    /// Each CSS file that the last stylesheet read, canonical, and the directories of the class scan.
    pub style_read: BTreeSet<PathBuf>,
    pub scan_dirs: Vec<PathBuf>,
}
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Classes { pub config: bool, pub routes: bool, pub public: bool, pub server: bool, pub web: bool, pub style: bool }
impl Classes { pub fn is_empty(self) -> bool; pub fn union(self, other: Classes) -> Classes; }
/// The path of `change` as the app shows it (`packages/notes/schema.ts` also for a linked package), or `None` outside the roots.
pub fn app_path(layout: &Layout, path: &Path) -> Option<String>;
pub fn classify(layout: &Layout, change: &FileChange) -> Classes;
```

- [ ] **Step 1: Tests (a table; it fails to compile).** `each_kind_of_path_has_its_classes`, with `Layout { app: "/w/app", linked: [("/w/linked/notes", "notes")], server_read: {"/w/app/lib/rules.ts"}, style_read: {"/w/app/lib/part.css"}, scan_dirs: ["/w/app/app", "/w/app/lib", "/w/app/packages"] }`. Each row is `(path, kind, classes)`:

| Path (below `/w/app` unless absolute) | Kind | Classes |
|---|---|---|
| `package.json`, `pnpm-lock.yaml`, `tsconfig.json`, `.env`, `.env.development.local` | Update | config |
| `lib/.env` | Update | none (hidden, not in the app root) |
| `app/new.tsx` | Create | routes, web, style |
| `app/new.tsx` | Update | web, style |
| `app/old.ts` | Delete | routes, web, style |
| `app/style.css` | Create | web (a CSS file under `app/` is no route and no scan input until a stylesheet reads it) |
| `public/logo.png`, `public/.well-known/x` | Update | public |
| `packages/notes/schema.ts` | Update | server, web, style |
| `packages/notes/server.ts` | Update | server |
| `packages/notes/migrations/0002_x.sql` | Create | server |
| `/w/linked/notes/schema.ts` | Update | server, web, style |
| `lib/rules.ts` | Update | server, web, style (two reasons for one path) |
| `lib/part.css` | Update | web, style |
| `lib/x.ts` | Update | web, style |
| `README.md` | Update | web |
| `.x.swp`, `lib/x.ts~`, `lib/4913`, `lib/.hidden.ts`, `.git/HEAD`, `node_modules/a/index.js` | Update | none |
| `/elsewhere/x.ts` | Update | none |

  And `a_package_directory_that_is_added_or_removed_is_server`: `packages/todo/schema.ts` with `Create` and `packages/todo/server.ts` with `Delete` have `server`. And `app_path_names_a_linked_file_through_the_link`: `/w/linked/notes/lib/a.ts` gives `Some("packages/notes/lib/a.ts")`.
- [ ] **Step 2: Run; expect the compile error.** `$BURI cargo test -p ferrobase --lib dev::classify`.
- [ ] **Step 3: Implement.** One pure function with no file system access. The rules, in order: no `app_path` → empty; a component that starts with `.` (except `.env*` in the app root, and `.well-known` directly under `public`), a name that ends with `~`, the name `4913`, a `node_modules` or `.git` component → empty; then each class test of the table of spec 7 by its own `if`, with `web` for "each other file" exactly as the table above shows (`server.ts` of a package root is never `web`: the web build never reads it).
- [ ] **Step 4: Run.** Expected: `3 passed`.
- [ ] **Step 5: All checks, then commit.** `git commit -m "Dev: the classes of a changed path"`.

### Task 17: The files that the backend read, and the watch roots of an app

**Files:**
- Modify: `crates/ferrobase-build/src/server_bundle.rs`, `schema_bundle.rs`, `lib.rs`, `public.rs`; `crates/ferrobase/src/schema.rs`, `app.rs`, `dev/watcher.rs`
- Test: `crates/ferrobase-build/tests/schema.rs` (two tests added), unit tests in `watcher.rs` and `public.rs`

**Interfaces:**
- Consumes: `build_server_bundle(app: &Path) -> Result<String, BuildError>` (`server_bundle.rs:181`), `build_schema_bundle(app: &Path, package: &str) -> Result<String, BuildError>` (`schema_bundle.rs:170`), `rolldown_common::OutputChunk::module_ids: Vec<ModuleId>` (`rolldown_common-1.3.2/src/types/output_chunk.rs:19`), `public::copy_public(app, out)` (`public.rs:41`), `app::packages(dir)` (`app.rs:22`), `WatchRoots` (Task 9).
- Produces:

```rust
// ferrobase-build
/// The bundle, and each file that it read (canonical, sorted; no virtual module).
pub async fn build_server_bundle_with_files(app: &Path) -> Result<(String, Vec<PathBuf>), BuildError>;
pub async fn build_schema_bundle_with_files(app: &Path, package: &str) -> Result<(String, Vec<PathBuf>), BuildError>;
/// The files of `<app>/public` by their path in the output, with the rules of the web build (no symlink, no reserved name, no case collision).
pub fn public_files(app: &Path) -> Result<BTreeMap<String, PathBuf>, BuildError>;
// ferrobase
impl App { /** As `load`, and each file that the schema bundles read. */ pub async fn load_with_files(dir: &Path) -> anyhow::Result<(App, Vec<PathBuf>)>; }
impl WatchRoots { /** The roots of `app` (canonical): the linked packages, and `data` as ignored when it is inside the app. */ pub fn of(app: &Path, data: &Path) -> anyhow::Result<WatchRoots>; }
```

- [ ] **Step 1: Tests (they fail to compile).** `tests/schema.rs`: `the_schema_bundle_names_each_file_that_it_read` (a `schema.ts` that imports `./rules` gives the two canonical paths, sorted) and `the_server_bundle_names_each_file_that_it_read` (`server.ts` and a helper; no id that starts with `\0`). `public.rs`: `the_list_has_the_rules_of_the_copy` (a symlink is `BuildError::Public`; `public/index.html` is refused; `.DS_Store` is not listed). `watcher.rs`: `the_roots_have_each_linked_package_and_ignore_the_data_directory_inside_the_app` (`packages/notes` is a symlink to a sibling directory; `data` is `<app>/.data`).
- [ ] **Step 2: Run; expect the compile errors.** `$BURI cargo test -p ferrobase-build --test schema && $BURI cargo test -p ferrobase --lib dev::watcher`.
- [ ] **Step 3: Implement.** The `_with_files` functions collect `module_ids` of each output chunk whose path is absolute and exists, made canonical; the old functions call them and drop the list. `copy_public` uses `public_files` for its walk. `load_with_files` uses `build_schema_bundle_with_files` in `schema::evaluate`.
- [ ] **Step 4: Run.** `$BURI cargo test -p ferrobase-build --test schema --test assets && $BURI cargo test -p ferrobase --lib`. Expected: all pass.
- [ ] **Step 5: All checks, then commit.** `git commit -m "Build: the files that a server or schema bundle read, and the list of public files"`.

**Corrections after Task 17 (as built; later tasks use these):**
- The `_with_files` functions record the id of each module that the bundle's `load` hook saw, not the `module_ids` of the output chunk: a module that tree shaking leaves out (an import of which nothing is used) was read all the same, and a change can give it a side effect. Each id that is an absolute path of a file, canonical, sorted, each once (`schema_bundle::read_files`).
- The files of a schema bundle include the builder's files (`@ferrobase/client/schema` and what it imports), not only the package's: the test checks the package's files exactly and that every other file is of the client package.
- `App::load_with_files` gives the union of the files of every schema bundle of the app (`schema::compiled_schemas_with_files`).
- `WatchRoots::of` leaves out a package that is a link to a place inside the app (the app root watches it already).

**Corrections after the review of Tasks 16 and 17 (the fix round "Review 17 fixes"; later tasks use these; they replace the bullets above where they differ):**
- Ruling: `classify` is conservative. A missed build shows old code; an extra build only costs time. A path goes to each class that it can change.
- `build_server_bundle_with_files(app) -> (Result<String, BuildError>, Vec<PathBuf>)` and `build_schema_bundle_with_files(app, package) -> (Result<String, BuildError>, Vec<PathBuf>)`: the list is there also when the bundle failed. It has the ids of the `load` hook, Rolldown's `Bundler::watch_files` (each module read from disk and its governing tsconfig), the file of an id with a query (`a.txt?raw` gives `a.txt`), and the nearest `package.json` of each file (up to the app root). `App::load_with_files(dir, &mut BTreeSet<PathBuf>) -> anyhow::Result<App>` and `schema::compiled_schemas_with_files(app, packages, &mut read)` fill the set also on failure. Task 24 keeps the files of the last list for a package that a failed load did not reach (the load stops at the first failed package).
- The digest of `DevStyles` holds, for each path that a step read, the canonical file that the path led to (`css::Inputs`, `(target, bytes)` by path): a link that gets another target is a change also when the bytes are equal.
- `WatchRoots` has `inside: Vec<(PathBuf, String)>`: each package that is a link to a place inside the app, with its name. `Layout` has the same field (`inside`); a file below such a directory has the classes of its app path and of its package path. A package that is a link to the app or to a directory that holds it is an error of `WatchRoots::of`.
- `classify`: the hidden rule is that of production (dot directories are read; a hidden name with no extension, an editor's temporary name, `node_modules` and `.git` are not); a file in `server_read` or `style_read` has its class whatever its name; a public file is also `web`; a `package.json` or `tsconfig*.json` of the root is `config` and `server`, of a package `server`; a `Delete` under `app/` of a name with no extension is `routes`; `packages/<name>` is a package only when `<name>` is a valid package name; on macOS the names compare with no case.

**Corrections after the review of Task 18 (the fix round "Review 18 fixes"; later tasks use these):**
- The list of a server or schema bundle also has each path that a relative import that found no file would have read (the path, with each extension of the bundle, and its `index` file with each), and the `extends` chain of each tsconfig in it. These paths are no files.
- `Layout::backend_failed`: Task 24 sets it when the last load of the backend failed and clears it after a good load. While it is set, a Create under `packages/` or beside a file of `server_read` is `server`.
- Each Delete under `app/` is `routes`. Editor temporaries (Vim, Emacs, JetBrains, `.~x`) are in no class. A directory of `packages/` whose name is no package name is a package for the classes (its load fails).
- The CSS step and Tailwind's step resolve the imports and `url()`s of a CSS file that is a link from its target's directory. The CSS step keys an imported path as the file system reads it (`..` kept), and a CSS file that code imports is also a key by its own path (its link target is in the digest).
- The target of a Tailwind entry comes from the open file (`sources::read_with_target`: `/proc/self/fd` on Linux, `F_GETPATH` on macOS, else `canonicalize`).

**Corrections after the review of Task 19 (the fix round "Review 19 fixes"; later tasks use these):**
- `guard::check(headers, port)`: one rule for the dev socket and each HTTP request. An `Origin` must be the dev server's own (a local name and the listener's `port`); `Sec-Fetch-Site` with a `cross-site` token is 403. Tasks 22 and 23 pass the listener's port.
- The paths of a missing relative import come from the resolver's own options (`PluginContext::resolver`): extensions, Rolldown's extension aliases, a directory's `package.json` and its `main` fields, and the main files.
- Task 24 sets and clears `Layout::backend_failed`, and has a test of a failed load and then a Create of the missing file (its step 1 and its test list).
- `page_errors`: a line 0 gives no source lines.

**Corrections after the review of Task 20 (the fix round "Review 20 fixes"; later tasks use these; they replace the bullets above where they differ):**
- `guard::check(headers, port)`: a `Sec-Fetch-Site` with a token that is not `same-origin` or `none` is 403 (`same-site` too: a `<script>` of another local port); no such header passes. The `Host` must have the listener's `port` (no port is port 80). Spec 17 rules 2 to 5.
- `guard::protect(&mut HeaderMap)` adds `Cross-Origin-Resource-Policy: same-origin` and `X-Content-Type-Options: nosniff`. `DevSite::respond` calls it. **Task 23:** the router's layer calls it on every response (the 403 of the guard, `/ws`, the dev socket upgrade, `client.js`, the lazy path, the site), with a test of each path.
- `Backend::stop(self) -> Result<(), StopError>` waits at most `STOP_LIMIT` (30 s) for the sync connections (`StopError::Sockets`) and the database (`StopError::Database`, `StopError::Panicked`). **Task 24:** a `stop` that fails is the state `Failed` with its message (`backend failed`), and the session does not open the data directory again in the process (the old database can still commit); the next Server batch reports the same failure. Task 24 does not hold the write lock of the current hub (`RwLock<Option<Arc<Hub>>>`) while `stop` waits: it sets `None` under the lock, drops the guard, then calls `stop`.
- The paths of a missing relative import also have, for a `main` of a directory's `package.json` that names a directory, each `main_files` name in it with each extension.

### Task 18: The table of spec 10 and the events

**Files:**
- Create: `crates/ferrobase/src/dev/rules.rs`, `crates/ferrobase/src/dev/events.rs`

**Interfaces:**
- Consumes: `ferrobase_build::Diagnostic`, `ReactCompilerReport`, `build_command::json_line(&serde_json::Value) -> String` (`build_command.rs:124`).
- Produces:

```rust
// rules.rs
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Action { None, Css, Refresh, Reload }   // the order is the strength
/// What is true for one batch.
#[derive(Debug, Clone, Copy, Default)]
pub struct Facts { pub failed: bool, pub reload_class: bool, pub schema_changed: bool, pub fast_refresh: bool, pub css_changed: bool }
/// What the engine gave for one page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PageUpdate { Patch, FullReload, Noop }
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision { Error, Reload(&'static str), Update { js: bool, css: bool }, Nothing }
pub fn decide(facts: Facts, page: PageUpdate) -> Decision;
impl Decision { /** `None` for `Error`: a failed batch has no action. */ pub fn action(self) -> Option<Action>; }
// events.rs
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
#[serde(tag = "event", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum Event {
    Ready { url: String, seq: u64, mode: &'static str, session: String, build: u64, state: BuildState },
    Built { build: u64, changed: Vec<String>, action: Action, duration_ms: u64, warnings: Vec<Diagnostic>, react_compiler: CompilerCounts },
    Failed { changed: Vec<String>, errors: Vec<Diagnostic>, omitted_errors: usize },
    Backend { state: BackendState, schema_version: String, #[serde(skip_serializing_if = "Option::is_none")] message: Option<String> },
    Applied { client: String, build: u64, result: Action },
}
pub enum BuildState { Ok, Failed }                               // "ok", "failed"
pub enum BackendState { Restarted, Unchanged, Pending, Failed }  // lower case
pub struct CompilerCounts { pub state: String, pub compiled_files: u64, pub unchanged_files: u64, pub failed_files: u64, pub skipped_functions: u64, pub cache_hits: u64, pub cache_misses: u64 }
impl From<&ReactCompilerReport> for CompilerCounts;
pub const MAX_ERRORS: usize = 20;
impl Event { pub fn failed(changed: Vec<String>, errors: Vec<Diagnostic>) -> Event; /** One line, with the line end. */ pub fn line(&self) -> String; }
```

`build` is the number of the last good build whose output a page can see: it starts at 1 (0 when the first build failed), and a good batch adds 1 when its action is not `None`. A failed batch and a batch with the action `None` keep the number.

- [ ] **Step 1: Tests (they fail to compile).**
  - `rules.rs`, `the_first_rule_that_matches_wins`: the rows below, then a loop over all 96 combinations of the five facts and the three page updates that asserts the result against this reference, written in the test as six `if` lines in the order of spec 10.

| failed | reload_class | schema_changed | fast_refresh | css_changed | page | Decision |
|---|---|---|---|---|---|---|
| true | true | true | true | true | Patch | `Error` |
| false | true | false | true | true | Noop | `Reload("config, routes or public")` |
| false | false | true | true | false | Noop | `Reload("schema version")` |
| false | false | false | true | true | FullReload | `Reload("engine")` |
| false | false | false | false | false | Patch | `Reload("no fast refresh")` |
| false | false | false | false | true | Noop | `Update { js: false, css: true }` |
| false | false | false | true | false | Patch | `Update { js: true, css: false }` |
| false | false | false | true | true | Patch | `Update { js: true, css: true }` |
| false | false | false | false | false | Noop | `Nothing` |

  - `the_action_follows_the_decision`: `Update { js: true, .. }` is `Refresh`; `Update { js: false, css: true }` is `Css`; `Nothing` is `None`; `Reload` is `Reload`; `Error` is `None` (the Rust `None`). `the_strongest_action_is_the_max`: `[Css, Reload, Refresh].into_iter().max() == Some(Reload)`.
  - `events.rs`, `each_event_is_one_json_line_with_the_fields_of_the_spec`: exact text for one value of each variant, for example `Event::Applied { client: "c".into(), build: 2, result: Action::Refresh }.line() == "{\"event\":\"applied\",\"client\":\"c\",\"build\":2,\"result\":\"refresh\"}\n"`; `Built` has the keys `event, build, changed, action, durationMs, warnings, reactCompiler` in this order, and `reactCompiler` has `compiledFiles`. `failed_keeps_twenty_errors_and_counts_the_rest`: 23 errors give 20 and `omittedErrors: 3`. `no_event_text_has_a_line_end_inside`: an error message with `\n` is one line.
- [ ] **Step 2: Run; expect the compile error.** `$BURI cargo test -p ferrobase --lib dev::rules dev::events`.
- [ ] **Step 3: Implement** `decide` as six `if` lines in the order of the table of spec 10, and the serde types.
- [ ] **Step 4: Run.** Expected: all pass.
- [ ] **Step 5: All checks, then commit.** `git commit -m "Dev: the rules of what goes to a page, and the events"`.

### Task 19: The frames of the dev socket and the request checks

**Files:**
- Create: `crates/ferrobase/src/dev/frames.rs`, `crates/ferrobase/src/dev/guard.rs`

**Interfaces:**
- Consumes: `ferrobase_sync::server::origin_allowed(origin: &str) -> bool` (Task 10); `axum::http::{HeaderMap, StatusCode}`; `Action`.
- Produces:

```rust
// frames.rs
pub const MAX_CLIENT_FRAME: usize = 64 * 1024;
pub const MAX_DEV_SOCKETS: usize = 32;
pub const KEPT_PATCHES: usize = 64;
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
#[serde(tag = "t", rename_all = "lowercase", deny_unknown_fields)]
pub enum ClientFrame { Hello { client: String, session: String, build: u64 }, Delivered { file: String }, Applied { build: u64, result: Action } }
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
#[serde(tag = "t", rename_all = "lowercase")]
pub enum ServerFrame {
    Ready { build: u64, #[serde(skip_serializing_if = "Option::is_none")] error: Option<ErrorBody> },
    Update { build: u64, #[serde(skip_serializing_if = "Option::is_none")] js: Option<JsUpdate>, #[serde(skip_serializing_if = "Option::is_none")] css: Option<CssUpdate> },
    Reload { build: u64, reason: String },
    Error(ErrorBody),
    Clear { kind: ErrorKind },
}
pub struct ErrorBody { pub kind: ErrorKind, pub errors: Vec<PageError> }
pub enum ErrorKind { Build, Backend, Schema, Update }            // lower case
/// An error as a page shows it: the diagnostic, and up to five lines of the source around its line.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct PageError { #[serde(flatten)] pub diagnostic: Diagnostic, #[serde(skip_serializing_if = "Vec::is_empty")] pub source: Vec<SourceLine> }
pub struct SourceLine { pub line: usize, pub text: String }
/// The errors for a page (at most `MAX_ERRORS`). The source lines are read only for a file that is inside `app`
/// (no `..` component, no absolute path, not hidden); a file that cannot be read gives no lines.
pub fn page_errors(app: &Path, errors: &[Diagnostic]) -> Vec<PageError>;
#[serde(rename_all = "camelCase")] pub struct JsUpdate { pub url: String, pub seq: u32, pub changed_ids: Vec<String> }
pub struct CssUpdate { pub href: String }
/// A frame of a page: `Err` for text that is too long, is no JSON, has an unknown `t`, or has an unknown field.
pub fn parse_client_frame(text: &str) -> Result<ClientFrame, FrameError>;
// guard.rs
/// 403 for a `Host` that is not `localhost`, `127.0.0.1` or `[::1]` (any port), for `Sec-Fetch-Site: cross-site`,
/// and, when `dev_socket`, for an `Origin` that is not local.
pub fn check(headers: &HeaderMap, dev_socket: bool) -> Result<(), StatusCode>;
```

- [ ] **Step 1: Tests (they fail to compile).**
  - `frames.rs`: `each_frame_to_json_and_back` (exact JSON for each `ServerFrame`, for example `{"t":"update","build":3,"js":{"url":"/__ferrobase/dev/payload/hmr_patch_1.js","seq":1,"changedIds":["app/index.tsx"]}}` and `{"t":"error","kind":"build","errors":[…]}`; each `ClientFrame` from its JSON); `an_unknown_t_an_unknown_field_and_a_long_frame_are_refused` (`{"t":"run","cmd":"x"}`, `{"t":"delivered","file":"a","x":1}`, a text of 64 KiB + 1 byte, `not json`, `{"t":"hello","client":"c","session":"s","build":-1}`); `page_errors_have_two_lines_before_and_after_and_read_nothing_outside_the_app` (a file of 10 lines and an error at line 5 give the lines 3 to 7; line 1 gives the lines 1 to 3; a diagnostic with the file `../secret.txt`, with `/etc/passwd` and with `.env` gives no lines; a diagnostic with no file gives no lines; 23 errors give 20).
  - `guard.rs`, `the_host_must_be_local` (a table): allowed `localhost`, `localhost:4320`, `LOCALHOST:1`, `127.0.0.1:8080`, `[::1]`, `[::1]:8080`; refused `localhost.evil.com`, `evil.com:8080`, `127.0.0.1.nip.io`, `127.0.0.2`, `[::2]`, `localhost:`, `localhost:80a`, an empty value, no `Host` header, two `Host` headers. `a_cross_site_request_is_refused_and_the_other_values_are_not` (`cross-site` is 403; `same-origin`, `same-site`, `none` and no header pass). `the_dev_socket_needs_a_local_origin_when_it_has_one` (`http://evil.com:8080` and `http://localhost.evil.com` are 403 with `dev_socket: true` and pass with `false`; no `Origin` passes; `http://localhost:4320` passes).
- [ ] **Step 2: Run; expect the compile error.** `$BURI cargo test -p ferrobase --lib dev::frames dev::guard`.
- [ ] **Step 3: Implement.** The host test reuses the parse of `origin_allowed` by `origin_allowed(&format!("http://{host}"))` after it refuses a host with `/`, `@`, `?` or `#`.
- [ ] **Step 4: Run.** Expected: all pass.
- [ ] **Step 5: All checks, then commit.** `git commit -m "Dev: the frames of the dev socket and the checks of a request"`.

**PR group 6: Tasks 15 to 19.** Pure code of the session with its tests.

### Task 20: The backend as one value, for `serve` and `dev`

**Files:**
- Create: `crates/ferrobase/src/backend.rs`
- Modify: `crates/ferrobase/src/lib.rs` (`serve` uses it; `build_server`, `check_hooked_collections`, `migrations_of`, `mismatch_message`, `read_ledger` move to `backend.rs`)
- Test: unit tests in `backend.rs`; `crates/ferrobase/tests/serve.rs` unchanged

**Interfaces:**
- Consumes: the body of `serve` (`lib.rs:272-386`); `App::load_with_files` and `build_server_bundle_with_files` (Task 17); `Hub::with_config`, `Hub::on_commit`, `Hub::attach`, `Hub::close_all`, `CLOSE_SERVICE_RESTART`; `Database::open`, `write`, `with_writer`, `seq`, `shutdown`; `hooks::factory`; `up`, `check_shape`, `ShapeCheckError::Mismatch`; `PackageMigrations { package, files }` (`ferrobase-migrate/src/run.rs:65`).
- Produces:

```rust
/// What a backend is made from: all that can fail with no database.
pub(crate) struct BackendInputs {
    pub app: App,
    pub bundle: String,
    pub migrations: Vec<PackageMigrations>,
    /// Each file that the schema bundles and the server bundle read, canonical.
    pub read: BTreeSet<PathBuf>,
}
impl BackendInputs {
    /// Evaluates the schemas, builds the server bundle and loads it once in a scratch runtime, and reads the migration files.
    pub(crate) async fn load(app_dir: &Path) -> anyhow::Result<BackendInputs>;
    /// True when the compiled schemas, the server bundle and the list of migration files (package, name, text) are equal.
    pub(crate) fn same_as(&self, other: &BackendInputs) -> bool;
}
pub(crate) struct Backend { pub hub: Arc<Hub>, pub database: Arc<Database>, pub schema_version: String, pub seq: u64 }
/// Why a backend did not start, by what the database is now.
pub(crate) enum StartFailure {
    /// Before the migrations were committed: the database is as it was.
    Unchanged(anyhow::Error),
    /// After the migrations were committed, the tables do not match the schemas. The text has each difference and the command.
    Shape(String),
    /// After the migrations were committed, another step failed.
    After(anyhow::Error),
}
/// The start sequence of `serve` with no web build and no listener: open, load the hooks, migrate, compare, add the dev users, attach.
pub(crate) fn start_backend(inputs: &BackendInputs, data: &Path, dev_users: &[DevUser], settings: &Settings) -> Result<Backend, StartFailure>;
impl Backend { /** Closes each sync socket with 1012 and stops the database. */ pub(crate) async fn stop(self); }
impl StartFailure { pub(crate) fn into_error(self) -> anyhow::Error; }
```

- [ ] **Step 1: Tests (they fail to compile).** In `backend.rs`, on `common`-like copies of `example/packages` made in the test (`copy_dir` of `lib.rs`'s tests):
  - `equal_inputs_are_the_same_and_each_part_makes_them_differ`: two loads of one app are `same_as`; a changed hook text, a changed rule in `schema.ts`, and a new file `migrations/0099_x.sql` each give `false`.
  - `a_backend_starts_stops_and_starts_again_on_the_same_data`: `start_backend`, `write` of one row through `backend.database`, `stop().await`, `start_backend` again: `seq` of the second is the `seq` after the write, and the `schema_version` is equal.
  - `a_migration_that_fails_is_unchanged`: a migration file with `CREATE TABL x` gives `StartFailure::Unchanged`, and a start with the file removed works.
  - `tables_that_do_not_match_are_shape_with_the_command`: a new field in `schema.ts` with no migration, on a database that an earlier start made, gives `Shape(text)` with `ferrobase migrate generate --package notes --name <name>` in the text.
- [ ] **Step 2: Run; expect the compile error.** `$BURI cargo test -p ferrobase --lib backend`.
- [ ] **Step 3: Implement** by moving the code of `serve`, in its order. `serve` becomes: lock; `load_web` when `prebuilt`; `BackendInputs::load`; the web build; `start_backend(..).map_err(StartFailure::into_error)?`; listen; the `ready` line; `axum::serve(listener, http::app_router(backend.hub, site))`. Each error text of `serve` stays the text of today.
- [ ] **Step 4: Run.** `$BURI cargo test -p ferrobase`. Expected: all pass; `tests/serve.rs`, `tests/migrate.rs` and `tests/static_files.rs` pass with no change of a test.
- [ ] **Step 5: All checks, then commit.** `git commit -m "Serve: the backend is one value that starts and stops"`.

### Task 21: The site in memory

**Files:**
- Create: `crates/ferrobase/src/dev/site.rs`
- Modify: `crates/ferrobase/src/static_files.rs` (`content_type`, `lookup_key`, `is_page_request`, `stub_response`, `not_found` become `pub(crate)`)

**Interfaces:**
- Consumes: `DevOutput`, `DevStylesheet`, `Patch`, `LazyChunk`, `dev_index_html`, `dev_shell_html`, `public_files`, `one_artifact_stub`, `KEPT_PATCHES`, `static_files::{content_type, lookup_key, is_page_request}`.
- Produces:

```rust
pub struct DevSite { /* files, public, payloads: VecDeque<(String, Bytes)>, html: String */ }
impl DevSite {
    /// The site of a start: the shell page for each page path until `set_build`.
    pub fn new(session: &str) -> DevSite;
    /// The files of a good build replace those of the build before; the page gets the entry, the stylesheet, the session and `build`.
    pub fn set_build(&mut self, output: &DevOutput, stylesheet: Option<&DevStylesheet>, build: u64);
    /// Only the stylesheet and the page change.
    pub fn set_stylesheet(&mut self, stylesheet: Option<&DevStylesheet>, build: u64);
    /// Reads `<app>/public` again.
    pub fn read_public(&mut self, app: &Path) -> Result<(), BuildError>;
    /// Keeps a patch or a lazy chunk (and its map) for `/__ferrobase/dev/payload/<file>`; the oldest goes when there are more than `KEPT_PATCHES`.
    pub fn add_payload(&mut self, file: &str, code: &str, map: Option<(&str, &str)>);
    /// GET and HEAD. Each response has `Cache-Control: no-store` and `X-Content-Type-Options: nosniff`, and none has an `Access-Control-Allow-Origin` header.
    pub fn respond(&self, method: &Method, path: &str, headers: &HeaderMap) -> Response;
}
```

- [ ] **Step 1: Tests (unit tests in the file; they fail to compile).** `before_a_build_each_page_path_is_the_shell_page` (`/`, `/notes/7`; `/assets/x.js` is 404); `a_build_serves_its_files_and_the_index_for_a_page_path` (`/assets/entry.js`, its `.map`, the stylesheet under `/assets/<name>`, `/` and `/notes/7` give the index with the entry; an unknown path under `/assets/` is 404; One's three preload names give the stubs); `a_new_build_removes_the_files_of_the_old_one`; `a_public_file_is_served_with_its_bytes_from_disk_at_the_time_of_the_read` (a change of the file with no `read_public` still gives the old bytes: the site read it into memory); `a_payload_and_its_map_are_served_by_name` (`/__ferrobase/dev/payload/hmr_patch_1.js` and `.js.map`); `the_65th_patch_drops_the_first` (65 `add_payload` calls; the first name is 404, the second is 200); `each_response_has_no_store_and_nosniff_and_no_cors_header` (a 200, a 404 and the index); `a_post_is_405`; `a_path_with_dot_dot_or_a_nul_is_404` (`/assets/..%2f..%2fx`, `/__ferrobase/dev/payload/..%2fentry.js`, `/a%00`).
- [ ] **Step 2: Run; expect the compile error.** `$BURI cargo test -p ferrobase --lib dev::site`.
- [ ] **Step 3: Implement** with a `HashMap<String, (Bytes, &'static str)>` by the key of `lookup_key`.
- [ ] **Step 4: Run.** Expected: all pass, and `static_files` tests still pass.
- [ ] **Step 5: All checks, then commit.** `git commit -m "Dev: the site in memory, with the last patches"`.

**Corrections after the review of Task 21 (the fix round "Review 21 fixes"; later tasks use these; they replace the text of Tasks 23, 24, 25 and 30 where it differs):**
- `DevOutput::files` holds `Arc<[u8]>`; the site shares those bytes (no second copy of a build).
- **Payload URLs (ruling):** `ferrobase_build::dev::payload_url(engine, file)` is `/__ferrobase/dev/payload/<engine>/<file>`; `DevOptions::engine` is the number of the engine in the session (Task 23 counts the starts of `DevWeb`, from 1). `JsUpdate::url` is `payload_url(engine, patch.file)`. A new engine's `hmr_patch_1.js` therefore never answers a page of an old engine.
- `DevSite::set_engine(engine)` clears every payload; Task 23 calls it after each `DevWeb::start`. `DevSite::add_patch` keeps the last `KEPT_PATCHES` patches (a ring); `DevSite::add_lazy_chunk` keeps each lazy chunk and its map until the next engine (Task 23 calls it for each chunk of `/__ferrobase/dev/lazy`). `add_payload` is gone. A patch that is not kept (dropped from the ring, or of an old engine) is 404, and the page reloads (a failed patch load). **Task 31** (or Task 28's QuickJS tests, with the shell's `load` rejecting) has the test: a patch load fails, and the page reloads.
- A lazy chunk's map comment is the absolute `payload_url` of its map (a chunk loads from `/__ferrobase/dev/lazy?id=…`, where a relative name finds nothing); a patch keeps the relative name (it loads beside its map).
- `DevSite::respond(method, uri, headers)` takes the URI and ignores its query. Each path under `/__ferrobase` that is no kept file is 404, never the page.
- `Database::shutdown` returns `Result<(), WriterPanicked>`; `StopError::Panicked` is a writer thread that panicked. The failure path of `start_backend` stops the database with the same limit (`StartFailure::NotStopped(failure, StopError)`): the session then opens the data directory no more in the process. The backend tests call `stop_until(std::future::pending())`, not the 30 s limit.
- **Tasks 24 and 25:** after a `StopError::Database` (or `NotStopped`) a thread of the old database can still run, and the runtime's drop waits for blocking tasks. The command ends its runtime with `Runtime::shutdown_timeout` (or ends the process with an explicit exit code) after it printed the failure, so a stuck database thread cannot make the exit hang. Task 25 has a test of the exit after a held stop (a test hook holds the write, as in `backend.rs`).

### Task 22: The dev sockets and the shell part of the dev client

**Required by the review of Task 12:** a page's client id (the `client` of `hello`, of `/__ferrobase/dev/lazy` and of each frame) must be a UUID (`crypto.randomUUID()` in the shell); the server refuses any other text (the socket closes; the lazy path answers 400). So no page can use the id of the observer (`ferrobase-observer`) or the id of another page by a guess. `/__ferrobase/dev/lazy` serves each proxy that `DevWeb::lazy` accepts (routes and the dynamic imports of app code).

**Required by the review of Task 14:** the lazy proxy id is the absolute path of the file with `?rolldown-lazy=1` (D31), and the runtime puts it into page code and into the URL of `/__ferrobase/dev/lazy`. Before Task 22 serves a page, the ids that a page sees must be relative to the app (the plugin rewrites each lazy id, and `DevWeb::lazy` maps it back), with a test that no page file, chunk or lazy URL holds the app's absolute path. If the engine refuses a rewritten id, stop and report (a new fact, as D31's row of the owner table says).

**Files:**
- Create: `crates/ferrobase/src/dev/clients.rs`, `crates/ferrobase/src/dev/shell.js`, `crates/ferrobase/tests/dev_socket.rs`
- Modify: `crates/ferrobase/Cargo.toml` (dev-dependencies `tokio-tungstenite.workspace = true`, `futures-util.workspace = true`), `tools/dev-client/tsconfig.json` (add `"../../crates/ferrobase/src/dev/shell.js"`)

**Interfaces:**
- Consumes: `ClientFrame`, `ServerFrame`, `ErrorBody`, `parse_client_frame`, `MAX_CLIENT_FRAME`, `MAX_DEV_SOCKETS`, `guard::check`, `Action`; `axum::extract::ws::{WebSocketUpgrade, WebSocket, Message}`; the contract `FerrobaseDevShell` (Task 14).
- Produces:

```rust
/// What the sockets tell the loop.
#[derive(Debug)]
pub enum ClientEvent {
    /// A page of the current session and build: the loop registers it with the engine.
    Joined { client: String },
    Gone { client: String },
    Delivered { file: String },
    Applied { client: String, build: u64, result: Action },
}
/// What the sockets read of the session, set by the loop.
#[derive(Debug, Clone)]
pub struct PageState { pub build: u64, pub error: Option<ErrorBody> }
pub struct Clients { /* session id, watch::Sender<PageState>, the senders by client id, the event sender */ }
impl Clients {
    pub fn new(session: String) -> (Arc<Clients>, tokio::sync::mpsc::UnboundedReceiver<ClientEvent>);
    pub fn session(&self) -> &str;
    pub fn set_state(&self, state: PageState);
    /// The ids of the pages after `hello`, sorted.
    pub fn ids(&self) -> Vec<String>;
    /// Sends one frame to one page; `false` when the page is gone.
    pub fn send(&self, client: &str, frame: ServerFrame) -> bool;
    /// The handler of `GET /__ferrobase/dev/ws`.
    pub async fn upgrade(self: Arc<Self>, headers: HeaderMap, upgrade: WebSocketUpgrade) -> Response;
}
/// The shell part of the dev client, served at `/__ferrobase/dev/client.js`.
pub const DEV_SHELL: &str = include_str!("shell.js");
```

- [ ] **Step 1: Tests (`tests/dev_socket.rs`; they fail to compile).** Each test serves `Router::new().route("/__ferrobase/dev/ws", get(...))` with a `Clients` on port 0 and connects with `tokio_tungstenite::connect_async` (a helper `DevSocket { send(json), next() -> Value, closed() -> bool }`; `next` waits on the socket only):
  - `a_hello_of_the_current_build_is_registered_and_gets_ready`: the event `Joined { client }`, the frame `{"t":"ready","build":1}`, `ids() == [client]`; a drop of the socket gives the event `Gone`.
  - `a_ready_frame_has_the_current_error`: `set_state` with an error of the kind `build`; `ready` has `error.kind == "build"`.
  - `a_hello_with_an_old_build_gets_reload`: state build 5, `hello` with build 3: the frame `{"t":"reload","build":5,"reason":"another build"}`, no `Joined` event (the test sends a second, good socket and receives its `Joined` first).
  - `a_hello_of_another_session_gets_reload`: the reason is `"another session"`.
  - `delivered_and_applied_reach_the_loop`.
  - `a_frame_that_does_not_parse_closes_the_socket` (`{"t":"run"}`), `a_frame_over_64_kib_closes_the_socket`, `a_frame_before_hello_that_is_not_hello_closes_the_socket`, `a_second_hello_closes_the_socket`.
  - `the_33rd_socket_gets_503`.
  - `an_upgrade_with_another_origin_gets_403`, and `with_no_origin_it_is_let_in`.
  - `a_send_to_one_page_reaches_only_that_page` (two sockets).
- [ ] **Step 2: Run; expect the compile error.** `$BURI cargo test -p ferrobase --test dev_socket`.
- [ ] **Step 3: Implement `clients.rs`.** `upgrade`: `guard::check(&headers, port)` (the listener's port; see the corrections after the review of Task 19); a count of sockets (an `AtomicUsize` with a drop guard) against `MAX_DEV_SOCKETS`; `upgrade.max_message_size(MAX_CLIENT_FRAME).on_upgrade(..)`. The task of a socket: read the first text frame as `Hello`; compare the session and the build with the state; register an `UnboundedSender<ServerFrame>` under the client id; send `Ready`; then `select!` on the socket and on the receiver. On each way out, remove the sender and send `Gone` when `Joined` was sent.
- [ ] **Step 4: Write `shell.js`** (`// @ts-check`, JSDoc types, one IIFE, no import). It: reads the `meta name="ferrobase-dev"`; makes `window.__ferrobase_dev__` (the contract of Task 14; `load` is `(url) => import(url)`); opens `new WebSocket((location.protocol === 'https:' ? 'wss://' : 'ws://') + location.host + '/__ferrobase/dev/ws')` and sends `hello`; on `ready` with an error shows the overlay; on `reload` sends `applied` with `reload`, sets `window.__ferrobase_dev__.build`, and calls `location.reload()`; on `update` removes the overlay, swaps the stylesheet when the frame has `css` (a new `link rel="stylesheet" data-ferrobase-dev`, wait for its `load` event, then remove the old `link[data-ferrobase-dev]`), then, when the frame has `js`, calls `applyJs` when the runtime gave it and else reloads; then sets `build`, sends `applied`, and sends the DOM event `new CustomEvent('ferrobase:dev', { detail: { build, result } })`; on `error` shows the overlay (the kinds `build` and `backend` cover the page and have no close button; `schema` and `update` are a bar with a close button), with each text written by `textContent` and never by `innerHTML`; on `clear` removes the overlay of that kind; on a closed socket connects again with a new client id after 1 second (this timer is in no test). The overlay is one `div` with a shadow root, with the id `ferrobase-dev-overlay` and the attribute `data-kind`; each error is an element with `data-code`, its place is the text `<file>:<line>:<column>`, and each source line is an element with `data-line`.
- [ ] **Step 5: Run.** `$BURI cargo test -p ferrobase --test dev_socket` and `$BURI sh -c 'cd e2e && pnpm exec tsc --noEmit -p ../tools/dev-client'`. Expected: `13 passed`; `tsc` prints nothing.
- [ ] **Step 6: All checks, then commit.** `git commit -m "Dev: the dev sockets and the shell part of the dev client"`.

**Corrections after Task 22 (as built; later tasks use these):**
- `Clients::new(session, port)`: the listener's port, for `guard::check` of the upgrade. Task 23 binds the listener before it makes `Clients`. The state starts at build 1 with no error.
- `clients::is_client_id(text)`: a UUID as `crypto.randomUUID()` writes it (lower case). A `hello` with any other client id closes the socket with no frame. **Task 23:** `/__ferrobase/dev/lazy` answers 400 for a `client` that `is_client_id` refuses, before it looks at `ids()`.
- A second socket with the client id of a page that is open closes with no frame. A refused `hello` (another session, another build) gets `reload` and then a close. `Clients::until_sockets(count)` is a test hook (feature `test-support`).
- **D31 (Required by the review of Task 14):** a page sees each lazy proxy id relative to the app (`app/index.tsx?rolldown-lazy=1`). `DevWeb` writes each `"<app>/<file>?rolldown-lazy=1"` literal of the entry, a chunk, a patch and a lazy chunk in that form, padded with spaces to the same length (no column moves, so the maps stay right); a map gives no source text for a lazy proxy module (Rolldown's template, which names the target by its absolute path). `DevWeb::lazy` takes the relative id only (an absolute id, or one with `..` or `.`, is `Unknown`) and maps it back; `DevWeb::lazy_ids` gives the relative ids. The engine never sees a rewritten id, so the stop condition of D31 did not occur. Test: `tests/dev_engine.rs`, `no_page_file_chunk_patch_or_lazy_id_holds_the_app_path`. A dynamic import of a file outside the app (a linked package) keeps its absolute id; no test of this plan has one.
- **Corrections after the review of Task 22 (the fix round "Review 22 fixes"; they replace the bullet "The shell after a lost socket" above):**
  - The padding of a lazy id counts UTF-16 units (the columns of a source map), not bytes. Test: `tests/dev_engine.rs`, `a_padded_lazy_id_keeps_the_columns_of_the_map_under_a_path_that_is_not_ascii`.
  - A socket that sends no `hello` within `HELLO_LIMIT` (10 s) closes and gives its place back (test hook `Clients::fire_hello_limit`).
  - The queue of a page holds at most `PAGE_QUEUE` (256) frames. A page that falls behind gets no more frames, and its socket closes with `CLOSE_BEHIND` (4001); the shell reloads for that code.
  - `Joined` and `Gone` are sent under the lock of the pages, so a page that connects again with its id is never removed by mistake.
  - **Ruling (spec D34 binds):** the shell keeps its client id when its socket connects again. **Task 23:** after `Gone`, the loop keeps the client's state in the engine; at the next batch that raises the build number, it removes (`remove_client`) each client that is not connected. A page that connects again with no build in the gap keeps its state (its `Joined` re-registers nothing); after a build, its `hello` has an old build and gets `reload`. No time-based expiry.
  - The shell reloads for a `reload` frame at most once for each build number (`sessionStorage`); after that it shows a bar of the kind `update`. `DevSite::build` gives the build number of the page; the session gives the sockets the same number.
  - `DevSite::set_engine` with the number of the engine that runs keeps the payloads.
- **Lazy ids outside the app (ruling after Task 22, as built before Task 23):** a lazy id of a file outside the app reaches a page as an opaque token of the session, `@ext/<n>` (`ExternalIds`, `DevOptions::external_ids`; the session gives one table to each of its engines), padded with spaces as above; `DevWeb::lazy` maps a token back only when the table gave it. The token is for the lazy ids only. The ids of other modules outside the app stay relative to the app (`../../<dir>/linkedpkg/later.js`) in the chunks, the patches and the maps (ruling of the review of Task 23, recorded; the owner can veto): the dev server answers only same-origin requests (the guard, CORP, `Sec-Fetch-Site`), so only the developer's own page sees them. Test: `tests/dev_engine.rs`, `a_lazy_id_outside_the_app_is_an_opaque_token` (a package linked from a directory outside the app, imported by `import()`).
- **The shell after a lost socket (the implementer's choice; the controller confirms or rules otherwise):** it connects again after 1 second with a new client id, and a `ready` on that socket reloads the page. The server registered the new id with no module of the page, so a later patch would not reach it; a new load keeps the page and the engine in step. So the runtime's `loadLazyChunk` never runs with an old client id. A socket of another session or build gets `reload` from the server, as before.

### Task 23: The session and its loop (the web engine, the styles, the site, the pages)

**Files:**
- Create: `crates/ferrobase/src/dev/session.rs`, `crates/ferrobase/tests/dev_session.rs`, `crates/ferrobase/tests/common/dev.rs` (the harness)
- Modify: `crates/ferrobase/src/dev/mod.rs`
- **Memory on Linux (group 3 fixes):** set a malloc arena limit (`M_ARENA_MAX`, as `GLIBC_TUNABLES=glibc.malloc.arena_max=1` does) or another allocator for the server on Linux, then measure U8 again (`crates/ferrobase/tests/dev_numbers.rs`). See the facts file, U8.

**Interfaces:**
- Consumes: every item of Tasks 9 and 11 to 22; `backend::{BackendInputs, start_backend, Backend}`; `ferrobase_sync::server::upgrade_on`; `lock_data_dir` (`lib.rs:145`).
- Produces:

```rust
pub struct SessionOptions { pub app: PathBuf, pub data: PathBuf, pub dev_users: Vec<DevUser>, pub fast_refresh: bool, pub settings: Settings }
pub struct DevSession { /* the parts of spec 6 */ }
impl DevSession {
    /// Locks the data directory, starts the backend and the first web build, and reads `public/`. `Err` is a failure
    /// that is no build error of the app. A web build error is a session with `BuildState::Failed`.
    pub async fn start(options: SessionOptions, source: Box<dyn ChangeSource>) -> anyhow::Result<DevSession>;
    pub fn events(&self) -> tokio::sync::broadcast::Receiver<Event>;
    /// The router: the guard for each request, `/ws` on the current backend, the dev paths of spec 13, then the site.
    pub fn router(&self) -> axum::Router;
    /// The `ready` event for the address `url`.
    pub fn ready(&self, url: &str) -> Event;
    /// The loop. Ends with `Ok` when the change source ended.
    pub async fn run(self) -> anyhow::Result<()>;
}
```

The loop, for one merged batch (`merge(waiting, &known)`, see "Corrections after Task 15"; an empty result takes the next batch with no event):

1. `classes` is the union of `classify` over the changes. A batch whose changes all have no class gives no event.
2. Config: close the engine and `DevWeb::start` again. A `BuildError` of the start is a failed batch (`Event::failed` with `BuildError`'s diagnostics); the session then has no engine, and the next Config batch starts one. With no engine, a batch with no Config path gives `failed` again with the same errors.
3. Else Routes: `full_build()`. Else when the batch has a Web path: `change(&web_changes)`.
4. Public: `site.read_public`.
5. Styles: when the batch has a Style path, or the `css_files` of the task are not those of the task before, or step 2 or 3 was a full build: `styles.run(app, &css_files)`.
6. A failure of 2 to 5: `site` keeps its files; `Clients::set_state` with the error; the frame `Error(ErrorBody { kind: Build, errors: page_errors(app, &errors) })` to each page; `Event::failed`; one line `error: <diagnostic>` for each error through `tracing::error!` (stderr; the text through `build_command::printable`). Go to 9.
7. Good: when the output or the stylesheet changed, `build += 1`, `site.set_build` (or `set_stylesheet`), `site.add_payload` for each patch. For each page: `decide(facts, page_update)`; send the frame (`Reload`, or `Update` with the patch URL `/__ferrobase/dev/payload/<file>` and the stylesheet `href` `/assets/<name>`); a page with no update of the engine in a task with `PageChange::Code` (it joined during the task) gets `Reload("joined during a build")`. When the state before was an error: each page also gets `Clear { kind: Build }` before its frame, or alone when its decision is `Nothing`.
8. `Event::Built` with the strongest action (with no page: `decide` with the page update that `Task::page_change` gives: `Code` is `Patch`, `Reload` is `FullReload`, `None` is `Noop`), `changed` as `app_path` of each change, the warnings, and `CompilerCounts`.
9. The backend procedure (Task 24) when the batch has a Server path.
10. Between two batches, the loop also takes each `ClientEvent`: `Joined` → `web.register_client`; `Gone` → `remove_client`; `Delivered` → `web.delivered`; `Applied` → `Event::Applied`. The loop is one `select!` over the change source and the client events; a batch and a client event never run at the same time.

- [ ] **Step 1: The harness and the tests (they fail to compile).** `tests/common/dev.rs`: `Harness::start(fixture: &Path, options_edit) -> Harness` (a copy of the fixture with the link to `example/node_modules`, a temporary data directory, `ChannelSource`, `DevSession::start`, the router on `127.0.0.1:0`, `tokio::spawn(session.run())`); `write(&self, rel, text) -> FileChange` (writes the file and gives the change with the right kind), `remove(rel) -> FileChange`, `send(&self, waiting: Waiting)`, `event(&mut self) -> Event` (the next event of the broadcast channel), `socket(&self) -> DevSocket` (connected, after `hello` with the current build, after its `ready`), `get(path) -> (u16, String)` (with `ureq`). `tests/dev_session.rs`, on `e2e/fixture-dev` with a CSS file and a `public/` file added (write the list of added files at the top of the test file):
  - `the_first_build_is_served`: `ready(url)` has `mode: "dev"`, `build: 1`, `state: Ok`; `GET /` holds `/assets/entry.js` and the session id; `GET /__ferrobase/dev/client.js` is the shell.
  - `a_component_change_gives_built_and_the_page_reloads_in_stage_one`: `built` with `action: Reload` (stage 1: `fast_refresh: false`), `changed: ["app/Counter.tsx"]`, `reactCompiler.compiledFiles: 1`; the socket gets `{"t":"reload","build":2,"reason":"no fast refresh"}`; `GET /assets/entry.js` or the lazy chunk of the route holds the new text.
  - `the_same_bytes_give_none_and_no_frame`: `built` with `action: None` and `build: 2` (not 3); the socket's next frame is the frame of a later change (the test makes a later change and asserts that the frame it receives has `build: 3`).
  - `a_syntax_error_gives_failed_and_the_fix_gives_built`: `failed` with `file`, `line`, `column`; the socket gets `error` of the kind `build`; `GET /` still serves build 2 (the last good build), and a new socket's `ready` has the error; the fix gives `built`, and the socket gets `clear`, then `reload`.
  - `a_css_change_gives_css_with_a_new_url`: `built` with `action: Css`; the frame `update` has `css.href` that starts with `/assets/app-` and no `js`; `GET <href>` holds the new rule. `a_new_class_in_a_component_gives_a_stylesheet_too`: in stage 1 the frame is `reload`, and `GET /` links a stylesheet that holds the rule.
  - `a_new_route_file_gives_reload_and_the_entry_has_it`; `a_deleted_route_file_gives_reload_and_the_entry_does_not_have_it`.
  - `a_change_of_env_development_gives_a_new_engine`: `FERROBASE_PUBLIC_X=two` shows in `GET /assets/entry.js` after `built` with `Reload`; `SECRET=abc123xyz` in the same file is in no file of the site (the test gets each path that the index and the entry name).
  - `the_lock_file_gives_a_new_engine_and_a_reload`; `the_react_compiler_key_is_read_again_by_the_new_engine` (`package.json` gets `"ferrobase": { "reactCompiler": false }`: the next `built` has `reactCompiler.state == "off (package.json)"`).
  - `a_config_file_that_is_broken_then_fixed_gives_a_new_engine`: `package.json` with the text `{`: `failed` with the code `react_compiler_config`; a module change then gives `failed` again; the fix gives `built` with `Reload`.
  - `a_public_file_change_gives_reload_and_the_new_bytes`.
  - `a_path_in_no_class_gives_no_event`: send a batch with `.x.swp`, then a batch with a module change; the first event that the test receives is the `built` of the second.
  - `two_batches_that_wait_are_one_build`: one `send` with two batches for two modules gives one `built` whose `changed` has the two files; the next event belongs to a later `send`.
  - `fifty_batches_that_wait_are_one_build_and_one_frame`: one `send` with 50 batches (the same module 49 times as `Update`, and one `Create` of a new file); one `built`; the socket gets exactly one frame before the frame of a later change.
  - `a_module_deleted_while_a_build_runs_fails_and_its_restore_builds`: one `send` with `[[Update app/index.tsx], [Delete lib/label.ts]]` after the file was removed: `failed` with `unresolved_import`; the restore gives `built`.
  - `a_page_that_joins_gets_nothing_and_loads_the_current_output`.
  - `a_lazy_route_is_served_for_a_registered_client_and_an_unknown_id_is_404`: `GET /__ferrobase/dev/lazy?id=<a lazy id from the entry text>&client=<the socket's id>` is 200 with `registerFactory(`; `id=/etc/passwd?rolldown-lazy=1` is 404; a `client` that is no page is 404.
  - `a_request_with_another_host_is_403_for_each_path` (`/`, `/assets/entry.js`, `/ws`, the dev socket), and `a_cross_site_request_is_403`.
  - `react_compiler_has_cache_hits_in_a_second_session_on_the_same_data`: stop the first harness (drop the sender; `run` ends), start a second on the same data directory: the directory `<data>/cache/react-compiler` has more than 0 files before the second start, and the same number after it (no new entry: each file of the first build was a hit; no event has the counts of the first build, so the test counts files).
- [ ] **Step 2: Run; expect the compile error.** `$BURI cargo test -p ferrobase --test dev_session`.
- [ ] **Step 3: Implement** `session.rs` as the ten steps above. `start` order: `lock_data_dir`; `BackendInputs::load` and `start_backend` (a failure is `Err`: the first start has no old backend); `DevWeb::start` with `cache: Some(data.join("cache"))` and `env: process_environment()`; `DevStyles::run`; `DevSite`; `WatchRoots` is the caller's (the source is a parameter). The router: a `from_fn` layer that calls `guard::check(headers, port)` (the listener's port); `GET /ws` → `upgrade_on(current hub)` through an `Arc<tokio::sync::RwLock<Option<Arc<Hub>>>>` (503 when `None`); `GET /__ferrobase/dev/ws` → `Clients::upgrade`; `GET /__ferrobase/dev/client.js` → `DEV_SHELL`; `GET /__ferrobase/dev/lazy` → a request to the loop over an `mpsc` channel with a `oneshot` answer (the loop owns the engine; it answers 404 for a client that is not in `Clients::ids()`, calls `web.lazy`, adds the map to `site.add_payload`, and answers the code); the fallback → `site.respond` under a `std::sync::RwLock<DevSite>`.
- [ ] **Step 4: Run.** Expected: all tests of `dev_session` pass.
- [ ] **Step 5: All checks, then commit.** `git commit -m "Dev: the session, one loop from a change batch to the pages"`.

**Corrections after Task 23 (as built; later tasks use these):**
- `SessionOptions::port`: the caller binds the listener first and gives its port (the guard and `Clients::new` need it); `DevSession::clients()` gives the sockets (their test hooks). Task 25 binds `127.0.0.1:<port>`, then starts the session, then serves `router()`.
- The loop is one `select!`, biased: the socket events first, then the lazy requests, then the batches. A page's `Joined` is in the channel before its `ready`, so a test that waits for `ready` and then sends a batch sees the page registered.
- A lazy compile that adds a route to the build updates the site's files (its assets); when it changes the CSS files, the styles step runs, and a changed stylesheet is a good build with no changed path (`built` with `changed: []`, an `update` with `css` to each page).
- A lazy compile that fails answers 500 and sends the page an `error` frame of the kind `build`; when an error is in another route that a page holds, the first error is `route_blocked` ("The route <asked> cannot open while <file> has an error: <file> is another route, …"). The page reloads after the next good build.
- A `Delete` of a path that is no module of the engine (after the merge) does not go to the engine: its build would scan the path as an entry ("Cannot resolve entry module").
- Spec D34 (review of Task 22): `Gone` keeps the client in the engine; after a good batch that raised the build number, or that gave a closed page an update, the loop removes each closed page from the engine; such a page that connects again gets `reload` ("a build happened while the page was away"). A new engine registers each open page.
- `run` ends by closing the engine and stopping the backend (`Backend::stop`), so a second session on the same data directory can open it in the process.
- The fixture of `tests/dev_session.rs` is `e2e/fixture-dev` with files written into the copy (the list is at the top of the test file); `node_modules` of the copy links the example's packages and `tailwindcss` of `crates/ferrobase-build/tests/fixture-uniwind`.
- Not done in Task 23 (reported to the controller): the malloc arena limit on Linux (it needs `unsafe` for `mallopt`, which the workspace forbids, or a new allocator crate, an owner decision; and its measurement needs Linux).

### Task 24: The backend procedure of the session

**Files:**
- Modify: `crates/ferrobase/src/dev/session.rs`, `crates/ferrobase/tests/common/dev.rs`
- Create: `crates/ferrobase/tests/dev_backend.rs`

**Interfaces:**
- Consumes: `BackendInputs::{load, same_as}`, `start_backend`, `StartFailure`, `Backend::stop`, `check_shape` (through `Database::with_writer`, as `start_backend` calls it), `Event::Backend`, `ErrorKind::{Backend, Schema}`, `ferrobase_sync::test_support::Client` (`connect`, `connect_resuming`, `read_close`, `write`).
- Produces: step 9 of the loop; `Layout::server_read` is the `read` of the last `BackendInputs` that loaded.

**Required by the review of Task 20:** `Backend::stop` returns `Result<(), StopError>` and waits at most `STOP_LIMIT`. Call `start_backend` on a blocking thread. Before `stop`, set the current hub to `None` under its write lock and drop the guard (no wait with the lock held). A `stop` that fails gives `Event::Backend { state: Failed, message: <the StopError text> }` and the frame `Error { kind: Backend }`; the session then opens no backend on the data directory again in the process, and each later Server batch gives the same failure. Test: `a_stop_that_fails_is_failed_and_opens_nothing_again` (a held write through a test hook of the session, and a limit that the test fires, as `backend.rs`'s `a_stop_that_cannot_end_fails_with_a_named_error_at_its_limit` does).

The procedure (spec 15), with the names of this plan:

1. `BackendInputs::load_reading(app, &mut read)`. `Err`: `Event::Backend { state: Failed, schema_version: <running>, message }`, the frame `Error { kind: Backend }` to each page, the running backend stays; `Layout::server_read` gets `read` added (the files of the failed load, with the paths of a missing relative import; the files of the last good load stay, for the packages that the failed load did not reach); `Layout::backend_failed` is set. Each load that works, and each start of a backend that works, clears `backend_failed` and sets `server_read` to the new `read`.
2. `new.same_as(&running)`: `Unchanged`; when the state before was a backend or schema error, `Clear` of that kind to each page.
3. No new migration file (the lists of `(package, name)` are equal) and `check_shape` of the new schemas on the running database gives a mismatch: `Pending`, the frame `Error { kind: Schema }` with one error whose message has each difference and the text `ferrobase migrate generate --app <app> --package <p> --name <name>`; the running backend stays.
4. Else: take the write lock of the hub slot (new sync upgrades wait); `running.stop().await`; `start_backend(&new, ..)`.
5. `StartFailure::Unchanged`: `start_backend(&old, ..)` (when this fails too: the slot stays `None`, `Failed`, the frame of the kind `backend`); `Failed` with the message.
6. `StartFailure::Shape` or `After`: the slot is `None` (`/ws` answers 503); `Failed`; the frame of the kind `backend`. The next Server batch runs the procedure again from step 1 with no running backend (steps 2 and 3 are skipped).
7. Success: put the hub into the slot, release the lock, `Restarted` with the new version. `facts.schema_changed` is `new.schema_version != old.schema_version`: the pages then get `reload` by rule 3 of spec 10. `Clear` of the kinds `backend` and `schema`.

- [ ] **Step 1: Tests (`tests/dev_backend.rs`, on a copy of the example app; they fail: a Server batch gives no event).**
  - `a_server_file_change_restarts_and_a_client_resumes`: a sync client (`Client::connect(port, alice)`) subscribes to `notes`; change `packages/notes/server.ts` so that `beforeCreate` puts `NEW:` before the title; the event `backend` with `restarted`; the client's `read_close()` is `Some((1012, _))`; `connect_resuming` gives `ready` with `resumed: true`; a write of a note gives a row whose title starts with `NEW:`; no dev socket frame (the test sends a module change after and receives its frame first).
  - `a_server_file_that_throws_then_its_fix`: `throw new Error('boom')` at the top of `server.ts`: `backend` with `failed` and `boom` in the message; the dev socket gets `error` of the kind `backend`; a write through the old client still runs the old hook; the fix gives `restarted` and `clear`.
  - `a_rule_change_gives_a_new_schema_version_and_reload`.
  - `a_new_field_with_no_migration_is_pending`: `pending`; the frame `error` of the kind `schema` holds `ferrobase migrate generate --app`; a read of the old client still works; then the test writes the migration file (`ferrobase::migrate::generate` with `GenerateArgs`, as `tests/migrate.rs` calls it) and sends its path: `restarted`, and `reload`.
  - `an_applied_migration_that_changed_fails_and_the_old_backend_runs`: change one byte of `migrations/0001_*.sql`: `failed`; a write through a new sync client works.
  - `equal_inputs_are_unchanged_and_no_socket_closes`: send `Update` for `packages/notes/server.ts` with no change of the file (a save with the same bytes): `unchanged`; then a write through the sync client works on the same socket (no close came before its answer).
  - `after_a_shape_failure_the_sync_path_is_503_and_the_next_batch_recovers`: a new migration file that adds a column that `schema.ts` does not declare: the migration commits, the tables do not match: `failed`, the dev socket gets `error` of the kind `backend`, and `Client::try_connect_raw(port, None)` gives `Err(503)`. The recovery (an applied migration cannot go back): a `schema.ts` that declares the column gives `restarted`, and a sync client connects.
  - `a_package_directory_that_is_added_restarts_and_reloads`.
  - `a_failed_load_then_a_create_of_the_missing_file_restarts` (review of Task 19): `server.ts` imports `./helpers` (a relative import that finds no file) and, in a second case, `@h/a` through a tsconfig alias whose target directory is wrong: `failed`; then a batch with only `Create` of the missing file (`packages/notes/helpers.ts`; for the alias, the file at the alias's path): `restarted`. Each case also asserts that `classify` of the Create gives `server` with the session's `Layout` (the first through `server_read`, the second through `backend_failed`).
- [ ] **Step 2: Run; expect the failures "no backend event".** `$BURI cargo test -p ferrobase --test dev_backend`.
- [ ] **Step 3: Implement** step 9 as above; update `Layout::server_read` after each load that worked.
- [ ] **Step 4: Run.** `$BURI cargo test -p ferrobase --test dev_backend --test dev_session`. Expected: all pass.
- [ ] **Step 5: All checks, then commit.** `git commit -m "Dev: server code and schema changes start the backend again in the process"`.

**Corrections after Task 24 (as built; later tasks use these):**
- The procedure runs after the web task and before the frames of the batch (the schema version is rule 3). The `backend` event goes out after the batch's `built` or `failed`.
- `Backend::stop` is gone: the session calls `Backend::stop_until(limit)`, with the end of `STOP_LIMIT`. The step 3 check (`backend::schema_pending`, on the writer thread) waits at most the same limit: a write that does not end gives `failed`, not a loop that hangs.
- A failed load adds its files to `server_read` (a union: the files of the packages that it did not reach stay). The message of an event or a frame has no absolute path: the app directory is left out and the data directory is `<data>`. The command of `pending` is `ferrobase migrate generate --app <app> --package <p> --name <name>` (the app and the name as placeholders).
- `ready` carries the build error, else the error of the backend procedure (kind `backend` or `schema`).
- Test hooks (feature `test-support`): `DevSession::backend_hooks()` gives `BackendHooks` (`hold_write`, `take_stop_limit`, `fire_stop_limit`, `layout`). The harness's `web_only` skips the `backend` events for the tests of the web steps.
- The exit after a stop that is stuck: `main` already ends its runtime with `shutdown_timeout(200 ms)`; Task 25 has the test of the binary.

**Corrections after the review of Task 24 (the fix round "Review 24 fixes"; they replace the text above where it differs):**
- The session keeps the schema version of the last backend that started (`last_version`, beside `inputs`). A start after a failure of step 6 (no backend runs) compares with it: a new version is rule 3 (`reload` with the reason "schema version").
- When the new inputs fail before their migrations and the last inputs do not start again either, `failed` has both errors and no backend runs (`/ws` is 503). A start whose blocking thread panicked is `StartFailure::After` with the text of the panic (its database can be in any state), not `Unchanged`.
- The procedure runs in two parts: steps 1 to 3 before the web task of the batch, steps 4 to 7 after it (still before the frames). While the check of step 3 waits for the writer, the loop takes the events of the dev sockets and the lazy requests; the batch waits. At the limit the loop gives the check up (its thread ends alone).
- The watcher (ruling; the owner can veto): a `Delete` of a path that exists now is no `Delete`: the handler walks the path and gives the differences with the files that it knows below it (`Create`, `Update`, `Delete` of each file). The patch of `rolldown-notify` gives `Remove`, then `Create`, and the debouncer can flush them in two batches; the debouncer is not patched.
- Test hooks (`BackendHooks`): `fail_start`, `panic_start`, `until_check_started`.

### Task 25: The command `ferrobase dev`

**Files:**
- Modify: `crates/ferrobase/src/main.rs`, `crates/ferrobase/src/dev/mod.rs`, `crates/ferrobase/tests/common/mod.rs`
- Create: `crates/ferrobase/tests/dev_command.rs`

**Interfaces:**
- Consumes: `DevSession`, `SessionOptions`, `WatcherSource`, `WatchRoots::of`, `Event::line`, `ferrobase_sync::server::listener`.
- Produces:

```rust
pub struct DevArgs { pub app: PathBuf, pub data: PathBuf, pub port: u16, pub dev_users: Vec<DevUser>, pub fast_refresh: bool, pub watch_poll: bool, pub settings: Settings }
/// Runs the dev server until the process ends. Prints each event as one JSON line on stdout.
pub async fn dev(args: DevArgs) -> anyhow::Result<()>;
```

`main.rs`: `Command::Dev { app, data, port (default 8080), insecure_dev_auth, dev_user, no_fast_refresh, watch_poll }`; the doc comment of the variant starts with `Experimental: ` (Task 26 removes the word); the two `--dev-user` checks of `main` also cover `Dev`; `default_log_filter` is `info,rolldown=warn`; `run` bails with the text of `serve` when `--insecure-dev-auth` is absent. In stage 1 `dev` gives `fast_refresh: false` to the session whatever the flag says. The log line at start: `tracing::warn!("ferrobase dev is for development only: it serves source text and accepts an unverified user id")`.

- [ ] **Step 1: Tests (`tests/dev_command.rs`, the binary; they fail: clap refuses `dev`).** `common::start_dev(app, data, more) -> DevServer { child, url, lines: Lines<BufReader<ChildStdout>> }` with `next_event(&mut self) -> Value` (reads one line):
  - `the_ready_line_has_the_fields_of_the_spec`: `event: "ready"`, `mode: "dev"`, `state: "ok"`, `build: 1`, a `session` of 32 hex characters, a `url` that starts with `http://127.0.0.1:`.
  - `a_file_write_gives_a_built_line`: write `app/index.tsx` of the copy; the next line has `event: "built"` and `changed: ["app/index.tsx"]` (the real watcher; no sleep).
  - `a_broken_app_at_start_gives_ready_with_failed_and_the_shell_page`: `app/index.tsx` is `export default function (`; the lines `ready` with `state: "failed"`, `build: 0`, then `failed`; stderr (the harness reads it on a thread into a shared buffer, and the test reads the buffer after the `failed` line of stdout and then after the `built` line; the log line is written before the event is sent, so it is in the buffer) has exactly one line that holds `app/index.tsx` and `syntax_error`; `GET /` is the shell page (it holds `/__ferrobase/dev/client.js` and no `/assets/entry.js`); the fix gives `built`; the exit code is not read (the process still runs).
  - `another_host_another_origin_and_a_cross_site_request_get_403` (with `ureq`'s `set("Host", "evil.com")`, a dev socket upgrade with `Origin: http://evil.com`, and `Sec-Fetch-Site: cross-site`).
  - `an_unknown_lazy_id_gets_404`.
  - `the_listener_is_on_the_loopback_address`: the test learns an address of the machine that is not the loopback address (`std::net::UdpSocket::bind("0.0.0.0:0")`, `connect("192.0.2.1:9")`, `local_addr()`: no packet is sent), and `TcpStream::connect((that address, port))` gives `Err` with the kind `ConnectionRefused`, while `connect(("127.0.0.1", port))` is `Ok`. On a machine with no such address the test fails with the message "this test needs a network interface".
  - `no_file_appears_in_the_app_directory`: the sorted list of each path of the app copy (no `node_modules`) is equal before the start and after one `built`.
  - `a_locked_data_directory_is_exit_1_and_no_flag_is_exit_1_with_the_text_and_a_bad_flag_is_exit_2`: a second `dev` on the same data exits with 1 and "in use by another ferrobase server"; no `--insecure-dev-auth` exits with 1 and the text of `serve`; `--host 0.0.0.0` exits with 2.
  - `watch_poll_gives_a_built_line`.
- [ ] **Step 2: Run; expect "unrecognized subcommand 'dev'".** `$BURI cargo test -p ferrobase --test dev_command`.
- [ ] **Step 3: Implement.** `dev`: canonical app; `WatcherSource::start(&WatchRoots::of(app, data)?, watch_poll)`; `DevSession::start`; bind `127.0.0.1:port`; print `session.ready(&url).line()`; `tokio::spawn` a task that prints each event of `session.events()` with `print!` and a flush (a lagged receiver prints the events that it still has and logs one warning); `tokio::select!` over `axum::serve(listener(tcp), session.router())` and `session.run()`.
- [ ] **Step 4: Run.** `$BURI cargo test -p ferrobase --test dev_command`. Expected: `9 passed`. (CI runs this file on macOS too, in the part `rest`; the local Mac run stays for `dev_watcher` only.)
- [ ] **Step 5: All checks, then commit.** `git commit -m "Dev: the command ferrobase dev (experimental)"`.

**Corrections after Task 25 (as built; later tasks use these):**
- The test of a broken app at start breaks `.env.development` (code `env_file_invalid`), not `app/index.tsx`: the routes are lazy (U3), so the first build reads no route, and a syntax error in a route (also in the root layout) gives `ready` with `state: "ok"` and shows only when a page opens the route.
- The `error:` log line of a failed batch has the field `code=<code>`.
- The warning at start is in `dev::dev`, with the text of this task; the session has no warning of its own.
- `dev::dev` returns only with an error: a server that stops, or a loop that ends (the watcher stopped; the text tells the developer to start again), so the exit code is 1, never 0 (spec 5).
- The harness is `tests/common/dev_server.rs` (included by path), not `tests/common/mod.rs`: the other tests of the binary include `mod.rs` and would have dead code. `DevServer` reads stdout on a thread into a channel, so that a wait fails at `HANG_GUARD`.
- The test of the exit after a held stop is `a_stop_that_cannot_end_does_not_hold_the_exit`, with the test hook `FERROBASE_TEST_DEV_END_ON_STDIN` (a line on stdin: hold a write, fire the stop limit, end the change source). Mutation `drop(runtime)` in place of `shutdown_timeout`: the test fails at the hang guard.
- `dev_command.rs` has 10 tests (the nine of this task and the exit test).

**PR group 7: Tasks 20 to 25.** `serve` runs on the shared backend value. `ferrobase dev` exists and its help says "Experimental".

### Task 26: Browser tests of stage 1, CI and the README

**Files:**
- Create: `e2e/dev.spec.ts`, `e2e/dev-server.ts`
- Modify: `e2e/fixture-dev/` (add `app/about.tsx`, `app/global.css` imported by `app/_layout.tsx`, `lib/only-about.ts`, `packages/notes/` as a copy of `example/packages/notes`, `lib/db.ts` and a note list in `app/notes.tsx` copied from the example's `app/index.tsx` at the smallest size that shows a live list and adds a note), `.github/workflows/ci.yml`, `README.md`, `crates/ferrobase/src/main.rs` (remove "Experimental: "), `crates/ferrobase/tests/readme.rs` if it lists the commands, `docs/specs/2026-11-30-ferrobase-design.md` (section 8, the three changes of spec 23), `docs/plans/2026-12-06-build-react-compiler.md` (D16: "part 5d" for dev mode), the 5d spec (`Status: stage 1 built`)

**Interfaces:**
- Consumes: the binary; the frames; `ferrobase:dev`.
- Produces: `e2e/dev-server.ts`:

```ts
export type DevServer = { app: string; url: string; stop(): Promise<void>; nextEvent(name: 'built' | 'failed' | 'backend' | 'applied'): Promise<Record<string, unknown>> }
/** `ferrobase dev` (the release binary, PATH one empty directory) on a copy of e2e/fixture-dev at `port`, after `edit` changed the copy. */
export function startDev(port: number, flags: string[], edit?: (app: string) => void): Promise<DevServer>
/** A promise of the next `ferrobase:dev` event of the page. Make it before the file changes. */
export function nextApplied(page: Page): Promise<{ build: number; result: string }>
/** A promise of the next full load of the page. Make it before the file changes. */
export function nextLoad(page: Page): Promise<void>   // page.waitForEvent('load')
```

- [ ] **Step 1: The browser tests of stage 1 (they fail: `dev-server.ts` does not exist).** One server for the file on `base + 10`, a second on `base + 11` for test 7. Each test ends with `expect(consoleErrors).toEqual([])` for the errors that the test did not cause (test 6 and 7 filter nothing: a build error is not a console error). The numbers are those of spec 18:
  - 5 `a css change and a new tailwind class`: `window.__stay = 1`; `nextApplied`; change `.title { color: rgb(255, 0, 0) }` to `rgb(0, 0, 255)`; the event is `{ result: 'css' }`; `getComputedStyle` of the title is `rgb(0, 0, 255)`; `__stay` is 1 and the counter is still 3. (The Tailwind class part of test 5 needs a JavaScript update with state: Task 31.)
  - 6 `a syntax error shows the overlay and the fix removes it`: wait for the selector `#ferrobase-dev-overlay[data-kind="build"]`; its text holds `app/Counter.tsx:` and the line number, and an element with `data-line` holds the text of the broken line; `nextLoad`; the fix; after the load the overlay is gone. (Stage 2 changes the end: no reload, the counter stays: Task 31.)
  - 7 `a start with a broken file shows only the overlay`: the page has the overlay and no element of the app; `nextLoad`; the fix; the app shows.
  - 8 `a new route file`: `nextLoad`; write `app/extra.tsx` and add a `Link` to it in `app/index.tsx` in the same test step (two writes; wait for the load and then for the link); a click opens the route.
  - 9 `a module that only an unopened route imports`: `nextLoad` (stage 1 reloads); change `lib/only-about.ts`; after the load click the link to `/about`; the route shows the new text. (Stage 2: no reload: Task 31.)
  - 11 `a change of server.ts`: `window.__stay = 1`; `server.nextEvent('backend')`; change the hook to put `NEW:` before the title; the event has `state: 'restarted'`; add a note in the page; the list shows `NEW:<title>`; `__stay` is 1.
  - 12 `a rule change in schema.ts`: `nextLoad`; change a rule; the page loads again.
  - 14 `two tabs get the same message`: two pages; `nextLoad` on both; one change; both load.
  - 15a `a css change does not reload` is test 5 on this server (stage 1 is `--no-fast-refresh` behaviour); nothing more.
- [ ] **Step 2: Run; expect the failure of the import.** `$BURI sh -c 'cargo build --release -p ferrobase && cd e2e && FERROBASE_E2E_PORT=4320 pnpm exec playwright test dev.spec.ts'`.
- [ ] **Step 3: Write `dev-server.ts`** from `start` of `e2e/react-compiler.spec.ts` (the same env and the empty PATH), with the program arguments `['dev', '--app', app, '--data', join(work, 'data'), '--port', String(port), '--insecure-dev-auth', '--dev-user', testId('alice'), ...flags]` and a line reader that puts each JSON line into a queue for `nextEvent`.
- [ ] **Step 4: Run.** Expected: `8 passed`. Then the whole suite: `$BURI sh -c 'cd e2e && FERROBASE_E2E_PORT=4320 pnpm exec playwright test'`.
- [ ] **Step 5: CI.** The Playwright job (`ci.yml`, lines 353 to 395) runs `pnpm exec playwright test`, which now has `dev.spec.ts`: no new step. `playwright.prebuilt.config.ts` gets `testIgnore: ['dev.spec.ts']`, with the comment "dev.spec.ts starts its own dev servers; the prebuilt path has no part in it" (the React Compiler spec has the same property and runs two times today; do not change that here). In the job `build-numbers` (lines 186 to 260) add two steps on the three targets, which fail only on an error: `cargo test --release -p ferrobase-build --test dev_numbers -- --ignored --nocapture` and `cargo test --release -p ferrobase --test dev_numbers -- --ignored --nocapture`.
- [ ] **Step 6: Documents.** README: a section `## Develop: ferrobase dev` after "Quick start" with the flags of spec 5, the event table, the table of spec 10, the backend table of spec 15, the security rules of spec 17 (with the sentence of D31: "The dev output can hold absolute paths of your machine. It never leaves the machine: the server listens on 127.0.0.1 only."), the limits of spec 16, and "Fast Refresh: not in this version; each JavaScript change reloads the page" (Task 31 replaces the sentence). Remove dev mode from "Not supported in this version". The main design, section 8, and the React Compiler plan as spec 23 says.
- [ ] **Step 7: All checks, then commit.** `git commit -m "Dev: browser tests of stage 1, numbers in CI, and the documents"`.

**Corrections after Task 26 (as built; later tasks use these):**
- Rulings first: a route conflict at start is production's error (it was already: `app/index.tsx` with `app/(home)/index.tsx` is no conflict in production either, only the warning `route_warning`; dev mode now logs the warnings of the first build and of each batch); SIGINT and SIGTERM stop `dev` in order, with the exit code 130 or 143 (`dev::Stopped`; the change source ends at the signal, so the loop's own stop runs); a start that panicked is `StartFailure::Panicked` and opens the data directory no more in the process.
- `e2e/dev-server.ts` has `watchDevEvents(page)` (call it before the page opens; `nextApplied` needs it: a binding of the page gives each `ferrobase:dev` event to the test with no race) and `nextReadyFrame(page)` (the `ready` frame of the dev socket: the server knows the page, so a lazy request of a click works). `nextEvent(name)` gives the next line of that name after the call.
- Test 9 asserts `none` and no reload (spec 10 and spec 18), not a reload. Test 8 waits for each of its two writes in turn (each is one batch and one reload).
- Found by the browser tests and fixed: FSEvents gives events of writes from before the stream started (an event of a known file whose stamp did not change is no change now); One's client asks for loaders under `/_one/assets/` in development (the site serves the stubs there); a lazy route that did not compile answers 200 with a module that waits for ever (a 500 was a console error, and the router's error could reload the page before the `error` frame).
- The fixture has `tsconfig.json` (the example's `@tanstack/db` path, so the client and the app use one copy). Task 31 changes tests 6, 9 and 14 by number, as planned; test 9 already has the stage 2 form.

**PR group 8: Task 26.** Stage 1 is whole: `ferrobase dev` is a documented command.

---

## Part C: stage 2 (React Fast Refresh)

Stage 2 starts only when the facts file has "Proved" (or a recorded fallback) for U1, U2 and U5.

### Task 27: The refresh transform, the dev footer and the preamble in their final form

**Required by the review of Task 14 (Tasks 27 and 28):** until Task 27, the preamble of Task 3 calls `__rolldown_runtime__.refreshRegister` and sets `refresh`, and the runtime of Task 14 keeps both with no effect. No test runs the real preamble with this runtime. Task 27 (or Task 28, which replaces the two members) adds a QuickJS test in `tests/dev_runtime.rs` with a React fixture: the entry of a dev build with the real preamble and the real `react-refresh` runs with the runtime, `$RefreshReg$` reaches the runtime for a component of app code, and no exception goes out. Task 27 also removes `window.__hookInjected` (the mark of the deleted spike test).

**Files:**
- Create: `crates/ferrobase-build/src/dev/preamble.rs`
- Modify: `crates/ferrobase-build/src/web.rs` (the code of Task 3 moves out), `dev.rs`, `error.rs` (no new variant: the warning is a `Diagnostic`), `crates/ferrobase-build/tests/dev_facts.rs`, `README.md` (the warning code)

**Interfaces:**
- Consumes: `sources::node_package_root(from: &Path, name: &str) -> Result<Option<PathBuf>, (PathBuf, std::io::Error)>` (`sources.rs:59`), `react_compiler::is_source` (Task 3), `Mode::Dev { fast_refresh }`, facts F1 to F4 of the spec.
- Produces:

```rust
// dev/preamble.rs
/// The id of the preamble module, and its resolved id.
pub(crate) const PREAMBLE: &str = "virtual:ferrobase-preamble";
pub(crate) const PREAMBLE_RESOLVED: &str = "\0virtual:ferrobase-preamble";
/// The statement that the build adds at the end of each module of app and package source.
pub(crate) const FOOTER: &str = "\n;import.meta.hot.ferrobaseEnd();";
/// `react-refresh/runtime` of the app: from the app's `node_modules`, then from the directory of `react-native`. `None`: no Fast Refresh.
pub(crate) fn refresh_runtime(app: &Path) -> Result<Option<PathBuf>, BuildError>;
/// The text of the preamble: imports the runtime at `runtime` (a JSON string of the canonical path), calls
/// `injectIntoGlobalHook(globalThis)`, sets `globalThis.$RefreshSig$`, and calls `__rolldown_runtime__.setRefresh(runtime)`.
pub(crate) fn preamble_module(runtime: &Path) -> String;
```

`DevWeb::fast_refresh()` is `options.fast_refresh && refresh_runtime(app)?.is_some()`. When the option is on and the runtime is absent, the first task has the warning `Diagnostic::new("fast_refresh_unavailable", "the app has no react-refresh package (react-native brings it), so each JavaScript change reloads the page")`.

- [ ] **Step 1: Tests (the unit tests fail to compile; the facts tests fail on the names).**
  - `dev/preamble.rs`: `the_runtime_is_found_in_the_app_then_beside_react_native` (two temporary trees; `None` for a tree with neither); `the_preamble_has_the_four_statements_in_order` (the index of `injectIntoGlobalHook` is less than the index of `setRefresh`); `a_path_with_a_quote_is_a_json_string`.
  - `tests/dev_facts.rs`: `f2_the_registrations_are_after_each_statement_of_the_source` (in a factory of a patch for `app/Counter.tsx` of `e2e/fixture-dev`: the index of the last statement of the source text, a marker `globalThis.__LAST = 1` that the test adds as the last line, is less than the index of `ferrobaseEnd()`, which is less than the index of the first `$RefreshReg$(`); `f3_the_footer_is_the_last_statement_before_the_registrations_in_the_first_chunk_and_in_a_factory` (the same order in the entry or lazy chunk); `the_footer_is_only_in_app_and_package_source` (no `ferrobaseEnd` in the factory of a module of `node_modules`: assert on a lazy chunk that carries `react-native-web` code); `with_fast_refresh_off_the_output_has_no_refresh_code` (no `$RefreshReg$`, no `ferrobaseEnd`, no `injectIntoGlobalHook`); `an_app_with_no_react_refresh_has_no_refresh_code_and_one_warning` (a unit test of `dev.rs` on the seam `fn fast_refresh_state(option: bool, runtime: Option<&Path>) -> (bool, Option<Diagnostic>)`: `(true, None)` gives `(false, Some(warning with the code fast_refresh_unavailable))`; `(false, None)` gives `(false, None)`; `(true, Some(path))` gives `(true, None)`. A whole build with no `react-refresh` is not a test: the example's `node_modules` has the package, and a tree without it would be a second install); `the_footer_does_not_move_a_source_position` (the map of a patch gives the same source line for a marker in a file with the footer as Task 7's test gives).
- [ ] **Step 2: Run; expect the failures.** `$BURI cargo test -p ferrobase-build --lib dev::preamble && $BURI cargo test -p ferrobase-build --test dev_facts f2_ f3_ footer refresh`.
- [ ] **Step 3: Implement.** Move the footer, the preamble and the JSX options from `web.rs` into `preamble.rs` and call them from the `transform`, `resolve_id` and `load` hooks. The footer is added after the React Compiler step and after uniwind's suffix, to the code that the hook returns (when the hook would return `None`, it returns the source text with the footer and no map: Rolldown's `SOURCEMAP_BROKEN` warning for it is dropped in `take_task`, as for the two edits of today). The preamble is the first import of the virtual entry only when `fast_refresh()` is true.
- [ ] **Step 4: Run.** `$BURI cargo test -p ferrobase-build`. Expected: all pass.
- [ ] **Step 5: All checks, then commit.** `git commit -m "Build: the refresh transform, the dev footer and the preamble"`.

**Corrections after Task 27 (as built; later tasks use these):**
- `dev/preamble.rs` has `PREAMBLE`, `PREAMBLE_RESOLVED`, `FOOTER`, `jsx_options(fast_refresh)`, `refresh_runtime(app)` and `preamble_module(runtime)`. `refresh_runtime` gives the canonical `runtime.js` of `react-refresh` (from the app, then beside `react-native`, both by `node_package_root`); the plugin resolves the preamble's import of that path with `ctx.resolve` from the app (the facts of its package).
- The preamble names `globalThis`, not `window` (the same text runs in QuickJS and in part 5e): `injectIntoGlobalHook(globalThis)`, `globalThis.$RefreshSig$ = …createSignatureFunctionForTransform`, `globalThis.__rolldown_runtime__.setRefresh(RefreshRuntime)`. No `window.__hookInjected`. The U2 test finds `.injectIntoGlobalHook(globalThis);`.
- The runtime has `setRefresh(runtime)`: it keeps `refresh` and sets `globalThis.$RefreshReg$ = (type, name) => this.refreshRegister(type, name)`. `refreshRegister` still has no effect (Task 28 replaces both members; `setRefresh` keeps its name).
- `BuildInputs::refresh_runtime: Option<&Path>`; the plugin's `fast_refresh()` is "a refresh runtime was given in a dev build with Fast Refresh". `Core::start` takes the option, looks for the runtime, and `fast_refresh_state(option, runtime)` gives the flag of the build (`Mode::Dev { fast_refresh }`, so the JSX refresh option too) and the warning `fast_refresh_unavailable` of the first task. `DevWeb::fast_refresh()` is that flag.
- The `transform` hook adds the footer to the output of every other step (the compiler's output, uniwind's suffix, the dependency patches, the server-only port), or to the source text with `map: null` when no step changed it (`OneEntryPlugin::edit` holds the edits after the compiler step).
- Tests: `dev/preamble.rs` (4 unit tests), `dev.rs` `an_app_with_no_react_refresh_has_no_refresh_code_and_one_warning`, `tests/dev_facts.rs` `f2_…`, `f3_…` (the factory of the home page's lazy chunk, and the first chunk of a plain build of the new fixture `tests/fixture-dev-react`), `the_footer_is_only_in_app_and_package_source` (the entry carries `react-native-web`; the lazy chunk of a route that alone imports `deepmerge`, because the entry holds all of `react-native-web`), `with_fast_refresh_off_the_output_has_no_refresh_code`, `the_footer_does_not_move_a_source_position` (`lib/label.ts`), and `tests/dev_runtime.rs` `the_real_preamble_and_react_refresh_run_with_this_runtime` (the plain build of `tests/fixture-dev-react`, whose entry imports the preamble; a spy on `refreshRegister`). The QuickJS harness links `node_modules` of each fixture copy to the example's (else Fast Refresh is off).

### Task 28: The Fast Refresh rules in the runtime

**Files:**
- Modify: `crates/ferrobase-build/src/dev/runtime.js`, `crates/ferrobase-build/tests/dev_runtime.rs`, `crates/ferrobase-build/tests/fixture-dev-plain/` (add `Comp.jsx`, `Mixed.jsx`, `hook.js`, `throws.js`, `connects.js`), `tools/dev-client/types.d.ts`

**Interfaces:**
- Consumes: the `DevRuntime` members of Task 14; the shell contract; `react-refresh`'s `register(type, id)`, `performReactRefresh()`, `isLikelyComponentType(type)`, `createSignatureFunctionForTransform()`; the reference walk of fact R8.
- Produces (members of `FerrobaseDevRuntime`; `types.d.ts` declares them):

```js
/** The preamble gives the refresh runtime. Sets `globalThis.$RefreshReg$`. */
setRefresh(runtime)
/** Rules 1 to 11 of spec 11 for one `js` part. The shell calls it through `shell.applyJs`. */
async applyJs({ url, seq, changedIds })   // → 'refresh' | 'none' | 'reload'; 'none': no module ran (rule 3), or a module threw (rule 9)
/** `@ferrobase/client` calls `globalThis.__ferrobase_dev_connection__()` when it opens a socket; the runtime sets that global. */
```

State of the runtime: `currentModule` (cleared by `registerModule(id)`, set by `ferrobaseEnd()` of the context of `id`), `componentModules: Set<string>` (a module is added when `$RefreshReg$` runs with a current module, and removed by `registerModule` of the same id), `lastSeq = 0`, `connectionsOpened = 0`.

- [ ] **Step 1: Tests (`tests/dev_runtime.rs`; they fail: `applyJs` is not a function).** The harness of Task 14, with `start_plain_for_tests(.., DevOptions { fast_refresh: true, .. })`, `__ferrobase_dev__.load = (url) => { evalPatch(url); return Promise.resolve() }` (a host function that evaluates the patch code that the test stored under the URL; a URL with no stored code rejects), and a stub refresh runtime given through `__rolldown_runtime__.setRefresh({ registered: [], refreshes: 0, register(t, id) { this.registered.push(id) }, performReactRefresh() { this.refreshes++ }, isLikelyComponentType: (t) => typeof t === 'function' && /^[A-Z]/.test(t.name), createSignatureFunctionForTransform: () => () => {} })`. The fixture graph: `main.js` imports `a.js` and `Comp.jsx`; `a.js` imports `leaf.js` and calls `import.meta.hot.accept()`; `Comp.jsx` exports only `Comp` and imports `hook.js`; `hook.js` exports `useLabel`; `Mixed.jsx` exports `Mixed` and `LIMIT` and is imported by `main.js`; `cycle1.js` and `cycle2.js` import each other and `main.js` imports `cycle1.js`; each module adds its id to `globalThis.__runs`. Each test makes a real patch with `DevWeb::change` and calls `applyJs` with the patch's `seq` and `changed_ids`. Each test whose result is `reload` also asserts `reloads.length == 1` and `errors.length == 0`, so that an exception in the walk cannot pass as a reload:
  - `a_self_accepting_module_runs_again`: a change of `a.js`: result `refresh`; `__runs` gains `a.js` only; `refreshes == 1`.
  - `a_component_module_is_a_boundary`: a change of `Comp.jsx`: `refresh`; `__runs` gains `Comp.jsx` only; `registered` gains `"Comp.jsx Comp"`.
  - `a_change_below_a_boundary_runs_the_chain`: a change of `hook.js`: `refresh`; `__runs` gains `hook.js` then `Comp.jsx`; `main.js` does not run. And a change of `leaf.js`: `leaf.js` then `a.js`.
  - `no_boundary_asks_for_a_reload`: a change of `Mixed.jsx` (a component and a constant): the walk reaches `main.js`, an entry: result `reload`, `reloads.length == 1`, `refreshes` is as before, and no module ran.
  - `an_import_cycle_asks_for_a_reload`: a change of `cycle2.js`.
  - `a_missing_factory_asks_for_a_reload`: the test deletes `__rolldown_runtime__.factories` entry of `Comp.jsx` after the patch loaded (it wraps `load`), then the walk needs it: `reload`.
  - `a_seq_gap_asks_for_a_reload`: `applyJs` with `seq: 3` when the last was 1: `reload`, and `loads` did not grow (the patch is not loaded).
  - `a_patch_that_does_not_load_asks_for_a_reload`: a URL with no stored code.
  - `a_changed_id_that_did_not_run_is_skipped`: `lazy.js` was never imported; a real patch of a change of `lazy.js`: the result is `none`, `__runs` does not gain `lazy.js`, `refreshes` is as before, and `lastSeq` is the patch's `seq`.
  - `dispose_runs_for_each_removed_module_and_data_stays`: `a.js` and `leaf.js` call `import.meta.hot.dispose((data) => { data.n = (data.n ?? 0) + 1 })`; after a change of `leaf.js`, the `data.n` of both contexts is 1, and the second run of `a.js` reads `import.meta.hot.data.n == 1`.
  - `a_boundary_that_is_no_longer_only_components_walks_on`: change `Comp.jsx` so that it also exports `const X = 1`: the walk goes on to `main.js`: `reload`.
  - `a_module_that_throws_shows_an_update_error_and_the_next_update_runs_it`: a change of `a.js` to code that throws: the result is `none`, `errors` has one entry of the kind `update` with the message of the throw, `reloads` is empty, `refreshes` is as before; then a good change of `a.js`: `refresh`, and `a.js` ran.
  - `a_sync_connection_opened_during_an_update_asks_for_a_reload`: `connects.js` (imported by `a.js`) calls `globalThis.__ferrobase_dev_connection__?.()` at load; a change of `connects.js`: `reload`. A call outside an update (at the first load) asks for nothing.
  - `a_module_with_no_footer_registers_no_component`: call `$RefreshReg$(function Lib() {}, 'Lib')` directly after `registerModule('x')` with no `ferrobaseEnd`: `registered` does not grow.
  - `accept_with_a_function_gets_the_new_exports`.
- [ ] **Step 2: Run; expect the failures.** `$BURI cargo test -p ferrobase-build --test dev_runtime`.
- [ ] **Step 3: Implement** `applyJs` as the eleven rules in their order (one function for the walk that returns the update set and the boundaries, or the reason for a reload; one function that runs it). A reload goes through `shell.reload(reason)` and gives the result `reload`. `shell.applyJs = (js) => this.applyJs(js)` is set in the constructor. `invalidate()` of a context calls `shell.reload`.
- [ ] **Step 4: Run.** `$BURI cargo test -p ferrobase-build --test dev_runtime`, then the type check of the dev client. Expected: all pass.
- [ ] **Step 5: All checks, then commit.** `git commit -m "Dev: the Fast Refresh rules in the runtime part of the dev client"`.

**Corrections after Task 28 (as built; later tasks use these):**
- The engine patches only the modules that a page holds: a change of `lazy.js`, which no page asked for, gives `Noop`. So `a_changed_id_that_did_not_run_is_skipped` first gives the page the lazy chunk of `lazy.js` on the server side (`DevWeb::lazy` and `delivered`), and the page does not run it. Then the change gives a real patch whose changed id the page did not run.
- The fixture has no `throws.js`: the test of rule 9 changes `a.js` to code that throws.
- `applyJs` asks for each reload with `shell.reload(reason)`. The shell does not reload a second time after a result `reload` of `applyJs`; it reloads by itself only when no runtime gave `applyJs`.
- Rule 9 shows the error `{ code: 'update_threw', message }` (kind `update`). The modules whose run did not come to its end (no dev footer ran) get back their `accept` calls and their component mark, so the next update finds the same boundaries. A boundary that did not run because an earlier boundary threw stays out of the module cache.
- Rule 8: the walk goes on from a component boundary that ran, without a second run of it; a module that already ran in the update stops the walk.
- `refreshRegister` stays (the React test spies on it) and has its effect. `ferrobaseEnd()` sets the current module. The test's load function is JavaScript (`(0, eval)(code)` of the stored text), not a host function.

### Task 29: The client library tells the dev runtime when it opens a connection

**Files:**
- Modify: `client/src/connection.ts` (line 1065, before the socket is made)
- Test: `client/tests/` (the test file that covers `connect`; read the directory and add to the file that has the `webSocketFactory` tests)

**Interfaces:**
- Produces: one call, `(globalThis as { __ferrobase_dev_connection__?: () => void }).__ferrobase_dev_connection__?.()`, each time `connection.ts` makes a socket (the first connect and each reconnect).

- [ ] **Step 1: Tests (they fail: the call does not exist).** `the dev signal is called once for each socket`: set the global to a counter, connect with a `webSocketFactory`, close the socket, let the client connect again: the counter is 2. `no dev signal is no error`: with the global absent, `connect` works (the existing tests are the proof; add one assertion that `typeof globalThis.__ferrobase_dev_connection__ === 'undefined'` in a test that connects).
- [ ] **Step 2: Run; expect 0 calls.** `$BURI sh -c 'cargo build --release -p ferrobase && cd client && pnpm install --frozen-lockfile && pnpm exec vitest run'`.
- [ ] **Step 3: Implement** the one line, with the comment "Dev mode only: the dev runtime reloads the page when an update opens a second connection (Ferrobase part 5d). In production the global does not exist."
- [ ] **Step 4: Run** the command of Step 2 and `$BURI sh -c 'cd client && pnpm exec tsc --noEmit'`. Expected: all pass.
- [ ] **Step 5: Commit.** `git commit -m "Client: tell the dev runtime when a sync connection opens"`.

**Corrections after Task 29 (as built; later tasks use these):**
- Ruling 1 (after Task 28): when a boundary of an update throws, each module of that update's set that is not in the module cache after the throw (the boundaries that did not run, and the modules that only they would have run) is stale (`stale` of the runtime). A changed id that is stale, or a walk that meets a stale importer, reloads with the reason `<id> did not run again after an update that threw`. A new run of the module (`registerModule`) clears the mark. The module that threw stays in the cache (rule 9: the next update runs it again).
- Ruling 2 (after Task 28): `shell.reload` called while `applyJs` runs is held; the shell sends `applied` with `reload` (and the `ferrobase:dev` event), then reloads. A reload asked during an update (for example `invalidate` in an `accept` function) makes the result `reload` though `applyJs` gave another one. The contract `applyJs({url, seq, changedIds})` and its use of `shell.reload` are unchanged.
- The client calls the global in `open()` of `connection.ts` (not at line 1065: the file grew), before the socket is made.
- Review 27 fix: `DevSession::run_until` waits for each backend start that the stop cancelled (a drop guard on the start's `JoinHandle`), with the data-dir lock held, and stops a backend that such a start gave as the final stop. Test hooks `BackendHooks::hold_start` and `until_cancelled_start_awaited`; the dev test harness runs `run_until` with a stop (`Harness::signal`, `until_listener_closed`). The first start (in `DevSession::start`, cancelled by `dev`) is not waited for.

### Task 30: The session sends hot updates

**Files:**
- Modify: `crates/ferrobase/src/dev/mod.rs` (`dev` gives `fast_refresh: !no_fast_refresh`), `session.rs`, `crates/ferrobase/tests/dev_session.rs`, `crates/ferrobase/tests/dev_command.rs`

**Interfaces:**
- Consumes: `DevWeb::fast_refresh()`, `Facts::fast_refresh`, `Decision::Update { js: true, .. }`, `JsUpdate`, `DevSite::add_payload`.

- [ ] **Step 1: Tests (they fail: the frame is `reload`).** In `dev_session.rs`, with `fast_refresh: true` in the harness options:
  - Replace `a_component_change_gives_built_and_the_page_reloads_in_stage_one` with `a_component_change_gives_refresh_and_an_update_with_a_patch`: `built` with `action: Refresh`; the frame is `{"t":"update","build":2,"js":{"url":"/__ferrobase/dev/payload/<file>","seq":1,"changedIds":["app/Counter.tsx"]}}`; `GET <url>` holds the new text and ends with the delivery statement and the map comment; `GET <url>.map` is JSON whose `sources` hold `app/Counter.tsx`.
  - `the_same_bytes_give_none` stays.
  - `after_a_failed_batch_the_fix_gives_an_update_not_a_reload`: the socket gets `error`, then `clear` and `update` with `seq: 2`.
  - `a_new_tailwind_class_gives_an_update_with_both_parts`: one frame with `js` and `css`.
  - `no_fast_refresh_gives_reload_for_a_component_change_and_css_for_a_style_change` (the harness with `fast_refresh: false`): the two stage 1 tests under this name.
  - `two_pages_get_their_own_seq`: a second socket joins after the first update; the next change gives the first socket `seq: 2` and the second `seq: 1`.
  - `a_delivered_frame_reaches_the_engine`: after `delivered` of the first patch's file, a change of a module that the first patch carried gives a patch whose code does not hold a marker of an unchanged module that the first patch held (the test picks `lib/label.ts` as the unchanged module and `app/Counter.tsx` as the changed one, and asserts on the marker `LABEL_ONE`).
  - `applied_from_a_page_is_an_event`.
  - In `dev_command.rs`: `no_fast_refresh_is_a_flag` (with the flag, the output has no `$RefreshReg$`: `GET /assets/entry.js` and the lazy chunk of `/` are read).
- [ ] **Step 2: Run; expect the failures.** `$BURI cargo test -p ferrobase --test dev_session --test dev_command`.
- [ ] **Step 3: Implement.** `facts.fast_refresh = web.fast_refresh()`; step 7 of the loop sends `Update { js: Some(JsUpdate { url, seq, changed_ids }), css }` for `Decision::Update { js: true, .. }`.
- [ ] **Step 4: Run.** Expected: all pass.
- [ ] **Step 5: All checks, then commit.** `git commit -m "Dev: the session sends hot updates to the pages"`.

**Corrections after Task 30 (as built; later tasks use these):**
- The patch URL of the `js` part is `/__ferrobase/dev/payload/<engine>/<file>` (corrections after the review of Task 21), not `/__ferrobase/dev/payload/<file>`. Step 7 of the loop already sent the `update` with `js` (Task 23); Task 30 gave `dev` the value of `--no-fast-refresh`. `dev_session.rs`: `start()` has Fast Refresh, `start_with_no_fast_refresh()` the stage 1 form.
- Rulings after Task 29: rule 8 compares export names as a set. The first start of the backend and a stop of a restart run in an `OnItsThread` guard; a dropped future leaves the thread, with a clone of the data-dir lock, in `BackendThreads` (new field `SessionOptions::threads`). `BackendThreads::end()` waits for them with no time limit; `dev` calls it when the signal comes during `DevSession::start`, and `run_until` at its end. A `DevSession` dropped with a backend (a signal during the first web build) gives it the orderly stop through the same list.
- Review 29 fixes: the runtime's `stale` set is `pending` (each module of an update that threw whose run did not end, with whether it was a boundary); the next update starts its walk from them and runs them again. An `accept` that throws still refreshes, then shows `accept_threw`. A rejected `applyJs` sends `applied` with `reload`, then reloads. The second signal also closes the database of a start that still runs (`BackendThreads::close_starting_within`).
- **The blocker (ruling; the owner can veto it):** the preamble is gone. The first lazy compile moved React DOM into a plain shared chunk that ran before the preamble on any later load, so hot updates rendered nothing after a reload. `DevWeb::refresh_script()` (from `preamble::refresh_script`) is a module script that holds the app's `react-refresh`, calls `injectIntoGlobalHook(globalThis)`, sets `$RefreshSig$` and keeps the runtime in `globalThis.__ferrobase_refresh__`; the dev runtime's constructor takes it. The site serves it at `ferrobase_build::dev::REFRESH_PATH` (`/__ferrobase/dev/refresh.js`, through the guard), `DevSite::set_refresh_script` sets it for each engine, and `dev_index_html(entry, stylesheet, session, build, refresh)` puts the script before the entry. Browser tests 6, 8 and 14 have the stage 2 form (hot updates), and `a hot update after a lazy compile and a full reload renders` is the test of the blocker.

### Task 31: Browser tests of stage 2 and the documents

**Files:**
- Modify: `e2e/dev.spec.ts`, `e2e/fixture-dev/` (add `app/mixed-page.tsx` that imports `lib/Mixed.tsx`, which exports a component and a constant; `app/memo.tsx` and `lib/render-log.ts` copied from `crates/ferrobase-build/tests/fixture-react-compiler`), `e2e/package.json` and `e2e/pnpm-lock.yaml` (`@jridgewell/trace-mapping`, for test 16), `README.md`, the 5d spec (`Status: built`, and a section "Changes made during the build"), `docs/specs/2026-11-30-ferrobase-design.md` section 8

- [ ] **Step 1: The browser tests (they fail on the server of stage 1 behaviour only where the text says).** Servers: `base + 10` (the default), `base + 12` with `--no-fast-refresh`. Each test of a hot update sets `window.__stay = 1` first and asserts it at the end.
  - 1 `a changed component keeps its state`: the test of Task 3 on the product (`applied` is `{ build, result: 'refresh' }`; the counter is 3).
  - 2 `a second useState mounts the component again with no reload`: the counter is 0; `__stay` is 1.
  - 3 `a changed helper module`: change `lib/label.ts`; the label shows `LABEL_TWO`; the counter is 3.
  - 4 `a file with a component and a constant reloads`: on `/mixed-page`; `nextLoad`; change `lib/Mixed.tsx`; `server.nextEvent('applied')` has `result: 'reload'`.
  - 5 (the second part) `a new tailwind class`: add `className="mt-[13px]"` to the counter's wrapper; `applied` is `refresh`; `getComputedStyle(...).marginTop` is `13px`; the counter is 3.
  - 6 (changed) `a syntax error and its fix keep the state`: the overlay shows; the fix gives `applied` with `refresh` (no load); the overlay is gone; the counter is 3.
  - 9 (changed) `a module of an unopened route`: change `lib/only-about.ts`; `server.nextEvent('built')`; the page did not load again (`__stay` is 1); click the link; the route shows the new text.
  - 10 `the lab page of React Compiler`: on `/memo`, run the step of `e2e/react-compiler.spec.ts` (3 ticks, a report) and read `fixed=1 changing=4` for the compiled parent; change a text of `app/memo.tsx`; `applied` is `refresh`; one tick and a report: the compiled parent still has `fixed=1`, and its tick count did not go back to 0.
  - 13 `one sync socket before and after a component change`: count `page.on('websocket')` for URLs that end with `/ws`: 1 before and 1 after a change of `app/Counter.tsx`; then `nextLoad`, change `lib/db.ts` (the module that calls `connect`): the page loads again.
  - 14 (changed) `two tabs get the same update`: both give `applied` with `refresh`.
  - 15 `--no-fast-refresh`: on `base + 12`: a component change loads the page again; a CSS change gives `applied` with `css` and `__stay` is 1.
  - 16 `a source map`: change `app/Counter.tsx` so that a click on a new button throws `new Error('E2E_THROW')` on a line that the test knows (it writes the whole file); `applied`; `const error = page.waitForEvent('pageerror')`; click; in `error.stack`, take the first frame `…/__ferrobase/dev/payload/<file>:<line>:<column>`; fetch `<that URL>.map`; `originalPositionFor(new TraceMap(map), { line, column })` gives `source` that ends with `app/Counter.tsx` and the known `line`.
- [ ] **Step 2: Run.** `$BURI sh -c 'cargo build --release -p ferrobase && cd e2e && pnpm install && FERROBASE_E2E_PORT=4320 pnpm exec playwright test dev.spec.ts'`. Expected before the fixture and the test changes: the failures of tests 1 to 4, 10, 13, 15, 16 "not found"; after: `17 passed` (8 of stage 1 with 3 changed, and 9 new).
- [ ] **Step 3: The whole suite three times, each a new server** (not to get a pass: to see a test that depends on an order): `$BURI sh -c 'cd e2e && for i in 1 2 3; do FERROBASE_E2E_PORT=4320 pnpm exec playwright test || exit 1; done'`. A failure in a run is a defect: find its cause.
- [ ] **Step 4: Documents.** README, section "Develop: ferrobase dev": replace the sentence about Fast Refresh with the table "What the developer sees" of spec 11, the flag `--no-fast-refresh`, the warning `fast_refresh_unavailable`, and the limits of spec 16 for Fast Refresh. The 5d spec: `Status: built`; each row of spec 22 has its state; "Changes made during the build" lists each fallback that a spike applied. The main design, section 8: the dev client has Fast Refresh.
- [ ] **Step 5: All checks, then commit.** `git commit -m "Dev: browser tests of Fast Refresh, and the documents of part 5d"`.

**PR group 9: Tasks 27 to 31.** Stage 2 is whole.

---

## Pre-flight scan

Read before Task 1. Each row was checked in the text of this plan. "Ruling" is the decision for a conflict; the task text above already has it.

### Pairs of tasks that share a file or an interface

| Tasks | Shared | Produced against consumed | Conflict and ruling |
|---|---|---|---|
| 1, 12 | `dev.rs`: `DevWeb`, `Task`, `DevOutput`, `ClientUpdate`, `Patch` | Task 12 adds `PageChange`, `remove_client`, `delivered`, `fast_refresh` | Conflict: a spike type with a second, final type later would make two names. Ruling: Task 1 makes the types with their final names and signatures, hidden; Task 12 only adds. |
| 1, 11 | `web.rs` `Mode` and `react_compiler::Build` | `Mode::Dev { fast_refresh }` (the plugin and the options); `Build::WebDev` (the compiler step) | Conflict: two values for "dev". Ruling: both stay, with one rule: `Mode::Dev` makes a step with `Build::WebDev`; no code tests `Build` for the plugin's behaviour. |
| 1, 2 | `options()` `dev_mode.lazy` | Task 1 `Some(false)`, Task 2 `Some(true)` | Conflict found in Task 2: with `Some(true)` no build reads a route until a page asks for it, so the U4 tests that read route code failed. Done in Task 2: those tests open their routes with `lazy` and `delivered` first. |
| 1, 9, 15 | `ChangeKind`, `FileChange` | Task 1 makes them in `ferrobase_build::dev`; Task 9 re-exports them in `change.rs`; Task 15 merges them | Conflict: a second `ChangeKind` in `crates/ferrobase` would need a map between two equal types. Ruling: one type, in the build crate. |
| 9, 15 | `change.rs` | Task 9: `ChangeSource`, `Waiting`; Task 15: `merge`, `ChannelSource` | Conflict: the watcher (a spike) needs the trait before the task that owns the file. Ruling: Task 9 creates the file with the trait and the two types only. |
| 3, 14, 28 | `runtime.js` | Task 3: a first file with `applyUpdate`; Task 14: the stage 1 file; Task 28: adds `applyJs` | Conflict: after Task 14 the scratch server's page has no `applyUpdate`, and its browser test would fail. Ruling: Task 14 deletes the scratch server, its spec and its Playwright config; Task 28 writes `applyJs` new, with the git history of Task 3 as its reference. |
| 3, CI | `e2e/` | The spike spec needs `target/release/examples/dev_spike`; CI builds only the binary | Conflict: `pnpm exec playwright test` in CI would run the spike spec and fail. Ruling: the spec is in `e2e/spike/` with its own config `playwright.spike.config.ts`; the two main configs get `testIgnore: 'spike/**'`. It is run by name in Tasks 3 and 4 only. |
| 3, 27 | The footer, the preamble, `jsx.refresh` in `web.rs` | Task 3 writes them in `web.rs`; Task 27 moves them to `preamble.rs` and adds the warning | None: Task 27's tests name the same output. |
| 3, 14 | The hot context | The footer calls `import.meta.hot.ferrobaseEnd()` in each build with `fast_refresh: true` (the tests `u2_`, `u5_`) | Conflict: a stage 1 runtime with no `ferrobaseEnd` would throw in those builds. Ruling: the context of Task 14 has `ferrobaseEnd` with no effect; Task 28 gives it its effect. |
| 5, 8, 26 | `dev_numbers.rs` in two crates | Task 5: `ferrobase-build`; Task 8: `ferrobase`; Task 26 runs both in CI | None: two files, two commands. |
| 10, 19 | `origin_allowed` | Task 10 makes it public; `guard.rs` calls it for the Origin and, with `http://` before it, for the Host | None. |
| 10, 20, 24 | `Hub::close_all`, `Database::shutdown`, `upgrade_on` | `Backend::stop` calls the first two; the session's `/ws` route calls the third | Conflict: the hub and a late query can still hold an `Arc<Database>` after the stop. Ruling: `shutdown` does not need the last `Arc`; a late read on the old handle is correct. |
| 1, 13 | `AssetSink::memory` | `DevStyles::run` gives `bundle_css` a memory sink and takes its files | None. |
| 12, 18 | `Task::react_compiler` and the event | The task has a `ReactCompilerReport`; the event has `CompilerCounts` | Conflict: the whole report in each event line would print each skipped function for each save. Ruling: `CompilerCounts: From<&ReactCompilerReport>` with seven fields. |
| 12, 23 | `PageChange` | The session uses it for the action when no page is connected | Conflict (names): the first draft named the type `Change` and the field `change`, beside `DevWeb::change` and `FileChange`. Ruling: `PageChange` and `Task::page_change`. |
| 13, 16, 23 | `DevStylesheet::read`, `scan_dirs` → `Layout::style_read`, `scan_dirs` | The session copies them after each good styles step | None. |
| 14, 22 | The shell contract (`types.d.ts`) | The runtime reads `client`, `send`, `load`, `reload`, `showError`, sets `applyJs`; the shell makes them | None; `tsc` checks both files against one declaration. |
| 14, 21 | `dev_index_html` | The site calls it with the entry, the stylesheet `href`, the session, the build | None. |
| 17, 20 | `App::load_with_files`, `build_server_bundle_with_files` | `BackendInputs::load` joins the two lists into `read` | None. |
| 17, 21 | `public_files` | `DevSite::read_public` | None. |
| 18, 22, 23 | The build number | `Event::Built::build`, `PageState::build`, `Ready::build`, the `meta` of the page | Conflict: a number that grows for a batch with the action `none` would make a page that got no frame reload at its next `hello`. Ruling: defined once in Task 18: the number grows only for a good batch whose action is not `none`. |
| 19, 21, 23 | The URL of a patch | `JsUpdate::url` is `/__ferrobase/dev/payload/<file>`; the site serves that path | None. |
| 20, 23 | `start_backend` at the first start | `DevSession::start` returns `Err` when it fails | None: spec 5, exit 1 is "a failure at start that is not a build error of the app". |
| 23, 24 | Step 9 of the loop | Task 23 leaves it empty; Task 24 fills it | Between the two tasks a Server batch gives no event. Ruling: accepted; both tasks are in PR group 7. |
| 23, 30 | The test `a_component_change_gives_built_and_the_page_reloads_in_stage_one` | Task 30 replaces it | Conflict: the stage 1 test would fail in stage 2. Ruling: Task 30 names the replacement. |
| 25, 30 | `DevArgs::fast_refresh` | Task 25 parses the flag and gives `false`; Task 30 gives the flag's value | None. |
| 26, 31 | `e2e/dev.spec.ts`, tests 6, 9, 14 | Stage 1 waits for a load; stage 2 waits for `applied` | Conflict: the stage 1 form would time out in stage 2. Ruling: Task 31 changes the three tests, by number. |
| 26, 31, existing | Ports | `base + 7`, `+ 8`: React Compiler spec; `+ 9`: the spike; `+ 10`, `+ 11`: stage 1; `+ 12`: `--no-fast-refresh` | None. |
| 29, 28 | `globalThis.__ferrobase_dev_connection__` | The client calls it; the runtime sets it | None: the name is equal in both tasks. |

### Each task: its tests against its code

| Task | Do the tests prove the code, and can they pass with the code absent? | Ruling |
|---|---|---|
| 1 | Each `u4_` test reads a text or a count that only a build gives. | None. |
| 2 | `u3_an_unknown_id…` could pass if `lazy` refused each id. | The test `u3_a_lazy_route_is_factories…` in the same file fails then. |
| 3 | The counter at 3 with the new text could be a reload with a restored state. | The test asserts `window.__stay`. |
| 4 | A renderer count above 0 needs the hook before `react-dom`. | None. |
| 5, 8 | Measurement tests: they assert only that each task worked. | Correct by the rule for numbers. |
| 6 | `transformed == ["lib/shared.ts"]` cannot pass when the hook did not run: the list would be empty. | None. |
| 7 | A map with no token for the line would give no source. | The test asserts the source name and the line, not "no error". |
| 9 | "No batch under `node_modules`" passes when the watcher gives nothing at all. | Each such test waits for the batch of a later write outside, which must come. |
| 10 | `open_sockets() == 0` directly after the await proves that `close_all` waited. | None. |
| 11 | The secret test could pass when `.env.local` is not read at all. | The same test asserts that `FERROBASE_PUBLIC_X` of the same file is defined. |
| 12 | `the_observer_is_not_a_page` could pass with no observer. | `with_no_page_the_task_says_what_a_page_would_get` fails then. |
| 13 | `equal_inputs_give_unchanged` could pass if `run` always said `Unchanged`. | The first test needs `Changed(Some)`. |
| 14 | The QuickJS tests run the real entry of a real build. | None. |
| 15, 16, 18, 19 | Pure tables. | None. |
| 17 | The file lists are compared with exact paths. | None. |
| 20 | `tests/serve.rs` proves that `serve` did not change. | None. |
| 21 | The 404 tests could pass with an empty site. | Each has a 200 for a path beside it. |
| 22 | "No `Joined` event" is proved by the order: the event of a later good socket comes first. | None. |
| 23 | "No frame" and "no event" are proved by the order of a later frame or event. Conflict found: the first draft of the cache test read counts that no event has. | Ruling: the test counts the files of the cache directory. |
| 24 | "The old hook still runs" needs a write whose result differs between the two hooks. | The hook of the test changes the title. |
| 25 | The listener test needs a second address of the machine. | It fails, with a message, on a machine with none. |
| 26, 31 | Each reload test makes its wait before the write; each hot test asserts `__stay`. | None. |
| 27 | The order tests use indexes in real output. | None. |
| 28 | A `reload` result could come from an exception in the walk. | Each reload test asserts `reloads.length == 1` and that `errors` is empty. |
| 29 | The counter is 2 only when the reconnect also calls the global. | None. |
| 30 | The patch URL is fetched and its text is read. | None. |
