# Build pipeline, part 5d: web dev mode: design

Date: 2026-12-07
Status: built (stage 1 and stage 2; section 25 lists the changes made during the build)
Parent: `docs/specs/2026-11-30-ferrobase-design.md`, section 8 ("Dev mode") and section 12. Builds on part 5a (`docs/specs/2026-12-01-build-5a-web-build-design.md`) and on the React Compiler step (`docs/plans/2026-12-06-build-react-compiler.md`).

## 1. Goal

`ferrobase dev` serves an app for development. It watches the files of the app. After a change it builds only what changed, and the open page shows the result without a manual reload: a changed component with React Fast Refresh (its state stays), a changed style with a new stylesheet, and any other change with a full reload. A build error shows in the terminal and in the page, and the next good build removes it. A change of server code or of a schema restarts the data part of the server in the same process.

Part 5d has two stages. Each stage is complete and can ship alone.

| Stage | Contents | Depends on the unproved facts |
|---|---|---|
| 1 | The command, the watcher, the incremental rebuild, the dev client with full reload, stylesheet update, the error overlay, the server and schema procedure | U3, U4, U6, U7, U8, U10, and U9 for a lazy chunk (section 22) |
| 2 | React Fast Refresh | U1, U2, U5, and U9 for a patch |

Stage 1 is the v1 minimum of the main design. If the spike of stage 2 fails, stage 1 stays and the owner decides.

## 2. Not in part 5d

- Native dev mode, a dev server for phones, dev TLS, a bind address other than the loopback address (part 5e and sub-project 8).
- A change of `ferrobase serve` or `ferrobase build`. `serve` keeps its full build at start and does not watch.
- A debugger, a view of the compiled code, an overlay for run-time errors of the app outside a hot update.
- `import.meta.hot` as a documented API for app code (decision D24).
- A seed, a reset of the dev database, `ferrobase dev --seed` (sub-project 4).
- A migration that dev mode writes or applies by itself from a changed `schema.ts` (decision D27).
- A watch of `node_modules`. A change of the lock file restarts the web engine (section 7); a hand edit in `node_modules` needs a new start.
- Windows.
- A disk cache of modules. The only disk cache is the React Compiler cache that exists (`<data>/cache`).

## 3. What exists

Read in the code on 2026-12-07.

- `ferrobase serve` (`crates/ferrobase/src/lib.rs`, `serve`, lines 272 to 386) does one sequence at start: lock the data directory, evaluate the schemas, build and load the server code, build the web app into `<data>/web`, open the database, run the migrations, compare the tables with the schema, add the dev users, listen on `127.0.0.1`. It has no file watch. A source change has no effect until the process starts again, and the new start builds everything again.
- The web build (`crates/ferrobase-build/src/web.rs`, `bundle`) makes a new `Bundler` for each bundle run and calls `write()`. It has no state between two builds. The only cache is the React Compiler cache on disk (plan of 2026-12-06, D9).
- The static handler (`crates/ferrobase/src/static_files.rs`) serves an index that is made once from `build.json`.
- The database (`ferrobase_data::Database`) gets its schema and its hooks at `open`. No function replaces the hooks or the schema of an open database. The hub (`ferrobase_sync::server::Hub`) has no function that closes its sockets.
- The names in the code that hold "watch" (`CompileWatch`, `tokio::sync::watch`) are not a file watch.
- Part 5a measured the incremental build of the `rolldown` crate and moved the module cache to this part (5a spec, sections 6 and 11).
- The spike (Q7) ran `rolldown_dev::DevEngine` with a full reload in a browser, and got HMR patches with React Refresh code on the server side. It built no client runtime.

## 4. Facts

Each fact that the design depends on has a state: **Proved** (by code or a document that was read, or by a probe that ran), or **Not proved** (then section 22 has its spike, and what the design does if it is false). Paths that start with `rolldown`, `oxc_` are in the Cargo registry source (`$HOME/code/vendor/cargo/registry/src/index.crates.io-*/`). "Probe" is a scratch crate that ran on Linux on 2026-12-07 with `rolldown` 1.3.2 (feature `experimental`) and `rolldown_dev` 1.3.2 (feature `testing`), on five small TypeScript files; it is not kept. The first task of the plan writes it again as a kept test.

### Rolldown

| # | Fact | State | Evidence |
|---|---|---|---|
| R1 | `Bundler` has `incremental_write(ScanMode)`, `incremental_generate(ScanMode)` and `compute_hmr_update_for_file_changes`, behind the crate feature `experimental` | Proved | `rolldown-1.3.2/src/bundler/impl_bundler_incremental_build.rs:46,53`; `impl_bundler_hmr.rs:28` |
| R2 | The crate `rolldown_dev` 1.3.2 has a dev engine: one task at a time, an HMR stage, then a rebuild with `RebuildStrategy::Always`; callbacks `on_output`, `on_hmr_updates`, `on_additional_assets`; `skip_write` keeps the output in memory; `watch.enabled: false` turns its own watcher off | Proved | `rolldown_dev-1.3.2/src/dev_engine.rs:67`; `bundling_task.rs:383-387`; `rolldown_dev_common-1.3.2/src/types/dev_options.rs:36-51`, `dev_watch_options.rs:14-39`; probe |
| R3 | With its watcher off, the engine takes a batch of changed files only through `ensure_task_with_changed_files`, which is behind the crate feature `testing`. The feature builds from crates.io, and the call gives the patch and the output | Proved | `dev_engine.rs:495-524`; probe: a changed file gave `Patch` (seq 1), then the output in `on_output` |
| R4 | The same bytes again give `HmrUpdate::Noop` | Proved | Probe; `https://github.com/rolldown/rolldown/blob/v1.3.2/internal-docs/hmr/design.md`, principle 6 |
| R5 | A syntax error gives `Err` in both callbacks with the diagnostic, and `BundleState { last_build_errored: true }`. The fix gives a patch again | Proved | Probe (`PARSE_ERROR`, then `Patch` seq 2) |
| R6 | The client decides the HMR boundary, not the server. A patch holds `registerGraph` and `registerFactory` calls and no driver code. The push carries `changedIds`, the patch file name and `seq` | Proved | `rolldown-1.3.2/src/hmr/hmr_stage.rs:836-965` ("No driver tail"); `rolldown_common-1.3.2/src/hmr/hmr_patch.rs:4-18`; the design document above |
| R7 | The Rust layer has no browser runtime of its own. `experimental.dev_mode.implement` is text that the HMR plugin adds to Rolldown's runtime module, after the class `DevRuntime` (a store: graph rows, module cache, factory map). Text with no side effect is removed by tree shaking | Proved | `rolldown_plugin_hmr-1.3.2/src/hmr_plugin.rs:33-48`; `runtime/runtime-extra-dev-common.js:54-399`; `rolldown-1.3.2/src/utils/apply_inner_plugins.rs:41-43`; probe (no `DevRuntime` in the output with an `implement` that is a comment) |
| R8 | A reference of the client walk exists (MIT): `crates/rolldown_testing/src/hmr-runtime.js` at the tag `v1.3.2`, 215 lines | Proved | Read at `https://raw.githubusercontent.com/rolldown/rolldown/v1.3.2/crates/rolldown_testing/src/hmr-runtime.js` |
| R9 | In the first chunk and in a factory, each module calls `createModuleHotContext(id)` and `registerModule(id, …)` before its own statements. `import.meta.hot` becomes the hot context of the module. The id is the path relative to `cwd` | Proved | Probe (the output text) |
| R10 | The server keeps one session for each client: the ship map and a sequence number. The engine has `register_client`, `remove_client` and `notify_payload_delivered(filename)`. The server adds `__rolldown_runtime__.payloadDelivered(<file>)` at the end of each patch and lazy chunk | Proved | `dev_engine.rs:316-353`; the design document, principle 2 |
| R11 | The engine sends `FullReload` by itself only after a tsconfig change or a lost update. It clears the resolver cache after a create, a delete, a `package.json` change or a failed task | Proved | `rolldown_dev-1.3.2/src/bundling_task.rs:92-101,154-207` |
| R12 | A changed file maps to its own module and to each module that named it, or a directory above it, as a transform dependency | Proved | `rolldown-1.3.2/src/hmr/hmr_stage.rs:141-163` |
| R13 | `dev_mode.lazy` compiles a dynamic import on request for one client (`DevEngine::compile_lazy_entry`), with the ship map. A page gets scope-hoisted code only at its start; each lazy route comes as factories. JSON and text modules are broken inside a lazy chunk at this version | Proved (document and code; not run) | `dev_engine.rs:372-451`; `https://github.com/rolldown/rolldown/blob/v1.3.2/internal-docs/lazy-compilation/design.md`, notes 1 to 12 and "Scope" |
| R14 | `rolldown_fs_watcher` 1.3.2 watches a directory with everything below it, gives batches of `FsEvent { path, kind }` (create, update, delete; files only) to a handler, and never watches a path that an `ignored` pattern matches | Proved (code; not run by us) | `rolldown_fs_watcher-1.3.2/src/watcher.rs:33-74`, `event.rs:5-20`, `config.rs:53-58` |

### Fast Refresh

| # | Fact | State | Evidence |
|---|---|---|---|
| F1 | Rolldown's transform takes `jsx.refresh`. The Oxc transform has three options: `refresh_reg` (default `$RefreshReg$`), `refresh_sig` (default `$RefreshSig$`), `emit_full_signatures` | Proved | `oxc_transformer-0.158.0/src/jsx/options.rs:178-204` |
| F2 | The transform adds `var _c; … $RefreshReg$(_c, "Name")` at the end of the module, after each statement of the source. It adds `var _s = $RefreshSig$()` at the start. It adds no import, no module id and no `accept` call | Proved | `oxc_transformer-0.158.0/src/jsx/refresh.rs:162-206`; probe |
| F3 | A statement that the build adds at the end of the source text of a module is the last statement before the `$RefreshReg$` calls, in the first chunk and in a factory. In a factory, the modules that it imports run after `registerModule` of the module itself | Proved | Probe (a line `import.meta.hot.x()` at the end of each file) |
| F4 | `react-refresh` 0.14.2 is in the example app (a dependency of `react-native` 0.88.0). Its runtime exports `register`, `createSignatureFunctionForTransform`, `performReactRefresh`, `injectIntoGlobalHook`, `isLikelyComponentType` | Proved | `example/node_modules/react-refresh/cjs/react-refresh-runtime.development.js:645-656` (after `pnpm install`) |
| F5 | React 19.3.0 in development fills the memo cache of a component again with the sentinel when the component function was replaced (`current.type !== workInProgress.type`). Thus Fast Refresh clears the memo cache of React Compiler | Proved | `react-dom@19.3.0`, `cjs/react-dom-client.development.js:8002-8003,8298` |
| F6 | The vendored React Compiler declares `enable_reset_cache_on_source_file_changes` and no code reads it | Proved | `vendor/oxc_react_compiler/src/react_compiler_hir/environment_config.rs:72,128` (the only two places) |
| F7 | One 2.24.0 sets up refresh in its own dev entry with `injectIntoGlobalHook` and the two globals. Its client code does not use `import.meta.hot` | Proved | `one/dist/esm/vite/plugins/virtualEntryPlugin.mjs:141-144`; a search of `one/dist/esm` |

### Ferrobase

| # | Fact | State | Evidence |
|---|---|---|---|
| B1 | A `Database` that is dropped stops its writer thread, and the same directory opens again in the same process | Proved | `crates/ferrobase-data/src/database.rs:3134-3141`; `crates/ferrobase-data/tests/seq.rs:777-784` |
| B2 | A client whose socket closes connects again and resumes with deltas when the session is the same | Proved (part 2a, across a process restart) | 2a spec, section 15 |
| B3 | `ferrobase migrate generate` needs no data directory, so it runs beside a dev server | Proved | `crates/ferrobase/src/main.rs:238-267` (no `--data`) |
| B4 | One web build of the example app takes 177 ms; an incremental build with one changed file of 300 takes 8.8 ms | Proved (part 5a, macOS arm64) | 5a spec, section 11 |

The facts that are **not proved** are U1 to U10 in section 22.

## 5. The command

```
ferrobase dev --app <dir> --data <dir> [--port <n>] --insecure-dev-auth [--dev-user <ID[:ROLE]>]…
              [--no-fast-refresh] [--watch-poll]
```

- `--app`, `--data`, `--port` (default 8080; 0 is a free port), `--insecure-dev-auth` and `--dev-user` have the meaning that they have for `serve`. `--insecure-dev-auth` is required until part 1c gives authentication (decision D30).
- `--no-fast-refresh`: a JavaScript change gives a full reload. A style change still gives a stylesheet update.
- `--watch-poll`: the watcher reads the file system at an interval (for a file system with no change events).
- No `--prebuilt`, no `--source-maps` (source maps are always on), no `--allow-origin`, no `--host`.
- React Compiler follows the key `"ferrobase": { "reactCompiler": false }` of `package.json`, as `serve` does. Its cache is `<data>/cache`.
- The command holds the lock of the data directory, as `serve` does. It writes nothing into the app directory and nothing into `<data>/web`: the web output stays in memory.
- Exit codes: 0 never (the command runs until a signal), 1 a failure at start that is not a build error of the app (a locked data directory, a port in use), 2 a usage error. A build error of the app at start does not stop the command (section 14).

### Output

Stderr has the log, as `serve`. Stdout has one JSON line for each event. The lines are the event seam for a test and for an agent.

| Event | Fields | When |
|---|---|---|
| `ready` | `url`, `seq`, `mode: "dev"`, `session`, `build`, `state` (`ok` or `failed`) | The server listens. Once |
| `built` | `build`, `changed` (paths relative to the app), `action` (`none`, `css`, `refresh`, `reload`), `durationMs`, `warnings`, `reactCompiler` (the counts for the modules of this build) | A change batch gave a good build; also a first visit of a route that changed the stylesheet (`changed` empty, `action` `css`, zero counts) |
| `failed` | `changed`, `errors` (each `{code, message, file?, line?, column?}`, at most 20, and `omittedErrors`) | A change batch gave a build error |
| `backend` | `state` (`restarted`, `unchanged`, `pending`, `failed`), `schemaVersion`, `message?` | The server procedure of section 15 ended |
| `applied` | `client`, `build`, `result` (`refresh`, `css`, `none`, `reload`) | A page reported what it did with an update |

`action` in `built` is what the server sent. A page can still change `refresh` into `reload` (section 11); `applied` says what the page did.

`build` is the number of the last good build whose output a page can see. It is 1 after a good first build, and 0 when the first build failed. A good batch adds 1 when its action is not `none`. A failed batch and a batch with the action `none` keep the number, so a page that got no frame still has the current number at its next `hello` (section 13).

## 6. The dev session

One type, `DevSession` (`crates/ferrobase/src/dev/`), owns everything that changes during a run.

| Part | Holds | Changes when |
|---|---|---|
| Change source | The watcher (section 7) | Never |
| Web engine | One `rolldown_dev::DevEngine`, the web plugin, the React Compiler step | A config change makes a new one |
| Styles | The inputs and the text of the stylesheet | A style input changes |
| Site | The files of the last good build, in memory | Each good build |
| Backend | The schemas, the server bundle, the `Database`, the `Hub`, the schema version | Section 15 |
| Clients | The dev sockets of the pages | A page connects or goes |

The session has one loop. It takes one change batch, does the work for it, sends one message to each page, writes the events, and takes the next batch. Batches that arrive during the work wait in a queue; the loop takes all of them as one batch (section 7). So there is always at most one build, and no timer decides when a build starts.

Three seams let a test wait on an event and never on a time:

1. **The change source** is a trait with one method that gives the next batch. The product uses the watcher. A Rust test uses a channel and sends the batch itself.
2. **The event stream.** The session sends each event of section 5 to a broadcast channel. The command prints them. A Rust test receives them.
3. **The page.** The dev client sets `window.__ferrobase_dev__.build` and sends a DOM event `ferrobase:dev` with `{ build, result }` when it has applied a message. A browser test makes its wait before it changes the file.

## 7. The file watcher

### What it watches

- The app directory with everything below it, and the real directory of each package of `<app>/packages` that is a link to a place outside the app.
- A package that is a link to a place inside the app is no root of its own: the app root watches it. The session knows its real directory and its name (`WatchRoots::inside`), and a file below it has the classes of its path in the app and of its path in the package (`packages/<p>/…`). A package that is a link to the app or to a directory that holds the app is an error at start.
- Not watched: `node_modules`, `.git` and `.ferrobase` (the seed snapshots) at any depth (`ferrobase_build::walk::NEVER_WALKED`, the one list of the walks of an app), each directory that has a `CACHEDIR.TAG`, and the data directory when it is inside the app.
- Not watched also (plan dev-fixes, ruling 5): `ios`, `android` and `.expo` directly below each watched root (the app, each linked package, each companion, and each root that is added later). `ios` and `android` are the native projects (Xcode, Gradle and their build output); `.expo` is the local state of the Expo CLI. Dev builds no native code, and by convention no JS module of the app is there. A native debug build writes tens of thousands of files there. The walk, the patterns of the watcher and a rescan all skip them. A directory with one of these names deeper down (`src/ios`) is watched, and a root itself is always watched. `.gitignore` is no rule here: the generated route files of an app are git-ignored sources that dev must watch. A JS file that is kept below `<root>/ios` gets no rebuild when it changes; the next build of another change reads it, and a restart of `dev` also does. Tests: `the_native_project_directories_below_a_root_are_not_walked`, `a_write_below_a_native_project_directory_gives_no_batch`, `a_write_below_a_native_project_directory_of_an_added_root_gives_no_batch`.
- The library is `rolldown_fs_watcher` (fact R14): it is already part of the build through `rolldown_dev`, and it maps the events of the operating system to three kinds for files only. A rename is a delete and a create.
- A directory that goes (a delete or a rename) gives one `delete` of the directory only, on Linux and on macOS, not one for each file below it. The change source forgets the files below it, so that a new file at one of their paths is a `create`; the merge of the batches (Task 15) treats the `delete` of a directory as a `delete` of each file below it.
- A root that the process cannot read (mode 000): on Linux (inotify) the watcher cannot watch it, and the start fails with "the file watcher cannot watch <path>". On macOS (FSEvents watches a path, and opens no directory) the start succeeds, and the root gives events. The tests of the watcher state both (`a_root_that_cannot_be_read_fails_on_linux_and_starts_on_macos`). A process that can read the directory (root) starts on Linux too.
- `rolldown-notify` 11.0.1 (the inotify watcher under `rolldown_fs_watcher`) has a race on Linux: it adds the watch of a new directory only after it gave the directory's event to the handler, so a file written into a new directory between the handler's walk of the directory and the watch gives no event. The workspace uses a patched copy (`third-party/rolldown-notify`, `[patch.crates-io]`; `PATCHED.md` there) that adds the watch first. The copy goes when an upstream release has the fix. The test is `a_file_in_each_of_many_new_directories_is_named`.
- On macOS, FSEvents drops events in a burst (a `git checkout`, a generator) and says so with one rescan event (`MustScanSubDirs` with `UserDropped` or `KernelDropped`), some 200 to 500 ms later. `rolldown_fs_watcher` 1.3.2 drops that event. The workspace uses a patched copy (`third-party/rolldown_fs_watcher`, `[patch.crates-io]`; `PATCHED.md` there) that gives it to the handler (`FsEventHandler::handle_rescan`). The change source then walks its roots and gives one batch of the differences with the files that it knows: `create` for a new file, `delete` for a file that is gone, `update` for a file whose size or time changed. The copy goes when an upstream release gives the rescan to its handler. Tests: the burst test above (also on macOS) and `a_rescan_gives_each_difference_with_the_known_files`.
- On macOS, FSEvents repeats the earlier flags of a path late: after `rm -rf d && mkdir d`, an event of `d` with "created" and "removed" can come after the events of the new files in `d`. `rolldown-notify` 11.0.1 gives `create`, then `remove`, and its debouncer then keeps only the `remove` and drops the events that wait below `d`: a file written in `d` gives no event, and no rescan comes. The same patched copy of `rolldown-notify` gives `remove` first, then `create`, when the path exists, so that the directory is walked again. Tests: `w1_a_directory_removed_and_made_again_is_watched` and `fsevent::tests::a_removal_of_a_path_that_exists_is_followed_by_a_create` in the copy.

### What an event becomes

The watcher gives batches of `(path, kind)`; the kind is `create`, `update` or `delete`. The session merges the batches that wait into one batch, by a pure function:

| First | Then | Result |
|---|---|---|
| create | update | create |
| create | delete | nothing |
| update | update | update |
| update | delete | delete |
| delete | create | update (an editor that saves by rename) |

Then it puts each path into classes, by a second pure function. A path can be in more than one class. A path in no class is dropped, and a batch with no path left gives no event.

The function is conservative: a missed build shows old code, and an extra build only costs time. When a path can change the work of a class, it is in that class.

| Class | Paths | Work |
|---|---|---|
| Config | `package.json`, `pnpm-lock.yaml`, each `tsconfig*.json`, each `.env*` file in the app root | A new web engine (section 8), then `reload` |
| Routes | A create or a delete of a `.ts` or `.tsx` file under `app/` (also in a dot directory), each delete under `app/` (it can be of a directory, also one with a dot in its name) | A full build in the same engine, then `reload` |
| Public | A file under `public/` | The site reads `public/` again, then `reload` |
| Server | `packages/<p>/schema.ts`, each file under `server/` (part 3a; `packages/<p>/server.ts` before it), each file that the last schema bundles or the last server bundle read (also a bundle that failed; with the governing `tsconfig` and its `extends` chain, and the nearest `package.json` of each file), each path that a relative import of them that found no file would have read, each file of `packages/<p>/migrations/`, a create or a delete of a package directory, a `package.json` or `tsconfig*.json` of the app root or of a package. While the last load of the backend failed: also each create under `packages/` or beside a file that the bundles read | Section 15 |
| Web | Each other file under the watched roots that is not ignored (below), a file under `public/` too | The web engine gets the path when the path is a module of the engine, or a path that a failed import of app code would have read; any other path is no work (the engine would scan it as an entry) |
| Style | A file under the class-scan directories of Tailwind (5a spec, section 5), a file that the last stylesheet read (`@import` and `url()` targets too, also under `public/`) | Section 12 |

Note (2026-12-22, G40): the old text of the Web row was "The web engine gets the path; it ignores a path that is no module". That was wrong. Rolldown's dev engine scans each changed file that it gets as an entry, and it does not ignore a file that is no module. Repro: with `ferrobase dev --native ios --native android` running, write `native-lab/notes.md` in the app. Each engine got the file and tried to parse it as JavaScript, so each platform gave a `failed` event and the error screen stayed until the next good build. A new `.ts` file that no module imports joined the dev bundle as an extra entry. Now the session gives an engine a path only when the path is a module of that engine or a path that a failed import of app code would have read (the engine's missing set). A directory moved in is one `Create` of the directory: the engine gets a `Create` of each file below it that is in the missing set, and a `Create` at or below a package root of a failed import (a bare subpath of a linked package, a `#imports` name) gives the engine an `Update` of the importer. The native engines use the same rule (5e spec, section 8, "Which paths a native engine gets").

`<p>` is a directory of `packages/`: a valid package name, or a directory whose name is no package name (it makes the load of the app fail). A file directly in `packages/` is no package. On macOS the names compare with no case, as the file system does (`App/new.tsx` is a file of `app/`).

These paths are in no class: a temporary name of an editor (Vim `x~`, `4913`, `.x.swp`, `.x.swo`, `.x.swx`; Emacs `.#x`, `#x#`; JetBrains `x___jb_tmp___`, `x___jb_old___`; a name that starts with `.~`), a hidden name with no extension (`lib/.env`; no import can load it, and `.env*` of the app root is Config), and a path under `node_modules` or `.git`. A dot directory is no reason: production's route walk and the read rule of the web build read the files in it. A file that the last bundles or the last stylesheet read has its classes whatever its name.

### Debounce

- The watcher of the product collects the events of the operating system for a short time before it gives a batch (the debounce of the library; 20 ms). This timer is inside the change source. No other code knows it.
- The rest is not a timer: the loop takes the batches that wait when the last work ends.
- A test never sees a timer. A Rust test gives whole batches to the channel source. A test of the real watcher writes a file and waits for the batch that names it. No test asserts how many builds two fast writes give; a test waits for the `built` or `failed` event of a write before it writes again.

## 8. The web engine: the incremental rebuild and the module cache

### The engine

- The engine is `rolldown_dev::DevEngine` 1.3.2, pinned with `=`, with its own watcher off (`watch.enabled: false`), `skip_write: true` and `RebuildStrategy::Always`. The session gives it each batch through `ensure_task_with_changed_files` (fact R3) and waits for the future that the call returns.
- One task does this (fact R2): the `watchChange` hook; the HMR stage (a patch for each connected page); then the incremental build of the whole output, which the next page load gets.
- The plugin is the web plugin of part 5a with a dev mode (section 9). The options are those of `web.rs`, with the differences of section 9.

### The module cache

The module cache is the scan cache inside the engine's `Bundler` (fact R1 and 5a spec, section 6). Ferrobase adds no cache of its own for modules.

- **Key:** the resolved id of a module (its canonical absolute path, with its query).
- **Entry:** the result of `load`, of the plugin's `transform` (React Compiler and the dev footer) and of Rolldown's parse and transform.
- **An entry is made again** when a batch names its file, or names a file or a directory that the module gave as a transform dependency (fact R12).
- **The whole cache is dropped** by a full build (a change of the route set, a tsconfig change, a lost update) and by a new engine (a config change).
- **No content hash.** A file that is written with the same bytes is loaded and transformed again; the engine then drops it from the update because its output is the same (fact R4).
- **Not in the key:** the options, the env values, the React Compiler setting, the package set. Each of these is in the Config class, which makes a new engine.
- The cache lives in the memory of the process and ends with it. A new start builds everything; the React Compiler cache on disk makes that start faster.

Two other caches work in dev mode:

- The React Compiler cache on disk, with its key as it is (plan of 2026-12-06, D9). After a change of one file, the step runs for that file only; it is one miss and one new entry. The map flag is in the key, and dev mode makes maps, so the entries of `dev` are other entries than those of `serve`.
- The stylesheet: the session keeps a digest of the style inputs (the sorted class list, the text of each CSS input, the uniwind options). Equal digest, no work.

### A new engine

A Config change closes the engine and makes a new one from the app as it is now: the env values, the tsconfig, the uniwind detection, the React Compiler setting, the package versions. All pages get `reload`. The cost is one full build (fact B4).

## 9. The dev build

The dev build is the web build of part 5a with these differences. Each is one constant or one branch in `crates/ferrobase-build`; the dev build is a third `Build` beside `Web` and `Native`.

| Topic | Production | Dev |
|---|---|---|
| `process.env.NODE_ENV`, `import.meta.env.MODE` | `production` | `development` |
| `.env` files | `.env`, `.env.production` | `.env`, `.env.development`, `.env.local`, `.env.development.local` (later wins) |
| Minify | Yes | No |
| JSX | Automatic runtime | Automatic runtime, `development: true`, `refresh: true` (not with `--no-fast-refresh`) |
| `experimental` | None | `dev_mode` with `lazy: true` and the dev runtime as `implement`; `incremental_build` |
| Route imports | A chunk for each route file | A lazy compile for each route file (below) |
| Source maps | None, or a directory | Always, served ("Source maps" below) |
| Output | A directory, then `build.json` | Memory; no `build.json`, no build id |
| Missing export in a dependency | A second bundle run with shims | Shims from the first run; a missing export that app code imports is still an error (fact U4) |
| File names | Hashed | As Rolldown gives them; every response has `Cache-Control: no-store` |
| HTML | The entry | The dev shell script, then the entry; a `meta` with the session and the build number |

The read rule, the server-code guard, the env rule (`FERROBASE_PUBLIC_`), the asset rules and the CSS rules of part 5a do not change.

The dev output is not a product. It can hold an absolute path of the machine: the id of a lazy route (fact R13) is the absolute path of its file (decision D31).

What a page sees: a lazy id relative to the app, or, for a file outside the app, an opaque token of the session (`@ext/<n>`). The ids of other modules outside the app (a linked package) stay relative to the app in the chunks, the patches and the maps (`../../<dir>/linkedpkg/later.js`). Only the developer's own page sees them: the dev server answers only same-origin requests (the guard, CORP, `Sec-Fetch-Site`). (Ruling of the review of Task 23; the owner can veto.)

### Routes

- With `dev_mode.lazy`, the build does not compile a route file until a page asks for it. A page asks through the runtime (`requestLazy`), and the dev server answers `GET /__ferrobase/dev/lazy?id=<id>&client=<client>` with the modules that this page does not hold, as factories (fact R13).
- Why not a chunk for each route, as in production: a page that started with build 3 would load the route chunk of build 3 after the route file changed, or would bind a route chunk of build 5 to shared code of build 3. A lazy compile always gives the current code for that page.
- One's three preload paths are answered by pattern, as `serve` does.
- A `.json` or `.txt` import is turned into a JavaScript module by the web plugin's `load` hook in dev mode, because Rolldown's own JSON modules are empty inside a lazy chunk at this version (fact R13).

### The dev footer and the preamble

- The web plugin adds one statement at the end of the text of each module that React Compiler would read (app code and package source; the file test of the compiler step, also when the compiler is off): `;import.meta.hot.ferrobaseEnd();`. It adds it after the compiler step, so the cache key of the compiler does not change. The statement comes after the last line of the source, so no source position moves. The root layout gets no footer (2026-12-11, Task 31): One calls it as a function and keeps its first module, so no hot update can reach it; with no footer it is no component module and no boundary, and its change reloads the page (section 11, the table).
- The dev page runs the refresh script `/__ferrobase/dev/refresh.js` as a module script before the entry (fact U2, changed 2026-12-11). It holds `react-refresh/runtime` (found in the app, then in the directory of `react-native`), calls `injectIntoGlobalHook(globalThis)`, sets `$RefreshSig$`, and keeps the runtime in `globalThis.__ferrobase_refresh__`; the dev runtime takes it when it first needs it (its first `$RefreshReg$`, `ferrobaseEnd` or `applyJs`), not when its chunk starts, so a native host can set it in a preamble that runs after the runtime chunk (ruling for part 5e, 2026-12-11; the owner can veto it). It must run before `react-dom` starts, and module scripts run in the order of the document, so no chunk can start `react-dom` first. The entry has no preamble.
- When the app has no `react-refresh`, or its `react-refresh` has no development build (review 30), Fast Refresh is off, the build gives one warning (`fast_refresh_unavailable`), and each JavaScript change is a full reload.

### React Compiler

- The compiler is on in dev mode by the same setting as in `serve` (decision D22). A developer then sees the code that production runs.
- The order is the order of production: the compiler first, on the source text; then Rolldown's transform, which does TypeScript, JSX and refresh.
- Fast Refresh and the memo cache: React clears the memo cache of a component whose function was replaced (fact F5). The compiler needs no option for this, and the port has none (fact F6).
- The step lives as long as its engine. After each task the session takes its tally; the `built` event has the counts of that task.
- A component that the compiler changed must still keep its state through a hot update, and must still be memoized after it (test 10 of section 18).

### Source maps

- Every chunk, every patch and every lazy chunk has a source map with the source text. The site serves the map of a chunk at `/assets/<file>.map`, of a patch and a lazy chunk at `/__ferrobase/dev/payload/<file>.map`.
- The names of the sources are relative to the app, by the function of part 5a (`map_source_name`).
- The stylesheet has its map, as with `serve --source-maps`.
- The chain through React Compiler is the one of the web build (plan of 2026-12-06, D12). A test checks one position in a patch (fact U9).

## 10. What goes to the browser

For each batch the session sends at most one message to each page. The rules, in order; the first rule that matches wins.

| # | Condition | Message | `action` |
|---|---|---|---|
| 1 | The web task or the styles step failed | `error` (kind `build`) | (event `failed`) |
| 2 | The batch has a path of the class Config, Routes or Public | `reload` | `reload` |
| 3 | The backend started again with another schema version (section 15) | `reload` | `reload` |
| 4 | The engine gave `FullReload` for this page | `reload` | `reload` |
| 5 | `--no-fast-refresh`, or Fast Refresh is not available, and the engine gave a patch for this page | `reload` | `reload` |
| 6 | The engine gave a patch for this page, or the stylesheet changed | `update` with `js`, `css`, or both | `refresh` when it has `js`, else `css` |
| 7 | Else | Nothing | `none` |

- Rule 1 sends no reload: the page keeps its code and shows the overlay. After a failed batch, the next good batch follows the same rules; the engine sends its patch also when the output is the same as before the error (fact R4, the exception).
- An `update` with both parts: the page loads the new stylesheet first and applies the JavaScript after the stylesheet has loaded, so a new class is never on the page without its rule.
- The `action` of the `built` event is the strongest action that any page got (`reload`, then `refresh`, then `css`, then `none`). With no page connected, it is the action that a page would get. The engine makes an update only for a registered client (`rolldown_dev-1.3.2/src/bundling_task.rs:246-263`: one input for each client session), so the web engine always has one observer client that is no page: its update gives this action, and it is in no frame.
- A page that connects after the build gets nothing: it loads the current output.

## 11. React Fast Refresh

The page decides, with the walk of Rolldown's design (facts R6 and R8). The server never names a boundary.

### Which module a component belongs to

- The refresh script sets `globalThis.$RefreshSig$` to `createSignatureFunctionForTransform` once (section 9), and the dev runtime sets `globalThis.$RefreshReg$` to a function of its own when it takes the refresh runtime.
- The dev runtime keeps one value, the current module. `registerModule(id)` clears it (each module calls it first, fact R9). `ferrobaseEnd()` of a hot context sets it to the id of that context. `$RefreshReg$(type, name)` with a current module calls `register(type, id + " " + name)` and notes the module as a component module; with no current module it does nothing.
- This is exact because the footer is the last statement before the `$RefreshReg$` calls of the same module (fact F3). A module of `node_modules` has no footer, so its components are never registered.

### The rules

For an `update` with a `js` part:

1. `seq` must be the last `seq` of this page plus 1. Else: reload.
2. The page loads the patch. A failed load: reload.
3. For each changed id that this page has executed, walk up. A changed id that the page has not executed is skipped: the page gets its current code when it asks for it.
4. A module is a **boundary** when one of these is true:
   - it is a component module in its last run, and each of its exports is a component by `isLikelyComponentType`;
   - its code called `import.meta.hot.accept()` with no argument or with one function.
5. A module that is not a boundary gives the walk to each importer that the page has executed (static and dynamic importers). No such importer, an entry module, or an import cycle: reload.
6. The update set is every module that the walk passed. Each must have a factory in the page. Else: reload.
7. The page removes the update set from the module cache (each `dispose` callback runs), and runs each boundary; its imports run first.
8. After a boundary ran again as a component module: when its exports are not all components now, or the names of its exports changed, the walk goes on from it as from a module that is not a boundary (rules 5 to 7).
9. A module that throws while it runs: the page shows the error in the overlay (kind `update`), and stays as it is. The next update runs the module again.
10. When `@ferrobase/client` opened a sync connection during rules 7 and 8: reload (below).
11. Else the page calls `performReactRefresh()` once, and reports `applied` with `refresh`.

A reload in these rules: the page reloads itself, except while it shows a build error; then it waits for the next message.

What the developer sees:

| Change | Result |
|---|---|
| The body of a component in a file that exports only components | The component renders again; state stays |
| The hooks of a component (their order or kind) | React mounts that component again; no reload |
| A file with a custom hook, a constant or a helper | Each component file that imports it (directly or through other files) runs again; state stays where the hook signatures did not change |
| A file that exports a component and another value | The files that import it run again; a component file that imports it takes the update (state stays); when the walk reaches the entry: reload |
| The root layout (it has no dev footer, section 9), or a file that the entry imports with no component file between | Reload |
| The module that opens the sync connection | Reload |

### The sync connection

- A component change runs only component modules again. The module that holds the connection and the collections does not run, so the WebSocket of the app and each live query stay.
- A change of the module that opens the connection would run it again and open a second connection beside the first one. So `@ferrobase/client` tells the dev runtime when it opens a connection (one call of a global that exists only in dev mode; no effect in production), and an update during which that happens ends in a reload.

## 12. Styles

- The stylesheet is made by the code of part 5a (`tailwind_styles`, `css::bundle_css`): one stylesheet, the same order, the same rules. In dev mode it is not minified.
- The order of the CSS files comes from the module graph of the engine (`DevEngine::get_module_info`), by the walk that the web plugin does in `build_end` in production.
- The styles step runs after the web task of a batch when the batch has a Style path, or when the task changed the set of CSS files. It makes the digest of its inputs first (section 8).
- A new stylesheet has a new name (the hash of its text). The `css` part of `update` carries the new URL. The page adds a `link` for it, waits for its `load` event, and then removes the old `link`.
- A CSS module in the JavaScript graph is an empty module in dev mode too, so a CSS change gives no JavaScript update.
- A style error (a syntax error, a missing `url()` target, a version that is not supported) is a build error (rule 1 of section 10).
- uniwind: the theme artifact and the CSS visitor run again in QuickJS when the CSS entry or a file that it reads changes. The `__reinit` suffix of uniwind's `config.js` follows the options of `package.json`, which is in the Config class.

## 13. The dev client and its transport

### Two parts

| Part | Where | Does |
|---|---|---|
| Shell | `/__ferrobase/dev/client.js`, loaded by `index.html` before the entry | The dev socket, the overlay, `reload`, the stylesheet swap, the `ferrobase:dev` event |
| Runtime | The `implement` text inside the bundle (fact R7) | A subclass of `DevRuntime`: hot contexts, the walk, the Fast Refresh rules, the delivery report |

- Both are plain JavaScript files with JSDoc types, embedded in the binary. No build step makes them, so the build needs no Node. `tsc` checks them in CI.
- The shell works with no bundle: a first build that fails gives a page with the shell and the overlay only.
- The runtime uses no `window` and no `document` of its own; it gets the socket, the reload function and the overlay from the shell. Part 5e gives it another shell.
- The page has the build number and the session id in a `meta` element; the shell reads them.

### The socket

- `GET /__ferrobase/dev/ws`, a WebSocket with JSON text frames. Each frame has `t`.
- It is not the sync socket (`/ws`), and it shares no code path with it but the origin check. Reasons: the sync socket belongs to the app and its user, it closes when the backend starts again, and it does not exist when the first build failed. The dev socket must live through all three. The sync protocol does not change: no new message, no new version.

| Direction | Frame | Fields |
|---|---|---|
| Page to server | `hello` | `client` (a UUID that the shell makes), `session`, `build`. Part 5e adds `platform` (`ios` or `android`; absent means `web`), `secret` (required when `platform` is not `web`) and `fingerprint` (the runtime version of a native binary, when it gives one; at most 128 bytes) |
| Page to server | `log` (part 5e, native clients only) | `level` (`log`, `info`, `warn`, `error`, `debug`), `message` (at most 16 KiB; a longer message is dropped, and a frame of more than 64 KiB closes the socket) |
| Page to server | `delivered` | `file` (the name of a patch or a lazy chunk that ran) |
| Page to server | `applied` | `build`, `result` |
| Server to page | `ready` | `build`, and the current `error` when there is one |
| Server to page | `update` | `build`, `js?: { url, seq, changedIds }`, `css?: { href }` |
| Server to page | `reload` | `build`, `reason` |
| Server to page | `error` | `kind` (`build`, `backend`, `schema`, `update`), `errors` |
| Server to page | `clear` | `kind` |
| Server to page | `warn` (part 5e, native clients only) | `message`: the shell gives it to `console.warn`. A web page never gets it |

- Part 5e: a native `hello` with a wrong or missing `secret`, or for a platform that the session has no engine for, is closed with the code 4003 and no frame. A native client has the build number of the engine of its own platform, and the dev socket counts it in the limit of 32. The server compares `fingerprint` with the debug fingerprint of the app and, when it differs, adds `warning` to the `native` event and sends one `warn` frame; the client stays registered.
- `hello` with another `session`, or with a `build` that is not the current build: the server answers `reload`. A page is then never registered with a state that the server does not know. The session id is random for each start of `ferrobase dev`, so a page of an earlier run reloads.
- `hello` of the current build registers the page with the engine (`register_client`); a closed socket removes it (`remove_client`).
- A page that applied each update has the current build: after an `update` it sets its build number to the number of the message.
- `delivered` calls `notify_payload_delivered`. The server adds the `payloadDelivered` statement to each patch and lazy chunk (fact R10).
- The shell connects again after a lost socket, with a new client id. Its timers are not part of any test.
- A frame from a page has at most 64 KiB. A frame with an unknown `t`, or a frame that does not parse, closes the socket. At most 32 dev sockets.

### The other paths

| Path | Answer |
|---|---|
| `/__ferrobase/dev/client.js` | The shell |
| `/__ferrobase/dev/payload/<file>` | A patch of the last 64 patches, by its file name; else 404 |
| `/__ferrobase/dev/lazy?id=…&client=…` | The lazy chunk of `compile_lazy_entry`; an id that the build does not know is 404, and no file is read for it. A client id with no page waits for its `hello` at most 5 s (at most 8 requests of one id, 64 in all; a refused `hello` ends the wait), then 404 |
| Each other path | The site: the files of the last good build, with the rules of `serve` for the fallback and for One's preload paths |

## 14. Errors and the overlay

- A build error has the form of `ferrobase build`: `{code, message, file?, line?, column?}`, with paths relative to the app, and the same codes. The session makes it from Rolldown's diagnostic with the code that exists (`Diagnostic::from_rolldown`).
- The terminal gets one `error:` line for each error on stderr, and the `failed` event on stdout.
- Each page gets `error` with the same list. The overlay shows the kind, and for each error the code, the message, the place and up to five lines of the source around it. The server reads those lines and puts them into the frame (`source`, a list of `{line, text}` for each error), only for a file inside the app that is not hidden; the page reads no file. The page writes each text as text, never as HTML.
- The overlay of the kinds `build` and `backend` covers the page and cannot be closed: the code on the page is older than the source. The overlay of the kinds `schema` and `update` is a bar that the developer can close.
- The next good build sends its normal message; the page removes the overlay when it gets `update`, `reload` or `clear`.
- **A failed build at start.** The server still listens and prints `ready` with `state: "failed"` and the `failed` event. Each page path gives the shell page with the overlay. The first good build sends `reload`.
- **A failed build later.** The site keeps the files of the last good build. A page that loads then gets that build, and its `ready` frame has the error.
- A warning is in the `built` event and in the log. It does not show in the page.

## 15. Server code and schema changes

The backend is one value: the compiled schemas, the server bundle, the `Database`, the `Hub` and the schema version. `serve` and `dev` make it with the same function, which is the start sequence of `serve` without the web build and without the listener. The HTTP router of `dev` reads the current backend through one shared pointer, so the listener and the port never change.

**With part 3a (the merge of 2026-12-11).** The server code is `server/index.ts` and what it imports (spec 5.1 of part 3), not `packages/<p>/server.ts`: the class Server has each file under `server/` in place of `packages/<p>/server.ts`, and a `server.ts` of a package is a plain file of the package. The backend also holds the pool of the server code and its job runner (spec 7 and 11 of part 3): the "new hooks" of step 4 are a new pool, which loads the new server module before the database opens; a stop stops the runner first, and the next start recovers a run that the stop cut (spec 11.5 of part 3). The load of step 1 checks the generated types of `ferrobase types` and loads the module in a scratch pool, as `build` does; as `build`, it writes nothing in the app (no file appears in the app directory of `dev`), so a stale `server/ferrobase-fields.ts` that server code imports is the error `server_fields_stale` of a failed load. `dev` uses the defaults of the server-code settings, and the `SIGHUP` reload of part 3a is not part of `dev` (it ignores the signal with `sighup_ignored`; a change of a file starts the backend again).

A batch with a Server path runs this procedure after its web task:

1. Evaluate the schemas of core and each package, and build and load the server bundle once in a scratch runtime (the checks of `serve`). A failure: `backend failed`, an `error` of the kind `backend` to each page; the running backend stays.
2. When the compiled schemas, the server bundle and the list of migration files are all equal to those of the running backend: `backend unchanged`. Nothing else happens.
3. When there is no new migration file: compare the tables with the new schemas on the running database (`check_shape`, a read). A difference: `backend pending`, an `error` of the kind `schema` with the differences and the command `ferrobase migrate generate --app <app> --package <p> --name <name>`; the running backend stays, with the old schema.
4. Else start the backend again: hold new sync upgrades; close each sync socket with the code 1012 and wait until each connection task has ended (a new function of the hub); stop the writer thread of the database (a new function, `Database::shutdown`, which the drop also calls: the hub and a late query can still hold the database, so its drop is not an event that the procedure can wait for); open it with the new schemas and the new hooks; run the pending migrations in one transaction; compare the tables; add the dev users; make the new hub; let the held upgrades go on.
5. A failure in step 4 before the migrations are committed (a migration that fails, an applied migration file that changed): the database is as it was, so the session starts the old backend again; `backend failed` with the message.
6. A difference between the tables and the schemas after the migrations are committed: no backend can start. `backend failed`; the sync path answers 503; the overlay of the kind `backend` shows the differences. The next Server batch tries again.
7. Success: `backend restarted` with the schema version. When the version is not the version before: `reload` to each page (rule 3 of section 10). Else the pages get nothing: each sync client connects again and resumes with deltas (fact B2), and the page keeps its state.

What starts again, and what does not:

| Change | Web engine | Backend | Page |
|---|---|---|---|
| `server/index.ts` (part 3a) or a file that it imports | No (the web build never reads server code) | Starts again | Stays; the sync socket connects again |
| A rule in `schema.ts` | A hot update of the modules that import the schema | Starts again; the schema version changes | Reload |
| A field or a collection in `schema.ts`, no migration | A hot update | Stays, with the old schema; `pending` | Stays; a bar names the command |
| A new migration file | No | Starts again and applies it | Reload when the schema version changed |
| `packages/<p>/` added or removed | A full build when it has route or client files | Starts again | Reload |

- The procedure never writes a migration, never changes a table outside a migration file, and never reverses a migration.
- Between step 3 and the new migration, the page can hold a schema that the server does not have. A write of a new field is then refused by the server with its normal error. This is the state that the bar names.
- `ferrobase migrate generate` and `migrate check` run beside the dev server (fact B3). `migrate down` needs the dev server stopped, as it needs `serve` stopped.

## 16. Limits

- One web task at a time, and one backend procedure at a time; both belong to the one loop.
- At most 32 dev sockets. The server keeps the last 64 patches; a page that asks for an older one reloads (a failed patch load).
- The site holds the files of one build. The engine holds each module that a build read since the engine started. A test reports the resident size after 200 changes; it asserts no number (fact U8).
- No time limit and no memory limit for a dev build. `ferrobase build` has them. Build code in QuickJS keeps its own limits.
- A change in `node_modules` that the lock file does not show, a change of a package that is a link in `node_modules`, and a change of the Ferrobase binary need a new start.
- Fast Refresh does not keep state through a change of the entry, of the root layout, of a file whose importers lead to the entry with no boundary (a file that mixes a component with another export, when no component file above it takes the update), or of the module that opens the sync connection.
- A page that was open during a restart of `ferrobase dev` reloads when its socket connects again.
- React Compiler: the counters of the port for the whole process (plan of 2026-12-06, D9) grow with each compile. One compile took at most 1662 steps of a counter whose bound is 2^30, so a dev session does not reach the bound. If it does, the build gives the warning `react_compiler_restart`, as `serve` does.

## 17. Security of the dev server

The dev server gives the source text of the app (source maps, modules that are not minified) to each client that can reach it, and it accepts an unverified user id (`--insecure-dev-auth`). So it must not be reachable from another machine or from a page of another site.

1. **Bind address.** `127.0.0.1` only. There is no flag for another address in part 5d (decision D28).
2. **Host check.** Each request, also a WebSocket upgrade, must have a `Host` of `localhost`, `127.0.0.1` or `[::1]`, with the port of the listener (no port is port 80). Else 403. This stops a page that reaches the server through a DNS name that points at the loopback address.
3. **Origin check.** Each request, the dev socket and each HTTP request, with an `Origin` header must have the dev server's own origin: `http` or `https`, a host of `localhost`, `127.0.0.1` or `[::1]`, and the port of the listener (the scheme's default port when it has none). Else 403. A page of another site, or of another server on this machine, sends its own `Origin` on a CORS request and on each POST that it makes. It sends no `Origin` when it includes a file with no CORS (a GET of a `<script>`, an `<img>` or a `<link>`): rules 4 and 5 cover that case. A request with no `Origin` is let in by this rule: a browser sends none for its own top-level GET, and a local process can read the files of the app anyway.
4. **Requests of another site or origin.** A request with a `Sec-Fetch-Site` value that is not `same-origin` or `none` gets 403, for each path: a top-level link or redirect from another site to the dev page (`cross-site`), and a `<script>` on a page of another local port (`same-site`: a port does not make a site). The developer opens the page by its URL (`Sec-Fetch-Site: none`). A request with no `Sec-Fetch-Site` (a tool, an older browser) is let in by this rule. No response has an `Access-Control-Allow-Origin` header.
5. **Response headers.** Each response has `Cross-Origin-Resource-Policy: same-origin` and `X-Content-Type-Options: nosniff`, so a browser that sends no `Sec-Fetch-Site` still gives no page of another origin the bytes of a file that it includes with no CORS. With no such header, a page that defines `__rolldown_runtime__` first and then includes a chunk as a `<script>` could read the module source.
6. **The lazy path** takes an id from the page. The engine refuses an id that is not a lazy route of the build, and the read rule of part 5a still judges each file that a compile reads.
7. **Frames** from a page are small, parsed strictly, and never become a path or a command. `delivered` names a file; a name that the server did not send is ignored.
8. **The overlay** writes text as text. An error message can hold text of the app.
9. **No program runs.** The dev server starts no editor, no browser and no other process, and it reads no `vite.config.*`.
10. The `ready` line has `mode: "dev"`, and the log says at start that the server is for development only.

Decision D29 covers rules 2 to 5.

Part 5e (`docs/specs/2026-12-10-native-dev-5e-design.md`, section 13) changes rule 1 and gives each listener its own lists. The loopback listener always exists. `--lan <address>` with `--device <IP>` adds a second listener on a private or link-local address; `--tls` adds an HTTPS twin of each listener. Rules 2 to 5 apply to each listener with the lists of that listener: the peer address must be in the `--device` list on the LAN listener (before the request is read further), the `Host` list is the `--lan` address with the port of the listener, and `Origin` has the same hosts. The LAN listener serves phones only; the HTTPS twin of the LAN listener also serves a web client of a listed device. A native client needs the session secret (`hello` and each native payload). `--lan` with `--insecure-dev-auth` is a usage error until part 1c is merged. The sync upgrade accepts the origins of the lists of all the listeners, because React Native on Android sends an `Origin`.

## 18. Proof

Each bullet becomes a test. No test asserts an upper bound of a time, polls with a deadline, or sleeps. Each test of a hot update also asserts that the page did not reload (a value that the test put on `window` is still there), so a reload cannot pass as a refresh.

- **Pure functions (Rust, `crates/ferrobase`):** the merge table of section 7, each row; the classes of section 7 for each kind of path, with a path in two classes and a path in none; the rules of section 10 as a table over every combination of its conditions; the frames of section 13 to and from JSON; the Host, Origin and `Sec-Fetch-Site` checks, with `localhost.evil.com` and `evil.com:8080`.
- **The engine facts (Rust, `crates/ferrobase-build/tests/dev_facts.rs`):** the probe of section 4 as a kept test, on the web plugin of the product: facts R3, R4, R5, R9, F2, F3; the `transform` hook runs only for the changed module (U6); a lazy route (U3).
- **The session (Rust, in process, with the channel source and the event stream):**
  - a change of a component file gives `built` with `refresh`; a dev socket of the test gets `update` with a patch URL, and the patch has the new text and the delivery statement;
  - the same bytes give `built` with `none`;
  - a syntax error gives `failed` with the file, line and column; the fix gives `built`, and the socket gets an update;
  - a CSS change gives `css` with a new URL, and the new stylesheet has the new rule; a new Tailwind class in a component gives an update with both parts;
  - a new route file gives `reload`, and the new entry has the route; a deleted route file too;
  - a change of `.env.development` gives a new engine, `reload`, and the new value in the output; a secret name is still not in the output;
  - a change of a `public/` file gives `reload` and the new bytes;
  - a path in no class gives no event (the test sends a second batch and receives its event first);
  - two batches that wait are one build;
  - React Compiler: one changed file gives `compiledFiles: 1` and one new cache entry; a second session on the same data directory has cache hits;
  - 200 changes, one after the other, each with its event; the test prints the resident size.
- **The watcher (Rust):** a file write, a rename over a file, a delete and a new directory with a file each give a batch that names the file; a write under `node_modules` and under a tagged directory gives no batch before the batch of a later write outside.
- **The backend (Rust, in process, with a sync client of the test):** a change of `server.ts` gives `backend restarted`, the client's socket closes with 1012, the client resumes with `resumed: true`, and a new write runs the new hook; a `server.ts` that throws at load gives `backend failed` and the old hook still runs; a rule change gives a new schema version and `reload`; a new field with no migration gives `pending`, and a read still works; the migration file then gives `restarted`; an applied migration file that changed gives `failed` and the old backend; equal inputs give `unchanged` and no closed socket.
- **The dev runtime without a browser (Rust, QuickJS):** the runtime text and real patches of the engine run in QuickJS with a fixture of plain modules: a self-accepting module runs again; a change below it runs the chain; no boundary asks for a reload; an import cycle asks for a reload; a missing factory asks for a reload; a `seq` gap asks for a reload; `dispose` runs for each removed module.
- **The command (Rust, the binary):** the `ready` line; a file write gives a `built` line; a broken app at start gives `ready` with `failed`, and the page path gives the shell; a request with a `Host` of another name gets 403; a dev socket upgrade with another `Origin` gets 403; a cross-site request gets 403; an unknown lazy id gets 404; the listener is on `127.0.0.1`; no file appears in the app directory.
- **Browser (Playwright, `e2e/dev.spec.ts`, on a copy of a fixture app):**
  1. A counter at 3; the text of its component changes; the new text shows and the counter is 3.
  2. A second `useState` in that component: the counter is 0 again, with no reload.
  3. A change of a helper module that the component imports: the new value shows, the counter stays.
  4. A file that exports a component and a constant, imported by a route that exports only a component: the route takes the update, the new value shows, and the page does not reload. A route that exports a component and a constant: the page reloads, and `applied` says `reload`. A change of the root layout: the page reloads.
  5. A change of a CSS file, and a new Tailwind class: the computed style changes, the counter stays.
  6. A syntax error: the overlay names the file and the line; the fix removes it, and the counter stays.
  7. A start with a broken file: the overlay only; the fix loads the app.
  8. A new route file: the page reloads, and a link opens the route.
  9. A change of a module that only a route imports which the page has not opened; then the link: the route shows the new text, with no reload.
  10. The lab page of React Compiler (`memo.tsx`): after a change of its text, the state of the compiled parent stays, the refresh renders each component once (`fixed=2 changing=5` after 3 ticks), and the parent is memoized again: a tick then renders `Changing` and not `Fixed` (`fixed=2 changing=6`).
  11. A change of `server.ts`: the next note has the new title prefix, the page did not reload, and the list is live.
  12. A rule change in `schema.ts`: the page reloads.
  13. The page has one sync WebSocket before and after a component change; a change of the module that opens it reloads the page.
  14. Two tabs get the same update.
  15. `--no-fast-refresh`: a component change reloads; a CSS change does not.
  16. A source map: the place of an error that the changed component throws is the line of the source file.
  Each test asserts that the console has no error that the test did not cause.
- **CI:** the three Rust targets run the Rust tests; the browser tests run on Linux.

## 19. What part 5e (native dev mode) needs from this part

- **The session** with a second engine for a native bundle. The change source, the merge, the classes, the loop, the event stream, the backend procedure and the error form are not web code. The `built` and `applied` events get a `platform` field then.
- **The dev socket protocol** as it is. `hello` gets a `platform`; a phone sends the fingerprint of its binary.
- **The runtime part** of the dev client with another shell: React Native's WebSocket, its reload call and its error screen. The runtime has no DOM code for this reason.
- **The Fast Refresh rules** of section 11 and the dev footer as they are. React Native sets up `react-refresh` itself, so the native preamble only connects it to the dev runtime.
- **The dev build as a `Build` value**, so that the native plugin gets its own: the same footer, the same compiler order, and uniwind's native style module made again after a style change.
- **Not lazy on native:** a native bundle is one chunk (part 5b), so native dev mode builds each route at start.
- **The security rules as lists.** Part 5e adds a bind address and the names and addresses of the LAN to the Host and Origin lists; the checks do not change.
- Part 5e must find out by its own spike what a React Native debug binary asks of a dev server. Nothing in this part answers that.

## 20. Decisions made in this spec

`Ruling`: easy to reverse; the owner can veto. `Owner`: hard to reverse, about security, or a product choice (section 21 has each as a question).

| # | Decision | Options | Why this one | Cost if wrong | Mark |
|---|---|---|---|---|---|
| D1 | A new command `ferrobase dev`; `serve` does not change | A flag of `serve`; a new command | The main design names the command. `serve` stays a command that never watches and never serves a dev client | A second start path to keep equal; the shared backend function limits that | Ruling |
| D2 | Two stages: full reload first, then Fast Refresh | One stage | Stage 1 needs no unproved browser fact | A second review | Ruling |
| D3 | The engine is the crate `rolldown_dev` | `rolldown_dev`; our own loop over `Bundler` | The crate has the state machine, the client sessions, the resolver cache rules and the recovery after an error; the spike and the probe ran it. Our own loop would copy about 1300 lines that change with each Rolldown release | One more crate of Rolldown to pin, with an API that is not stable | Ruling |
| D4 | The engine's watcher is off; changes go in through the feature `testing` of `rolldown_dev` | The engine's watcher and a second watcher for the other files; the feature; our own loop | One watcher, one merge, one seam for tests. The engine's watcher sees only modules, and has no way to take a batch from a test | The feature is made for Rolldown's tests and can change or go. Then: the engine's watcher for modules and ours for the rest (the session code stays) | Ruling |
| D5 | The watcher library is `rolldown_fs_watcher` | It; the `notify` crate with our own event map | It is in the build already and has the event map for the three kinds | The same as D3 | Ruling |
| D6 | Debounce: the library's timer inside the change source, and a queue that the loop empties; no timer in the session | A timer in the session; no debounce | A test can drive the session with no clock. A save of many files is still one build in most cases | A save of many files can be two builds | Ruling |
| D7 | The module cache is the cache of the engine; no Ferrobase module cache and no disk cache | A cache at the `load` seam; a disk cache | Part 5a measured that the `load` seam saves about 23 % of a build of 15 ms and changes the output for enums; the engine's cache saves the real work | A new start builds everything (177 ms for the example) | Ruling |
| D8 | `RebuildStrategy::Always`: each change also makes the whole output again | `Always`; `Never` with a build when a page loads | The output, the CSS order and the errors of the whole app are current after each change; the probe ran this path | About twice the work for each change (8.8 ms for 300 modules in part 5a) | Ruling |
| D9 | A config change makes a new engine | Patch the options of the engine in place | One rule for every option, and no key for the module cache | A full build after a change of `.env` or `package.json` | Ruling |
| D10 | A change of the route set is a full build and a reload | Make only the virtual entry again | The entry is a virtual module with no file; a full build reads the routes again with no special case | A full build for a new route file | Ruling |
| D11 | The dev output is in memory | `<data>/web` | No write for each change, and no half-written directory for a page to read | The memory of one build | Ruling |
| D12 | Routes are lazy compiles in dev mode | A chunk for each route as in production; no code splitting | A page must never run a route chunk of an older build beside newer shared code; Rolldown's dev design uses lazy compiles for this | A feature of Rolldown that we did not run (U3). Then: no code splitting in dev mode | Ruling |
| D13 | The dev build uses Rolldown's own transform with `jsx.refresh`, not a transform in the plugin | Our own Oxc transform in the `transform` hook, then a wrapper as Vite has it | Dev and production use one transform, with the same tsconfig handling and the same enum rule | Section 11 needs the footer and the current-module rule, which Vite does not have | Ruling |
| D14 | A boundary is decided in the page from what ran (a component module with only component exports), with no `accept` call in the source | A static `import.meta.hot.accept` that the build adds | The build cannot know before the transform if a file registers a component; Metro decides in the same way | The server's walk has no stop rule, so the first patch of a file can carry each file that imports it (U5). Then: add a static `accept` by an Oxc parse | Ruling |
| D15 | The module of a component comes from the dev footer and the current-module value | A header and a footer as Vite; a wrapper of the factory | The transform puts the registrations after the last statement and the signature before the first (fact F2), so a header and a footer in the source cannot hold both; the footer needs one statement and fact F3 | A change of the order in a later Oxc or Rolldown breaks the binding; the kept facts test shows it | Ruling |
| D16 | A change of a file with no component runs the files that import it again, up to the component files | Reload for each file that is not a component file | A custom hook file is the common case, and Metro and Vite do it | A module with a side effect at load runs again. The connection rule covers the one that Ferrobase owns | Owner, accepted 2026-12-10 |
| D17 | An update during which the client library opens a sync connection ends in a reload | Close the old connection; no rule | Exact, and needs one call in the library | A reload that is not necessary when an app opens a second connection on purpose | Ruling |
| D18 | `react-refresh` comes from the app's `node_modules` | Embed a copy in the binary | The app has it through `react-native`, at the version that fits its React | An app with no `react-native` has no Fast Refresh (a warning) | Ruling |
| D19 | The dev client is two plain JavaScript files in the binary | TypeScript with a build step; one file | No Node in the build; the runtime text must be one piece with no import (fact R7) | Types only by JSDoc | Ruling |
| D20 | An own dev socket, not the sync socket | A channel on the sync socket | Section 13: other lifetime, other owner, and the sync protocol stays as it is | A second WebSocket for each dev page | Ruling |
| D21 | The stylesheet stays one file with a hashed name; a change swaps the `link` | A style module in the JavaScript graph | The code of part 5a, and a stylesheet is in place before the code that needs it | The whole stylesheet loads again after each style change | Ruling |
| D22 | React Compiler is on in dev mode by the app's setting | Off in dev mode | The developer runs what production runs; React clears the memo cache after a refresh (fact F5) | A compiler defect shows in dev mode first; the key turns it off | Ruling |
| D23 | Source maps are always on in dev mode, with the source text | A flag | The server is local, and an error with no source place is of little use | None while the server is local | Ruling |
| D24 | `import.meta.hot` is not documented for app code; the runtime has `accept()`, `accept(fn)`, `dispose`, `data` and `invalidate` only | A documented API as Vite's | A library can call it; a documented API is a promise to keep through a change of engine | An app that needs `accept` of a dependency has no way | Ruling |
| D25 | Server code and schema changes start the backend again in the process | A child process; a new function that replaces the hooks of an open database | One path for hooks, rules and migrations; the port and the web engine stay | Each sync client connects again after a `server.ts` change (it resumes with deltas) | Ruling |
| D26 | Build errors cover the page; a pending schema is a bar | A bar for both | The code on the page is older than the source after a build error. A pending schema is a normal state during a schema change | An overlay in the way of a developer who wants to use the old page | Ruling |
| D27 | Dev mode never writes or applies a schema change by itself | Apply the schema to the dev database directly | Migrations are the source of truth for the database (main design, section 4). A table that dev mode changed would not match the migration files | One more command for each schema change | Owner, accepted 2026-12-10 |
| D28 | The dev server binds `127.0.0.1` only, with no flag | A `--host` flag now | Nothing in part 5d needs another address; part 5e decides it with dev TLS | A developer who wants a second device waits for part 5e | Owner, accepted 2026-12-10 |
| D29 | The Host check, the Origin check, the refusal of cross-site requests, and no CORS header | The Origin check of the sync socket only | The dev server gives out source text and takes an unverified user id | A tool that sends a `Host` of another name gets 403 | Owner, accepted 2026-12-10 |
| D30 | `dev` needs `--insecure-dev-auth`, as `serve`, until part 1c | `dev` implies it | The flag says what the server does; no command turns authentication off without a word | One more flag to type | Owner, accepted 2026-12-10 |
| D31 | The dev output can hold absolute paths of the machine | Change the lazy ids to relative ids in the plugin | The dev output never leaves the machine (D28); the ids are Rolldown's | The rule "no absolute path" of the builds has an exception that a reader must know | Owner; changed by the ruling of the review of Task 22 (2026-12-10): a page sees lazy ids relative to the app, and an opaque token of the session (`@ext/<n>`) for a file outside the app (section 9) |
| D32 | Stdout has one JSON line for each event | Only the `ready` line | A test and an agent wait on a line and never on a time | A contract to keep | Ruling |
| D33 | `--data` is required; no default directory in the app | A default `<app>/.ferrobase` | A default writes into the app and needs an ignore rule; `ferrobase new app` (sub-project 7) can give both | One more flag to type | Ruling |
| D34 | A page whose session or build is not the server's reloads at `hello` | Bring the page up to date with patches | The server then never holds a session for a page whose state it does not know | A reload after a lost socket when a build happened in the gap | Ruling |
| D35 | In dev mode a missing export is found at its importer: the dev build reads the importers of each shimmed export from the engine's graph, parses them with Oxc (with scope analysis), follows re-exports, `export *` and `export * as`, and gives Rolldown's own `MISSING_EXPORT` and `IMPORT_IS_UNDEFINED`. The rules of `ferrobase build` then apply: when an importer is app code, every missing export is an error and the run's warnings are not given; when all are library code, they are warnings and a namespace member gives nothing. A shim from which the walk gives no diagnostic is itself one (an error that names the exporter when it is app code) | A warning in dev mode, the error left to `ferrobase build` (the fallback of section 22); an error at the exporter only | The same error at the same place in dev and in production | A parse for each importer of the exporter when a shim occurs (34 for a shared module of the app of 300 routes, then 1 for each later change; a cache by module text) | Ruling |

## 21. Decisions for the owner

1. **D16.** When a file with no component changes (a custom hook, a helper), do the component files that import it run again with their state kept, or does the page reload? Recommendation: run them again, as Metro and Vite do; rule D17 covers the sync connection.
2. **D27.** Can dev mode change the tables of the dev database from `schema.ts` with no migration file? Recommendation: no; it shows the command and waits for the migration file.
3. **D28.** Is the loopback address the only bind address in part 5d? Recommendation: yes; part 5e adds the LAN with its own rules.
4. **D29.** Are the three request checks (Host, Origin, cross-site) and "no CORS header" the rule for the dev server? Recommendation: yes.
5. **D30.** Must `ferrobase dev` get `--insecure-dev-auth` on the command line until part 1c? Recommendation: yes.
6. **D31.** Is an absolute path in the dev output accepted? Recommendation: yes, because the output stays on the machine; the README says so.

## 22. Facts that are not proved, and the first tasks of the plan

Each is a task before the task that depends on it. The task records "Proved", "Refuted" or "Changed" here, with the file and line, as parts 5a and 2a did.

| # | Fact | Spike | If it is false |
|---|---|---|---|
| U1 | The dev runtime applies a patch in a browser, with One 2.24, React 19.3.0 and `react-refresh` 0.14.2, and a component keeps its state. **Proved** (macOS, Chromium): the counter of `e2e/fixture-dev` stays at 3 after a change of its text, the page does not reload, and the page reports `refresh` (`e2e/spike/dev-spike.spec.ts`, `u1 a changed component keeps its state`; `docs/plans/2026-12-07-build-5d-web-dev-facts.md`, U1). Also proved on Linux (Task 4) | Write the runtime for the example app; browser test 1 of section 18 | Stage 2 stops; stage 1 (full reload) is the result, and the owner decides |
| U2 | The preamble runs `injectIntoGlobalHook` before `react-dom` starts, as the first import of the entry in a dev chunk. **Proved** (macOS and Linux, Chromium): the preamble's call comes before the registration of `react-dom/client` in the entry (`crates/ferrobase-build/tests/dev_facts.rs:1172`, `u2_the_preamble_is_the_first_import_of_the_entry`), and the page has `window.__hookInjected` and a mounted root in the refresh runtime, which it records only for a renderer that its hook got (`e2e/spike/dev-spike.spec.ts:90`, `u2 the hook exists before react-dom starts`; `docs/plans/2026-12-07-build-5d-web-dev-facts.md`, U2). **Changed (2026-12-11, the blocker of Task 30; ruling, the owner can veto it): the fallback is now the design.** The proof held only for the first build: the first lazy compile moves the code that the entry and the routes share (React DOM, `one`) into a plain chunk with no factories, which `entry.js` imports, so a page that loads after it runs React DOM before the preamble, and each hot update gives `refresh` and changes nothing on the page. Now the dev page runs the refresh script `/__ferrobase/dev/refresh.js` as a module script before the entry (as Vite does); module scripts run in the order of the document, so the order of the chunks does not matter. The script holds the app's `react-refresh` (`runtime.js` and its development build, as CommonJS modules), calls `injectIntoGlobalHook(globalThis)`, sets `$RefreshSig$`, and keeps the runtime in `globalThis.__ferrobase_refresh__`, which the dev runtime takes when it starts. The entry has no preamble. Tests: `crates/ferrobase-build/src/dev/html.rs` (the script before the entry, only with Fast Refresh; the production page has none), `tests/dev_facts.rs` `u2_the_refresh_runtime_is_out_of_the_entry_and_in_the_refresh_script`, `tests/dev_runtime.rs` `the_refresh_script_and_react_refresh_run_with_this_runtime`, `e2e/dev.spec.ts` `a hot update after a lazy compile and a full reload renders` | The same test; a log line in the preamble and one check in the page | Build the refresh runtime as a small script of its own at start, and load it in `index.html` before the entry (done: see "Changed") |
| U3 | `dev_mode.lazy` works with the web plugin of the product (its `resolve_id` and `load` with a query, the read rule, the asset sink) and with One's route table; a JSON module that the plugin turns into JavaScript works in a lazy chunk. **Proved**: the entry holds no route code, a lazy chunk is factories for one client, an unknown id is refused, the read rule and D35 judge a lazy compile (`crates/ferrobase-build/tests/dev_facts.rs`, the `u3_` tests; `docs/plans/2026-12-07-build-5d-web-dev-facts.md`, U3). A route enters the build only when a page asks for it or its file changes; `DevWeb::lazy` waits for the rebuild that the engine runs after the compile (about 0.4 s in the app of 300 routes). The engine runs that rebuild after each compile, so each `lazy` call waits for it: a first visit, a second visit of the same route, and each new page (a new client) that opens a route (review of Task 2: 153 ms and 121 ms for the second visit by the same client and by another client in the fixture app, release build; about 0.4 s for each route of each page load in the app of 300 routes). To serve an unchanged route with no rebuild needs a change of `rolldown_dev`; see the plan, "Corrections after Task 2". Since the final review (section 24, the lazy chunks), a new page whose record is that of an earlier compile gets that chunk with no compile and no rebuild | The kept facts test with a lazy route; browser test 9 | No code splitting in dev mode: the entry imports each route file with a static import and gives One a function that returns it |
| U4 | The web plugin of the product runs under the engine: the virtual entry, the CSS stub modules, the assets, the env report for each task, and one run with shims in which a missing export of app code is still found. **Proved, with D35**: the engine runs the plugin; with shims Rolldown names only the exporter of a missing export, so the dev build finds the importer itself and gives the error of `ferrobase build` (`crates/ferrobase-build/tests/dev_facts.rs`, `u4_the_missing_exports_of_app_code_are_the_errors_of_production`; `docs/plans/2026-12-07-build-5d-web-dev-facts.md`, U4) | The kept facts test on `tests/fixture-routes` | Each part that fails gets its own change in the plugin; a missing export of app code becomes a warning in dev mode, with the error left to `ferrobase build` |
| U5 | With no static `accept`, the first patch of a shared component in the app of 300 routes is small enough: its size and its time are measured. **Proved**: the first patch carries only the changed module and the virtual entry (2 modules; 76,641 bytes on Linux), and the second carries only the changed module (2,826 bytes). The count is the same for a page with 1 route or 334 routes open. The task takes 39 ms on the Mac and 168 ms on a busy Linux machine (`crates/ferrobase-build/tests/dev_numbers.rs`, `u5_the_first_patch_of_a_shared_component`; `docs/plans/2026-12-07-build-5d-web-dev-facts.md`, U5) | A number test on the generated app | The build adds `import.meta.hot.accept()` to each file that an Oxc parse finds to register a component (decision D14) |
| U6 | In a partial scan, the plugin's `transform` hook runs only for the changed modules, and the compiler step can give its tally after each task. **Changed**: the hook runs only for the changed module, but two times in each task (the HMR stage, then the rebuild). The step counts a module that it reads again with the same text one time, so the tally is that of the task (`crates/ferrobase-build/tests/dev_facts.rs`, `u6_`; `docs/plans/2026-12-07-build-5d-web-dev-facts.md`, U6) | A counter in the kept facts test | The `built` event has no compiler counts |
| U7 | The backend starts again in the process while sync clients are connected: the new hub function closes each socket, the writer thread ends, and each client resumes with deltas. **Proved** (Linux and macOS): `Hub::close_all` closes each socket with 1012, also one with no `hello`, and returns when each connection task has ended; an upgrade during it gets 503; `Database::shutdown` ends the writer thread; the same directory opens under a new hub on the same listener, and a client resumes (`resumed: true`) and gets a `delta`, then the live feed (`crates/ferrobase-sync/tests/restart_in_process.rs`; `docs/plans/2026-12-07-build-5d-web-dev-facts.md`, U7) | The backend tests of section 18 | A child process for the backend, with the listener in the parent |
| U8 | The memory of a long session stays in a range that is usable. **Proved**: after 200 changes the resident size is 704 MB on the Mac and 917 MB on Linux (medians of 3 runs). The growth per task (from the medians) falls from 2.34 MB on the Mac and 2.71 MB on Linux (tasks 10 to 100) to 0.03 and 0.66 MB (tasks 100 to 200). It levels off on the Mac only; Linux is at about 1.0 GB after 1000 tasks, and the cause is glibc's per-thread arenas (with `glibc.malloc.arena_max=1` the resident size stays at about 360 MB). Ruling (Task 23): no code limits the arenas (`mallopt` needs `unsafe`, and another allocator is a choice of the owner); the README tells Linux users to set `MALLOC_ARENA_MAX=2` for a long session, and the Linux measurement waits for CI. The asset sink and the engine's module list keep one entry for each new module (for Tasks 12 and 23) (`crates/ferrobase/tests/dev_numbers.rs`; `docs/plans/2026-12-07-build-5d-web-dev-facts.md`, U8) | The test of 200 changes prints the resident size | A new engine after N tasks |
| U9 | The source map of a patch and of a lazy chunk gives the right source line, also through React Compiler. **Proved**: a `throw` on line 12 of a compiled component, and on line 4 of a module that the compiler leaves, maps to that line in a lazy chunk and in a patch, with relative source names. The dev footer gives `map: null`: an omitted map took all mappings of a module that the compiler did not change (`crates/ferrobase-build/tests/dev_facts.rs`, `u9_`; `docs/plans/2026-12-07-build-5d-web-dev-facts.md`, U9) | Browser test 16 | The maps of patches are off, and the README says so |
| U10 | `rolldown_fs_watcher` keeps `node_modules` out of the watch on Linux and on macOS, and reports a file in a new directory. **Proved** (Linux, inotify; macOS, FSEvents): a write, a rename over a file, a delete and a file in a new directory each give a batch that names the file; a write under `node_modules`, under a tagged directory and under an ignored directory gives no change. A pattern must match every path below a directory (`**/node_modules/**`), and a `Create` of a file that exists is an `Update` (FSEvents keeps the flag "created" of a path) (`crates/ferrobase/tests/dev_watcher.rs`; `docs/plans/2026-12-07-build-5d-web-dev-facts.md`, U10) | The watcher tests of section 18, on the three targets | The `notify` crate with our own event map (decision D5) |

## 23. Changes to other documents when this part is built

- The main design, section 8, "Dev mode": the watcher is Ferrobase's change source, not the watcher of `rolldown_dev`; routes are lazy compiles in dev mode; the dev client and its socket exist.
- The plan of 2026-12-06 (D16) and the README ("Not supported in this version") name part 5e for React Compiler in dev mode and with Fast Refresh. This spec puts it into part 5d.
- The README gets a section for `ferrobase dev`: the flags, the events, the rules of sections 10 and 11, the security rules, and the limits.

## 24. Corrections after the plan was written

Made on 2026-12-07 with the plan `docs/plans/2026-12-07-build-5d-web-dev.md`. Each is a defect of the first text, with its reason.

- **Section 1, the stage table.** Stage 1 named only U3 and U4. The watcher (U10), the backend restart (U7), the compiler counts of the `built` event (U6), the memory test (U8) and the map of a lazy chunk (U9) are also stage 1.
- **Section 5, the build number.** The text did not say when the number grows. A number that grows for a batch with the action `none` makes a page that got no frame reload at its next `hello` (D34).
- **Section 10, no page connected.** The engine gives no update when no client is registered, so "the action that a page would get" had no source. The observer client is that source. Fact U4 has the test (`u4_with_no_client_the_engine_gives_no_update`).
- **Section 14, the source lines of the overlay.** The `error` frame had only the diagnostics, and a page cannot read a source file. The server puts the lines into the frame.
- **Section 15, step 4.** "Drop the database" is not a step that the procedure can do: each connection task holds the hub, and the hub holds the database. The procedure stops the writer thread with a function, and does not depend on the last holder. Fact U7 has the test.
- **Section 7, the classes (2026-12-10, ruling of the review of Tasks 16 and 17).** The first table missed builds: a hidden route under `app/`, a file in a dot directory that a bundle read, a package that is a link to a place inside the app, the config files that resolve the imports of server code, a public file that the stylesheet or web code reads, and the files of a server or schema bundle that failed. Ruling: the classes are conservative (an extra build only costs time). Changed rows: Config has each `tsconfig*.json`; Server has the files of a failed bundle and the `package.json` and `tsconfig*.json` files; Web and Style have files under `public/`. The hidden rule is production's, and a package linked inside the app has the classes of a package.
- **Section 7, the classes (2026-12-10, ruling of the review of Task 18).** The fix of an import that found no file is a Create of a file that no list held, so the backend stayed failed. Ruling: the paths that a relative import would have read are in the Server list, and while the last load failed each Create under `packages/` or beside a file that the bundles read is Server. Also: the `extends` chain of a tsconfig is in the Server list, the temporary files of Emacs and JetBrains are in no class, and each delete under `app/` is Routes.
- **Section 17, the Origin check (2026-12-10, ruling of the review of Task 19; the owner can veto it).** The first text let a local `Origin` with any port open the dev socket, and checked no `Origin` of an HTTP request: a page of another local server could open the socket, and a page of another site could send a request in a browser that sends no `Sec-Fetch-Site`. Ruling: each request with an `Origin` must have the dev server's own origin (a local name and the listener's port).
- **Section 17, requests with no `Origin` (2026-12-10, ruling of the review of Task 20; the owner can veto it).** Rule 3 said that a page of another site or server sends its own `Origin` on each request that it makes. That is false for a GET with no CORS: a `<script>` of a chunk sends no `Origin`, so a page of another local port, or of any site in a browser with no `Sec-Fetch-Site`, could include a chunk and, with its own `__rolldown_runtime__`, read the module source. Ruling: only `Sec-Fetch-Site` of `same-origin` or `none` (or no such header) passes (rule 4); each response has `Cross-Origin-Resource-Policy: same-origin` and `nosniff` (rule 5, new; the rules after it move down by one); the `Host` must have the listener's port (rule 2).
- **Section 5, the exit codes (2026-12-10, ruling before Task 26).** "The command runs until a signal" did not say what a signal does. Ruling: SIGINT and SIGTERM stop the command in order (the sockets close, the backend stops and its database closes cleanly), and the exit code is 128 and the number of the signal (130 or 143); a stop that fails is 1. Still never 0.
- **Section 5, the close code of a last stop (2026-12-10, ruling before Task 27).** The stop of the command closed each sync socket with 1012 ("the server restarts"), the code of a restart in the process (section 15). No backend starts after a last stop, so the code is 1001 ("going away"). A restart in the process keeps 1012. The client connects again after both.
- **Sections 9 and 11, the preamble (2026-12-10, Task 27).** The text said `injectIntoGlobalHook(window)` and `window.$RefreshSig$`. The preamble names `globalThis` (the same object in a page; a runtime with no `window`, as QuickJS in the tests and part 5e, runs the same text). It gives the refresh runtime to the dev runtime with `setRefresh`, which sets `$RefreshReg$`.
- **Section 5, the signals (2026-12-10, ruling of the review of Task 26; the owner can veto it).** The stop waited for the batch that ran, so a build that did not end (a schema that loops) held the process, and a second signal did nothing. Ruling: the first signal starts the stop in order at once: the listener closes (no new connection), the running batch or first build is cancelled, and the stop runs. A second signal exits at once with 130 or 143, after a last attempt (at most 1 s) to close the database.
- **Section 13, the lazy path for a route that did not compile (2026-12-10, Task 26).** The first form answered 500. The browser then logs the failed load and One's router logs "Error loading route", so a build error was a console error, and the router's error could reload the page before the `error` frame came. Now the answer is 200 with a module that waits for ever (no route code); the `error` frame gives the overlay, and the page loads again after the fix.
- **Section 13, a route that did not compile, and a reconnect (2026-12-10, review of Task 26).** The error of the route was lost when the socket of the page closed: a page that connected again (D34) showed no overlay and waited for ever, and the fix did not reload it. Now the error of the route stays with the page until the next good build, as the rest of its state does. `ready` of that page carries it, the next good build reloads the page, and a page that is away during that build reloads when it comes back. The failure also gives the `error:` lines and the `failed` event (section 14), with no changed path.
- **Section 18, browser test 9 (2026-12-10, Task 26).** The plan said that stage 1 reloads the page for a change of a module that only an unopened route imports. Section 10 gives `none` to a page that holds no changed module, and the test asserts that (no reload; the route shows the new text when the page opens it), as this section says.
- **Sections 9 and 22, the preamble (2026-12-11, the blocker of Task 30; ruling, the owner can veto it).** The preamble was the first import of the entry. After the first lazy compile, the code that the entry and the routes share is in a plain chunk that the entry imports, so a page that loads later starts React DOM before the preamble, and each hot update gives `refresh` with no change on the page and no error. The fallback of fact U2 is now the design: the dev page runs the refresh script `/__ferrobase/dev/refresh.js` before the entry, and the entry has no preamble. The script goes through the same request checks as each path of the dev server.
- **Sections 9, 11 and 18, the root layout (2026-12-11, Task 31; ruling, the owner can veto it).** The browser test of a root layout change found a silent wrong state: the page reported `refresh` and showed the old layout. One calls the root layout as a function (`RootLayoutRenderer` in `one/dist/esm/router/useScreens.mjs`) and keeps the module of its first load, so React has no component of it to refresh, and One's own event `one-hmr-update` does not help either. The root layout now gets no dev footer, so the walk reaches the entry and the page reloads, as the table of section 11 said.
- **Section 18, browser tests 4 and 10 (2026-12-11, Task 31).** Test 4 said that a file with a component and a constant, imported by a route, reloads the page. By rule 4 a route that exports only a component is a boundary, so it takes the update and the page keeps its state; the test now asserts that, and a reload for a route that itself exports a component and a constant. Test 10 said `fixed=1` after the change: the refresh renders each component of the changed module once (React clears the memo cache of a changed component, fact F5), so the count is 2; the test asserts that a tick after the refresh does not render `Fixed` again.
- **Section 11, rule 9 (2026-12-11, review of Task 30).** A module that an update imports for the first time and that throws stayed half run in the module cache, and a later update used it. Each module that the run started and that did not end now leaves the module cache and runs again in the next update.
- **Section 9, a `react-refresh` with no development build (2026-12-11, review of Task 30).** The first build failed with an I/O error. It now gives the warning `fast_refresh_unavailable` and runs without Fast Refresh, as for an app with no `react-refresh`.
- **Sections 9 and 13, the lazy chunks (2026-12-11, final review, item 1; ruling, the owner can veto it).** The site kept each lazy chunk until the next engine, and each page load compiled its routes again: memory grew with each load, and each load waited for a compile and a rebuild (fact U3). Now a chunk is shared by route and content: a page whose record in the engine (its ship map and the modules that its entry ran) is the record of the compile, with no edit since, gets the same chunk and its name, and nothing compiles. When that page reports the chunk as run, the server writes the chunk's modules into its ship map, as the engine does for the page of the compile. A page whose socket closes with 1001 (the browser unloaded it) is removed at once; the site stops serving a chunk that no page holds. The engine keeps at most 16 chunks that no page holds, of the current source, for the next pages of their routes. A page restored from the back-forward cache reloads. Cost: a page that goes into the back-forward cache and comes back loads again.
- **Section 5, the `built` event (2026-12-11, final review, item 5).** The table named only a change batch. A first visit of a route that changes the stylesheet also gives `built`: `changed` is empty, the action is `css`, and the counts are zero.
- **Section 13, a lazy request before `hello` (2026-12-22, NB-3).** The shell imports its first lazy route before its dev socket says `hello`, and nothing orders the two. The server answered 404 for a client id that it did not know, so a reloaded page failed with "Error during client initialization: TypeError: Failed to fetch dynamically imported module" (Flashwright trial, browser test 13 after its `lib/db.ts` reload). Now the HTTP handler holds the request, before the loop, until the page of that id joins. A request that waits holds up no turn of the loop and takes no place in its lazy queue. The loop takes the `Joined` of the page before the request, and checks the page again. Limits: 5 s, then 404; at most 8 requests of one id and 64 in all, and a request over a limit is 404 at once. A refused `hello` of the id (another session or build, or a refused native or LAN `hello`) ends the wait with 404; the end of the session ends it with 503. Accepted cost: a client that passes the request checks can fill the 64 places, and a real page then gets 404 at once, as before.

## 25. Changes made during the build

Each fallback or change of design that a spike or a later task applied. The rows of section 22 give the proof of each fact; section 24 gives the reason of each correction.

| Topic | Planned | Built | Where |
|---|---|---|---|
| U2, the place of the refresh runtime | The preamble as the first import of the entry | The fallback of U2: the refresh script `/__ferrobase/dev/refresh.js` runs before the entry. The first lazy compile moves React DOM into a plain shared chunk, which ran before the preamble | Section 22, U2; section 24 |
| U4, a missing export with shims | The fallback: a warning in dev mode | No fallback: decision D35 finds the importer and gives the error of production | Section 22, U4; D35 |
| U6, the transform hook | Once for each changed module | Two times in each task (the HMR stage and the rebuild); the compiler step counts a module once | Section 22, U6 |
| U8, memory on Linux | Limit the glibc arenas in code, or another allocator | No code change: the README names `MALLOC_ARENA_MAX=2` | Section 22, U8 |
| U10, the watcher | `rolldown_fs_watcher` as published | Two patched copies in `third-party/` (`[patch.crates-io]`): `rolldown-notify` (the watch of a new directory before its events; the order of a late FSEvents removal) and `rolldown_fs_watcher` (an FSEvents rescan goes to the handler, which walks the roots and compares) | `third-party/*/PATCHED.md` |
| D31, lazy ids | Absolute paths in the dev output | A page sees ids relative to the app, and an opaque token `@ext/<n>` for a file outside the app | Section 9; D31 |
| Section 7, the classes | The first table | Conservative classes (an extra build costs only time) | Section 24 |
| Section 17, the request checks | The Origin check of the socket, and `Host` | Each `Origin` must be the server's own; `Sec-Fetch-Site` must be `same-origin` or `none`; CORP and `nosniff` on each response | Section 24 |
| Section 5, signals | Not said | First signal: an orderly stop at once (exit 130 or 143); second signal: exit at once after a last close of the database (at most 1 s); a last stop closes sync sockets with 1001 | Section 24 |
| When the runtime takes the refresh runtime | When the runtime chunk starts | When it first needs it (its first `$RefreshReg$`, `ferrobaseEnd` or `applyJs`), so a native preamble can set it later (ruling for part 5e) | Section 9 |
| The root layout | A component boundary | No dev footer: its change reloads the page | Sections 9, 11, 24 |
| Fixture of the browser tests | `e2e/fixture-dev` | With Tailwind (`app/global.css`), the lab page of React Compiler, `lib/Mixed.tsx`, `app/mixed-page.tsx` and `app/mixed-route.tsx`. The harness links `tailwindcss` from the uniwind fixture of the build crate | `e2e/dev-server.ts`, `crates/ferrobase/tests/common/` |
