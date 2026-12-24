# G85 Build Identity Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Each build knows its identity: the app commit and build time, the binary version, and the version and commit of each package of the set. The client reads it as `build` of `ferrobase:packages`, server code as `build` of `ferrobase:server`, and `build.json` holds it.

**Architecture:** One plain type `BuildIdentity` in `ferrobase-data` (both `ferrobase-build` and `ferrobase-js` depend on that crate). `ferrobase-build` reads it (`read_build_identity`: two env values and a small `.git` reader with no `git` program). The binary computes it once at each load of the app (`App.build`), gives it to every client build through `CompileWatch` and to the server bundle through `Bundle.build`. The client build writes it into `ferrobase:packages` and into `build.json`; `serve --prebuilt` takes the server value from `build.json`, so the client and the server of one build always agree.

**Tech Stack:** Rust (edition 2024), Rolldown 1.3.2, QuickJS (rquickjs), TypeScript declarations in `client/` (vitest, tsc).

**Base:** `09f3e8a6d` (branch `g16`). Every `file:line` below is of that commit.

**Spec:** the approved design of lane g16, PR 1 (`.superpowers/g16/g85-spec.md`, not committed). Its full content:

> # G85 build identity — spec (approved design of lane g16, PR 1)
>
> Source: TinyCld G85: "client + ferrobase:server get app { commit, builtAt } and per package { version, commit? } at build time (About, issue report, G16 operator screens)". The G16 design (owner-approved 2026-12-23) puts it in PR 1.
>
> ## Shape
>
> ```ts
> interface BuildIdentity {
>     app: { commit: string | null; builtAt: number | null }      // builtAt: ms since the epoch
>     server: { version: string }                                 // the ferrobase binary version (CARGO_PKG_VERSION)
>     packages: { readonly [name: string]: { version: string; commit: string | null } }
> }
> ```
>
> - `packages` has every package of the built set (app, operator, npm, Rust), not only those of the `packages` array of `ferrobase:packages`.
>
> ## Where it goes
>
> 1. Client: the virtual module `ferrobase:packages` gets a named export `build: BuildIdentity` (web, native and dev builds). Types in the client package's declaration of `ferrobase:packages`.
> 2. Server code: `ferrobase:server` exports `build: BuildIdentity` (frozen object), with the same values as the client of the same build. Types in `client/src/server.d.ts`.
> 3. `build.json` holds it (so `serve --prebuilt` and later the G16 operator API read it). The G16 operator API itself is PR 2; PR 1 only makes the value available in Rust from the loaded build.
>
> ## The values (rulings)
>
> - `app.commit`: the env `FERROBASE_BUILD_COMMIT` when set (40 or 64 lowercase hex; another value is a build error `invalid_build_commit` naming the env, never echoing more than needed). Else the HEAD commit of the git repository that holds the app directory, read from the files (no `git` program, no new git crate): find `.git` (a directory, or a file `gitdir: <path>` for a worktree, with `commondir`), read `HEAD`, follow one `ref: refs/...` to a loose ref or to `packed-refs`. A detached HEAD is its hex. Anything that cannot be read gives `null` (no error, no warning). Size limits on each file read (small, for example 64 KiB for HEAD/ref files, a sane cap for packed-refs).
> - `app.builtAt`: `SOURCE_DATE_EPOCH` (decimal seconds) × 1000 when set; a bad value is a build error `invalid_source_date_epoch`. Else `null`. NEVER the wall clock: the build is deterministic (same app, options and public values give the same bytes and the same `buildId` on any machine; README "What build.json holds").
> - `packages[n].version`: the version of the built set.
> - `packages[n].commit`: npm package: the `gitHead` field of its `package.json` when it is 40/64 hex, else null. Local package (app or operator directory): the HEAD of the git repository that holds its directory (same reader as the app). Rust package of the binary: null.
> - `server.version`: the ferrobase binary version.
> - The identity is part of the client bytes, so a new commit gives a new `buildId`. Accepted.
>
> ## Docs
>
> README: "What build.json holds", "The module ferrobase:packages", "The exports of ferrobase:server" describe `build`, the env names, and the determinism rule (set `SOURCE_DATE_EPOCH`, e.g. `git log -1 --format=%ct`, in CI).

## Facts (checked on 09f3e8a6d)

Build crate:
- One test binary: `autotests = false` and `[[test]] name = "integration", path = "tests/main.rs"` (`crates/ferrobase-build/Cargo.toml:7,105-107`); each test file is a `mod` of `tests/main.rs:4-68`. So a test runs as `cargo test -p ferrobase-build --test integration -- <module>::<test>`. The same holds for `ferrobase-js` (`Cargo.toml:7,73-75`) and `ferrobase` (`Cargo.toml:47-49`).
- `ferrobase:packages` text: `packages_module(packages, topics)` (`src/packages_module.rs:52-117`); it ends with `export default packages` (`:115`). `PackagesModules::of(app, client)` makes it (`:350-398`). Callers: `RouteState::of` (`src/web.rs:1626-1627`) and `NativeEntry::of` (`src/native/entry.rs:49-57`). Their callers: `web.rs:1458` (web build), `dev.rs:734` and `dev.rs:931` (dev web start and full build), `native/mod.rs:1873` (native build), `native/dev.rs:510` and `:767` (dev native). A test seam: `packages_module_for_tests` (`src/lib.rs:61-66`), called at `tests/packages_module.rs:251,252,258` and `crates/ferrobase/tests/example_slots.rs:83`; the exact module text is pinned by `tests/packages_module.rs:219-262` (`the_module_text`). The test helpers `web()` (`:131`) and `native()` (`:144`) make their own watch (`with_client_packages` only); `native_options(platform, watch)` (`:113`) takes one.
- `CompileWatch` holds what the caller sets for each build: server entries, client packages, package imports, each in a `Mutex` (`src/react_compiler/watch.rs:36-44`), set by `set_*`/`with_*` and read once at a build start (`:72-126`).
- `BuildInputs` holds what a web build reads once at its start, `client` among them (`src/web.rs:1561-1583`); built at `web.rs:2008` and `dev.rs:716`.
- `build.json`: `BuildManifest` (`src/output.rs:358-385`, `deny_unknown_fields`, fields in name order, derives `Default`; `BuildManifest::default()` is used at `crates/ferrobase/src/static_files.rs:631,760`, so `BuildIdentity` needs `Default`). `FORMAT_VERSION = 4` (`:68`); a reader accepts only that number (`known_manifest`, `:845-855`; `read_manifest`, `:1181-1183`). The ids: `client_hasher` (`:435-470`) hashes the pipeline, `CARGO_PKG_VERSION`, the options, the public env, the schema version as its own field (`:458-467`: "also where a build leaves no trace of it in the files"), and the files; `build_id` (`:480-498`). `ManifestParts` (`:501-513`), `write_manifest` (`:516-531`), built at `web.rs:2086-2095`.
- Tests pin the format: `tests/output.rs:258-266` (`assert_eq!(FORMAT_VERSION, 4)`), `tests/output.rs:480,494,525` (`supported: 4`), `:507` (`current: 4`), `:1650-1658` (5 as the unknown version, "supports formatVersion 4"), `crates/ferrobase/tests/static_files.rs:537` (`for value in [5, 1]`: 5 as an unknown version), `crates/ferrobase/tests/build_command.rs:123`; the recorded routes id `tests/output.rs:709-735` (`FERROBASE_BLESS=1` to record), the recorded native ids `tests/native_hermes.rs:214-237` (`the_order_change_keeps_the_bundle_id`).
- A safe small-file read exists: `read_package_json_with` (`src/resolve.rs:659-707`): `symlink_metadata` is a regular file, `O_NOFOLLOW | O_NONBLOCK`, same `(dev, ino)` after the open, `take(cap + 1)`; `PACKAGE_JSON_CAP = 1 MiB` (`:584`, private: `const`, not `pub(crate)`).
- The build crate never reads the process environment itself: the env is a parameter (`src/env.rs:37-38`, `BuildEnv` `:69`, `process_environment` `:96-100`).
- Each `BuildError` variant must be in `one_of_each` and in the exhaustive match of `every_variant_has_its_own_code_in_snake_case` (`src/error.rs:1296-1300`, `:1427-…`); codes in `code()` (`:992-…`); and in the exhaustive match of `diagnostics()` (`:1107-1223`, no catch-all arm; a unit variant goes in the `vec![whole(None)]` arm).

Server code:
- `ferrobase:server` is one instance per package: `instance.js` re-exports the fields of `bind()` (`crates/ferrobase-js/src/instance.js:1-29`); `bind()` (`src/server_module.js:2247-2283`) returns a frozen object. The shared natives come from the global `__ferrobaseNative` (`server_module.js:37-38`); the module calls intrinsics only through references captured at its start (`:40-52`, more at `:878`); `Object.create` is not captured yet (no `ObjectCreate`); set by `set_natives(ctx, state)` (`src/runtime.rs:1737-1858`), called only in `start_runtime` (`src/engine.rs:461-480`), which `load(bundle, …)` calls (`engine.rs:390-407`).
- `Bundle` (`src/bundle.rs:39-56`): `modules`, `packages`, `access`, `grants`, `build_id`, `step_modules`; `Bundle::empty`/`single` (`:58-90`). Struct literals also in `bundle.rs:173`, `resolver.rs:188`, `crates/ferrobase/src/backend.rs:1608`, `crates/ferrobase/src/lib.rs:943`, `crates/ferrobase/tests/common/package_server.rs:82`, and the `ferrobase-js` tests and examples (`grep -rn "Bundle {" crates/ferrobase-js`).
- `tests/load.rs` loads one package only (`bundle(code)` = `Bundle::single`, `:96`); a bundle of two packages is `bundle_of(names, entries, module_order, extra)` of `tests/packages_load.rs:37`, with its own `start` and `eval` (`:56`, `:67`).
- The test `the_module_exports_exactly_the_names_that_the_declarations_give` (`crates/ferrobase-js/tests/load.rs:536-569`) compares the names of `export const` / `export function` in `client/src/server.d.ts` with the namespace of `ferrobase:server`.
- `client/src/server.d.ts:17` opens `declare module 'ferrobase:server'`; it imports types from leaf modules of the client package (`:18-21`, e.g. `@ferrobase/client/auth/events`, a types-only export in `client/package.json` `"./auth/events": { "types": … }`). The fixture test `client/tests/server-types.test.ts` lists its files (`:26`) and checks the list as a set (`:87-95`).
- `ferrobase:packages` types: `client/src/packages.d.ts:5-59`.

Binary:
- `PackageSource` `Local { dir } | Rust(_) | Npm { dir, npm }` (`crates/ferrobase/src/app.rs:23-38`); `Package { name, source, manifest, origin, grants }` (`:62-75`); the version is `package.manifest.version` (`crates/ferrobase-packages/src/manifest.rs:189-197`).
- `App` (`app.rs:147-161`); `App::load_with_files` makes `package_imports` from the installed set (`:1046-1056`); `App` literals also in `types_command.rs:976,1002,1059,1082`.
- `set_watch_packages(watch, app)` (`backend.rs:1561-1568`) and `watch_packages_at(watch, dir)` (`:1570-1583`) set the watch; callers `build_command.rs:523`, `lib.rs:747`, `dev/session.rs:1747-1751`, `build_native_command.rs:127`. The dev session sets a changed set at `dev/session.rs:2741-2760` and marks `client_moved`. `serve`'s native builds get `NativeBuildInputs` (`ota/at_start.rs:202-215`, used `:266-272`; built at `lib.rs:1673-1684`, `operation/live.rs:1330-1343`).
- `bundle_of(app, server, build_id)` (`backend.rs:1595-1608`), called by `build_server` (dev, `:1484-1499`), `build_command.rs:664` (check), `operation/steps.rs:1066`. `read_server_bundle` (`lib.rs:902-943`) makes the pool's bundle of a prebuilt or start build from `build.json`; `load_build` (`lib.rs:948-962`). `BackendInputs::same_as` (`backend.rs:346-354`) decides if dev restarts the backend.
- `serve` gives the build only the public env (`lib.rs:727-729`); `build` gives `process_environment()` (`build_command.rs:527`). An `App::load` error reaches `failure_of` (`build_command.rs:505`, `:671-676`), which finds a `BuildError` in the chain and reports its code. So the identity env cannot come from `BuildOptions::env`.
- The binary tests run the binary with `env_clear()` (`crates/ferrobase/tests/common/mod.rs:129-134`); `static_files.rs:37-63,74-139` has a prebuilt build, `serve --prebuilt` and a raw HTTP request helper.

README: "What `build.json` holds" `README.md:553-555`; the `build --json` field list `:674`; "Error codes" `:721-…`; "The module `ferrobase:packages`" `:2618-2647`; "The exports of `ferrobase:server`" `:5176-5178` (`:5178` says "No other export works at load").

## Rulings (what — why — cost if wrong)

1. The type is `ferrobase_data::BuildIdentity` (new `crates/ferrobase-data/src/build_identity.rs`), serde `camelCase`, `deny_unknown_fields`, fields in name order: `{ app: { builtAt: Option<u64>, commit: Option<String> }, packages: BTreeMap<String, { commit, version }>, server: { version } }`. — `ferrobase-build` and `ferrobase-js` both depend on `ferrobase-data`, not on each other — a move later is a rename.
2. The value is computed once per load of the app (`App.build`, in `load_with_files` beside `package_imports`) and never inside a build. — the client builds (web, native), the server bundle and `build.json` of one load then hold one value — a bad env value now stops every command that loads the app (`types`, `seed`, `migrate`), not only a build (owner ruling O1).
3. The env is the process environment, read by the binary: `FERROBASE_BUILD_COMMIT` and `SOURCE_DATE_EPOCH` only (`IdentityEnv`, `OsString` values). `build --data` reads them from the process too, not from the supervisor env file. — `serve` passes only public values into the build (fact above) — owner ruling O2.
4. `FERROBASE_BUILD_COMMIT`: exactly 40 or 64 bytes of `[0-9a-f]`; anything else (empty, upper case, a newline, non-UTF-8) is `invalid_build_commit`, message `the environment variable FERROBASE_BUILD_COMMIT must be 40 or 64 lower-case hex characters`. `SOURCE_DATE_EPOCH`: 1 to 12 ASCII digits, value at most 253402300799 (9999-12-31); `builtAt` = value × 1000; anything else (empty, sign, space, dot, too large, non-UTF-8) is `invalid_source_date_epoch`, message `the environment variable SOURCE_DATE_EPOCH must be whole seconds since 1970, from 0 to 253402300799`. No message holds the value. — fail closed; `builtAt` stays below 2^53 — none.
5. The `.git` reader (`crates/ferrobase-build/src/build_identity/git.rs`, `pub fn git_head(dir: &Path) -> Option<String>`):
   - Start at `dir.canonicalize()`; for each ancestor up to `/`, `symlink_metadata(<a>/.git)`: a directory is the git dir; a regular file must be `gitdir: <path>` (relative to `<a>`); a link or any other kind gives `None` (stop). Not found: the next ancestor. No env (`GIT_DIR`, `GIT_CEILING_DIRECTORIES`) is read.
   - The common dir: `<gitdir>/commondir` (one line, relative to the git dir) when it exists, else the git dir.
   - `HEAD` (in the git dir): 40/64 lower hex → that; `ref: <name>` → a valid ref name (below) → `<gitdir>/<name>`, then `<common>/<name>` (loose); the loose file must be hex (a second `ref:` gives `None`); no loose file → `<common>/packed-refs`, the first line `<hex> <name>` (skip `#` and `^` lines).
   - A ref name: starts with `refs/`, ≤ 1024 bytes, parts split on `/`, no part empty, `.` or `..`, starting with `.` or ending with `.lock`, no byte `\0`, `\\` or below 0x20. Joined part by part.
   - Each read: the `resolve.rs:659-707` checks (regular file, `O_NOFOLLOW | O_NONBLOCK`, same `(dev, ino)`, `take(cap + 1)`), UTF-8; one trailing run of `\n`/`\r` is cut. Caps: `HEAD`, `.git` file, `commondir`, a loose ref: `GIT_SMALL_CAP = 64 KiB`; `packed-refs`: `PACKED_REFS_CAP = 16 MiB`, read line by line (a line over 4 KiB gives `None`).
   - Any failure is `None`, with no log line. — spec — a link `.git` or a non-ASCII-free ref gives `null`, never an error.
6. A package's commit (`CommitSource`): `Local` → `git_head(dir)` (canonical, so a package dir that is a link to another repository gets that repository's HEAD); `Npm` → `gitHead` of `<dir>/package.json` (read with `PACKAGE_JSON_CAP`) when 40/64 lower hex, else `None`; `Rust` → `None`. Every package of `App.packages` is a key (inactive Rust packages too). — spec.
7. `server.version` is the `CARGO_PKG_VERSION` that the binary passes (`read_build_identity(…, server_version)`); `BuildIdentity::unknown()` (nulls, no packages, `ferrobase-data`'s `CARGO_PKG_VERSION`; the workspace has one version, `Cargo.toml:20-21`) is the default of `CompileWatch` and of `Bundle::empty`/`single`, and `impl Default for BuildIdentity` returns it (a hand-written impl, not a derive: `BuildManifest` derives `Default`, fact above). — tests and builds with no caller value stay deterministic — none.
8. `ferrobase:packages` gets, after `slot()` and before `export default`:
   ```js
   export const build = Object.freeze({
     app: Object.freeze({ commit: <json|null>, builtAt: <int|null> }),
     server: Object.freeze({ version: <json> }),
     packages: Object.freeze(Object.assign(Object.create(null), {
       <json name>: Object.freeze({ version: <json>, commit: <json|null> }),
     })),
   })
   ```
   (name order; the null prototype as `slots`, `packages_module.rs:98-99`). — spec — none.
9. `build.json` gets `build` (first field, name order), `FORMAT_VERSION` becomes 5, and `build_id` hashes `"build identity"` and the JSON text of the identity after the server packages, so the build id names it also when no code imports `ferrobase:packages` (tree-shaken). The client build id covers it only through the client bytes (controller ruling, CI of PR #149: an `install` adds a package to `build.packages`, and an explicit field in `client_hasher` made every current client stale after a server-code-only operation; the README rule is that the client build id covers the client files and the public env only). — the schema-version precedent (`output.rs:458-467`); `build.json` must not differ under one `buildId` — a `build.json` of format 4 is refused (`output_older_format`); delete and build again (owner ruling O3). `native.json` gets no field: the native bundle holds the value only in its bytes (owner ruling O4).
10. Server: `Bundle` gets `pub build: BuildIdentity`. `set_natives(ctx, state, build_json)` sets the string `buildJson`; `server_module.js` parses it once at its evaluation into a deep-frozen object whose `packages` has a null prototype, and `bind()` gives the same object to each package (`build` field); `instance.js` exports `build`. — one value per runtime, no app code can change it — none.
11. `serve --prebuilt` and a start build take `Bundle.build` from `build.json` (`read_server_bundle`), not from `App.build`; dev, the build check and the operation step take `App.build` (`bundle_of`). `same_as` also compares `bundle.build`. — the server always agrees with the client it serves — none.
12. Types: a new leaf `client/src/build-identity.ts` (types only, `export interface BuildIdentity`, all fields `readonly`), exported as `"./build-identity": { "types": "./src/build-identity.ts" }`; `packages.d.ts` and `server.d.ts` import it. — one declaration for two modules — a new public subpath of the client package.
13. Dev: the value is read at each load of the app (start and each manifest or package change), not at each git commit; a changed value sets the watch and makes a Routes batch (`client_moved`). — no watcher on `.git` — a new commit shows in dev only after the next reload (owner ruling O6).

### Owner rulings (controller, 2026-12-23; all accepted as proposed)

- O1 (ruling 2): a bad `FERROBASE_BUILD_COMMIT` / `SOURCE_DATE_EPOCH` stops every command that loads the app, not only a build. Fail closed everywhere.
- O2 (ruling 3): the identity env comes from the process environment only, also for `build --data` and `serve`.
- O3 (ruling 9): `build.json` format 5; existing output directories are refused until rebuilt. The identity is hashed into `buildId`, so a new commit changes `buildId` also when no code imports `ferrobase:packages`. `clientBuildId` changes only when the client bytes change (client code imports the module); then open web clients reload after the deploy of a new commit (amended by the controller ruling of ruling 9). Accepted: the project has no backward-compatibility needs.
- O4 (ruling 9): `native.json` (and the OTA update record) get no `build` field.
- O5 (ruling 5): a `.git` that is a link, a ref name with control bytes, or a `packed-refs` over 16 MiB gives `null`.
- O6 (ruling 13): in dev, a new commit shows at the next load of the app, not at the commit.
- O7 (ruling 12): the new types-only subpath `@ferrobase/client/build-identity`.

## Owner items (decisions only the owner can make)

None open.

## Global Constraints

- TDD: each task starts with a test that fails on an assertion (not on a compile error of the test alone: add the signature with `todo!()`-free stub bodies that return a wrong value, e.g. `None`/`unknown()`, then see the assertion fail); then the code; then the test passes.
- No sleeps or time bounds in tests (`HANG_GUARD` is a failure path only). No fixed ports (`--port 0`). No real network. Tempdirs 0700 (`ferrobase_testlog::private_tempdir()`). No `unwrap`/`expect`/`unreachable` on production paths. Never build SQL text from a variable. No new process-wide state (no `static` cache; tests never call `std::env::set_var`: the env is a parameter, and binary tests set it on the child `Command`). Start tasks only with the `ferrobase_spawn` helpers (this plan starts none). No `unsafe`.
- Tests that list keys or files compare sets, not counts.
- Each commit compiles; stage named paths only (`git add <paths>`); never `git add -A`. No mention of AI in commits.
- Build and test only on the Linux machine: `/Users/nas/code/vendor/bin/buri-run /Users/nas/code/ferrobase-g16 -- env CARGO_BUILD_JOBS=16 <cmd>`. Below, `$BR` stands for exactly that prefix. Per task, run locally only the task's new or changed tests, `cargo fmt --all --check`, and one `cargo clippy` on the changed crates (`-p <crate> … --all-targets -- -D warnings`); a task that changes a shared type (Tasks 1-4 all do: `BuildManifest`, `Bundle`, `App`, `BuildError`) also runs `cargo clippy --workspace --all-targets -- -D warnings` before push.
- Client JS: `$BR sh -c 'cd client && pnpm install --frozen-lockfile && pnpm exec <tool> …'`; never `npx`.
- Docs in ASD-STE100 style like the README (short sentences, simple tenses); the README changes in the task that changes the behaviour.

## Review Focus

1. A linked worktree: `.git` is a file `gitdir: ../main/.git/worktrees/wt` (relative), with `commondir` `../..`, and the branch only in `packed-refs` with `^` peeled lines — the worktree's HEAD hex (Task 1, `a_worktree_reads_its_head_and_the_common_refs`).
2. The TinyCld layout: the app is one repository and `packages/<name>` is a link to a sibling repository — the package commit is the sibling's HEAD, the app commit is the app's (Task 1, `a_linked_package_has_the_commit_of_its_own_repository`).
3. `serve --prebuilt` on a machine whose env differs from the build machine — the server's `build` equals `build.json`'s, not a value of the serve process (Task 4, `serve_prebuilt_gives_server_code_the_identity_of_build_json`).
4. A commit change in an app whose code never imports `ferrobase:packages` — `buildId` still changes; the same identity twice gives the same bytes and id (Task 2, `the_ids_name_the_identity`).
5. A hostile `.git`: `HEAD` that is a FIFO, a link, over 64 KiB, `ref: refs/../../etc/x`, a ref that is itself `ref:` — `null`, no hang, no error (Task 1, `a_bad_repository_gives_no_commit`).

## Security checklist (every implementer brief carries it; every review checks it)

- **Threads and races.** The identity is computed on the load's own thread, before any build starts; a build reads it once from the watch into `BuildInputs` (no second read between the module text and `build.json`). The watch field is a `Mutex` like its neighbours (poison: `into_inner`). Each `.git` read checks the file again after the open (`(dev, ino)`), so a file swapped after the check is not read.
- **Scope and authority.** The reader reads only files named `HEAD`, `commondir`, a validated ref name below the git or common dir, and `packed-refs`. The output is only 40/64 lower hex or `null`, so no other content of any file (and no env value) reaches a client, a log or an error. A `gitdir:`/`commondir` path may point anywhere (git worktrees need it); what is read there is the same fixed file set. Server code gets a frozen copy; it cannot change another package's view (one frozen object, null prototypes). The hex-or-`null` rule holds for the values that this binary computes; `serve --prebuilt` takes the `build` of `build.json` as it is, as it takes the other fields of that file (the output of `ferrobase build`, which the operator controls); `read_manifest` checks no value of `build` again, and the server parses it with `JSON.parse` inside the runtime's memory limit (`build.json` is at most `MANIFEST_LIMIT`, 16 MiB).
- **Limits on size, time and count.** Caps per file (64 KiB; `packed-refs` 16 MiB, lines 4 KiB); `O_NONBLOCK` so a FIFO never blocks; the ancestor walk is bounded by the path depth; one ref hop only; the package count is the installed set's (already bounded by the set rules). The env values have fixed lengths (40/64; ≤ 12 digits).
- **Durability across restarts.** Nothing new is stored but the `build` field of `build.json`, which the existing staged write and swap writes (`output.rs:516-531`); a prebuilt server reads it again at each start.
- **Descriptors and temp files.** Each file is opened, read and closed inside one function; no descriptor outlives the read. Tests use `ferrobase_testlog::private_tempdir()` only.
- **Fail-closed defaults.** A bad env value is an error, never ignored or replaced. A reader failure is `null`, never a guess (no fallback to another ref, no wall clock). A `build.json` of format 4 is refused. A Bundle with no caller value has `BuildIdentity::unknown()` (all `null`), never another build's value.

---

### Task 1: The type, the env rules and the `.git` reader

**Files:**
- Create: `crates/ferrobase-data/src/build_identity.rs`
- Modify: `crates/ferrobase-data/src/lib.rs` (add `mod build_identity;` and `pub use build_identity::{AppBuild, BuildIdentity, PackageBuild, ServerBuild};` in name order: the `mod` list `:8-52`, the re-exports `:54-126`)
- Create: `crates/ferrobase-build/src/build_identity.rs`, `crates/ferrobase-build/src/build_identity/git.rs`
- Modify: `crates/ferrobase-build/src/lib.rs` (module and re-exports, beside `:46-48`), `crates/ferrobase-build/src/error.rs` (two variants: `code()` `:992-…`, the `vec![whole(None)]` arm of `diagnostics()` `:1189-1223`, `one_of_each` and the match `:1296-…`), `crates/ferrobase-build/src/resolve.rs:584` (`PACKAGE_JSON_CAP` becomes `pub(crate)`)
- Test: create `crates/ferrobase-build/tests/build_identity.rs`; add `mod build_identity;` to `crates/ferrobase-build/tests/main.rs` (name order)

**Interfaces:**
- Produces (ferrobase-data):
  - `pub struct BuildIdentity { pub app: AppBuild, pub packages: BTreeMap<String, PackageBuild>, pub server: ServerBuild }`, `pub struct AppBuild { pub built_at: Option<u64>, pub commit: Option<String> }`, `pub struct PackageBuild { pub commit: Option<String>, pub version: String }`, `pub struct ServerBuild { pub version: String }`; all `Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize`, `rename_all = "camelCase"`, `deny_unknown_fields`.
  - `impl Default for BuildIdentity` (returns `unknown()`; ruling 7).
  - `impl BuildIdentity { pub fn unknown() -> BuildIdentity; pub fn to_json(&self) -> String }` (`to_json`: `serde_json::to_string`; a struct of strings and numbers cannot fail, so map the error to the JSON of `unknown()` with no panic).
- Produces (ferrobase-build, re-exported from `lib.rs`):
  - `pub enum CommitSource { Repository(PathBuf), PackageJson(PathBuf), None }` (`PackageJson` holds the package directory).
  - `pub struct IdentityPackage { pub name: String, pub version: String, pub commit: CommitSource }`
  - `pub struct IdentityEnv { pub build_commit: Option<OsString>, pub source_date_epoch: Option<OsString> }` (`Default`)
  - `pub const BUILD_COMMIT_ENV: &str = "FERROBASE_BUILD_COMMIT"`, `pub const SOURCE_DATE_EPOCH_ENV: &str = "SOURCE_DATE_EPOCH"`, `pub const GIT_SMALL_CAP: u64 = 64 * 1024`, `pub const PACKED_REFS_CAP: u64 = 16 << 20`
  - `pub fn read_build_identity(app: &Path, packages: &[IdentityPackage], env: &IdentityEnv, server_version: &str) -> Result<BuildIdentity, BuildError>`
  - `pub fn git_head(dir: &Path) -> Option<String>`
  - `BuildError::InvalidBuildCommit` (code `invalid_build_commit`) and `BuildError::InvalidSourceDateEpoch` (code `invalid_source_date_epoch`), unit variants, messages of ruling 4.

- [ ] **Step 1: Write the failing tests** in `tests/build_identity.rs`. Helpers: `repo(root, head: &str)` writes `<root>/.git/HEAD`; `file(root, rel, text)`; `pkg(name, commit: CommitSource) -> IdentityPackage` (version `"1.0.0"`); `const A: &str = "0123456789abcdef0123456789abcdef01234567"`, `const B64: &str` = 64 hex. Tests:

```rust
#[test] fn a_branch_head_is_its_loose_ref() {          // .git/HEAD "ref: refs/heads/main\n", refs/heads/main "A\n"
    assert_eq!(git_head(&root), Some(A.into()));
    assert_eq!(git_head(&root.join("a/b")), Some(A.into()));   // a subdirectory finds the repository above
}
#[test] fn a_packed_ref_is_read_when_no_loose_ref_exists() {
    // packed-refs: "# pack-refs with: peeled fully-peeled sorted\n<B> refs/heads/other\n<A> refs/heads/main\n^<B>\n"
    assert_eq!(git_head(&root), Some(A.into()));
}
#[test] fn a_detached_head_is_its_hex() { /* HEAD "A\n" → A; HEAD B64 → B64 */ }
#[test] fn a_worktree_reads_its_head_and_the_common_refs() {
    // main/.git/{refs/...}; wt/.git is the file "gitdir: ../main/.git/worktrees/wt\n";
    // main/.git/worktrees/wt/HEAD "ref: refs/heads/feature\n", main/.git/worktrees/wt/commondir "../..\n";
    // the branch only in main/.git/packed-refs
    assert_eq!(git_head(&root.join("wt")), Some(A.into()));
}
#[test] fn a_linked_package_has_the_commit_of_its_own_repository() {
    // app repo HEAD → A; sibling repo HEAD → B64; app/packages/notes is a link to sibling/notes
    let id = read_build_identity(&app, &[pkg("notes", CommitSource::Repository(app.join("packages/notes")))], &IdentityEnv::default(), "9.9.9").unwrap();
    assert_eq!((id.app.commit.as_deref(), id.packages["notes"].commit.as_deref()), (Some(A), Some(B64)));
}
#[test] fn a_bad_repository_gives_no_commit() {
    // one fresh tempdir per named case. Each case starts from a good repository and first asserts
    // `git_head(&case) == Some(A)` (so the test fails on the `None` stub), then breaks one part; it must then give None:
    // no .git; .git a link to a good .git dir; HEAD a link to a good file; HEAD a directory; HEAD a FIFO
    // (nix::unistd::mkfifo: the read must return, not wait for a writer); HEAD of GIT_SMALL_CAP + 1 bytes;
    // "ref: refs/../../x"; "ref: refs/heads/.x"; "ref: refs/heads/x.lock"; "ref: heads/main"; a loose ref that is
    // "ref: refs/heads/other"; upper-case hex; 39 hex; an unborn branch; packed-refs of PACKED_REFS_CAP + 1 bytes
    // (File::set_len, sparse) with the ref line after the cap; a ".git" file "gitdir: missing"
    assert_eq!(git_head(&case), None, "{name}");
}
#[test] fn the_env_wins_and_bad_env_values_are_refused() {
    // FERROBASE_BUILD_COMMIT = A on a repo whose HEAD is B64 → app.commit == A
    // SOURCE_DATE_EPOCH "1700000000" → built_at Some(1_700_000_000_000); "0" → Some(0); "253402300799" → Some(253402300799000)
    for bad in ["", "abc", &A[..39], &format!("{A}0"), &A.to_uppercase(), &format!("{A}\n"), "zz…(40 non-hex)"] {
        let error = read_build_identity(&app, &[], &env_commit(bad), "1").unwrap_err();
        assert_eq!(error.code(), "invalid_build_commit");
        assert!(error.to_string().contains("FERROBASE_BUILD_COMMIT"));
        assert!(bad.is_empty() || !error.to_string().contains(bad));
    }
    for bad in ["", "-1", "+1", " 1", "1.5", "1e3", "253402300800", "9999999999999"] { /* invalid_source_date_epoch */ }
    // a non-UTF-8 OsString (OsStr::from_bytes(b"\xff")) is refused for both names
}
#[test] fn each_package_gets_its_version_and_commit_and_no_wall_clock_is_read() {
    // packages: "local" Repository(dir in repo A); "npm" PackageJson(dir) with {"gitHead": B64}; "npmbad" with
    // {"gitHead": "HEAD"}; "npmnone" with no gitHead; "rust" CommitSource::None
    let keys: BTreeSet<&str> = id.packages.keys().map(String::as_str).collect();
    assert_eq!(keys, BTreeSet::from(["local", "npm", "npmbad", "npmnone", "rust"]));
    assert_eq!(id.packages["npm"], PackageBuild { commit: Some(B64.into()), version: "2.0.0".into() });
    assert_eq!((id.packages["npmbad"].commit.clone(), id.packages["rust"].commit.clone()), (None, None));
    assert_eq!(id.server.version, "9.9.9");
    assert_eq!(id.app.built_at, None);
    assert_eq!(id, read_build_identity(/* same inputs */).unwrap());
    assert_eq!(serde_json::to_value(&id).unwrap()["app"], serde_json::json!({"builtAt": null, "commit": A}));
}
```

For the FIFO case the crate has `nix` only for macOS (`Cargo.toml:93-94`), and `libc::mkfifo` needs `unsafe`. Add `nix = { version = "=0.30.1", default-features = false, features = ["fs"] }` under a new `[target.'cfg(unix)'.dev-dependencies]` of `crates/ferrobase-build/Cargo.toml` (the version of the lock, no new crate) and use the safe `nix::unistd::mkfifo`. Stage `crates/ferrobase-build/Cargo.toml` (and `Cargo.lock` if it changes) in Step 6.

- [ ] **Step 2: Run, see the assertions fail** (stubs: `git_head` returns `None`, `read_build_identity` returns `Ok(BuildIdentity::unknown())`).

Run: `$BR cargo test -p ferrobase-build --test integration -- build_identity::`
Expected: FAIL on `assert_eq!(git_head(&root), Some(A.into()))` and the env asserts.

- [ ] **Step 3: Implement** the type (ferrobase-data), `git.rs` per ruling 5 (a `pub(super) fn read_capped(path, cap) -> Option<String>` with the `resolve.rs:659-707` checks; a private `ref_name_ok(&str) -> bool`; `packed-refs` through `BufReader::new(file.take(PACKED_REFS_CAP + 1))` and `read_line` with the 4 KiB line cap), and `read_build_identity` per rulings 4, 6, 7 (env checks first, then the app commit, then each package; `PackageJson` reads `<dir>/package.json` with `PACKAGE_JSON_CAP` through the same `read_capped`, parses JSON, takes a string `gitHead` that passes the hex check).

- [ ] **Step 4: Run, see them pass.** Same command. Expected: PASS. Then `$BR cargo test -p ferrobase-build --lib error::` (the code list) — PASS.

- [ ] **Step 5: Checks.** `$BR cargo fmt --all --check`; `$BR cargo clippy -p ferrobase-data -p ferrobase-build --all-targets -- -D warnings`.

- [ ] **Step 6: Commit**

```bash
git add crates/ferrobase-data/src/build_identity.rs crates/ferrobase-data/src/lib.rs crates/ferrobase-build/src/build_identity.rs crates/ferrobase-build/src/build_identity/git.rs crates/ferrobase-build/src/lib.rs crates/ferrobase-build/src/error.rs crates/ferrobase-build/src/resolve.rs crates/ferrobase-build/tests/build_identity.rs crates/ferrobase-build/tests/main.rs crates/ferrobase-build/Cargo.toml
git commit -m "build: read the build identity (env values and the git HEAD from the files)"
```

---

### Task 2: The client: `build` of `ferrobase:packages` and of `build.json`

**Files:**
- Modify: `crates/ferrobase-build/src/react_compiler/watch.rs` (field `build_identity: Mutex<BuildIdentity>`, default `unknown()`, `:36-70`; three methods beside `:110-126`)
- Modify: `crates/ferrobase-build/src/packages_module.rs` (`packages_module` `:52-117`, `PackagesModules::of` `:350-398`), `crates/ferrobase-build/src/lib.rs:61-66` (`packages_module_for_tests`)
- Modify: `crates/ferrobase-build/src/web.rs` (`BuildInputs` `:1561-1583` and its literal `:2008`; `RouteState::of` `:1626`; call `:1458`; `ManifestParts` `:2086-2095`), `crates/ferrobase-build/src/dev.rs` (`:716`, `:734`, `:931`), `crates/ferrobase-build/src/native/entry.rs:49-57`, `crates/ferrobase-build/src/native/mod.rs:1873`, `crates/ferrobase-build/src/native/dev.rs` (`:510`, `:767`), and the test call `web.rs:2396`
- Modify: `crates/ferrobase-build/src/output.rs` (`FORMAT_VERSION` `:68`, `BuildManifest` `:358-385`, `client_hasher` `:435-470`, `ManifestParts` `:501-513`, `write_manifest` `:516-531`)
- Create: `client/src/build-identity.ts`; Modify: `client/package.json` (exports), `client/src/packages.d.ts:5-59`, `client/tests/packages.test.ts`
- Modify: `crates/ferrobase-build/tests/packages_module.rs`, `crates/ferrobase-build/tests/output.rs` (`:258-266`, and the format-4 asserts `:480`, `:494`, `:507`, `:525`, `:1650-1658`), `crates/ferrobase/tests/build_command.rs:120-123`, `crates/ferrobase/tests/static_files.rs:537`, `crates/ferrobase/tests/example_slots.rs:83` (the new argument of `packages_module_for_tests`: `&BuildIdentity::unknown()`); re-record `crates/ferrobase-build/tests/fixture-routes-build-id.txt` (and `fixture-native-bundle-ids.txt` only if its test fails for the new export)
- Docs: `README.md:553-555` ("What `build.json` holds"), `README.md:674` (the fields of `build --json`), `README.md:2618-2647` ("The module `ferrobase:packages`")

**Interfaces:**
- Consumes: Task 1 `BuildIdentity`, `BuildIdentity::unknown()`, `to_json()`.
- Produces: `CompileWatch::with_build_identity(self, BuildIdentity) -> Self`, `set_build_identity(&self, BuildIdentity)`, `build_identity(&self) -> BuildIdentity`; `BuildManifest::build: BuildIdentity` (first field); `FORMAT_VERSION = 5`; `packages_module_for_tests(packages, topics, build: &BuildIdentity) -> String`; TS `BuildIdentity` from `@ferrobase/client/build-identity`.

- [ ] **Step 1: Write the failing tests.**
  - `tests/packages_module.rs::the_module_text`: call `packages_module_for_tests(&packages, &topics, &identity)` where `identity` has `app.commit = Some(A)`, `built_at = Some(1_700_000_000_000)`, `server.version = "9.9.9"`, packages `notes` (`commit: None`) and `zeta` (`commit: Some(A)`); the expected text gains, after the `slot` function and before `export default packages`, exactly the block of ruling 8 with those values (`"notes"` before `"zeta"`). The other two calls of the test (`:252`, `:258`) pass `&identity` too.
  - New `tests/packages_module.rs::each_build_exports_the_identity`: a web build (`build_web` with `BuildOptions { minify: false, watch: CompileWatch::default().with_client_packages(..).with_build_identity(identity.clone()), ..Default::default() }`: the `web()` helper `:131` makes its own watch; the native build likewise calls `build_native` with `native_options(platform, watch)` `:113`), the probe importing `build` too: `PROBE_BUILD = "import { build } from 'ferrobase:packages'\nexport default function Probe() { return build.app.commit }\n"`) → `manifest["build"] == serde_json::to_value(&identity)` and a chunk holds `A`; a native build (`bundle.js` text) → `code.contains(A)`; a dev web start, then `watch.set_build_identity(other)` and `dev.full_build()` → the home chunk holds `other`'s commit and not `A`.
  - New `tests/output.rs::the_ids_name_the_identity`: the routes fixture (`fixture_app("fixture-routes", …)`, which does not import `ferrobase:packages`) built three times: identity X, identity X at another path, identity Y (other commit) → `build_id` and `client_build_id` equal for X/X, both differ for X/Y; the three trees differ only in `build.json`.
  - `tests/output.rs:258-266`: rename to `the_manifest_has_format_version_5_and_lists_the_server_files_apart`, expect 5, and `manifest.build == BuildIdentity::unknown()`.
  - `tests/output.rs`: `supported: 4` → `supported: 5` (`:480`, `:494`, `:525`); `current: 4` → `current: 5` (`:507`); in `read_manifest_refuses_an_unknown_key_and_an_unknown_format_version` the unknown version 5 → 6 and "supports formatVersion 4" → "supports formatVersion 5" (`:1650-1658`; with format 5 current, a manifest set to 5 is read and the `unwrap_err` panics).
  - `crates/ferrobase/tests/build_command.rs:120-123`: add `"build"` to the compared keys, expect `formatVersion` 5.
  - `crates/ferrobase/tests/static_files.rs:537`: `for value in [5, 1]` → `[6, 1]` (5 is no longer an unknown version).
  - `client/tests/packages.test.ts`: `import type { BuildIdentity } from 'ferrobase:packages'`; a typed literal of the spec shape, and `// @ts-expect-error a field of the identity is read-only` on an assignment to `identity.app.commit`.

- [ ] **Step 2: Run, see them fail.**
  Run: `$BR cargo test -p ferrobase-build --test integration -- packages_module::the_module_text packages_module::each_build_exports_the_identity output::the_ids_name_the_identity output::the_manifest_has_format_version_5`
  Expected: FAIL (text without `export const build`; `manifest["build"]` is `unknown()`, not `identity`; ids equal for X/Y; format 4). Client: `$BR sh -c 'cd client && pnpm install --frozen-lockfile && pnpm exec tsc --noEmit'` — FAIL (`ferrobase:packages` has no exported member `BuildIdentity`).

- [ ] **Step 3: Implement.** The watch methods (as `set_package_imports`). `BuildInputs` gets `build: &'a BuildIdentity`, read once from `options.watch.build_identity()` where `client` is read; the dev engines read `self.watch.build_identity()` beside `client_packages()` at each full build. `RouteState::of` and `NativeEntry::of` get `build: &BuildIdentity` after `client` and pass it to `PackagesModules::of(app, client, build)` → `packages_module(…, build)` (ruling 8; strings through `json()`, integers as decimal). `ManifestParts` gets `build: &'a BuildIdentity`; `write_manifest` stores a clone; `client_hasher` adds `put("build identity")`, `put(&build.to_json())` after the schema version. `FORMAT_VERSION = 5`; the doc comment lists 5: "`build.json` holds the build identity".
  Client: `client/src/build-identity.ts`:
  ```ts
  // The build identity (README "What build.json holds"): `build` of `ferrobase:packages` and of `ferrobase:server`.
  export interface BuildIdentity {
      readonly app: { readonly commit: string | null; readonly builtAt: number | null }
      readonly server: { readonly version: string }
      readonly packages: { readonly [name: string]: { readonly version: string; readonly commit: string | null } }
  }
  ```
  `client/package.json` exports `"./build-identity": { "types": "./src/build-identity.ts" }`; `packages.d.ts` inside the module: `import type { BuildIdentity } from '@ferrobase/client/build-identity'`, `export type { BuildIdentity }`, `export const build: BuildIdentity`.
  README "What `build.json` holds": add `build` first in the field list (and the missing `clientBuildId`, `output.rs:366-369`), `formatVersion` (5), "formats 1 to 4 are refused", and one paragraph: the shape, that `buildId` covers it and `clientBuildId` covers it only through the client bytes. README `:674`: add `build` (and `clientBuildId`) to the fields of `build --json`. README "The module `ferrobase:packages`": the export `build`, its shape, frozen, the same in web, native and dev builds, and that `packages` of `build` has every package of the set.

- [ ] **Step 4: Run, see them pass.** The Step 2 command, then `$BR cargo test -p ferrobase-build --test integration -- output::` (the changed format asserts) and `$BR cargo test -p ferrobase --test integration -- build_command::json_success_has_the_manifest_the_out_path_the_times_and_the_warnings static_files::a_directory_that_does_not_verify_stops_the_start_and_names_the_directory_and_the_reason example_slots::`, then the recorded ids: `$BR cargo test -p ferrobase-build --test integration -- output::the_build_id_of_the_routes_fixture_is_the_recorded_value native_hermes::the_order_change_keeps_the_bundle_id` — these fail because the output changed on purpose (format 5, the hashed identity); review the diff of the output, then `$BR env FERROBASE_BLESS=1 cargo test -p ferrobase-build --test integration -- output::the_build_id_of_the_routes_fixture_is_the_recorded_value` (and `native_hermes::the_order_change_keeps_the_bundle_id` only if it failed for the new export), and run them again: PASS. Client: `$BR sh -c 'cd client && pnpm install --frozen-lockfile && pnpm exec vitest run tests/packages.test.ts && pnpm exec tsc --noEmit'` — PASS.

- [ ] **Step 5: Checks.** `$BR cargo fmt --all --check`; `$BR cargo clippy --workspace --all-targets -- -D warnings` (`BuildManifest` is shared).

- [ ] **Step 6: Commit**

```bash
git add crates/ferrobase-build/src/react_compiler/watch.rs crates/ferrobase-build/src/packages_module.rs crates/ferrobase-build/src/lib.rs crates/ferrobase-build/src/web.rs crates/ferrobase-build/src/dev.rs crates/ferrobase-build/src/native/entry.rs crates/ferrobase-build/src/native/mod.rs crates/ferrobase-build/src/native/dev.rs crates/ferrobase-build/src/output.rs crates/ferrobase-build/tests/packages_module.rs crates/ferrobase-build/tests/output.rs crates/ferrobase-build/tests/fixture-routes-build-id.txt crates/ferrobase/tests/build_command.rs crates/ferrobase/tests/static_files.rs crates/ferrobase/tests/example_slots.rs client/src/build-identity.ts client/package.json client/src/packages.d.ts client/tests/packages.test.ts README.md
git commit -m "build: export the build identity from ferrobase:packages and write it to build.json"
```
(Add `crates/ferrobase-build/tests/fixture-native-bundle-ids.txt` only if it was recorded again.)

---

### Task 3: The server: `build` of `ferrobase:server`

**Files:**
- Modify: `crates/ferrobase-js/src/bundle.rs` (`Bundle` `:39-56`, `empty`/`single` `:58-90`, test literal `:173`), `crates/ferrobase-js/src/resolver.rs:188`, `crates/ferrobase-js/src/engine.rs` (`start_runtime` `:461-480`, its call `:407`), `crates/ferrobase-js/src/runtime.rs` (`set_natives` `:1737-1858`), `crates/ferrobase-js/src/server_module.js` (top `:37-50`, `bind` `:2247-2283`), `crates/ferrobase-js/src/instance.js`
- Modify every other `Bundle { … }` literal: `crates/ferrobase/src/backend.rs:1608`, `crates/ferrobase/src/lib.rs:943`, `crates/ferrobase/tests/common/package_server.rs:82`, and those in `crates/ferrobase-js/tests` and `crates/ferrobase-js/examples` (`grep -rn "Bundle {" crates/ferrobase-js crates/ferrobase`): `build: BuildIdentity::unknown()` (Task 4 gives the binary's two the real value)
- Modify: `client/src/server.d.ts` (import at `:18-21`; the export after `newId` `:1089`), `client/tests/server-types.test.ts` (`checked` `:26`; one refusal row), `client/tests/fixtures/server/packages/notes/server/good.ts`; Create: `client/tests/fixtures/server/packages/notes/server/bad-build.ts`
- Test: `crates/ferrobase-js/tests/load.rs`, `crates/ferrobase-js/tests/packages_load.rs`
- Docs: `README.md:5176-5178` ("The exports of `ferrobase:server`")

**Interfaces:**
- Consumes: Task 1 `BuildIdentity`, `to_json()`; Task 2 `@ferrobase/client/build-identity`.
- Produces: `Bundle::build: BuildIdentity`; `ferrobase:server` export `build`.

- [ ] **Step 1: Write the failing tests.**
  - `tests/load.rs::the_server_module_exports_the_frozen_identity_of_the_bundle`: a bundle `Bundle { build: identity, ..bundle(CODE) }` (identity with `app.commit = Some(A)`, `packages` `notes`), `CODE = "import { build } from 'ferrobase:server'\nglobalThis.b = build\n"`; then
    ```rust
    assert_eq!(serde_json::from_str::<serde_json::Value>(&eval(&rt, "JSON.stringify(globalThis.b)")).unwrap(), serde_json::to_value(&identity).unwrap());
    assert_eq!(eval(&rt, "[Object.isFrozen(b), Object.isFrozen(b.app), Object.isFrozen(b.server), Object.isFrozen(b.packages), Object.isFrozen(b.packages.notes), Object.getPrototypeOf(b.packages) === null].join()"), "true,true,true,true,true,true");
    assert_eq!(eval(&rt, "(() => { 'use strict'; try { b.app.commit = 'x'; return 'changed' } catch { return b.app.commit } })()"), A);
    ```
    (`load.rs` has no `RuntimeThread` helper for a given bundle: `RuntimeThread::start(&bundle, &untimed())`, then `eval`, `:160`.)
  - `tests/packages_load.rs::each_package_sees_the_one_frozen_identity`: a two-package bundle `Bundle { build: identity, ..bundle_of(&["notes", "crm"], &[A1, A2], &[0, 1], &[]) }` (`:37`; `A1` = `"import { build } from 'ferrobase:server'\nglobalThis.a1 = build\n"`, `A2` the same with `a2`): `eval(&rt, "String(globalThis.a1 === globalThis.a2)")` → `"true"`.
  - `tests/load.rs::the_module_exports_exactly_the_names_that_the_declarations_give` stays as is; it fails until both `server.d.ts` and `instance.js` have `build`.
  - `client/tests/fixtures/server/packages/notes/server/bad-build.ts`: `import { build } from 'ferrobase:server'` then `build.app.commit = 'x' // error here`; `good.ts` reads `build.app.commit`, `build.packages['notes']?.version`; `server-types.test.ts`: add `'bad-build.ts'` to `checked`, and the refusal row `['bad-build.ts', 'TS2540', "Cannot assign to 'commit' because it is a read-only property"]`.

- [ ] **Step 2: Run, see them fail.**
  Run: `$BR cargo test -p ferrobase-js --test integration -- load::the_server_module_exports_the_frozen_identity_of_the_bundle load::the_module_exports_exactly_the_names_that_the_declarations_give packages_load::each_package_sees_the_one_frozen_identity` and `$BR sh -c 'cd client && pnpm install --frozen-lockfile && pnpm exec vitest run tests/server-types.test.ts'`
  Expected: FAIL (`build` is undefined; the fixture list lacks `bad-build.ts` in the module; tsc finds no `build` export in `good.ts`).

- [ ] **Step 3: Implement** ruling 10. `start_runtime(&self, build_json: &str)`; `load` passes `&bundle.build.to_json()`; `set_natives` sets the string `buildJson`. In `server_module.js`, add `const ObjectCreate = Object.create` (and any other intrinsic that `freezeBuild` calls, such as `Object.keys`) to the captured intrinsics (`:40-52`; none exists yet), then after them: `const buildIdentity = freezeBuild(JSONParse(native.buildJson))`, where `freezeBuild` copies `packages` into an `ObjectCreate(null)` object, freezes each entry, `app`, `server`, `packages` and the whole; `bind()` adds `build: buildIdentity`; `instance.js` adds `export const build = api.build`. `server.d.ts`: `import type { BuildIdentity } from '@ferrobase/client/build-identity'` and
  ```ts
  /** The identity of the build that holds this code: the same values as `build` of `ferrobase:packages` (README "What build.json holds"). Frozen; it works at load too. */
  export const build: BuildIdentity
  ```
  README "The exports of `ferrobase:server`": `build` is a frozen value (not a function), the same values as the client of the same build; it is readable at load (change the sentence "No other export works at load", `:5178`).

- [ ] **Step 4: Run, see them pass.** The Step 2 commands, then `$BR cargo test -p ferrobase-js --test integration -- load:: packages_load::` — PASS.

- [ ] **Step 5: Checks.** `$BR cargo fmt --all --check`; `$BR cargo clippy --workspace --all-targets -- -D warnings` (`Bundle` is shared); `$BR sh -c 'cd client && pnpm install --frozen-lockfile && pnpm exec tsc --noEmit'`.

- [ ] **Step 6: Commit**

```bash
git add crates/ferrobase-js/src/bundle.rs crates/ferrobase-js/src/resolver.rs crates/ferrobase-js/src/engine.rs crates/ferrobase-js/src/runtime.rs crates/ferrobase-js/src/server_module.js crates/ferrobase-js/src/instance.js crates/ferrobase-js/tests crates/ferrobase-js/examples crates/ferrobase/src/backend.rs crates/ferrobase/src/lib.rs crates/ferrobase/tests/common/package_server.rs client/src/server.d.ts client/tests/server-types.test.ts client/tests/fixtures/server/packages/notes/server/good.ts client/tests/fixtures/server/packages/notes/server/bad-build.ts README.md
git commit -m "js: export the build identity of the bundle from ferrobase:server"
```
(Stage the changed files under `crates/ferrobase-js/tests` and `examples` by name: `git status --short` lists them.)

---

### Task 4: The binary: one identity per load, to the client, the server and `build.json`

**Files:**
- Modify: `crates/ferrobase/src/app.rs` (`App` `:147-161` field `pub(crate) build: ferrobase_data::BuildIdentity` and `pub fn build_identity(&self) -> ferrobase_data::BuildIdentity`; `load_with_files` `:1046-1056`; new `pub(crate) fn build_identity_of(dir: &Path, packages: &[Package]) -> anyhow::Result<ferrobase_data::BuildIdentity>` and `fn identity_env() -> ferrobase_build::IdentityEnv`), `crates/ferrobase/src/types_command.rs:976,1002,1059,1082` (`build: BuildIdentity::unknown()`)
- Modify: `crates/ferrobase/src/backend.rs` (`same_as` `:346-354`; `set_watch_packages` / `watch_packages_at` `:1561-1583`; `bundle_of` `:1595-1608`), `crates/ferrobase/src/lib.rs` (`read_server_bundle` `:902-943`; `NativeBuildInputs` literal `:1673-1684`), `crates/ferrobase/src/ota/at_start.rs` (`NativeBuildInputs` `:202-215`, the watch `:266-272`), `crates/ferrobase/src/operation/live.rs:1330-1343`, `crates/ferrobase/src/dev/session.rs:2741-2760`
- Test: create `crates/ferrobase/tests/build_identity.rs`; add `mod build_identity;` to `crates/ferrobase/tests/main.rs`
- Docs: `README.md:553-555` (the env names and the determinism rule), `README.md:721-…` ("Error codes": a row for `invalid_build_commit`, `invalid_source_date_epoch`)

**Interfaces:**
- Consumes: Task 1 `read_build_identity`, `IdentityPackage`, `CommitSource`, `IdentityEnv`, `BUILD_COMMIT_ENV`, `SOURCE_DATE_EPOCH_ENV`; Task 2 `CompileWatch::{set,with}_build_identity`, `BuildManifest::build`; Task 3 `Bundle::build`.
- Produces: `App::build_identity()`; `NativeBuildInputs::build_identity: &'a ferrobase_data::BuildIdentity`.

- [ ] **Step 1: Write the failing tests** in `crates/ferrobase/tests/build_identity.rs` (helpers from `crate::common`: `example_copy`, `ferrobase`, `serve_command`; copy the raw `request` of `static_files.rs:115-139`; `A` 40 hex):

```rust
#[test] fn build_json_holds_the_env_commit_the_time_and_each_package() {
    // example_copy(); `ferrobase build --app <app> --out <out>` with .env(BUILD_COMMIT_ENV, A).env(SOURCE_DATE_EPOCH_ENV, "1700000000")
    assert_eq!(build["app"], json!({"builtAt": 1_700_000_000_000u64, "commit": A}));
    assert_eq!(build["server"], json!({"version": env!("CARGO_PKG_VERSION")}));
    let keys: BTreeSet<&str> = build["packages"].as_object().unwrap().keys().map(String::as_str).collect();
    assert_eq!(keys, BTreeSet::from(["drive", "notes"]));   // example/packages; example/package.json names no npm or Rust package
    assert_eq!(build["packages"]["notes"], json!({"commit": null, "version": <notes manifest version>}));
}
#[test] fn build_json_reads_the_head_of_the_app_repository() {
    // example_copy() with .git/HEAD "ref: refs/heads/main\n" and .git/refs/heads/main "A\n", no env
    assert_eq!((build["app"]["commit"].as_str(), build["app"]["builtAt"].is_null()), (Some(A), true));
    assert_eq!(build["packages"]["notes"]["commit"].as_str(), Some(A));   // packages/notes is in the same repository
}
#[test] fn a_bad_env_value_stops_the_build_and_is_not_echoed() {
    // .env(BUILD_COMMIT_ENV, "not-a-commit-MARKER") with --json
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(json["error"]["code"], "invalid_build_commit");
    assert!(!stdout.contains("MARKER") && !stderr.contains("MARKER"));
    assert!(!out.exists());
    // the same for SOURCE_DATE_EPOCH "12x-MARKER" → "invalid_source_date_epoch"
}
#[test] fn serve_prebuilt_gives_server_code_the_identity_of_build_json() {
    // example_copy(); packages/notes/server/index.ts =
    //   "import { build, routes } from 'ferrobase:server'\nroutes.get('/build', async () => Response.json(build), { public: true })\n"
    // build with the env of the first test; serve --prebuilt with NO identity env (serve_command clears it)
    assert_eq!(manifest["build"]["app"]["commit"].as_str(), Some(A));   // else both sides are `unknown()` and the next assert passes on the old code
    let reply = request(&server, "GET", "/api/notes/build", &[]);
    assert_eq!(serde_json::from_slice::<Value>(&reply.body).unwrap(), manifest["build"]);
}
```

  `backend.rs` has no test that builds `BackendInputs` (its tests `:1720-…` cover the hub and the mail files), so the one added comparison of `same_as` is checked in review, not by a test.

- [ ] **Step 2: Run, see them fail.**
  Run: `$BR cargo test -p ferrobase --test integration -- build_identity::`
  Expected: FAIL (`build.app.commit` is null in `build.json`, so also the first assert of the serve test; no error for the bad value).

- [ ] **Step 3: Implement.** `identity_env()` reads `std::env::var_os` of the two names only. `build_identity_of` maps each `Package` to `IdentityPackage { name, version: manifest.version, commit }` with `Local { dir }` → `Repository(dir)`, `Npm { dir, .. }` → `PackageJson(dir)`, `Rust(_)` → `None`, and calls `read_build_identity(dir, &list, &identity_env(), env!("CARGO_PKG_VERSION"))?` (the `BuildError` stays in the chain, so `build_command::failure_of` (`build_command.rs:671-676`) reports its code). `load_with_files` sets `build`. `set_watch_packages` adds `watch.set_build_identity(app.build_identity())`; `watch_packages_at` computes `build_identity_of(dir, &packages)?` and sets it. The dev session (`session.rs:2741-2760`): when `new.app.build_identity() != self.watch.build_identity()`, set it and `self.client_moved = true`. `NativeBuildInputs` gets `build_identity`; `at_start.rs` adds `.with_build_identity(inputs.build_identity.clone())`; the two literals pass `&app.build_identity()`. `bundle_of` sets `build: app.build_identity()`; `read_server_bundle` sets `build: manifest.build.clone()`; `same_as` adds `&& self.bundle.build == other.bundle.build`.
  README "What `build.json` holds": the env names, ruling 4's rules, the `.git` rules in short (ruling 5: what it reads, what gives `null`), the package commit rules (ruling 6), that `serve --prebuilt` gives server code the values of `build.json`, and the determinism rule: "The build reads no clock. To get `builtAt`, set `SOURCE_DATE_EPOCH` in CI, for example `SOURCE_DATE_EPOCH=$(git log -1 --format=%ct)`. A new commit gives a new `buildId`." README "Error codes" (`:721-…`): one row for `invalid_build_commit` and `invalid_source_date_epoch` (every command that loads the app stops; the message names the variable and the rule, not the value).

- [ ] **Step 4: Run, see them pass.** The Step 2 command — PASS. Then `$BR cargo test -p ferrobase --test integration -- build_command:: static_files::` and `$BR cargo test -p ferrobase --lib types_command::` — PASS.

- [ ] **Step 5: Checks.** `$BR cargo fmt --all --check`; `$BR cargo clippy --workspace --all-targets -- -D warnings`.

- [ ] **Step 6: Commit**

```bash
git add crates/ferrobase/src/app.rs crates/ferrobase/src/types_command.rs crates/ferrobase/src/backend.rs crates/ferrobase/src/lib.rs crates/ferrobase/src/ota/at_start.rs crates/ferrobase/src/operation/live.rs crates/ferrobase/src/dev/session.rs crates/ferrobase/tests/build_identity.rs crates/ferrobase/tests/main.rs README.md
git commit -m "serve: one build identity per load for the client, the server and build.json"
```
