# Part 5b: Native Bundles Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** `ferrobase build-native` makes an iOS or Android React Native bundle of an app, as Hermes bytecode 99, with no Node in the build path, and a local runner proves the bundle in a release binary on the simulator and the emulator.

**Architecture:** A new module `native` in `crates/ferrobase-build` does a second Rolldown build (one IIFE chunk, Metro's resolve rules, One's native entry and prelude). SWC crates do the React Native transforms in the `transform` hook and lower block scoping in `render_chunk`. The `ferrobase` binary embeds one Hermes compiler and gives its path to the build crate. uniwind's native style module comes from uniwind's own build code in the part 5a QuickJS sandbox. The proved code of the spike (`spike/crates/spike-build`, `spike/crates/fingerprint`) is the source of each port; the spike stays unchanged.

**Tech Stack:** Rust 1.100.1, rolldown =1.3.2, SWC (the versions of `swc_react_native_worklets` 0.4.1), `swc_react_native_codegen` =0.4.1, lightningcss =1.0.0-alpha.72, rquickjs =0.15.0, tailwind =0.6.1, Hermes `hermes-v260318099.0.4` (bytecode 99), Maestro 2.6.1, pnpm.

**Spec:** `docs/specs/2026-11-30-ferrobase-design.md` section 8 and section 11 ("Native e2e"); `spike/answers2/SUMMARY.md` and `spike/answers2/Q0` to `Q6`; `spike/answers/Q2-native-bundle.md`, `Q3-hermes.md`; `docs/specs/2026-12-01-build-5a-web-build-design.md` (the rules of the web build that stay true for native: the read rule, the safe write, no absolute path in an id).

## Global Constraints

- Every Cargo command: `CARGO_HOME=$HOME/code/vendor/cargo cargo …`, run in `/Users/nas/code/ferrobase-5b`.
- pnpm only. Never Bun. No Docker. No Node, Bun or Deno in the build path: Node is only a developer tool that writes expected files (`tools/*.mjs`).
- All SWC crates use the versions that `swc_react_native_worklets` 0.4.1 uses: `swc_common` 26, `swc_ecma_ast` 29, `swc_ecma_parser` 45.1.6 (feature `flow`), `swc_ecma_codegen` 32, `swc_ecma_visit` 29, `swc_ecma_transforms_base` 49 (feature `inline-helpers`), `swc_ecma_transforms_typescript` 55, `swc_ecma_transforms_compat` 57. Pin each with `=` to the version in `spike/Cargo.lock`.
- Workspace lints stay: `unsafe_code = "forbid"`, `missing_docs`, pedantic clippy. `cargo fmt --all --check` and `cargo clippy --workspace --all-targets` with `CARGO_BUILD_WARNINGS=deny` must pass.
- Each new `BuildError` variant gets a code in `BuildError::code` (no catch-all arm).
- The build writes nothing into `node_modules` and nothing outside its output directory and its temporary directory.
- No absolute path, time or machine name in a bundle or in an id. The Hermes compiler gets a bare file name with the input's directory as its working directory.
- Tests: no upper bound on elapsed time as an assertion; no poll with a deadline; a check that passes because a step did not run is a failed check (assert that the step ran).
- A missing tool (the Hermes compiler, `node_modules`) makes a test fail with a message that names the command to run. It does not skip.
- Commits: no mention of an AI tool. Small commits, one for each task step group.
- Do not edit `spike/`. Do not edit `/Users/nas/code/ferrobase` or `/Users/nas/code/tinycld`.

## Decisions of this plan

1. **Command:** `ferrobase build-native --app <dir> --platform <ios|android> --out <dir> [--no-minify] [--plain-js] [--fingerprint <text>] [--json]`. `ferrobase build` (server and web) does not change.
2. **Output directory:** `bundle.hbc` (or `bundle.js` with `--plain-js`), `assets/…` (iOS: `assets/<path in the app>`; Android: `drawable-mdpi/<id>.<ext>`, as One.Updates expects), and `native.json`. The safe write of part 5a (`Destination`) is used.
3. **Bundle id:** SHA-256 over the pipeline version, the crate version, the platform, minify, the Hermes tag (or `plain-js`), the fingerprint text (when given), and the path and SHA-256 of each asset and of the **plain JS** of the bundle. The bytecode is not an input, so the id does not depend on the host's compiler binary. First 20 hex characters.
4. **Hermes compiler:** `tools/build-hermesc.sh` builds it into `target/hermesc/hermesc`. `crates/ferrobase/build.rs` embeds that file (or the file that `FERROBASE_HERMESC` names). A binary with no embedded compiler refuses `build-native` without `--plain-js` and names the script. The build crate takes the compiler as a path.
5. **Missing exports:** as in part 5a. The first build has no shim; a second build with the shim runs only when every error is a `MISSING_EXPORT` of a dependency.
6. **Fingerprint:** one for each platform. Extra native config files come from the app's `package.json`: `"ferrobase": { "nativeFiles": { "ios": ["…"], "android": ["…"] } }` (paths in the app).
7. **Native e2e is a local command**, `e2e-native/run.sh <ios|android>`. It is not a CI job in this part: a native binary build takes about 25 minutes and 18 GB.
8. **Not in this plan:** React Compiler (design step 4; part 5a does not have it either), One's `one:ios-sdk` resolver, source maps of native bundles, native dev mode and uniwind's dev mode (part 5e), the Android network config by build type (the decision waits for a real Android phone), serving bundles and the `check()` patch (part 5c).

## Review Focus

1. A package with a `.js` file that has Flow types but no `@flow` comment and is not in `react-native`: the build must fail with the file's name, not write a broken bundle.
   Note: reversed 2026-12-22 by nb-g38. Metro's Babel strips Flow from every file with no pragma, so such a file now builds (when a Flow parse finds Flow types in it). Only a file that is neither JavaScript nor Flow fails with its name; type arguments of a call in such a file are an error with the file's name.
2. An app with no codegen component, no Reanimated and no uniwind: each transform must do nothing, and the build must pass.
3. An image that is not a PNG (JPEG, WebP): the asset module must carry its real size, or the build must say that it cannot read the size. A size of 0×0 is a layout defect in the app.
4. A cancelled build and a failed Hermes step: the output directory of the last good build must stay complete.
5. Two apps with the same source in different directories: equal bundle bytes and an equal id.

Each line has a test in the task that owns the code (Tasks 1, 2, 5, 6, 5).

---

## Stage A: the bundle

### Task 1: The native target, the Flow strip and block scoping

**Files:**
- Modify: `Cargo.toml` (workspace deps: the SWC crates of Global Constraints), `crates/ferrobase-build/Cargo.toml`
- Create: `crates/ferrobase-build/src/native/mod.rs`, `native/entry.rs`, `native/prelude.js`, `native/resolve.rs`, `native/swc.rs`
- Modify: `crates/ferrobase-build/src/lib.rs`, `error.rs`, `env.rs`, `routes.rs`
- Test: `crates/ferrobase-build/tests/native.rs`, `tests/native_swc.rs`

**Port from:** `spike/crates/spike-build/src/native.rs` (options 270-337, entry 188-208, `route_files` 41-53, `needs_flow_strip` 108-112, `render_chunk` 257-263), `native_prelude.js` (copy; keep the MIT notice of vxrn), `swcx.rs` (`run` 8-39, `strip_flow` 42-50, `lower_block_scoping` 54).

**Interfaces (Produces):**
```rust
// native/mod.rs
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Platform { Ios, Android }
impl Platform { pub fn as_str(self) -> &'static str }   // "ios" | "android"
impl std::str::FromStr for Platform                      // Err: String that lists the two names

#[derive(Debug, Clone)]
pub struct NativeOptions {
    pub platform: Platform,
    pub minify: bool,
    pub env: BuildEnv,
    pub cancel: Cancel,
}
pub(crate) struct NativeBundle { pub code: String, pub warnings: Vec<Diagnostic>, pub assets: Vec<NativeAsset> }
pub(crate) async fn bundle_native(app: &Path, options: &NativeOptions) -> Result<NativeBundle, BuildError>;

// native/swc.rs
pub(crate) fn strip_flow(id: &str, code: &str) -> Result<String, BuildError>;
pub(crate) fn lower_block_scoping(code: &str, minify: bool) -> Result<String, BuildError>;
pub(crate) fn needs_flow_strip(id: &str, code: &str) -> bool;

// error.rs
BuildError::NativeTransform { step: &'static str, file: String, reason: String }  // code "native_transform"
```
`NativeAsset` is an empty placeholder struct in this task; Task 5 fills it.

**Rules:**
- Rolldown: input `virtual:one-entry-native`, `Platform::Neutral`, `OutputFormat::Iife`, no code splitting, `.js` as JSX, JSX automatic, target `es2020`, the prelude as `intro` with `__PLATFORM__` replaced, `keep_names: !minify`. `bundler.generate()`: this task writes no file.
  - Later (G39): target `es2020` keeps async generators, and Hermes refuses them. Thus `render_chunk` also lowers all async functions and async generators on the chunk, as Metro's preset does.
- Resolve: extensions for prefix in `[".<platform>", ".native", ""]` × `[.tsx, .ts, .jsx, .js]`, then `.mjs`, `.cjs`, `.json`; conditions `["react-native", "require"]`; main fields `["react-native", "browser", "main", "module"]`; alias fields `[["react-native"], ["browser"]]`, and the absorbed alias (G42).
- Defines: the list of `spike native.rs` 285-301, with `ONE_APP_NAME` from the same source as the web build (`env::client_defines`), and the app's `FERROBASE_PUBLIC_` values. Refactor `env.rs` so that the platform is a parameter; the web values do not change.
- Entry: routes from `routes::scan_routes` with a platform parameter. For native, a file with a `.web` suffix is not a route, and `.native`, `.ios` or `.android` (the platform's own) wins over the plain file. `+api` files are not routes.
- The plugin keeps the part 5a guards: the read rule (`sources::check_script`), the `ferrobase:server` refusal, the server-file refusal.
- The Flow strip runs on `.js`/`.jsx` in `/node_modules/react-native/` and `/node_modules/@react-native/`, and on a file that contains `@flow`.
- Block scoping is lowered on the final chunk in `render_chunk`, always.
- An SWC parse error is a `BuildError::NativeTransform` with the step (`flow-strip`, `block-scoping`) and the file as the app shows it (`sources::display`). SWC must not print to stderr.

- [ ] **Step 1: Write the failing tests**

`tests/native_swc.rs` (no `node_modules`):
- `flow_strip_removes_types_and_keeps_commonjs`: input `// @flow\nconst a: number = 1; module.exports = (a as any);` → output has no `: number`, no ` as `, and no `export {}`.
- `flow_strip_reads_match_and_component_syntax`: a `component Foo(x: number) { return x }` source parses.
- `flow_strip_error_names_the_file`: input `const = ;` → `BuildError::NativeTransform { step: "flow-strip", .. }` whose `file` is the id given.
- `block_scoping_gives_each_loop_turn_its_own_binding`: input `var f=[];for(let i=0;i<2;i++){f.push(()=>i)}` → output has no `let`, and evaluated in `rquickjs` (dev-dependency) `f.map(g=>g()).join()` is `"0,1"`.

`tests/native.rs` (app = `tests/support/generate_app.rs` `Spec { routes: 3, seed: 1 }` with `link_node_modules`, as `tests/proof.rs` does):
- `native_bundle_builds_for_each_platform`: `bundle_native` is not public, so the test calls the public `build_native` of Task 5… **in this task** the test calls a `#[doc(hidden)] pub async fn bundle_native_for_tests(app, &NativeOptions) -> Result<String, BuildError>` in `lib.rs`. Assert for iOS and Android: the code starts with the prelude's first line; it contains `ONE_PLATFORM` set to the platform; it contains the marker text of `app/platform.native.tsx` and not the marker of `platform.web.tsx` or `platform.tsx`.
- `native_bundle_has_no_block_scoped_loop`: the regex `for\s*\(\s*(let|const)\b` has no match in the code (minify off).
- `native_bundle_is_the_same_twice_and_in_another_directory`: two apps with the same `Spec` in two temporary directories → equal code (Review Focus 5).
- `flow_file_outside_react_native_without_flow_comment_fails_with_its_name`: a package `node_modules/typed/index.js` with `export const a: number = 1` → the error text contains `node_modules/typed/index.js` (Review Focus 1).
- `web_only_condition_is_not_used`: a package with `exports: { "browser": "./web.js", "react-native": "./native.js", "default": "./web.js" }` → the bundle has the marker of `native.js`.

- [ ] **Step 2: Run the tests; they must fail**

Run: `CARGO_HOME=$HOME/code/vendor/cargo cargo test -p ferrobase-build --test native_swc --test native`
Expected: compile error (`native` module and `bundle_native_for_tests` do not exist).

- [ ] **Step 3: Implement**, in this order: deps; `swc.rs`; `resolve.rs`; `entry.rs` and `prelude.js`; `env.rs` and `routes.rs` platform parameter; `mod.rs`.

- [ ] **Step 4: Run the tests of the crate**

Run: `CARGO_HOME=$HOME/code/vendor/cargo cargo test -p ferrobase-build`
Expected: all pass, also every part 5a test (the web output must not change: `tests/proof.rs` and `tests/tailwind.rs` compare bytes).

- [ ] **Step 5: fmt, clippy, commit**

```bash
CARGO_HOME=$HOME/code/vendor/cargo cargo fmt --all --check
CARGO_BUILD_WARNINGS=deny CARGO_HOME=$HOME/code/vendor/cargo cargo clippy --workspace --all-targets
git add -A && git commit -m "build: native target with Metro's resolve rules, the Flow strip and block scoping"
```

### Task 2: Worklets

**Files:**
- Modify: `Cargo.toml`, `crates/ferrobase-build/Cargo.toml` (`swc_react_native_worklets = "=0.4.1"`), `native/swc.rs`, `native/mod.rs`
- Test: `tests/native_swc.rs`, `tests/native.rs`

**Port from:** `swcx.rs` 61-85, `native.rs` `needs_worklets` 115-119 and the version read 338-344.

**Interfaces:**
- Consumes: `swc.rs` runner of Task 1.
- Produces: `pub(crate) fn worklets(id: &str, code: &str, plugin_version: &str) -> Result<String, BuildError>`; `pub(crate) fn needs_worklets(id: &str, code: &str) -> bool`.

**Rules:**
- The plugin version is the `version` of `node_modules/react-native-worklets/package.json`, read with `serde_json`. When the package is not installed, the worklets step does not run for any file.
- A TypeScript file gets the TypeScript strip (`no_empty_export: true`) before the worklets pass.
- A file that got the Flow strip gets no worklets pass.
- Transform order in the hook after this task: Flow strip, or else worklets.
- Note: reversed by G43 (nb-g43). One strips Flow, then runs the worklets transform (`@vxrn/compiler` `transformWorklets.ts:164-190`), and packages ship raw worklets. A Flow file that is not a codegen spec now gets the Flow strip, then the worklets pass. This holds also for a package file that the Flow parse finds (nb-g38).

- [ ] **Step 1: Failing tests.** `native_swc.rs`: `worklet_function_gets_its_workletized_form` (input `function f(){'worklet';return 1}` → output contains `__workletHash` and `__initData`); `worklets_reads_tsx` (a `.tsx` id with a typed worklet); `needs_worklets_is_false_for_a_dependency_other_than_reanimated`. `native.rs`: `app_without_reanimated_builds_with_no_worklets_pass` (the generated app; the bundle has no `__workletHash`; Review Focus 2).
- [ ] **Step 2: Run:** `CARGO_HOME=$HOME/code/vendor/cargo cargo test -p ferrobase-build --test native_swc --test native` → the new tests fail to compile.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run the crate's tests; all pass.**
- [ ] **Step 5: fmt, clippy, commit** `build: worklets transform for native bundles`.

### Task 3: View-config codegen with a Babel snapshot test

**Files:**
- Modify: `Cargo.toml`, `crates/ferrobase-build/Cargo.toml` (`swc_react_native_codegen = "=0.4.1"`), `native/swc.rs`, `native/mod.rs`
- Create: `tools/regenerate-codegen-expected.mjs`, `crates/ferrobase-build/tests/fixture-codegen-expected/` (`specs.txt`, `versions.json`, one `<n>.expected.js` for each spec), `crates/ferrobase-build/tests/codegen.rs`
- Modify: `crates/ferrobase-build/examples/` (add `codegen_reprint.rs` only if the test needs a binary; prefer a test-only function)

**Port from:** `swcx.rs` `codegen` 89, `native.rs` `is_codegen_spec` 99-106, `spike/scripts/q1-babel-reference.cjs`, `q1-compare-codegen.sh`.

**Interfaces:**
- Produces: `pub(crate) fn codegen(id: &str, code: &str) -> Result<String, BuildError>`; `pub(crate) fn is_codegen_spec(id: &str, code: &str) -> bool`; `#[doc(hidden)] pub fn codegen_for_tests(id, code) -> Result<String, BuildError>` and `#[doc(hidden)] pub fn reprint_for_tests(id, code) -> Result<String, BuildError>` (parse and print only, the same printer).

**Rules:**
- Codegen is always on. It runs before the Flow strip, on a file that passes One's file test (`is_codegen_spec`).
- Transform order after this task: codegen, then Flow strip, or else worklets.
- Note: reversed by G43 (nb-g43). One strips Flow, then runs the worklets transform (`@vxrn/compiler` `transformWorklets.ts:164-190`), and packages ship raw worklets. A Flow file that is not a codegen spec now gets the Flow strip, then the worklets pass; a codegen spec gets codegen, then the Flow strip, and no worklets pass. This holds also for a package file that the Flow parse finds (nb-g38).
- The tool (Node, a developer tool): for each spec path in `specs.txt` (paths in `example/node_modules`), run `@babel/core` with `babel-plugin-syntax-hermes-parser` (Flow) or `@babel/plugin-syntax-typescript`, and `@react-native/babel-plugin-codegen`; write `<n>.expected.js`; write the package versions to `versions.json`. `specs.txt` holds every file under `example/node_modules/react-native` and the other installed packages that passes the file test (the tool finds them with `--scan` and writes the list). The Babel packages are `devDependencies` of `example` only if they are not already installed; state in the commit which were added.
- The test: for each spec, `reprint(codegen(spec))` equals `reprint(expected)` after the two normalisations of spike Q1 (the crate's `.colorAttribute ?? { process: … }` → `.colorAttribute`; `readonly ` removed). Any other difference fails. The test asserts that `specs.txt` has at least 16 lines and that each spec file exists.

- [ ] **Step 1: Write the tool; run it** (`node tools/regenerate-codegen-expected.mjs --scan`); commit the expected files.
- [ ] **Step 2: Failing tests.** `tests/codegen.rs`: `codegen_equals_babel_for_each_spec`; `versions_of_the_expected_files_are_the_installed_versions` (as `tests/tailwind.rs` does for uniwind). `tests/native_swc.rs`: `codegen_replaces_the_call_with_a_view_config` (a small Flow spec → output contains `NativeComponentRegistry.get` and not `codegenNativeComponent(`); `file_outside_ones_file_test_is_not_a_spec`.
- [ ] **Step 3: Run** `CARGO_HOME=$HOME/code/vendor/cargo cargo test -p ferrobase-build --test codegen --test native_swc` → fail (no `codegen`).
- [ ] **Step 4: Implement.**
- [ ] **Step 5: Run the crate's tests; all pass. fmt, clippy, commit** `build: view-config codegen with a Babel snapshot test`.

### Task 4: The three dependency patches in memory, and the drift check

**Files:**
- Create: `crates/ferrobase-build/src/depfix.rs`, `crates/ferrobase-build/src/depfix/one-dep-patches.lock`, `crates/ferrobase-build/tests/depfix.rs`
- Modify: `native/mod.rs` (first step of the transform hook), `web.rs` (the react-native-web patch in its transform hook), `error.rs`

**Port from:** `spike/crates/spike-build/src/depfix.rs` (maps 26-44 and 86-93; gesture-handler 46-65 and 94-110; react-native-web 78-85), `spike/patches/one-dep-patches.lock`, `spike/scripts/q2-patch-drift.sh`. Do not port `whatwg-punycode` or the codegen trace.

**Interfaces:**
- Produces: `pub(crate) fn apply(target: Target, id: &str, code: &str) -> Result<Option<String>, BuildError>` with `pub(crate) enum Target { Web, Native }`; `BuildError::StalePatch { patch: &'static str, file: String }` (code `stale_patch`); `#[doc(hidden)] pub fn depfix_for_tests(native: bool, id, code)`; `#[doc(hidden)] pub fn one_patch_drift(builtin_dep_patches_ts: &str, lock: &str) -> Vec<String>` (one line for each new, removed or changed entry; empty = no drift).

**Rules:**
- maps (`/node_modules/react-native-maps/src/*.tsx`, native and web): a file with no match is not an error.
- gesture-handler (`…/lib/module/getShadowNodeFromRef.js` and `…/src/getShadowNodeFromRef.ts`, native): a missing anchor is `BuildError::StalePatch`. The build fails.
- react-native-web (`/node_modules/react-native-web/dist/index.js`, web): append the export only when `unstable_batchedUpdates` is not in the file.
- The patches run before every other transform. Nothing is written to disk.
- Drift: split One's `vxrn/src/patches/builtInDepPatches.ts` into its array entries (a block starts at a line that is exactly two spaces and `{`), hash each with SHA-256 (first 16 hex), compare with the lock (`module<TAB>hash<TAB>lines`).

- [ ] **Step 1: Failing tests** (`tests/depfix.rs`):
  - `maps_field_becomes_a_declare` (`  getNativeComponent!: () => X;` → `  declare getNativeComponent: () => X;`), `maps_file_with_no_field_is_unchanged`.
  - `gesture_handler_gets_the_null_guard` (input = the anchor text of the spike; output contains `if (hostInstance == null)` or the guard's first line as in the spike), `gesture_handler_without_its_anchor_fails_the_build` (`StalePatch`).
  - `react_native_web_gets_the_export_once` (apply twice → one export).
  - `native_target_does_not_patch_react_native_web`, `web_target_does_not_patch_gesture_handler`.
  - `one_patch_list_is_the_reviewed_one`: find `vxrn` from `example/node_modules/one` (resolve its `package.json` through the pnpm link), read `src/patches/builtInDepPatches.ts`, assert `one_patch_drift(...)` is empty and that the file has 13 entries.
  - `drift_reports_a_new_a_removed_and_a_changed_entry` (an edited copy of the list in the test).
  - `bundle_with_maps_has_no_field_that_hides_the_method`: a stand-in package `node_modules/react-native-maps/src/MapView.tsx` with the four fields, imported by the generated app → the native bundle (minify off) has no `_defineProperty(this, "getNativeComponent"`.
- [ ] **Step 2: Run** `CARGO_HOME=$HOME/code/vendor/cargo cargo test -p ferrobase-build --test depfix` → fail.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run the crate's tests; all pass** (the web expected bytes must not change: `example` has no `unstable_batchedUpdates` gap, or state in the report what changed and why).
- [ ] **Step 5: fmt, clippy, commit** `build: carry three of One's dependency patches in memory, with a drift check`.

### Task 5: Assets, the output directory, the manifest and the bundle id

**Files:**
- Create: `crates/ferrobase-build/src/native/assets.rs`, `native/output.rs`
- Modify: `native/mod.rs`, `lib.rs`, `output.rs` (share `Destination` and `FileEntry`), `error.rs`
- Test: `tests/native_output.rs`

**Port from:** `native.rs` `asset_module` 65-76, `emit_asset` 80-97, `png_size` 55-61; part 5a `output.rs` (`build_id`, `write_manifest`, `Destination`).

**Interfaces:**
```rust
pub enum Bytecode { PlainJs, Hermes(HermesCompiler) }      // HermesCompiler: Task 6; in this task only PlainJs exists
pub struct NativeOptions { pub platform, pub minify, pub bytecode: Bytecode, pub fingerprint: Option<String>, pub env, pub cancel }
pub struct NativeOutput { pub files: Vec<String>, pub warnings: Vec<Diagnostic>, pub manifest: NativeManifest }
#[derive(Serialize, Deserialize)] #[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NativeManifest {
    pub bundle_id: String, pub bytecode_version: Option<u32>, pub files: BTreeMap<String, FileEntry>,
    pub fingerprint: Option<String>, pub format_version: u32, pub launch: String, pub platform: String,
}
pub const NATIVE_FORMAT_VERSION: u32 = 1;
pub async fn build_native(app: &Path, out: &Path, options: &NativeOptions) -> Result<NativeOutput, BuildError>;
pub fn read_native_manifest(dir: &Path) -> Result<NativeManifest, ManifestError>;
```
Remove `bundle_native_for_tests`; the tests of Tasks 1 to 4 call `build_native` with `Bytecode::PlainJs` and read `bundle.js`.

**Rules:**
- Asset module: `registerAsset({ __packager_asset: true, name, type, scales: [1], httpServerLocation: "/assets/<directory in the app>", hash: <sha256 of the bytes, 16 hex>, width, height })`.
- Size: PNG from IHDR, JPEG from the SOF marker, GIF from the header, WebP from the VP8/VP8L/VP8X chunk. A file whose size cannot be read is `BuildError::NativeAsset { file, reason }` (code `native_asset`). No 0×0.
- Asset files: iOS `assets/<path in the app>`; Android `drawable-mdpi/<id>.<ext>` with id = the path without the extension, lower case, `/` → `_`, only `[a-z0-9_]`. Two assets with the same Android id are a `BuildError::NativeAsset`.
- Scale files (`logo@2x.png`): the scales present go into `scales`, and Android gets `drawable-xhdpi` and so on as React Native names them. If this is more than the spike did, it is still required: an app with `@2x` files must work.
- The id: Decision 3. `native.json` is written last; the directory is replaced with the part 5a safe write; a cancelled build leaves the old directory.

- [ ] **Step 1: Failing tests** (`tests/native_output.rs`): `output_has_the_bundle_the_assets_and_the_manifest` (both platforms; every file in the directory is in `files` with its real size and hash); `android_asset_names_are_resource_names`; `jpeg_and_webp_assets_have_their_real_size` (small files written by the test; Review Focus 3); `asset_with_an_unreadable_size_fails_with_its_name`; `scale_files_are_listed`; `bundle_id_is_equal_for_the_same_app_in_two_directories` (Review Focus 5); `bundle_id_changes_with_the_platform_the_fingerprint_and_a_source_change`; `cancelled_build_keeps_the_last_output` (as `tests/cancel.rs`; Review Focus 4); `read_native_manifest_refuses_a_web_build_directory`.
- [ ] **Step 2: Run** `CARGO_HOME=$HOME/code/vendor/cargo cargo test -p ferrobase-build --test native_output` → fail.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run the crate's tests; all pass.**
- [ ] **Step 5: fmt, clippy, commit** `build: native output directory, assets, manifest and bundle id`.

### Task 6: The Hermes compiler: build script, compile step, embed, and the command

**Files:**
- Create: `tools/build-hermesc.sh`, `crates/ferrobase-build/src/native/hermes.rs`, `crates/ferrobase/build.rs`, `crates/ferrobase/src/build_native_command.rs`, `crates/ferrobase/src/hermesc.rs`
- Modify: `native/mod.rs`, `native/output.rs`, `lib.rs`, `error.rs`, `crates/ferrobase/src/main.rs`, `crates/ferrobase/Cargo.toml`
- Test: `crates/ferrobase-build/tests/native_hermes.rs`, `crates/ferrobase/tests/build_native.rs`

**Port from:** `spike/hermes/build.sh`, `spike/crates/spike-build/src/hermes.rs`, `.github/workflows/ci.yml` job `hermes-linux`.

**Interfaces:**
```rust
// ferrobase-build native/hermes.rs
pub const HERMES_TAG: &str = "hermes-v260318099.0.4";
pub const BYTECODE_VERSION: u32 = 99;
#[derive(Debug, Clone)] pub struct HermesCompiler { pub path: PathBuf }
pub fn bytecode_version(file: &Path) -> Result<u32, BuildError>;         // little-endian u32 at offset 8
pub(crate) fn compile(compiler: &HermesCompiler, js: &Path, out: &Path) -> Result<(), BuildError>;
BuildError::Hermes { reason: String }                                     // code "hermes"
// ferrobase hermesc.rs
pub fn embedded() -> Option<&'static [u8]>;
pub fn install(data_dir: &Path) -> anyhow::Result<Option<HermesCompiler>>; // writes <data_dir>/hermes/hermesc, mode 0755, only when the bytes differ
```

**Rules:**
- `tools/build-hermesc.sh`: clone `HERMES_TAG` (shallow) into `target/hermesc/src`, CMake + Ninja `Release`, target `hermesc`, compile a probe, check bytecode version 99, copy to `target/hermesc/hermesc`, `strip`. A second run with the file present and the right version does nothing and exits 0. The tag in the script and `HERMES_TAG` must be equal: a test reads the script and compares.
- `compile`: working directory = the directory of the JS file, the JS as a bare name, `-emit-binary -O -out <absolute out>`. After the run, check the exit status and that the output's bytecode version is 99. The compiler's stderr goes into `reason`.
- `build_native` with `Bytecode::Hermes`: write the plain JS to a temporary directory, compile to `bundle.hbc` in the stage directory; `bytecodeVersion` 99 in the manifest. The id still uses the plain JS (Decision 3).
- `build.rs` of `ferrobase`: source = `FERROBASE_HERMESC`, else `<workspace>/target/hermesc/hermesc` when it exists. It copies the file to `OUT_DIR` and sets `cfg(hermesc_embedded)`; `rerun-if-env-changed` and `rerun-if-changed`. Register the cfg with `cargo:rustc-check-cfg`.
- The command (Decision 1): JSON output with `--json` (`{"bundleId", "platform", "bytecodeVersion", "files"}` or the error with its code, as `ferrobase build --json`). With no embedded compiler and no `--plain-js`: exit code 2 and the text `this ferrobase binary has no Hermes compiler; run tools/build-hermesc.sh and build ferrobase again, or use --plain-js`.

- [ ] **Step 1: Write `tools/build-hermesc.sh`; run it; check `target/hermesc/hermesc`.**
- [ ] **Step 2: Failing tests.** `native_hermes.rs` (the helper `hermesc()` returns `target/hermesc/hermesc` and panics with `run tools/build-hermesc.sh` when it is missing): `bundle_is_bytecode_99`; `bytecode_has_no_absolute_path` (the bytes of `bundle.hbc` do not contain the temporary directory's path); `bundle_id_is_equal_with_and_without_bytecode_inputs_changed` (same app, `PlainJs` against `Hermes` → different ids because of the tag text; two `Hermes` builds → equal ids and equal `bundle.hbc` bytes); `failed_compile_keeps_the_last_output` (a compiler path that is a script which exits 1; Review Focus 4); `compiler_that_writes_another_version_is_refused` (a script that copies a prepared file with version 98 at offset 8); `script_tag_equals_the_constant`. `crates/ferrobase/tests/build_native.rs`: `build_native_writes_bytecode` (runs the binary; asserts `cfg` embedded through the binary's behaviour), `plain_js_flag_writes_js`, `unknown_platform_is_an_error_that_lists_the_platforms`, `json_error_has_the_code`.
- [ ] **Step 3: Run** `CARGO_HOME=$HOME/code/vendor/cargo cargo test -p ferrobase-build --test native_hermes && CARGO_HOME=$HOME/code/vendor/cargo cargo test -p ferrobase --test build_native` → fail.
- [ ] **Step 4: Implement.**
- [ ] **Step 5: Run** `CARGO_HOME=$HOME/code/vendor/cargo cargo test -p ferrobase-build && CARGO_HOME=$HOME/code/vendor/cargo cargo test -p ferrobase --test build_native` → pass. **fmt, clippy, commit** `build: Hermes bytecode step, embedded compiler and the build-native command`.

### Task 7: CI on three platforms, and the same bundle id

**Files:**
- Modify: `.github/workflows/ci.yml`, `crates/ferrobase/tests/build_numbers.rs` (or a new ignored test `native_numbers.rs`), `README.md`

**Rules:**
- Read the workflow as it is on `origin/main` at the time of the task (PR 12 changes its jobs). Keep its structure.
- A step before the Rust tests builds the Hermes compiler with `tools/build-hermesc.sh`, with `actions/cache` on `target/hermesc/hermesc` keyed by the runner OS, the architecture and the hash of the script. Linux needs `cmake` and `ninja-build`; macOS needs `ninja` (`brew install ninja`).
- The standalone `hermes-linux` job is removed: the new step proves the same on Linux x64 and Linux arm64, and macOS.
- `native_numbers` (ignored test, release): build the generated app (`Spec` of `build_numbers`) for iOS and Android with bytecode; print `nativeBundleId ios: <id>`, `nativeBundleId android: <id>`, the SHA-256 of each `bundle.hbc`, and the times. CI writes the lines to an artifact for each platform.
- A job `native-id-agree` (as `build-id-agree`): the two `nativeBundleId` lines are equal on the three platforms. It also prints whether the bytecode hashes agree; a difference in the bytecode hashes is not a failure, it is recorded in the README ("the bytecode of two hosts is / is not byte-equal").
- README: the `build-native` command, the Hermes script, what CI proves.

- [ ] **Step 1:** write the ignored test; run it locally: `CARGO_HOME=$HOME/code/vendor/cargo cargo test --release -p ferrobase --test native_numbers -- --ignored --nocapture`.
- [ ] **Step 2:** change the workflow; commit; push the branch; open a draft pull request `Part 5b: native bundles` into `main` (short body, no AI mention).
- [ ] **Step 3:** watch CI. Red → find the cause and fix it at the source. Never re-run a red job to get green.
- [ ] **Step 4:** write the measured facts (bytecode equal or not across hosts) into the README; commit; push.

### Task 8: The fingerprint for each platform

**Files:**
- Create: `crates/ferrobase-build/src/fingerprint.rs`, `crates/ferrobase-build/tests/fingerprint.rs`, `crates/ferrobase/src/fingerprint_command.rs`
- Modify: `lib.rs`, `error.rs`, `crates/ferrobase/src/main.rs`

**Port from:** `spike/crates/fingerprint/src/main.rs`; `spike/answers2/Q5-fingerprint-update-app.md`.

**Interfaces:**
```rust
pub struct Fingerprint { pub value: String, pub inputs: Vec<String>, pub packages: Vec<NativePackage> }
pub struct NativePackage { pub name: String, pub version: String, pub native_files: usize }
pub fn fingerprint(app: &Path, platform: Platform, bytecode_version: u32) -> Result<Fingerprint, BuildError>;
BuildError::Fingerprint { reason: String }   // code "fingerprint"
```
Command: `ferrobase fingerprint --app <dir> --platform <ios|android> [--json]` (bytecode version = `BYTECODE_VERSION`).

**Rules:**
- Inputs (sorted lines, SHA-256, first 20 hex): `platform <p>`; `hermes-bytecode-version N`; `react-native <version>`; `hermes-engine <HERMES_VERSION_NAME>`; `app-config vite.config.ts <sha256>`; `app-native-file <path in the app> <sha256>` for each file of Decision 6 for this platform (a listed file that does not exist is an error); `native <name> <version> <hash>` for each package with native code.
- Candidates: the app's `dependencies` and `devDependencies`, plus `bundledNativePackages` of `one/react-native-config.cjs`.
- A package has native code for iOS when it has a root `*.podspec`; for Android when it has `android/build.gradle` or `android/build.gradle.kts`.
- The package hash for iOS covers the root podspecs and `ios/`, `cpp/`, `common/`, `nitrogen/`; for Android `android/`, `cpp/`, `common/`, `nitrogen/`. Skip `build`, `.cxx`, `.gradle`, `node_modules`, `*.vxrn.original`. Each file: path in the package, `\0`, SHA-256.
- No absolute path in an input line.

- [ ] **Step 1: Failing tests** (`tests/fingerprint.rs`, with stand-in packages written by the test): `fingerprint_is_20_hex_and_stable`; `android_only_file_changes_only_the_android_fingerprint` (a file in `android/` of a package, and an app native file listed for Android); `js_only_change_does_not_change_it`; `new_native_package_changes_it`; `bytecode_version_changes_it`; `same_app_in_two_directories_has_the_same_fingerprint`; `listed_native_file_that_is_missing_is_an_error`; `build_directories_are_not_inputs`; `example_app_lists_react_native` (the `example` app: `packages` contains `react-native`'s autolinked set; assert the count is > 0 and print it).
- [ ] **Step 2: Run** `CARGO_HOME=$HOME/code/vendor/cargo cargo test -p ferrobase-build --test fingerprint` → fail.
- [ ] **Step 3: Implement; add the command with a test in `crates/ferrobase/tests/build_native.rs`** (`fingerprint_command_prints_the_value`).
- [ ] **Step 4: Run both crates' tests; pass. fmt, clippy, commit** `build: fingerprint for each platform`.

---

## Stage B: uniwind on native

Read `spike/answers2/Q6-uniwind-native.md` first. The source of each port is `spike/crates/spike-build/src/uniwind_native.rs` and `uniwind_native/entry.js`.

### Task 9: Share the part 5a adapter

**Files:**
- Modify: `crates/ferrobase-build/src/uniwind.rs`, `tailwind.rs`, `uniwind/entry.js`
- Test: the part 5a tests (`tests/tailwind.rs`) must pass with no change of an expected byte.

**Interfaces (Produces):**
- `tailwind::compile_entry` takes a `TailwindSettings { version: String, sources: ScanSources }` (`ScanSources::Web` = the part 5a rule; `ScanSources::EntryDirectory` = the entry's directory `**/*` plus the entry's `@source` rules). The web call passes the present values.
- `Uniwind::tailwind_version_for_native(&self) -> Result<String, BuildError>`: the exact `dependencies.tailwindcss` of uniwind's own `@tailwindcss/node` (`uniwind/node_modules/@tailwindcss/node` or the sibling). A range (not an exact version) is `BuildError::UnsupportedVersion`.
- `Host` and `Sandbox` set-up of `uniwind.rs` become a `pub(crate) struct UniwindRun` that both the web path and the native path use: `UniwindRun::start(&self, app, entry_script) -> Result<UniwindRun, BuildError>`, `artifact(&self, css_entry, platform: Option<Platform>)` (`fromViteConfig` when `None`, `fromMetroConfig(…, platform)` when `Some`).

- [ ] **Step 1:** failing unit test `native_tailwind_version_is_uniwinds_own` in `tests/tailwind.rs` (the fixture-uniwind install: expected `4.3.3`; read the expected value from `tests/fixture-uniwind/node_modules/uniwind/node_modules/@tailwindcss/node/package.json` or its sibling in the test and compare with the function's result, and assert that it is not the app's version when the two differ).
- [ ] **Step 2:** run → fail. **Step 3:** refactor. **Step 4:** `CARGO_HOME=$HOME/code/vendor/cargo cargo test -p ferrobase-build` → all pass, web bytes equal. **Step 5:** commit `build: share the uniwind sandbox and the Tailwind step between web and native`.

### Task 10: The npm form of the CSS AST, with a corpus test

**Files:**
- Create: `crates/ferrobase-build/src/uniwind/npm_form.rs`, `tools/regenerate-css-ast-expected.mjs`, `crates/ferrobase-build/tests/fixture-css-ast/` (`corpus.css`, `expected.json`, `versions.json`), `crates/ferrobase-build/tests/css_ast.rs`
- Modify: `uniwind.rs` (`__parseCss` uses the npm form for the native path)

**Port from:** `uniwind_native.rs` `parse_css` 211-232, `write_json` 238-342, `normalize_list` 412-468, 472-510 and the helpers 349-393.

**Interfaces:** `pub(crate) fn parse_css_npm_form(code: &str) -> Result<String, String>`; `#[doc(hidden)] pub fn css_ast_npm_form_for_tests(code: &str) -> Result<String, String>`.

**Rules:**
- The three corrections: the alpha.67 whitespace rule for token lists (not under a key that starts with `selector`), `f32` widened to `f64`, infinity as `1e999`.
- The corpus: the CSS that the `tailwind` crate compiles for every utility of a fixed list (at least 2,000 class names: reuse the list of the first spike's byte-equal test if it is in the repository, else generate it from Tailwind's default theme scales in the tool and commit the list), plus the `global.css` of the Q6 screen. The tool (Node) parses the corpus with the `lightningcss` npm package at the version that uniwind depends on (1.30.1 for uniwind 1.14.0) and writes the AST as JSON, with `Infinity` written as `1e999`.
- The test compares the two JSON values rule by rule and reports the first 10 differences with the rule's selector. Zero differences is the pass condition. If a difference has a cause other than the three corrections, fix the form; do not cut the corpus.
- Web: run the same comparison for the part 5a web path only as a report in the test output (`web path would differ in N rules`). If N > 0, stop and write the finding into the task report; do not change the web path in this task.

- [ ] **Step 1:** the tool and the expected file. **Step 2:** failing tests `npm_form_equals_the_npm_package_on_the_corpus`, `f32_is_widened`, `infinity_survives`, `whitespace_rule_matches_alpha_67` (three small cases from Q6's table). **Step 3:** run `CARGO_HOME=$HOME/code/vendor/cargo cargo test -p ferrobase-build --test css_ast` → fail. **Step 4:** implement. **Step 5:** crate tests pass; commit `build: Lightning CSS AST in the npm form for uniwind's native processor`.

### Task 11: The native style module

**Files:**
- Create: `crates/ferrobase-build/src/uniwind/native.rs`, `crates/ferrobase-build/src/uniwind/native_entry.js`
- Create: `tools/uniwind-metro-reference/` (copy of `spike/tools/uniwind-metro-reference`, adapted to `tests/fixture-uniwind`), `crates/ferrobase-build/tests/fixture-uniwind-expected/native.ios.js`, `native.android.js`, `native.uniwind.css`, `native.ios.resolutions.txt`, `native.android.resolutions.txt`
- Modify: `tests/fixture-uniwind/` (add the Q6 screen `app/q6.tsx`, the four themes in `global.css`, `extraThemes`; add `react-native`, `metro`, `@react-native/metro-config` as dev dependencies of the fixture for the reference tool only), `native/mod.rs` (load hook: the CSS entry → the module; other `.css` → an empty module)
- Test: `crates/ferrobase-build/tests/uniwind_native.rs`

**Port from:** `uniwind_native.rs` `build` 535-644, `entry.js`.

**Interfaces:** `impl Uniwind { pub(crate) async fn native_module(&self, app: &Path, entry: &Path, platform: Platform) -> Result<NativeStyles, BuildError> }` with `pub(crate) struct NativeStyles { pub module: String, pub warnings: Vec<String> }`; `#[doc(hidden)] pub async fn uniwind_native_module_for_tests(app, platform) -> Result<String, BuildError>`.

**Rules:**
- Module text: `const { Uniwind } = require('uniwind');Uniwind.__reinit(rt => <code>, <themes>, '<sha256(code \0 themes)>');`.
- The artifact stays in memory; when uniwind does not write it, the disk file is read. The disk file is never written.
- If the web expected files change because the fixture changed, regenerate them with `tools/regenerate-uniwind-expected.mjs` and say so in the commit.
- The CSS entry of an app: the same rule as the web build uses to find it.

- [ ] **Step 1:** fixture changes, the reference tool, the expected files (run with Node once). **Step 2:** failing tests `native_module_is_byte_equal_to_metros_for_each_platform`, `artifact_on_disk_is_not_changed` (hash before and after), `stale_artifact_on_disk_is_not_used`, `app_without_uniwind_gets_empty_css_modules` (Review Focus 2). **Step 3:** run `CARGO_HOME=$HOME/code/vendor/cargo cargo test -p ferrobase-build --test uniwind_native` → fail. **Step 4:** implement. **Step 5:** crate tests pass; commit `build: uniwind's native style module`.

### Task 12: The uniwind resolver rules

**Files:**
- Create: `crates/ferrobase-build/src/uniwind/native_resolve.rs`
- Modify: `native/mod.rs` (`resolve_id`), `tests/uniwind_native.rs`

**Port from:** `native.rs` 126-171 and the component list 22-26 (check it against uniwind 1.14.0 `src/bundler/adapters/metro/resolvers.ts` `SUPPORTED_COMPONENTS`; the list in the code must equal uniwind's, and a test reads uniwind's file and compares).

**Rules:** as Q6 "Resolver rules". Active only when the app uses uniwind.

- [ ] **Step 1:** failing tests `component_list_equals_uniwinds`, `redirects_contain_every_line_of_the_metro_reference` (build the fixture's native bundle with a test hook that records each redirect as `<importer in node_modules or app> <request> -> <target>`; every line of `native.<platform>.resolutions.txt` must be in the set), `react_native_own_imports_are_not_redirected_outside_animated`, `uniwind_own_imports_are_not_redirected`, `bundle_of_the_fixture_contains_the_style_module` (the bundle text has `Uniwind.__reinit(`).
- [ ] **Step 2:** run → fail. **Step 3:** implement. **Step 4:** crate tests pass. **Step 5:** commit `build: uniwind's native resolver rules`.

---

## Stage C: on the devices

These tasks need the iOS simulator and the Android emulator of `spike/answers2/VERSIONS.md` on the developer's Mac. Simulator and emulator commands do not work inside the agent sandbox; run them outside it. `JAVA_HOME=/Library/Java/JavaVirtualMachines/zulu-17.jdk/Contents/Home` for Maestro and Gradle. One native build needs about 18 GB of free disk: check `df -g .` first and stop if less is free.

### Task 13: The native e2e fixture and its release binaries

**Files:**
- Create: `e2e-native/fixture/` (copy of `spike/fixture` without `ios/`, `android/`, `node_modules`, and without the update UI of `lib/spike-updates.ts`), `e2e-native/build-binaries.sh`, `e2e-native/README.md`, `e2e-native/.gitignore` (`bin/`, `fixture/ios/`, `fixture/android/`, `fixture/node_modules/`, `out/`)
- Modify: `.github/workflows/ci.yml` (add `e2e-native/fixture` to the `pnpm install --frozen-lockfile` list), `crates/ferrobase-build/tests/native.rs`

**Rules:**
- The fixture adds `react-native-gesture-handler` (the version of the spike's scratch sample, 3.5.0) and a screen `app/gesture.tsx`: a `GestureDetector` with a tap gesture on a box that shows `tap:<n>`, and a text `ok:gesture` after the first render inside an error boundary (the pattern of `app/native-views.tsx`).
- The update URL and `runtimeVersion` in `vite.config.ts`: no update URL; `runtimeVersion` = the output of `ferrobase fingerprint` is not written in this part (part 5c). Remove the `updates` block.
- `build-binaries.sh <ios|android>`: `pnpm install --frozen-lockfile`; `pnpm exec one prebuild --platform <p>`; the release build commands of `spike/answers2/Q0-baseline.md` lines 14-15; copy the product to `e2e-native/bin/Fixture-release.app` or `fixture-release.apk`. Before an Android build it deletes `android/.gradle`, `android/**/build` and `.cxx`. Before an iOS build it deletes only `ios/build/dd`. It prints the free disk and stops below 18 GB.
- `one prebuild` patches `node_modules` in place. After the binaries are built, the script restores a clean install (`rm -rf node_modules && pnpm install --frozen-lockfile`) and the test of the next line proves that the build does not depend on it.
- A Rust test `fixture_bundle_builds_for_each_platform` in `tests/native.rs`: `build_native` of `e2e-native/fixture` for iOS and Android with bytecode; asserts bytecode 99; asserts with minify off (plain JS) that the bundle has no `codegenNativeComponent(` call left for a spec file, that the gesture-handler guard text is present, and that `Uniwind.__reinit(` is present. It also asserts that no file `*.vxrn.original` exists in `e2e-native/fixture/node_modules` (a clean install).

- [ ] **Step 1:** copy and change the fixture; `pnpm install`; commit the lockfile. **Step 2:** the failing Rust test; run; implement what it finds (a real app can show a transform defect: fix it in the owning module with a unit test). **Step 3:** `build-binaries.sh ios` and `android` (about 25 minutes; run the two one after the other). **Step 4:** commit `e2e-native: fixture with codegen components, gesture-handler and uniwind, and the binary build script`.

### Task 14: The runner and the flows

**Files:**
- Create: `e2e-native/run.sh`, `e2e-native/lib/ios.sh`, `e2e-native/lib/android.sh`, `e2e-native/lib/assert-log.py`, `e2e-native/maestro/*.yaml`
- Modify: `e2e-native/README.md`, `README.md`

**Port from:** `spike/scripts/check-native.sh`, `ios-try.sh`, `android-try.sh`, `q1-codegen-trace.sh`, `q6-device.sh`, `spike/tools/q6-assert.py`, `spike/e2e/maestro/` (`smoke`, `styled`, `native-views`, `q6-*`, `location-*`, `deep-link`).

**Rules:**
- `run.sh <ios|android> [flow …]`: build `target/release/ferrobase` if it is older than the sources (`cargo build --release -p ferrobase`); `ferrobase build-native` for the fixture with an **empty PATH** except `/usr/bin:/bin` (the script fails when `node`, `bun`, `deno`, `npm`, `npx` or `pnpm` is on that PATH), `TMPDIR` passed through; put `bundle.hbc` into a copy of the release binary (iOS `main.jsbundle`; Android `assets/index.android.bundle`, stored, `zipalign`, `apksigner` with the debug keystore); start the device from the command line with no window; clean install; run the flows; shut the device down when the script started it.
- Flows: `smoke`, `native-views`, `gesture` (new: tap the box, assert `tap:1`), `styled`, `location-<p>`, `deep-link`, and the Q6 steps (12 steps, the log checks of `q6-device.sh`).
- Every assertion comes from Maestro or from the app log (`console.error` lines), never from the screen only. Each step reads only its own log lines.
- The app log must have no line that matches `View config (not found|getter)|both static and native view config are missing|Failed to find native component|Unhandled JS|FATAL`.
- The script prints `<platform>: <n> checks ok, <m> failed` and exits non-zero when a check fails or a step did not run.
- No sleep as a wait for a result: wait for a log line or a Maestro assertion. A fixed pause is permitted only where the spike script documents why no event exists; copy that comment.

- [ ] **Step 1:** write the runner and the flows. **Step 2:** run `e2e-native/run.sh ios` and `e2e-native/run.sh android`; a failure is a defect: find the cause, fix it in the owning code with a unit test in the crate, run again. Keep the result files in `e2e-native/out/` (not in git) and copy the two summary lines and the check counts into the task report. **Step 3:** run each platform three times in a row; all three must pass (a flow that fails one time in three is a defect to fix, not to run again). **Step 4:** READMEs; commit `e2e-native: runner and flows for the simulator and the emulator`.

### Task 15: Documents

**Files:**
- Modify: `docs/specs/2026-11-30-ferrobase-design.md` (section 12: part 5b "built", what is proved and what is not; section 8 where a fact of this plan changes it: the bundle id rule of Decision 3, the output directory, the fingerprint inputs), `README.md`, `docs/specs/2026-12-01-build-5a-web-build-design.md` line 186 (uniwind's native build is part 5b, not 5c)

- [ ] **Step 1:** write the changes in Simplified Technical English; state each "not proved" item (a real phone, maps on a device, Linux on a device, dev mode, React Compiler, `one:ios-sdk`, source maps). **Step 2:** commit `docs: part 5b is built`.

---

## Self-review

- Spec coverage: design section 8 steps 3, 5, 8, 9 and "Hermes bytecode" → Tasks 1 to 6; "Styling" on native → Tasks 9 to 12; fingerprint → Task 8; section 11 native e2e → Tasks 13, 14; Linux and the same id → Task 7. The spike's task list (`SUMMARY.md` 5b 1 to 16): 1 → Task 3; 2, 3 → Task 4; 4 to 9 → Tasks 9 to 12 and 14; 10 (dev mode) → out, Decision 8; 11 → Task 8; 12 → Tasks 13, 14; 13 → Task 13; 14 → out, Decision 8; 15, 16 → Tasks 6, 7.
- Names: `Platform`, `NativeOptions`, `Bytecode`, `HermesCompiler`, `NativeManifest`, `build_native`, `fingerprint` are the same in every task that uses them.

## Note: G47

G47 (nb-g47): main fields are now Metro's `react-native`, `browser`, `main`; a tsconfig alias to a package directory resolves through `exports`, because the main fields gave a second copy of a dual package.

## Note: NB-1

NB-1 (nb-nb1): the conditions are now `["react-native"]`; Rolldown adds `import` or `require` by the kind of import, so an `import` no longer has `require` on, as Metro. The web conditions do not change (another lane owns them). A condition miss is still an error: Metro's fall back to the main fields is NB-5.

## Note: NB-5

NB-5 (nb-nb5): on native, an `exports` miss of a bare import falls back to the main fields with the warning `exports_fallback`, as Metro (`native/exports_fallback.rs`).
