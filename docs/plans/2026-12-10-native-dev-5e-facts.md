# Part 5e: facts that the spikes proved

Each section has the form of the plan `docs/plans/2026-12-10-native-dev-5e.md`, part A. A fact task changes its section here and the row of the fact in section 5 of the spec (`docs/specs/2026-12-10-native-dev-5e-design.md`) in the same commit.

The stop gate: N1 and N2 stop the plan when they are false. N3, N4 and N6 have a fallback that removes a stage. N5 gives numbers, and stops only above 20 s for the first build, or above 4 GB for the whole process with the web engine and both native engines, for the app of 300 routes on the Mac (question 2 of spec 28).

## N1: a debug binary of the fixture loads a plain JavaScript bundle from ferrobase

State: Not proved (Task 3)
Evidence: none yet. The task records, for the iOS simulator and the Android emulator: the path and the query of the bundle request; if `Accept` has `multipart/mixed`; if the query has `bytecode=hermes`; the line of the dynamic import in the device log; the line that the Android watcher saw when the app ended; the `Origin` and `Host` of each request and upgrade; the query and the frames of `/message` and `/hot`; the fields of the JSON error that the native red screen shows.
Consequence: if false, STOP.

## N2 (ESM form): a Rolldown dev build of the native entry runs on Hermes after the lowering step

State: Changed (Task 2, 2026-12-11): proved in the ESM form, with the text for Hermes (spec 8; ruling R18). The IIFE form is refuted (2026-12-10, below). The device half is N1 (Task 3).
Evidence of the ESM form:
- `crates/ferrobase-build/tests/native_dev_facts.rs`: 10 passed, for iOS and Android in each test (`n2_the_first_dev_build_is_one_chunk_with_each_route`, `n2_the_chunk_has_development_values`, `n2_the_hermes_text_has_no_module_syntax_and_a_module_scope`, `n2_a_changed_file_gives_a_lowered_patch`, `n2_a_dynamic_import_of_app_code_is_in_the_chunk`, `n2_react_lazy_of_app_code_is_in_the_chunk`, `n2_the_lowered_chunk_compiles_with_hermes`, `n2_a_lowered_patch_has_no_block_scoped_loop_binding`, `n2_a_syntax_error_then_the_fix`, `n2_the_plain_fixture_runs_in_the_hermes_vm`). And the unit test `native::swc::tests::the_hermes_text_of_a_dev_chunk`.
- The red run of the ESM form (format ESM, no text for Hermes, no dead-code step): 6 passed, 3 failed (`n2_the_lowered_chunk_compiles_with_hermes` and `n2_the_plain_fixture_runs_in_the_hermes_vm`: `Invalid expression encountered` at the `import(` of Rolldown's `DevRuntime`; `n2_the_chunk_has_development_values`: `react.production`).
- The line that the Hermes VM printed for the plain fixture: `global undefined` (a module's function is not a global: the module scope works), then `0,1,2 lazy Klass lazy-default` (the loop closures after the lowering step, `await import('./lazy.js')`, a class name, the default export through `React.lazy`).
- React: with `dce-only` the chunk calls `require_react_development()` and never `require_react_production()`. The dev engine keeps the module `react/cjs/react.production.js` in its graph (each module of the graph is registered for HMR), so its text stays, as a factory that never runs. So `react.production` "drops out" of the run, not of the text.
- The marker of the module scope must have an effect: the dead-code step dropped a plain string statement. It is `globalThis.__ferrobase_module_scope__ = true;`, and the step removes it.
- A patch of the fixture (`app/index.tsx`) reaches Rolldown's helpers only through the global `__rolldown_runtime__` (`__rolldown_runtime__.__toESM`, `.__exportAll`, `.loadExports`): a script-scope eval of a patch works with the module scope. The run-time proof is N3.
- The patch half of the run-time test waits for `applyJs` (Task 5): the base has no 5d Task 28.
Consequence: none for stage 1. The spec (3, 5, 8, 24, 26: R18) and the plan (Tasks 2, 3, 7, 8, 9, 26) have the ESM form.

Evidence of the refuted IIFE form (2026-12-10):
- The IIFE form is refused before the first build. All 9 tests of `crates/ferrobase-build/tests/native_dev_facts.rs` fail at `DevNative::start` with `INVALID_OPTION`: `Invalid value "iife" for option "output.format" - "experimental.devMode" only supports the "esm" format. Set "output.format" to "esm" when using dev mode.` The check is `rolldown-1.3.2/src/utils/prepare_build_context.rs:78` (message: `rolldown_error-1.3.2/src/build_diagnostic/events/invalid_option.rs:49`).
- One does the same: its native dev engine uses `format: 'esm'` (`e2e-native/fixture/node_modules/vxrn/src/utils/createNativeDevEngine.ts:598`; production uses `iife`, `:1521`). Then it post-processes the text for Hermes (`postProcessNativeBundle`, `:826-848`): it removes the `export` statements, replaces `typeof import.meta` with `"object"`, removes `if (import.meta.hot)` lines, and wraps the module scope in a function (`wrapNativeBundleModuleScope`, `:880-905`: "production uses rolldown's iife format; the dev engine needs this wrapper"). It also lowers the class fields of the runtime (`:907-940`) and uses `minify: 'dce-only'` (`:609`).
- A probe with `format: Some(OutputFormat::Esm)` in the dev options (one line; reverted, not in the tree). With the same tests: 5 passed, 4 failed.
  - Passed: `n2_a_changed_file_gives_a_lowered_patch` (a lowered patch with `registerFactory(` and the new marker, seq 1, for `spike`), `n2_a_lowered_patch_has_no_block_scoped_loop_binding`, `n2_a_syntax_error_then_the_fix` (`syntax_error`, `app/index.tsx`, line 1; then the fix as a patch), `n2_a_dynamic_import_of_app_code_is_in_the_chunk`, `n2_react_lazy_of_app_code_is_in_the_chunk`. The chunk has each route marker and no `export` statement; the ESM chunk is 12 MB.
  - `n2_the_lowered_chunk_compiles_with_hermes`: hermesc gives one error, `Invalid expression encountered` at `return import(\`/@vite/lazy?id=...\`)`: the method `loadLazyChunk` of Rolldown's own class `DevRuntime` has a dynamic `import()`, which Hermes does not parse. Our runtime overrides the method, but the text of the base class stays.
  - `n2_the_plain_fixture_runs_in_the_hermes_vm`: the VM stops at the same `import(` before it runs (no line printed).
  - `n2_the_chunk_has_development_values`: the chunk has `react.production` (8 times): with `minify: false` there is no dead-code step, so both branches of React's `index.js` stay.
  - `n2_the_first_dev_build_is_one_chunk_with_each_route`: a false positive of the test (React's error text holds `import('./MyComponent')`); the check is now for a relative `.js` file only.
  - The prelude notice is two times at the top (the intro keeps its comment, and `post_banner` adds it again); not a test, a fact for the fix.
- The Hermes VM: `tools/build-hermesc.sh` can make the `hermes` target with no new dependency (the configure step of Hermes finds ICU for both targets, `CMakeLists.txt:625-680` of the tag). The script now builds it into `target/hermesc/hermes` (92 s on the Mac with the compiler). The patch half of the run-time test waits for `applyJs` (Task 5): the base has no 5d Task 28.
- The consequence then: STOP (the N2 rule). The coordinator ruled on 2026-12-11, under the owner's rule "the design that makes the most technical sense", for the ESM form (ruling R18); the owner can veto.

## N3: a lowered patch that runs with eval keeps the state of a component on a device

State: Not proved (Task 5; it needs `applyJs` of 5d Task 28 in the base)
Evidence: none yet. The task also records which eval function the device has, and the signature of `applyJs` in `runtime.js`. "Refuted" is only "the patch ran and the state reset" or "eval refused"; a patch that did not run is a defect of the spike.
Consequence: if false, stage 2 is not built (Tasks 22 to 25).

## N4: the native preamble runs before React Native's renderer, with one copy of react-refresh

State: Not proved (Task 4; the device half in Task 5)
Evidence: none yet. The build half: the run order `inject`, `react-native`, `entry`. The device half: the log line `refresh-hook same=<true|false> renderers=<n>`; false is `same=false` or `renderers=0`.
Consequence: if false, stage 2 is not built (Tasks 22 to 25).

## N5: the time and the memory of the first native dev build of the app of 300 routes

State: Not proved (Task 6)
Evidence: none yet. A table: the time of the first build, the resident size, the bytes of the chunk, the time of the lowering step, the time and the bytes of one patch, the resident size of the whole process with three engines after the first builds and after 50 changes (the number of the 4 GB limit), and the time from the bundle request to the first screen of the fixture on each device.
Consequence: the numbers go to the owner. They decide if decision B6 stays, and if bytecode or lazy routes move in.

## N6: the source map of a native dev bundle and of a patch gives the right source line

State: Not proved (Task 7)
Evidence: none yet.
Consequence: if false, stage 3 is not built (Tasks 26 and 27): no map, `/symbolicate` answers 404.

## Other records

- The TLS crates: each name and version that Task 31 Step 1 added to the vendored registry (the pins are `rustls` 0.23.48, `tokio-rustls` 0.26.6, `ring` 0.17.14, `rustls-webpki` 0.103.17, `rustls-pki-types` 1.16.0, `time` 0.3.47, `rcgen` 0.14.12, `x509-parser` 0.18.1; the other crates come from the scratch lock file).
- The commit id of `web-dev-5d` at each merge (the section `## Base`, which Task 1 adds).
- Each test that is a guard with no red run (Tasks 8, 10, 17).
- uniwind: if its native runtime takes a second registration (Task 24).

## Base

- Task 1 (2026-12-10): merged `web-dev-5d` at `e90cf9a2` (it contains the 2c merge `a74dff4c` and `origin/main`) into `native-dev-5e` at `79f1ebc7`, with no conflict. The merge commit is `fc7d596c`.
- The 5d tasks 27 to 31 that the base has: Task 27 only (`947474e3`, the refresh transform, the dev footer and the preamble: `crates/ferrobase-build/src/dev/preamble.rs`, `pub(crate) mod preamble`). Tasks 28 to 31 are not in the base: `grep -n applyJs crates/ferrobase-build/src/dev/runtime.js` gives no line. So the patch half of the run-time test of Task 2 Step 5 moves to Task 5, and Task 5 moves to the start of part C unless a later merge brings 5d Task 28 before the end of Task 4.
