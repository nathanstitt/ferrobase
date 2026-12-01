# Build pipeline 5a: production web build: implementation plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** `ferrobase build` writes a production web build of an app with every One file route as its own chunk, hashed assets, CSS, Tailwind with uniwind, env values, tsconfig paths, source maps and a manifest; `ferrobase serve --prebuilt` serves it.

**Architecture:** `crates/ferrobase-build` keeps Rolldown in-process. The web build becomes a pipeline of small Rolldown plugins (routes, resolve, env, css, assets) plus a writer that produces a deterministic output directory and `build.json`. The uniwind build code runs in QuickJS. The binary gains `--prebuilt` and correct HTTP headers. A generated fixture app proves scale and gives numbers.

**Tech stack:** Rust 1.100.1 (edition 2024), rolldown =1.3.2 and rolldown_error =1.3.2, Lightning CSS, the `tailwind` crate 0.6, rquickjs =0.15.0, sha2; One 2.24, React 19.3, react-native-web; Playwright; pnpm 12.

**Spec:** `docs/specs/2026-12-01-build-5a-web-build-design.md` (binding). Parent: `docs/specs/2026-11-30-ferrobase-design.md` section 8. Spike notes: `spike/answers/` (Q1 web, Q5 uniwind, Q7 dev engine).

## Global constraints

- Work in the worktree `/Users/nas/code/ferrobase-5a`, branch `build-5a`. Do not edit `crates/ferrobase-data`, `crates/ferrobase-sync`, `crates/ferrobase-migrate`, `client/src/collection.ts`, `client/src/connection.ts`, `client/src/schema.ts`. Another branch changes them.
- No Node, Bun or Deno at build or run time of Ferrobase. A build never executes code from `node_modules` on the host: no plugin, no config file. JavaScript runs only in QuickJS with time and memory limits. Node is a test tool and a tool for regenerating expected files. pnpm only. No Docker.
- Every task ends with: `cargo fmt --all --check`; `CARGO_BUILD_WARNINGS=deny cargo clippy --workspace --all-targets`; `cargo test --workspace`; and, when the task changes build output or serving: `cargo build --release -p ferrobase`, the client's `pnpm exec vitest run`, and `pnpm exec playwright test` in `e2e/`.
- Test-first: write the test, see it fail for the expected reason, then write the code. Record the failing output in the task report.
- A failing check is fixed at its cause. Never re-run to get a pass, raise a timeout, add a retry or a sleep, skip a test, or add `#[allow]`.
- Library crates return `thiserror` enums (`#[non_exhaustive]`, sources kept); `anyhow` only in the binary crate. Every public item has a doc comment. No `unsafe`.
- Output is deterministic: the same inputs give the same bytes and names. No timestamp, no absolute path of the build machine, no map iteration order in any output file.
- Errors name a file relative to the app, with line and column when known, once. Warnings go to stderr. Stdout of `build` holds only its result.
- `tracing` spans for each build step, with durations and counts; never file contents or env values.
- The pinned `rolldown` version does not change in this plan.
- Commits: one or more for each task, conventional prefix, explicit paths, no mention of AI or Claude.
- Documentation and messages: short plain sentences, active voice, present tense.

## Review focus

1. A secret reaches a client file: an env value without the public prefix, a value from `.env.local`, a server-only module (a package's `server.ts` or `schema.ts` rules) pulled into a web chunk, an absolute path of the build machine.
2. Two builds of the same inputs differ in any byte or file name.
3. A route kind that One supports resolves to the wrong file or the wrong chunk, or a direct URL load of a nested dynamic route fails while client-side navigation works.
4. A failed build damages the last good output directory, or `serve --prebuilt` serves a directory that is incomplete or was changed after the build.
5. Path traversal or a wrong content type in static serving; an `index.html` fallback that hides a missing asset.

---

### Task 1: Three facts before the pipeline

**Files:**
- Create: `crates/ferrobase-build/tests/facts.rs`, `crates/ferrobase-build/tests/fixture-routes/` (a small app), `docs/specs/2026-12-01-build-5a-web-build-design.md` section 11 (record results)

**Interfaces:**
- Produces: three recorded facts that Tasks 2, 6 and 9 read.

- [ ] **Step 1: Fact A, One's router and lazy routes.** Read One 2.24's router entry in `example/node_modules/one` (how the client gets its route table: the shape that `createApp`/the router expects, and what the thin slice's `OneEntryPlugin` generates today). Build a 3-route fixture where each route is a dynamic `import()`. Prove in a browser (Playwright, in `e2e/`) that: the entry chunk does not contain a route's code; opening a route fetches its chunk; a direct URL load of a nested dynamic route works. Record the exact route-table shape that works.
- [ ] **Step 2: Fact B, the cache seam.** Read the `rolldown` =1.3.2 crate's public API and plugin hooks. Record: can a plugin's `transform` (or `load`) hook return a cached result and skip Oxc's work for a module; is there an option for a persistent or in-memory cache between two `Bundler` runs; what does a second build of an unchanged 300-module app cost with and without each. Measure with a generated 300-module input. Record the numbers and the recommended seam, or "no seam".
- [ ] **Step 3: Fact C, uniwind themes on web.** With the pinned uniwind version of the spike (`spike/answers/` Q5 has the adapter): prove or refute that uniwind's build code, run in QuickJS, produces the theme CSS (two themes and dark mode) for a fixture; compare with the CSS of uniwind's own Vite plugin (generate the expected file once with Node; check it in). Record what the adapter must supply.
- [ ] **Step 4:** Write each result into spec section 11 as "Proved: ..." or "Refuted: ...", with its consequence for Tasks 2, 6 and 9. Commit: `test(build): facts for lazy routes, the cache seam and uniwind themes`.

---

### Task 2: File routes and one chunk for each route

**Files:**
- Create: `crates/ferrobase-build/src/routes.rs`, `crates/ferrobase-build/tests/routes.rs`
- Modify: `crates/ferrobase-build/src/web.rs` (the entry plugin uses the route table), `lib.rs`

**Interfaces:**
- Consumes: Fact A.
- Produces:

```rust
pub struct Route { pub pattern: String, pub file: PathBuf, pub kind: RouteKind, pub layouts: Vec<PathBuf> }
pub enum RouteKind { Page, Layout, NotFound }
pub fn scan_routes(app: &Path) -> Result<Vec<Route>, BuildError>;   // sorted; deterministic
pub fn route_table_module(routes: &[Route]) -> String;              // the virtual module the router imports
```

- [ ] **Step 1: Scanner tests.** A table of directory trees and the expected patterns: `index.tsx` → `/`; `notes/index.tsx` → `/notes`; `notes/[id].tsx` → `/notes/[id]`; `files/[...rest].tsx`; `_layout.tsx` at two levels (each page lists its layouts, outermost first); route groups `(tabs)/home.tsx` → `/home`; `+not-found.tsx`; `+api.ts` ignored with a warning in the result; platform files (`index.web.tsx` wins over `index.tsx` on web; `index.native.tsx` is not a web route); a file that is not a route (`_helpers.ts`, `Component.test.tsx`: state the rule from One and test it). Errors that name both files: two files for one pattern; a dynamic segment conflict (`[id].tsx` and `[slug].tsx` in one directory). Order is stable across runs and platforms (sort by pattern bytes).
- [ ] **Step 2: Table tests.** `route_table_module` emits one dynamic `import()` for each page and layout in the shape of Fact A; the text is the same for the same routes; paths in it are relative to the app with forward slashes.
- [ ] **Step 3:** Implement. Rolldown options: code splitting on; chunk names `route-<sanitized pattern>-[hash]`, `entry-[hash]`, `chunk-[hash]`.
- [ ] **Step 4: Bundle tests** (`tests/build.rs` style, on the fixture of Task 1 extended to every route kind): the entry chunk does not contain a marker string of each page; each page's marker is in exactly one chunk; a component shared by two routes is in a shared chunk, not duplicated. Review focus 1: a package's `server.ts` and the rule functions of `schema.ts` are not in any web chunk when a route imports the package's schema for types or collection handles (state what of `schema.ts` legitimately ships: the collection handles; test the marker of a rule's literal).
- [ ] **Step 5:** All checks, including the example's e2e. Commit: `feat(build): One file routes with a chunk for each route`.

---

### Task 3: Resolver: platform files, conditions, tsconfig paths

**Files:**
- Create: `crates/ferrobase-build/src/resolve.rs`, `tests/resolve.rs`
- Modify: `web.rs`

- [ ] **Step 1: Tests.** `./Button` resolves `Button.web.tsx` before `Button.tsx`, never `.native`/`.ios`/`.android`; package `exports` with the conditions `browser`, `import`, `default` in that order of preference (state the list and test a package with each); `compilerOptions.baseUrl` and `paths` (`~/*`, an exact alias, several targets in order, `extends` of another tsconfig in the app); a path alias that points outside the app is an error; a missing `tsconfig.json` is fine; JSON with comments parses. An unresolved alias names the importer and the alias.
- [ ] **Step 2:** Implement with Rolldown's resolve options where they exist and a plugin only for what they lack. All checks. Commit: `feat(build): platform files, export conditions and tsconfig paths`.

---

### Task 4: Env values

**Files:**
- Create: `crates/ferrobase-build/src/env.rs`, `tests/env.rs`
- Modify: `web.rs`

- [ ] **Step 1: Tests.** Precedence: process environment over `.env.production` over `.env`; `.env.local` and `.env.development` are never read in a production build; only `FERROBASE_PUBLIC_*` names are defined; both `process.env.X` and `import.meta.env.X` forms; `NODE_ENV` and `MODE` are `production`; a non-public `process.env.SECRET` in app code compiles to `undefined` and gives one warning with the file; `process.env` as a whole object in app code is an error (it cannot be defined safely); a `.env` parse covers quotes, `export`, comments and empty values; a value with `</script>` or a quote is embedded safely. Review focus 1: after a build with `SECRET=abc123xyz` in `.env` and in the process environment, no file of the output contains `abc123xyz`.
- [ ] **Step 2:** Implement (Rolldown `define` plus a transform check for the non-public and whole-object cases). All checks. Commit: `feat(build): public env values in the web bundle`.

---

### Task 5: Plain CSS, assets and `public/`

**Files:**
- Create: `crates/ferrobase-build/src/css.rs`, `assets.rs` (move the thin slice's asset code), `tests/css.rs`, `tests/assets.rs`
- Modify: `web.rs`, root `Cargo.toml` (`lightningcss`)

- [ ] **Step 1: Tests.** A `.css` import from a route and from `_layout`: bundled, minified, one or more hashed files listed in the build result in a stable order; `@import` of a relative file and of a package file; `url(./a.png)` hashed and rewritten; a missing `url()` target is an error with file and line; a CSS syntax error names file and line. Images and fonts imported from code: hashed name, the import gives `/assets/<name>`; the same file imported twice is copied once; `public/` files are copied as they are and a `public/assets/...` or `public/index.html` or `public/build.json` collision is an error.
- [ ] **Step 2:** Implement. All checks. Commit: `feat(build): plain CSS with Lightning CSS, hashed assets and the public directory`.

---

### Task 6: Tailwind and the uniwind adapter on web

**Files:**
- Create: `crates/ferrobase-build/src/tailwind.rs`, `uniwind.rs`, `tests/tailwind.rs`, `tests/fixture-uniwind/`, `tools/regenerate-uniwind-expected.mjs`
- Modify: `web.rs`, `crates/ferrobase-js` (a pure evaluation entry for build code, if the existing one does not fit), root `Cargo.toml` (`tailwind`)

**Interfaces:**
- Consumes: Fact C; the spike's adapter (`spike/crates/spike-build`, `spike/answers/` Q5).

- [ ] **Step 1: Tests.** The class scan finds classes in `.tsx` of `app/` and `packages/` (and not in `node_modules`, except packages listed in the app's Tailwind sources); the compiled CSS for a fixed class list equals a checked-in expected file; uniwind's resolver rule applies on web as uniwind's Vite plugin does; two themes and dark mode produce the CSS variables and selectors of the expected file (generated by `tools/regenerate-uniwind-expected.mjs` with uniwind's own Vite plugin; the tool is run by a developer, never by the build or CI's build step); a uniwind or Tailwind version other than the pinned ones is a build error that names both versions; the QuickJS run has the time and memory limits and no I/O other than the file reads that Rust grants inside the app directory.
- [ ] **Step 2:** Implement. An app without Tailwind (the example) builds with no Tailwind work and no warning.
- [ ] **Step 3:** All checks. Commit: `feat(build): Tailwind v4 and the uniwind adapter for web`.

---

### Task 7: Output writer, `build.json`, determinism and source maps

**Files:**
- Create: `crates/ferrobase-build/src/output.rs`, `tests/output.rs`
- Modify: `web.rs`, `lib.rs`, `error.rs`

**Interfaces:**
- Produces:

```rust
pub struct BuildOptions { pub minify: bool, pub source_maps: SourceMaps, pub cache: Option<PathBuf>, pub time_limit: Duration }
pub enum SourceMaps { None, Directory(PathBuf), Served }
pub async fn build_web(app: &Path, out: &Path, options: &BuildOptions) -> Result<BuildManifest, BuildError>;
pub struct BuildManifest { pub format_version: u32, pub build_id: String, pub entry: String, pub styles: Vec<String>, pub routes: BTreeMap<String, String>, pub files: BTreeMap<String, FileEntry> }
pub fn read_manifest(dir: &Path) -> Result<BuildManifest, ManifestError>;      // parses and verifies sizes and hashes
```

- [ ] **Step 1: Tests.** `build.json` has the fields of spec section 4 and lists every file of the output with size and SHA-256; `index.html` references the entry and the styles; review focus 2: two builds of one fixture into two directories, on a COPY of the app at another absolute path, give byte-identical trees (compare every file); no output file contains either absolute path; `buildId` changes when a source file, the lock file or an option changes and not otherwise. Review focus 4: a build that fails at the last step leaves the previous output directory byte-identical; a build writes to a temporary sibling directory and moves it into place; a leftover temporary directory from a killed build is removed by the next build. Source maps: `Directory` writes maps there and the `.js`/`.css` files have no `sourceMappingURL`; `None` writes none; `Served` writes maps beside the files with the comment; a map's `sources` are app-relative paths.
- [ ] **Step 2:** Implement; `read_manifest` verifies every file's size and hash and refuses an unknown `formatVersion`, a missing file, an extra file under `assets/`.
- [ ] **Step 3:** All checks. Commit: `feat(build): a deterministic output directory with a manifest and source maps`.

---

### Task 8: `serve --prebuilt` and static serving

**Files:**
- Modify: `crates/ferrobase/src/http.rs`, `lib.rs`, `main.rs`; `crates/ferrobase/tests/serve.rs` (or a new `tests/static.rs`)

- [ ] **Step 1: Tests (run the binary).** `serve --prebuilt <dir>` starts with no web build (a broken `app/index.tsx` does not matter; assert by a start that succeeds) and refuses, with a message that names the directory and the reason: no `build.json`; an unknown format version; a file whose hash differs; a missing file. Headers: `/assets/*` has the immutable cache header; `index.html` has `no-cache` and an `ETag`, and `If-None-Match` gives 304; `nosniff` on every response; content types for `.js`, `.css`, `.map`, `.json`, `.wasm`, `.png`, `.svg`, `.woff2`, `.ico`. Review focus 5: an unknown path gives `index.html`; an unknown path under `/assets/` gives 404; `/assets/..%2f..%2fbuild.json`, `//etc/passwd`, an encoded NUL and a path with a backslash are 404 or 400 and never read outside the directory; `build.json` and `maps/` are not served; `/ws` still upgrades. A `HEAD` request and a `Range` request behave (state what is supported).
- [ ] **Step 2:** Implement. Without `--prebuilt`, `serve` builds at start into `<data>/web` with `SourceMaps::Served`, as before, and serves through the same code.
- [ ] **Step 3:** All checks, including the example's e2e on both paths. Commit: `feat: serve a prebuilt web build, with cache headers and a strict static file server`.

---

### Task 9: Module cache

**Files:**
- Create: `crates/ferrobase-build/src/cache.rs`, `tests/cache.rs`
- Modify: `web.rs`

**Interfaces:**
- Consumes: Fact B. If Fact B is "no seam", this task is only: delete the cache option from `BuildOptions`, state in the spec that the cache moves to part 5d, and record the measured build times. Then skip the steps below.

- [ ] **Step 1: Tests.** A second build with no change gives the same output bytes and reads every module from the cache (a counter); a change to one module transforms that module again and no other (state the rule for a module whose imports changed); a cache made by another build-pipeline version or other options is not used; a corrupted entry is ignored and rewritten; two builds at the same time on one cache directory both succeed with correct output; the size limit removes least-recently-used entries; the cache holds no absolute path and no env value.
- [ ] **Step 2:** Implement at the seam of Fact B. Measure cold and warm on the 300-module input and record the numbers in the report.
- [ ] **Step 3:** All checks. Commit: `feat(build): a module cache for the web build`.

---

### Task 10: The `build` command, limits and errors

**Files:**
- Modify: `crates/ferrobase/src/main.rs`, `lib.rs`; `crates/ferrobase/tests/` (build command tests)

- [ ] **Step 1: Tests (run the binary).** `ferrobase build --app <a> --out <o> [--source-maps <dir>] [--cache <dir>] [--no-minify] [--max-memory <MB>] [--time-limit <s>] [--json]`: exit 0 with the output path on stdout; `--json` prints the manifest plus `durationMs` and `peakMemoryBytes`; exit 1 with one error that names file, line and column for: a syntax error, an unresolved import, a missing export in app code, a CSS error, a route conflict; warnings on stderr; a `vite.config.ts` gives one note; the time limit stops an endless build step with the step named (make one with a test-only hook or a pathological input); `--max-memory` stops a build above the limit with a clear error (state how memory is measured on Linux and macOS, and what "not supported on this platform" does). `build` also validates the server bundle and the schemas, as it does today.
- [ ] **Step 2:** Implement. All checks. Commit: `feat: the build command with a manifest, limits and JSON output`.

---

### Task 11: Proof fixture, browser tests, CI numbers and documents

**Files:**
- Create: `crates/ferrobase-build/tests/support/generate_app.rs` (the generator), `e2e/routes.spec.ts`, `e2e/fixture-routes/` or a generated directory, `.github/workflows/ci.yml` (a `web-build-numbers` step)
- Modify: `README.md`; `docs/specs/2026-11-30-ferrobase-design.md` (section 8 and section 12: the five parts of sub-project 5; 5a built); the 5a spec (`Status: built`, "Changes made during the build")

- [ ] **Step 1: Generator tests.** The generator writes a deterministic app with N routes (nested layouts, groups, dynamic segments), 20 shared components, Tailwind classes, images and one package; the same seed gives the same bytes.
- [ ] **Step 2: Browser tests** on a 12-route generated fixture served with `--prebuilt`: each bullet of spec section 9: every route kind by direct URL and by client-side navigation; a route's chunk is requested only when the route opens (assert on the network log); the 404 route; an image and a font load; Tailwind classes, a theme and dark mode apply (computed styles); `FERROBASE_PUBLIC_` values are in the page; no console error.
- [ ] **Step 3: Numbers.** A test (ignored by default, run by a CI step with `--ignored`) builds the 300-route fixture and prints cold time, warm time, peak memory, chunk count, total size and entry size. The CI step runs on the three targets and fails only on an error. Put the numbers of one run and the minimum server size into the README.
- [ ] **Step 4: Documents.** As listed in Files; README sections "Build for production" and "Serve a prebuilt build".
- [ ] **Step 5:** All checks; e2e three times in a row. Push the branch; read CI on the three targets. Commit: `test(build): a generated proof app, route tests in a browser and build numbers in CI`.
