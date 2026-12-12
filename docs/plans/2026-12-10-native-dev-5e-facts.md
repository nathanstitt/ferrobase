# Part 5e: facts that the spikes proved

Each section has the form of the plan `docs/plans/2026-12-10-native-dev-5e.md`, part A. A fact task changes its section here and the row of the fact in section 5 of the spec (`docs/specs/2026-12-10-native-dev-5e-design.md`) in the same commit.

The stop gate: N1 and N2 stop the plan when they are false. N3, N4 and N6 have a fallback that removes a stage. N5 gives numbers, and stops only above 20 s for the first build, or above 4 GB for the whole process with the web engine and both native engines, for the app of 300 routes on the Mac (question 2 of spec 28).

## N1: a debug binary of the fixture loads a plain JavaScript bundle from ferrobase

State: Proved (Task 3, 2026-12-11), with the bundle of the dev engine itself (`DevNative`, ESM form, lowered for Hermes; the stand-in shell of Task 2), so this is also the device half of N2. The fallback of Step 6 (the production-form chunk) was not needed.
Evidence:
- `e2e-native/spike/dev-spike.sh ios` and `android`, each `<platform>: 5 checks ok, 0 failed` (results in `e2e-native/out/spike-dev-<platform>/`; the scratch server is `crates/ferrobase/examples/native_dev_spike.rs`). Debug binaries of Task 1; iOS simulator "iPhone 17 Pro Max" (iOS 26.5), Android AVD Medium_Phone (`sdk_gphone16k_arm64`, API 37).
  - The start line has the nonce of the run: iOS `[fixture] start updateId=embedded embedded=true runtimeVersion=02a9401111a4cc9d666a hbc=99 nonce=<this run>`; Android `[fixture] start updateId=null embedded=true runtimeVersion=6ab6b87db12218f45f67 hbc=99 nonce=<this run>`. (One.Updates calls a debug launch "embedded"; the nonce proves the bundle. `hbc=99` is Hermes' bytecode version property, also for a plain text bundle.)
  - No line of `ERRORS` (no missing view config, no uncaught JS error, no crash).
  - `[fixture] dynamic-import fixture:ab1A` on both: `import()` of app code works on the device.
  - The watcher: after `simctl terminate` the iOS read ended with `{"runner":"app-ended","pid":63913,"detail":"the process ended"}`; after `am force-stop` the Android read ended with the line `I am_kill : [0,2117,org.ferrobase.e2e.fixture,0,stop org.ferrobase.e2e.fixture due to from pid 3904,485616]`.
- The bundle request (both with `Accept: multipart/mixed`, no `Origin`, a `GET /status` first):
  - iOS: `GET /index.bundle?platform=ios&dev=true&lazy=true&minify=false&inlineSourceMap=false&modulesOnly=false&runModule=true&excludeSource=true&sourcePaths=url-server&app=org.ferrobase.e2e.fixture&bytecode=hermes`, `Host: localhost:8081`, user agent `Fixture/1 CFNetwork/...`. It has `bytecode=hermes`; the plain text bundle runs all the same.
  - Android: `GET /index.bundle?platform=android&dev=true&lazy=true&minify=false&app=org.ferrobase.e2e.fixture&modulesOnly=false&runModule=true&excludeSource=true&sourcePaths=url-server`, `Host: 10.0.2.2:8081` (with `adb reverse tcp:8081` set too), user agent `okhttp/4.12.0`. No `bytecode`.
- The sockets:
  - iOS: `GET /message?role=ios`, `GET /hot`, `GET /inspector/device?name=iPhone%2017%20Pro%20Max&app=org.ferrobase.e2e.fixture&device=<hash>&profiling=false`, each with `Origin: http://localhost:8081`. On `/hot` the stock HMRClient sent `{"type":"log-opt-in"}` and `{"type":"register-entrypoints","entryPoints":["http://localhost:8081/index.bundle?…"]}`. No frame on `/message`.
  - Android: `GET /message?device=sdk_gphone16k_arm64%20-%2017%20-%20API%2037&app=org.ferrobase.e2e.fixture&clientid=BridgelessDevSupportManager` (no `Origin`), `GET /hot` with `Origin: http://10.0.2.2:8081`, `GET /inspector/device?…` (no `Origin`). The same two `/hot` frames. No frame on `/message`.
  - Both ask for `/inspector/device` again and again, and LogBox posts `POST /symbolicate` and asks for `/assets/...?platform=<p>&hash=<h>` (the LogBox images and the app's `assets/logo.png`).
- The red screen of the JSON error (`out/spike-dev-<platform>/red.png`): iOS shows only `message` (`app/index.tsx: the spike failed this build on purpose`), with Dismiss, Reload, Copy, Extra Info; no `errors[].description`, `filename` or `lineNumber`. Android shows `The development server returned response error code: 500`, the URL, and `Body:` with the whole JSON as raw text.
- Facts for later tasks:
  - API 37 has the runtime permission `ACCESS_LOCAL_NETWORK` ("nearby devices"). Its prompt paused the debug app before its first request, and no event of the runner ends that wait (the app does not end). The runner installs with `adb install -g` (Maestro's `launchApp` grants it in `run.sh`). Spec 12 (`dev device`) and the owner's checklist must name it.
  - Another app on the shared AVD (`org.tinycld.app`, a debug build of another project) opened `/message` on port 8081 while the spike ran.
  - The Android debug APK with four ABIs (473 MB) did not install on the AVD (6 GB data, `INSTALL_FAILED_INSUFFICIENT_STORAGE`); the debug binary is now arm64-v8a only (149 MB).
Consequence: none for stage 1. Spec 4 (P7), 7 (the stock requests, `bytecode=hermes`, `/inspector/*`, the JSON error, the `/message` row) and 16 (`reload` by `/message`) are corrected to what was seen.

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

Review 3 (2026-12-11), the text for Hermes:
- (Replaced by Review 7, below.) The module scope was a strict function, and a patch started with `"use strict";`.
- Only the runtime's own `import()` is rewritten; another `import()`, a top-level `await`, and a missing or second marker are errors (`native::swc::tests`).
- `n2_the_fixture_chunk_runs_in_the_hermes_vm_up_to_the_native_modules`: the lowered chunk of the real fixture runs in the host VM through the prelude, the dev runtime and the modules, up to React Native's set-up; the one uncaught error is `Invariant Violation: __fbBatchedBridgeConfig is not set, cannot invoke native modules` (the host VM has no native modules), at `setUpDefaultReactNativeEnvironment`.

Review 7 (2026-12-11), the text for Hermes:
- The step adds no strict mode, to the chunk or to a patch, as the production IIFE (its first statement is no directive). The `"use strict"` of Review 3 made the `__commonJS` body of a sloppy package strict, in dev only. `n2_a_sloppy_commonjs_package_runs_sloppy_in_the_hermes_vm` prints `this=object leaked=number callee=function esm=sloppy`; the plain fixture prints `... lazy-default sloppy`; `n2_a_lowered_patch_adds_no_strict_mode_in_the_hermes_vm` prints `patch strict false`.
- Rolldown's dev chunk puts the code of an ESM module at the level of the chunk, with no factory, and a patch's factories have no directive. So "strict mode only for ESM modules" has no place to stay: ESM code runs sloppy, as in the production IIFE.
- A legacy octal number in a package is refused by Rolldown's own parse (`'0'-prefixed octal literals and octal escape sequences are deprecated`), in the dev build and in the production build alike. The text step reads the chunk with no error that only strict mode gives, so it does not add that refusal.
- A patch whose factory is `async` (a module with top-level `await`) is refused when it is lowered (`n2_a_patch_with_a_top_level_await_is_refused`).
- A computed `import()` in a package becomes a rejected promise that names the module; in app source it stays an error (`native::swc::tests::a_computed_import_in_a_package_throws_at_run_time`).
- Task 5 found two checks that the markers of Task 2 broke, and fixed them: `react_compiler.rs` `the_lab_page_is_one_file_in_three_places` (the marker of `app/memo.tsx` is gone; the facts tests find that route by `opted-out-tick`), and `babel_reference.rs` (the known-difference records of `depfix.tsx`, `location.tsx` and `queue.tsx` now have the marker lines and hashes). The new route `app/dev.tsx` (marker `MARKER_DEV`) is in the Babel reference (`files.txt`, `counts.json`).
- `n2_the_runtimes_import_runs_through_the_shells_load`: the rewritten `DevRuntime.loadLazyChunk` runs the payload through the stand-in shell's `load` (`lazy 7`).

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

State: Proved (Task 5, 2026-12-11) on the iOS simulator and the Android emulator.
Evidence:
- `e2e-native/spike/dev-spike.sh ios refresh` and `android refresh`: each `<platform> refresh: 10 checks ok, 0 failed` (results in `e2e-native/out/spike-dev-<platform>-refresh/`; the scratch server `crates/ferrobase/examples/native_dev_spike.rs` with `--fast-refresh`; the lab `e2e-native/fixture/app/dev.tsx`; the flow `e2e-native/maestro/dev-spike-refresh.yaml`). The same devices and debug binaries as N1.
  - The server printed `{"changed":"app/dev.tsx","url":"/__ferrobase/dev/payload/1/hmr_patch_0.js","seq":1}`, then `{"patch":"/__ferrobase/dev/payload/1/hmr_patch_0.js"}` (the device fetched the patch).
  - The log, on both platforms: `[fixture] dev-lab mounted 1`, `[fixture] spike-apply refresh`, no `spike-apply-failed`, no line of `ERRORS`, the start line one time, and no `dev-lab mounted` line after the `spike-apply` line. The flow saw `DEV_LAB_TEXT_B` and `count:3`.
- The red run (before the server's paths): `FAIL refresh: the server did not start: {"runner":"server-ended","code":1}` (`Error: unknown argument --fast-refresh`).
- The eval function: neither device has `globalThis.globalEvalWithSourceUrl` (`[fixture] eval globalEvalWithSourceUrl=undefined` on iOS and Android). The stand-in shell's `load` runs a patch with an indirect `eval` and a `//# sourceURL=` line, and the eval works on both.
- The signature of `applyJs` in `crates/ferrobase-build/src/dev/runtime.js` (merge of `web-dev-5d` at `82fa961b`): `async applyJs({ url, seq, changedIds })`, which returns `'refresh' | 'none' | 'reload'`, loads the patch with `shell.load(url)`, and is set on the shell in the runtime's constructor (`this.shell.applyJs = (js) => this.applyJs(js)`). It is the contract of the brief; no difference.
- React's StrictMode of a dev build runs the lab's mount effect two times at the mount (`dev-lab mounted 1`, then `dev-lab mounted 2`, both before the update, with the state kept). So check 4 is "no mount line after the update", not "no `mounted 2`" (the first run on iOS failed that check for this reason).
- The patch half of the run-time test of Task 2 Step 5: `n2_a_lowered_patch_runs_through_apply_js_in_the_hermes_vm` (the plain fixture's `loop.js` accepts itself; the VM prints `applied refresh 0,1,2,3` after the chunk's own line).
Consequence: none. Stage 2 stays.

## N4: the native preamble runs before React Native's renderer, with one copy of react-refresh

State: Proved: the build half (Task 4, 2026-12-11) and the device half (Task 5, 2026-12-11), with a changed check of the device half (below). The device half proves that React Native commits through the refresh hook that the preamble made (`same=true` and a commit through that hook). The proof that a refresh keeps the state is N3, not N4 (Review 7, item 6).
Evidence of the device half (Task 5, the runs of N3):
- Both platforms: `[fixture] refresh-hook same=true renderers=0`, then `[fixture] refresh-hook commit renderer=0`, and the update gave `refresh` with the state kept.
- `renderers=0` is not a refutation. With no DevTools hook before it, `injectIntoGlobalHook` of react-refresh 0.14.2 makes its own hook, whose `inject` keeps no renderer in `renderers` (`react-refresh/cjs/react-refresh-runtime.development.js:411-421`); it keeps the renderer in its own `helpersByRendererID` (`:435-441`). So the plan's check `renderers` of 1 or more cannot pass with a stock debug binary. The lab now logs the first commit through the hook's `onCommitFiberRoot` (`refresh-hook commit renderer=<id>`): React Native's renderer commits through the hook that the preamble made. With `same=true`, that commit proves the device half: React Native commits through the refresh hook. (The refresh that kept the count is the proof of N3.)
Evidence of the build half:
- `crates/ferrobase-build/tests/native_dev_facts.rs`, for iOS and Android in each test:
  - `n4_the_preamble_runs_before_react_natives_module`: `start_plain_for_tests` on `tests/fixture-native-dev-order` with `fast_refresh: true`; the lowered chunk runs in QuickJS after the head line; the result is `[["inject","react-native","entry"],true,"object"]` (the run order, then `__ferrobase_refresh_hook === __REACT_DEVTOOLS_GLOBAL_HOOK__`, then the type of the kept hook);
  - `n4_the_bundle_has_one_copy_of_react_refresh`: on the fixture copy, 1 module of the engine's graph is `react-refresh/cjs/react-refresh-runtime.development.js` (the preamble's runtime and React Native's `setUpReactRefresh` resolve to one file);
  - `n4_the_footer_is_only_in_app_and_package_source`: `.ferrobaseEnd()` is in the module `app/index.tsx`, and in none of the modules of `node_modules` (more than 100);
  - `n4_with_fast_refresh_off_the_chunk_has_no_refresh_code`: no `$RefreshReg$(`, no `.ferrobaseEnd()`, no preamble id, no `__ferrobase_refresh_hook`.
- `native::entry::tests::n4_the_preamble_is_the_first_import_of_the_native_entry` (a unit test, because `entry_module` is internal to the crate): in dev mode with Fast Refresh, the entry text starts with `import "virtual:ferrobase-native-preamble";`, and the rest is the text with Fast Refresh off.
- The red run: the test file did not compile (`no method named refresh_copies_for_tests found for struct DevNative`).
- The preamble finds `react-refresh/runtime` from the directory of `react-native` (`dev_stubs::native_refresh_runtime`), not from the app first as on the web: it is the copy that React Native's own set-up loads.
- The native preamble sets `$RefreshSig$`, and `$RefreshReg$` through `__rolldown_runtime__.setRefresh` (as the web preamble of 5d Task 27), not with a statement of its own.
- `start_plain_for_tests` now builds the virtual entry too: the preamble import (with Fast Refresh), then an import of the plain entry by its path. The N2 tests still pass (14 passed in the file).
Consequence: none.

## N5: the time and the memory of the first native dev build of the app of 300 routes

State: Proved (Task 6, 2026-12-11): each number is far below the limits of question 2 (20 s for a first build; 4 GB for the process with three engines).
Evidence: `crates/ferrobase-build/tests/native_dev_numbers.rs` (`#[ignore]`), `cargo test --release -p ferrobase-build --test native_dev_numbers -- --ignored --nocapture --test-threads 1`. The machine: Apple M4 Pro, 14 cores, 48 GB, macOS. The generated app of 300 routes (seed 1, `support/generate_app.rs`, with the example's `node_modules`), Fast Refresh on, React Compiler from the app. The median of 3 runs. A first build of one run has 333 modules of `app/` in its chunk (each route and layout; no lazy route).

| Number | iOS | Android |
|---|---|---|
| First build (`DevNative::start`) | 720 ms | 736 ms |
| Resident size of the test process after it | 702 MiB | 705 MiB |
| Chunk (not lowered) | 8,813,104 bytes, 2,199 modules | 8,175,674 bytes, 2,065 modules |
| Lowering step of the chunk (`lower`) | 384 ms | 359 ms |
| Lowered text | 11,346,739 bytes | 10,423,019 bytes |
| One change of `lib/components/c00.tsx` (the task, with the lowering of the patch) | 337 ms | 177 ms |
| The patch | 282,403 bytes | 282,403 bytes |
| The lowering step for a text of the patch's size (`lower_patch` of the lowered patch) | 3 ms | 3 ms |

The values are of the last run of the file. The two runs before it gave first builds of 607 to 812 ms, lowering steps of 301 to 308 ms, and changes of 257 to 260 ms: the times move by about 30 %, the sizes do not move.

The process with the web engine and both native engines of the same app (`n5_two_native_engines_and_the_web_engine`): 1,287 MiB after the three first builds, 1,313 MiB after 50 changes of the shared component (each engine ran each change; an earlier run: 1,268 and 1,309 MiB). The limit is 4 GB.

The device number (the small fixture, not the app of 300 routes; the scratch server; one run for each platform): from the `GET /index.bundle` request on the server (the host's clock, the `ms` field of the request line) to the start line of the app (the device's clock, `at=` in the start line), iOS simulator 1,327 ms, Android emulator 3,144 ms (`e2e-native/spike/dev-spike.sh <platform>`, the line `n5 <platform>_request_to_start`). The simulator's clock is the host's; the emulator's is set from the host, so the Android number can be off by the offset of the two clocks.

Decision B6 stays: `Always`, the lowering step at a bundle request.
Consequence: none. The later options (Hermes bytecode in dev, lazy routes) are not needed for these limits.

## N6: the source map of a native dev bundle and of a patch gives the right source line

State: Proved (Task 7, 2026-12-11), with line and column, through React Compiler, codegen, the Flow strip, worklets and the lowering step.
Evidence:
- `crates/ferrobase-build/tests/native_dev_facts.rs`, 7 passed (iOS, `maps: true`, on the fixture copy). Each test finds the generated place of a marker string in the bundle as a phone gets it (the head line, then the lowered text of `lower_mapped`) and reads the source name and line from the map:
  - `n6_a_throw_in_a_compiled_component_maps_to_its_line`: `app/memo.tsx`, the line that the test added in `Compiled` (React Compiler compiles it);
  - `n6_a_throw_in_a_worklet_file_maps_to_its_line`: `app/worklet.tsx` (React Compiler with the worklet directives, then the worklets transform);
  - `n6_a_line_of_a_flow_file_maps_to_its_line`: `lib/flow-sample.js` (`// @flow`, a typed function), line 3; the types are gone;
  - `n6_a_codegen_spec_file_still_maps`: the name `"RNSScreen"` of the view config in the module of `react-native-screens/src/fabric/ScreenNativeComponent.ts` maps into that file;
  - `n6_a_patch_maps_through_the_lowering_step`: a patch of `app/memo.tsx` and its map (`Patch::map`), to the added line;
  - `n6_the_head_line_and_the_notice_line_move_each_line_by_two`: line 2 is the notice line, the marker of `app/index.tsx` maps to its line, and no token is on line 1 or 2;
  - `n6_no_source_name_is_absolute_or_has_two_dots_at_the_start_for_an_app_file`: the sources have `app/index.tsx`, `app/memo.tsx`, `app/_layout.tsx` and `lib/app-log.ts`, none is absolute, and no app file has a `../` name (the names come from the web build's `map_path_transform`).
- `native_swc.rs` `the_production_text_of_each_step_is_unchanged`: the mapped form of each step prints the text of the production form, for each Flow file of `fixture-flow-strip-expected` (451), each spec of `fixture-codegen-expected` that has a view config, and two worklet samples. The production bundle ids of `tests/native.rs` do not change.
- Unit tests `native::maps::tests` (the join, the head lines).
- The red run: `error[E0432]: unresolved import ferrobase_build::lower_mapped`.
- One change was needed: the codegen makes the view config with no source place, so the module of a spec had no mapping at all (the first run: the name mapped to the module before it, `react-native-screens/src/core.ts`). In the mapped form only, each node that the codegen made gets the place of the default export that it replaces (`swc::place_generated_code`): the view config maps to the line and the column of the `export default codegenNativeComponent` statement (Review 7, item 7: `n6_a_codegen_spec_file_still_maps` checks both). Each generated property has that one place, not a place of its own; the code that the app wrote keeps its exact place.
- A module that only One's dependency patches change (`crate::depfix`, files of `node_modules`) gives no map from the hook, so Rolldown has no mappings for it. No test reads such a module.
Consequence: none. Stage 3 stays (Tasks 26 and 27).

## Other records

- The TLS crates: each name and version that Task 31 Step 1 added to the vendored registry (the pins are `rustls` 0.23.48, `tokio-rustls` 0.26.6, `ring` 0.17.14, `rustls-webpki` 0.103.17, `rustls-pki-types` 1.16.0, `time` 0.3.47, `rcgen` 0.14.12, `x509-parser` 0.18.1; the other crates come from the scratch lock file).
  - Task 31 (2026-12-11): one `cargo fetch` with the network, on a scratch package with the eight pins (`CARGO_HOME=$HOME/code/vendor/cargo`), downloaded `rcgen` 0.14.12, `x509-parser` 0.18.1, `yasna` 0.6.0, `pem` 4.0.0, `asn1-rs` 0.7.2, `asn1-rs-derive` 0.6.0, `asn1-rs-impl` 0.2.0, `der-parser` 10.0.0, `oid-registry` 0.8.1, `rusticata-macros` 4.1.0, `bit-vec` 0.9.1, `deranged` 0.5.9, `num-conv` 0.2.2, `powerfmt` 0.2.1, and also `cc` 1.14.0, `find-msvc-tools` 0.1.18 and `tokio` 1.54.2 (versions that the workspace lock does not use). The scratch lock has no `aws-lc-rs` and no `aws-lc-sys`; `cargo build --offline` of the scratch package passed.
  - The workspace lock got these packages (all offline): `asn1-rs` 0.7.2, `asn1-rs-derive` 0.6.0, `asn1-rs-impl` 0.2.0, `bit-vec` 0.9.1, `der-parser` 10.0.0, `deranged` 0.5.9, `num-conv` 0.2.2, `oid-registry` 0.8.1, `pem` 4.0.0, `powerfmt` 0.2.1, `rcgen` 0.14.12, `ring` 0.17.14, `rusticata-macros` 4.1.0, `rustls-pki-types` 1.16.0, `rustls-webpki` 0.103.17, `synstructure` 0.13.2, `time` 0.3.47, `time-core` 0.1.8, `time-macros` 0.2.27, `untrusted` 0.9.0, `x509-parser` 0.18.1, `yasna` 0.6.0, `zeroize` 1.9.2, and `windows-sys` 0.52.0 with `windows-targets` 0.52.6 and its eight `windows_*` 0.52.6 crates (for `ring` on Windows). `cargo tree -p ferrobase -d` shows no second `ring` and no second `rustls-pki-types`; `cargo tree -p ferrobase -i aws-lc-rs` matches no package.
  - Only the crates that Task 31 uses are in `[workspace.dependencies]`: `rustls-pki-types`, `rustls-webpki`, `time`, `rcgen`, `x509-parser`. Cargo 1.100 warns about a workspace dependency that no crate uses (`unused_workspace_dependencies`), so `rustls` =0.23.48, `tokio-rustls` =0.26.6 and `ring` =0.17.14 are added in Task 32, which uses them (all three are in the vendored registry). `x509-parser` is a normal dependency, not a dev-dependency: `DevCa::load` reads the end date and the public key of `ca.pem` with it (it is already a dependency of `rcgen` with the feature `x509-parser`). `nix` gets the feature `user` (`getuid`, for the owner check of the CA directory; no new crate).
- The commit id of `web-dev-5d` at each merge (the section `## Base`, which Task 1 adds).
- Each test that is a guard with no red run (Tasks 8, 10, 17).
- uniwind: its native runtime takes a second registration (Task 24, 2026-12-11). State: Proved. `native_dev_shell.rs` `uniwinds_native_runtime_takes_a_second_registration` runs uniwind 1.14.0's own `dist/common` runtime in QuickJS (stand-ins for React Native, `culori` and `react`) with the dev style module of build 1, then of build 2 (one more class, `pt-[37px]`): the store resolves the new class and the old one (`p-4`). The cause: `Uniwind.__reinit` of dev mode takes a new fingerprint and `UniwindStore.reinit` replaces the stylesheet and notifies all listeners (`__DEV__`). The module with the same fingerprint is a no-op. The test passed at once (a fact test).
- The order of a hot update (Task 24): the walk of the dev runtime (`runtime.js` `walk`) pops its starts from the end, so the module that runs first is the LAST of `changedIds`. The plan said "the order of `changedIds`" and "the style module first". The session puts the style module last (`style_module_runs_first` in `session/native.rs`), which makes it run first.

## Base

- Task 1 (2026-12-10): merged `web-dev-5d` at `e90cf9a2` (it contains the 2c merge `a74dff4c` and `origin/main`) into `native-dev-5e` at `79f1ebc7`, with no conflict. The merge commit is `fc7d596c`.
- Task 5 (2026-12-11): merged `web-dev-5d` at `82fa961b` (5d Task 28 `applyJs`, the Review 29 fixes up to `19455000`, and `a44ef430`, `82fa961b`) into `native-dev-5e` at `234f14b8`, with no conflict. The merge commit is `a26379f9`. Then `dev_runtime` (27 passed) and `native_dev_facts` (17 passed) ran green in this worktree. The merge brought one clippy warning of 5d's `crates/ferrobase/src/dev/session.rs` (`type_complexity` of `ThreadHooks::first_build`); Task 5 gives that field a type alias (`FirstBuildHold`), a one-line change that the 5d lane may make too.
- Part B, during Task 9 (2026-12-11): merged `web-dev-5d` at `10fbf894` (`d50d8cb4`: the dev runtime reads `globalThis.__ferrobase_refresh__` when it first needs it) into `native-dev-5e` at `4b70c1ec`. The merge commit is `7bea26c1`. Two conflicts, resolved: `crates/ferrobase-build/src/dev/preamble.rs` (5d's `runtime_file` that needs the development build, kept `pub(crate)` for the native preamble) and `crates/ferrobase/src/dev/session.rs` (5d's `FirstBuildHold` alias stays; the alias of Task 5 is gone, so one stays). With the merge, the native preamble sets `globalThis.__ferrobase_refresh__` and no longer calls `setRefresh` (plan correction 4, option (a)). Then `dev_runtime` 29, `dev_engine` 29, `dev_facts` 74, `native_dev_facts` 27, `native_dev` 3, `native` 22, `dev_session` 43, `dev_socket` 18, `dev_backend` 22, `dev_command` 19 and the lib 189 passed. N3 and N4 on devices were not run again (no device run in this round).
- The 5d tasks 27 to 31 that the base had at Task 1: Task 27 only (`947474e3`, the refresh transform, the dev footer and the preamble: `crates/ferrobase-build/src/dev/preamble.rs`, `pub(crate) mod preamble`). Tasks 28 to 31 are not in the base: `grep -n applyJs crates/ferrobase-build/src/dev/runtime.js` gives no line. So the patch half of the run-time test of Task 2 Step 5 moves to Task 5, and Task 5 moves to the start of part C unless a later merge brings 5d Task 28 before the end of Task 4.
