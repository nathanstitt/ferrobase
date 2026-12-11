# Part 5d: facts that the spikes proved

Each section has the form of the plan `docs/plans/2026-12-07-build-5d-web-dev.md`, part A. The tests are in `crates/ferrobase-build/tests/dev_facts.rs`, run on Linux with `rolldown` and `rolldown_dev` 1.3.2.

## U4: the web plugin of the product runs under the engine

State: Proved, with the rule D35 of the spec for a missing export.

Evidence:

- The engine runs the plugin:
  - `u4_the_first_build_has_the_entry_the_css_stub_and_an_asset`: the virtual entry (One's route table, `registerModule(`), the CSS stub modules (`css_files` is the one CSS file), an asset in the memory sink (`assets/logo-<hash>.png`), and no file written into the app.
  - `u4_r3_a_changed_file_gives_a_patch_and_the_output`: a patch with `seq` 1, `registerFactory(` and the new text, and the output.
  - `u4_r4_the_same_bytes_give_noop`: the same bytes again give `Noop`.
  - `u4_r5_a_syntax_error_then_the_fix`: one `syntax_error` in `app/index.tsx`, line 1; the fix gives a patch with `seq` 2.
  - `u4_the_env_report_is_of_each_task`: `env_not_public` in the task that reads the file, and not in a later task.
  - `u4_with_no_client_the_engine_gives_no_update`: with no registered client, a task gives no update.
  - `u4_a_full_build_in_the_same_engine_reads_a_new_route`: `trigger_full_build` loads the virtual entry again, with the new route.
  - `u4_a_removed_css_import_drops_the_stylesheet`: after an import of a CSS file is removed, the next task has no CSS file. (`build_end` leaves out a CSS file that no import reaches.)
- A missing export, in a run with shims. Rolldown reports it only as `SHIMMED_EXPORT`, with the exporter and the name and no importer: the link stage matches the import to a shim (`rolldown-1.3.2/src/stages/link_stage/bind_imports_and_exports.rs:2112`, `shim_missing_export` at :2161-2180) and pushes `MISSING_EXPORT` only for `NoMatch` (:1688). `ShimmedExport` has no `id()` (`rolldown_error-1.3.2/src/build_diagnostic/events/shimmed_export.rs`). The shim names the module that the import names, also when that module has the name through `export *` from another module. The dev build therefore finds the importers in the engine's graph and parses them (`src/dev/exports.rs`, rule D35). It gives the diagnostics of `ferrobase build`, with the same code, message, file, line and column:
  - `u4_the_missing_exports_of_app_code_are_the_errors_of_production`: six errors, equal to those of `ferrobase build` for the same app: a named import, the same name with `as` in a second importer, a default import, a re-export (`export { gone } from`) with an error in the re-exporter and one in the module that imports the name from it, and a name that is missing behind `export *`. A type-only import in the same app gives nothing.
  - `u4_a_missing_export_of_a_dependency_is_shimmed_and_one_of_app_code_is_an_error`: the error `"nope" is not exported by "lib/y.ts", imported by "lib/x.ts".` at `lib/x.ts:1:10`, and the missing export of the dependency as an error too, with no warnings: `ferrobase build` runs with no shims first, and that run fails with every missing export as an error and gives none of its warnings.
  - Fix round 1 of the review (the probes of the review, each now equal to `ferrobase build`): `u4_a_name_missing_behind_export_star_of_a_re_export_is_the_error_of_production` and `u4_a_name_of_a_dependency_lost_behind_export_star_of_a_re_export_is_the_error_of_production` (the walk follows `export *`, with a guard against cycles; before the fix the error at the importer was lost), `u4_a_computed_namespace_member_is_the_warning_of_production` (`ns['nope']`), `u4_a_member_of_a_re_exported_namespace_is_the_warning_of_production` (`export * as ns`), `u4_a_parameter_that_shadows_a_namespace_is_no_warning` (Oxc's scope analysis), `u4_a_namespace_member_beside_a_missing_export_of_app_code_is_as_production` and `u4_a_namespace_member_beside_a_missing_export_of_a_dependency_is_as_production` (no `import_is_undefined` when the run with no shims fails), `u4_a_re_export_chain_of_a_dependency_is_as_production` and `u4_a_missing_export_of_app_code_beside_one_of_a_dependency_is_as_production` (a missing export of a dependency is an error when one of app code is). The 32 probes `p01` to `p24` of the review all give the diagnostics of `ferrobase build` (run on the Mac, through `lazy` of the home page). Each shim is a root of the walk, and a root that gives no diagnostic is one itself, so no shim passes with no report.
  - `u4_a_missing_export_of_a_dependency_is_the_warning_of_production`: a warning at `node_modules/thirdparty/index.js`, equal to that of `ferrobase build`.
  - `u4_a_namespace_member_that_is_not_exported_is_the_warning_of_production`: `ns.absent` is the warning `import_is_undefined`, as `ferrobase build` gives it; no error.
  - `u4_a_type_only_import_of_a_missing_name_is_no_error`: `import type { T }` and `import { type U }`: nothing in both builds.
  - `u4_two_importers_of_one_missing_name_are_two_errors`, `u4_a_name_missing_behind_export_star_is_an_error_at_the_importer`, `u4_the_importer_fixed_gives_no_error_and_the_fixed_route`, `u4_the_exporter_fixed_gives_no_error_and_the_fixed_route`.
  - Unit tests of `dev::exports`: a shim of app code with no importer found is an error that names the exporter; a shim of library code with no importer found stays a warning.
- Cost (`u4_the_parses_of_a_missing_export_in_the_app_of_300_routes`, a measurement): one missing name of `lib/m02.ts` in the app of 300 routes gives 34 parses in its first task (the 34 importers of the module), and 1 in a later task that changes the importer again (the cache holds the text of each module that it parsed).
- Since Task 2 the routes are lazy (U3). The U4 tests open the routes that they read as a page does (`DevWeb::lazy`, then `DevWeb::delivered`), and the diagnostics of a route come from its lazy compile. The cost measurement opens each route first, so the graph is the whole app.

Consequence: none for the later tasks. The plan records the corrections of Task 1 after its Step 6.

## U3: lazy routes with the web plugin

State: Proved.

Evidence (`crates/ferrobase-build/tests/dev_facts.rs`, with `dev_mode.lazy: Some(true)`):

- `u3_the_entry_has_no_route_code_and_asks_for_it`: no file of the first build holds the code of a route; the entry holds `requestLazy(`. The plugin's `transform` hook skips the proxy modules (Rolldown's template), so `transformed` holds no proxy id.
- `u3_a_lazy_route_is_factories_for_one_client`: `lazy` for `app/notes/[id].tsx` gives `registerFactory(` with the route's code, the name `lazy_compile_<n>.js` and a map that names the route. `lazy_ids()` is one id for each route file, each with `?rolldown-lazy=1`.
- `u3_an_unknown_id_is_refused_and_no_file_is_read`: `/etc/passwd?rolldown-lazy=1`, `<app>/package.json?rolldown-lazy=1`, a module that is no route, and a route id with no query give `LazyError::Unknown`; no later task transforms them.
- `u3_a_json_and_a_text_import_work_in_a_lazy_chunk`: the plugin's `load` turns `.json` and `.txt` into JavaScript in dev mode; the chunk holds both texts, and a named import of a JSON key is no missing export (each key is a named export, as Rolldown makes it in production).
- `u3_the_css_of_a_lazy_route_is_in_the_output_of_its_compile`: the first build has no CSS file; the output of the lazy compile of the layout has its CSS file.
- `u3_a_changed_route_file_that_no_client_ran_is_in_the_next_lazy_chunk`: the change task builds, and the next lazy chunk has the new text.
- `u3_the_read_rule_judges_a_lazy_compile`: a route that imports `../.env` gives `LazyError::Failed` with `file_refused`, and no absolute path.
- `u3_a_missing_export_in_a_lazy_route_is_the_error_of_production` (rule D35): the first build is `Ok` (it reads no route); `lazy` gives the error of `ferrobase build` at the importer. The lazy compile links nothing (`rolldown-1.3.2/src/hmr/hmr_stage.rs:633`, `compile_lazy_entry`), so it gives no `SHIMMED_EXPORT`. After the compile, the engine queues a rebuild (`rolldown_dev-1.3.2/src/dev_engine.rs:447`, `notify_module_changed`; `bundle_coordinator.rs:148`). `DevWeb::lazy` waits for that rebuild (`ensure_latest_bundle_output`) and judges it as a task: its errors are the errors of the lazy compile, and its output and warnings are in `LazyChunk`.
- `u3_a_missing_export_of_a_dependency_in_a_lazy_route_is_the_warning_of_production`: the warning of `ferrobase build`, in `LazyChunk::warnings`.
- Engine behaviour that the tests show: a route file that changes enters the engine's graph in that task, also when no page asked for it (the incremental build loads each changed file). A patch that a page did not report as run (`delivered`) is carried again by the next task.
- Cost (`u3_the_time_of_a_lazy_route_in_the_app_of_300_routes`, a measurement, release build on the Linux machine): start 806 ms; one `lazy` call (the compile and the rebuild that it waits for) 426 ms for the first route and 391 ms for the 334th; 121 s for all 334 route files. A debug build takes about 3 s for each call.

Consequence (the corrections after Task 2 in the plan):

- A route is not in the build until a page asks for it or its file changes: its errors, its CSS files and its assets come from `DevWeb::lazy`. Tasks 12, 13, 21 and 23 use `LazyChunk::output` and `LazyChunk::warnings`.
- The observer client of Task 12 holds no route, so its update does not say what a page with a route gets.
- Each first visit of a route waits for one rebuild of the app (about 0.4 s in the app of 300 routes).

## U1: a hot update in a browser keeps the state of a component

State: Proved (macOS and Linux, Chromium of Playwright; the Linux run was made in Task 4).

Evidence: `e2e/spike/dev-spike.spec.ts`, `u1 a changed component keeps its state`, with the scratch server `crates/ferrobase/examples/dev_spike.rs` (release build) on a copy of `e2e/fixture-dev` and the example's `node_modules` (One 2.24.0, React 19.3.0, `react-refresh` 0.14.2):
- the page clicks `inc` three times (`count:3`) and sets `window.__stay`;
- `app/Counter.tsx` changes `count:` to `clicks:`;
- the page reports `{ build: 2, result: 'refresh' }` in the event `ferrobase:dev`, shows `clicks:3`, and `window.__stay` is still 1 (no reload).

How it works:
- The dev build of the spike has Fast Refresh: the refresh transform (`jsx.refresh`, with `development`) and React's development builds (`process.env.NODE_ENV` and `__DEV__` of development).
- The dev footer `;import.meta.hot.ferrobaseEnd();` is after the last line of each source module (`react_compiler::is_source`), after the compiler step.
- The preamble `virtual:ferrobase-preamble` is the first import of the entry: it puts `react-refresh/runtime` (from the app, else from the directory of `react-native`) into React's global hook and sets `$RefreshReg$` and `$RefreshSig$`.
- The first runtime (`crates/ferrobase-build/src/dev/runtime.js`) registers each component with `<module id> <name>` and notes its module as a component module. For an update it imports the patch and runs each changed component module again. Any other changed module that the page ran reloads the page. Then it calls `performReactRefresh()`.
- The page in the test held the route through a lazy chunk (U3), and the server put the delivery report at the end of each lazy chunk and patch.
- In this first runtime, `$RefreshReg$` and `$RefreshSig$` are no-ops from the start of Rolldown's runtime module until the preamble runs. A library module that runs before the preamble registers nothing, as spec 11 says for `node_modules`.

Consequence: none. Stage 2 (Tasks 27 to 31) may start after U2 and U5.

## U2: the preamble runs before react-dom starts

State: Proved (macOS and Linux, Chromium of Playwright). In the same Linux run, the test of U1 passed too.

Evidence:
- `crates/ferrobase-build/tests/dev_facts.rs:1172`, `u2_the_preamble_is_the_first_import_of_the_entry`: in the entry of a build with `fast_refresh: true` (`tests/fixture-routes`), the first `injectIntoGlobalHook` and the preamble's call `.injectIntoGlobalHook(window);` come before the line `registerModule("…/node_modules/react-dom/client.js", …)`. The id of `react-dom/client` in the output is the path of the file, relative to the output directory. With the preamble import put last in the entry (a mutation, then removed), the test fails: `injectIntoGlobalHook at 3807973, the registration of react-dom/client at 2477247`.
- `e2e/spike/dev-spike.spec.ts:90`, `u2 the hook exists before react-dom starts`, with the scratch server on `e2e/fixture-dev`: after the page shows `count:0`, `window.__hookInjected` is `true` (the preamble sets it after `injectIntoGlobalHook(window)`), and `__rolldown_runtime__.refresh._getMountedRootCount()` is more than 0. With the preamble import put last (the same mutation), the page still shows `count:0`, but the count is 0.

Why the page check is the mounted-root count, not `__REACT_DEVTOOLS_GLOBAL_HOOK__.renderers.size`:
- `react-dom` (React 19.3.0, development) calls `injectInternals` once, when its module starts. It gives its renderer to the hook (`hook.inject`) only when the hook exists at that time.
- When no DevTools are in the page, `injectIntoGlobalHook` of `react-refresh` 0.14.2 makes the hook. Its `inject` only returns the next id and puts nothing into `renderers`, so `renderers.size` is 0 also when the order is correct (the first run of the test showed 0).
- The refresh runtime wraps `inject` and keeps the helpers of each renderer that it got. It adds a root to its mounted roots at a commit only for a renderer with helpers. So a mounted root proves that `react-dom` found the hook when it started.

Consequence: none. The fallback of spec 22 (a separate refresh script before the entry) is not necessary.

## U5: the first patch of a shared component

State: Proved. The first patch carries the changed module and one other module (the virtual entry), not the modules that import the changed module. This is the same when the page opened one route or every route.

Evidence: `crates/ferrobase-build/tests/dev_numbers.rs`, `u5_the_first_patch_of_a_shared_component` (`#[ignore]`, release, `--ignored --nocapture`).
- The setup: the generated app of 300 routes (334 route files with the layouts), `fast_refresh: true`, the client `c1`. The page opens the routes and reports each chunk as delivered. Then the text of `lib/components/c00.tsx` changes two times.
- Two pages:
  - "home only": the page opened `app/index.tsx`, which imports `c00` through `lib/components/gallery.tsx`;
  - "every route": the page opened all 334 route files.
- The times are the medians of 5 runs ("home only") and 3 runs ("every route"), each with a new engine. Each machine ran one test at a time.

| Machine (load average at the start and end) | Page | Patch | Bytes | Modules carried | Task time, ms: median (low to high) |
|---|---|---|---|---|---|
| Mac, 14 cores (3.5 to 6.3) | home only | first | 94,126 | 2: `c00.tsx`, `\0virtual:one-entry` | 39 (38 to 42) |
| | home only | second | 2,904 | 1: `c00.tsx` | 38 (37 to 39) |
| | every route | first | 94,128 | 2: the same | 63 (63 to 64) |
| | every route | second | 2,906 | 1: `c00.tsx` | 64 (64 to 64) |
| Linux brokkr, 24 cores (26.6 to 121; the machine was busy with other work) | home only | first | 76,641 | 2: the same | 168 (165 to 188) |
| | home only | second | 2,826 | 1: `c00.tsx` | 166 (162 to 171) |
| | every route | first | 76,643 | 2: the same | 280 (276 to 365) |
| | every route | second | 2,828 | 1: `c00.tsx` | 293 (288 to 332) |

What the numbers show:
- The patch carries no importer of the changed module: not `gallery.tsx`, not `app/index.tsx`, no layout, and no other route. A page with 334 routes open gets the same modules as a page with one.
- The second patch has only the changed module (about 2.9 KB).
- The first patch also carries the virtual entry (about 74 KB on Linux, 91 KB on the Mac). The entry holds the route table, with an absolute path for each of the 334 routes (D31), so its size depends on the length of the app's path. The Mac's temporary directory is longer. After the page ran the first patch, the engine knows that the page holds the entry, so the second patch does not carry it. The page got the entry from the first build, not from a payload, so the engine had no record that the page holds it. That is the probable reason; it was not tested.

Consequence: none for the fallback of D14. No static `accept` is necessary. For Task 22: the engine has no record that a page holds the modules of the first build, so the first patch of each page carries the entry again (about 75 to 95 KB in this app). The size grows with the count of routes.

## The cost of a failed first visit (`Core::drop_route`, fix round 3)

Evidence: `crates/ferrobase-build/tests/dev_numbers.rs`, `drop_route_the_cost_of_a_failed_first_visit` (`#[ignore]`, release).
- The setup: the generated app of 300 routes. The page opened 324 of the 334 route files.
- Of the 10 other routes:
  - 5 get a missing export of app code and fail at their first visit. Each failed visit is a compile, the rebuild, and one full build.
  - 5 are good first visits.
- Then the test runs 5 full builds of the engine. A full build transforms 1,345 modules.

| Machine (load average at the start and end) | Failed first visit, ms | Good first visit, ms | Full build, ms |
|---|---|---|---|
| Mac (3.5 to 4.9) | 442 (435 to 465) | 77 (74 to 80) | 363 (358 to 370) |
| Linux brokkr (121 to 32.9, busy) | 863 (779 to 885) | 359 (347 to 374) | 491 (469 to 555) |

On each machine, a failed first visit costs about the time of a good first visit plus one full build.

## U6: a task transforms and compiles only the changed module

State: Changed. The `transform` hook runs only for the changed module, but it runs two times in each task. Before this task the compiler step counted both runs, so it gave each changed file two times. The step now counts a module that it reads again with the same text one time, and its tally is that of the task.

Evidence:
- `crates/ferrobase-build/tests/dev_facts.rs:1305`, `u6_a_task_transforms_only_the_changed_module`:
  - The first build transforms more than 10 modules and no route (the routes are lazy, U3).
  - The page opens `app/index.tsx`, which imports `lib/u6.ts`.
  - A change of `lib/u6.ts` gives `transformed == ["lib/u6.ts"]`.
- `crates/ferrobase-build/tests/dev_facts.rs:1329`, `u6_the_compiler_counts_are_of_the_task`, on a copy of `tests/fixture-react-compiler` with a cache directory:
  - The first task compiles 0 files, with 0 cache misses: it holds no route.
  - The page opens `app/memo.tsx`. A change of its text gives `transformed == ["app/memo.tsx"]`, `compiled_files == 1`, `cache_misses == 1`, `cache_hits == 0`, and one new file in the cache.
  - A second engine on the same cache: the page opens `app/memo.tsx`, and the file goes back to the text of the first visit. That gives `compiled_files == 1`, `cache_hits == 1`, `cache_misses == 0`, and no new cache file.
- Before the step changed, the second test failed: `compiled_files: 2`, `cache_misses: 2`, and each skipped function of `app/memo.tsx` was listed two times.

Why two runs:
- With `RebuildStrategy::Always`, a task of the engine is its HMR stage, then the rebuild. Each has its own partial scan of the changed module.
- `DevWeb` takes the step's report once for each task. Production takes it once for each bundle run, and a run reads each module once.
- With a cache, the second run reads the entry that the first run wrote. With no cache, the compiler runs two times for each changed file.

The change: `Step::run_marked` keeps, until `finish`, a set of each module id and a hash of its text. The second read of the same text gives the same module and adds nothing to the counts or the lists. Test: `crates/ferrobase-build/src/react_compiler.rs`, `a_file_read_again_with_the_same_text_is_counted_once`. `STEP_VERSION` is now 12, and its hash is recorded.

Consequence: none for the `built` event (spec 5): it keeps `reactCompiler`, with the counts of the task. A lazy compile gives no counts to its caller (noted for Task 12).

## U9: the source maps of a patch and of a lazy chunk

State: Proved, after one fix in the plugin. The fix is a dev footer with `map: null`.

Evidence: `crates/ferrobase-build/tests/dev_facts.rs`. Each test runs on a copy of `tests/fixture-react-compiler`, with React Compiler on and Fast Refresh on, so the dev footer is in the chain.
- `u9_a_lazy_chunk_maps_the_same_way` (line 1524): `app/memo.tsx` is a component that React Compiler compiles, with `throw new Error('U9_THROW')` on line 12. The chunk holds the compiled code (`.c)(7)`). The map of the lazy chunk gives `app/memo.tsx`, line 12, for the `throw`.
- `u9_a_patch_maps_a_line_of_a_compiled_component_to_its_source_line` (line 1569): the page holds the route. A change of line 7 gives a patch with the compiled code (`compiled_files == 1`), and its map gives `app/memo.tsx`, line 12.
- `u9_a_module_that_the_compiler_leaves_maps_the_same_way` (line 1537): `lib/u9.ts` has no component, so the compiler leaves it as it is. Its `throw` on line 4 maps to `lib/u9.ts`, line 4, in the lazy chunk and in a patch.
- No source of a map is absolute or starts with `..`. The lazy chunk's map has 267 sources (`app/…`, `node_modules/…`), and the patch's map has only `app/memo.tsx`. `dev.rs` renames nothing: Rolldown's names are already relative.
- A mutation check: with the footer put before the compiled code (in a line of its own), both compiled-component tests fail: the map gives nothing for the `throw`.

The fix:
- The plugin added the footer to a module that the compiler did not change with an omitted map. Rolldown takes that as a broken map (`SOURCEMAP_BROKEN`), and the module had no mappings in a lazy chunk or a patch. The third test failed: `None`.
- The footer path now returns `HookTransformOutputMap::Null` (Rollup's `map: null`: the edit moves no position), which is true for text after the last line (`crates/ferrobase-build/src/web.rs:626`).
- A module that the compiler changed already had the compiler's map, which the footer after the last line does not change.

Consequence: none. The maps of patches stay on.

## U8: the memory of a long session

State: Proved by the rule of the brief: on both machines the growth for each task from task 100 to task 200 is less than from task 10 to task 100. The resident size levels off on the Mac only; on Linux it grows more and more slowly, and the cause is glibc's allocator (below, group 3 fixes). Two stores grow by one entry for each task that adds a module, and they go to their owning tasks.

Evidence: `crates/ferrobase/tests/dev_numbers.rs` (`#[ignore]`, release, `--ignored --nocapture`).
- The session runs on a copy of the example app, with Fast Refresh on. The page `c1` opens the home page.
- `u8_two_hundred_changes`: each of 200 tasks writes `app/u8-<n>.png` (64 bytes) and changes `app/index.tsx` to import it in place of the image before. It also writes the counter into a comment and a string. Each task builds, and gives `c1` a patch with the counter.
- `u8_two_hundred_changes_of_text_only`: the control. Each task changes only the text, with no new module.
- `u8_a_thousand_changes_of_text_only`: the control, for 1000 tasks.
- `resident_bytes` is the resident size now (`ps`). `peak_resident_bytes` is `ferrobase::memory::peak_resident_bytes()`.
- The sizes below are medians of 3 runs, in MB (10^6 bytes).

Resident size, `u8_two_hundred_changes`:

| Machine (load average during the runs) | after 1 | 10 | 50 | 100 | 200 | MB per task, 10 to 100 | MB per task, 100 to 200 |
|---|---|---|---|---|---|---|---|
| Mac, 14 cores (53 to 114: the Mac was busy with other work) | 373.5 | 489.3 | 688.4 | 700.3 | 703.6 | 2.34 | 0.03 |
| Linux brokkr, 24 cores (12 to 26) | 385.6 | 606.9 | 790.6 | 850.6 | 917.0 | 2.71 | 0.66 |

Each rate in this file is the difference of the two medians of the table, divided by the count of tasks between them (for example Mac, 10 to 100: (700.3 − 489.3) / 90 = 2.34). The first text of this section had other rates (2.21, 2.75, 0.72 and 0.70), which do not follow from the medians; the review of Tasks 5 to 8 found them, and they are corrected here.

Peak resident size on the Mac (median): 373.5, 489.3, 688.4, 706.9, 712.0. On Linux the peak and the resident size are within 3 MB.

What the session keeps, after task n (the same in each run and on both machines):

| After task | 1 | 10 | 50 | 100 | 200 |
|---|---|---|---|---|---|
| `sink_files` | 2 | 11 | 51 | 101 | 201 |
| `sink_bytes` | 128 | 704 | 3,264 | 6,464 | 12,864 |
| `engine_modules` | 953 | 962 | 1,002 | 1,052 | 1,152 |
| `held_routes` | 1 | 1 | 1 | 1 | 1 |
| `resolution_importers` and `resolutions` | 672 and 2,567 | the same | the same | the same | the same |
| `parsed_modules` | 0 | 0 | 0 | 0 | 0 |

In the control (text only), every count stays flat: 1 sink file of 64 bytes and 952 engine modules.

Resident size of the controls (MB, medians of 3 runs for 200 tasks; one run for 1000):

| Machine (load) | after 100 | 200 | 500 | 1000 | MB per task, 100 to 200 |
|---|---|---|---|---|---|
| Mac, 200 tasks (31 to 62) | 621.6 | 627.0 | | | 0.05 |
| Linux, 200 tasks (7 to 9) | 807.2 | 863.7 | | | 0.57 |
| Mac, 1000 tasks (9.5 to 16) | 611.4 | 629.1 | 691.9 | 657.8 | |
| Linux, 1000 tasks (6 to 11) | 834.7 | 890.8 | 959.1 | 1,015.5 | 0.56 (200 to 500: 0.23; 500 to 1000: 0.11) |

What the numbers show:
- **The brief's rule:** the growth between task 100 and task 200 is less than between task 10 and task 100, on each machine (Mac 0.03 against 2.34 MB per task; Linux 0.66 against 2.71). So U8 is Proved, and no limit of engine tasks is necessary now.
- **The Mac** levels off at about 700 MB. Only the Mac levels off.
- **Linux** grows more and more slowly (0.23 MB per task from 200 to 500, 0.11 from 500 to 1000), and is at about 1.0 GB after 1000 tasks. The growth is the same in the text-only control, where every count of the session is flat. So it is not in a store of ours, the sink or the engine's module list.
- **The cause on Linux is glibc's allocator** (measured by the review of Tasks 5 to 8, not by Task 8). glibc gives each thread its own heap ("arena"), and memory that is free in an arena is seldom given back to the system:
  - with `GLIBC_TUNABLES=glibc.malloc.arena_max=1`, the resident size stays flat at about 360 MB over 1000 tasks;
  - a call of `malloc_trim(0)` frees 165 to 404 MB.

  So the growth is free memory that the allocator keeps, not memory that the session holds. Task 23 sets an arena limit (or uses another allocator) for the server on Linux, then measures U8 again.
- **The asset sink keeps each asset of the session** (one file for each task that imports a new asset, also after no module imports it). This is a defect for Task 12, as the brief says: `take_task` keeps only the assets of the modules of the current graph, with a test that an asset whose import was removed is not in `DevOutput::files` after the next task.
- **The engine's module list grows by one for each new module id** (each `u8-<n>.png`) and keeps the old ones. Rolldown keeps every module that the graph held (fix round 3 found the same for the module table). A full build reads the graph again from the entry. I did not measure whether it also empties this list. This is for Task 23: a long session that makes many new files grows by one module record each. It is not a count of tasks: the control's tasks add nothing.
- **The record of resolutions keeps only the current specifiers of each importer:** the entry of `app/index.tsx` held only `./u8-<n>.png` of the last task. It grows with the count of importers, not of tasks.
- **`held_routes` grows only with the routes that pages open.**
- **The parse cache of the importer search** has one entry for each module that had a missing export, replaced when the text changes. This session had none (0).

Consequence: none for Task 23's engine limit. Task 12 gets the rule for the sink (above). Task 23 gets the number for the engine's module list.

## U10: the file watcher as a change source

State: Proved on Linux (inotify) and macOS (FSEvents), with two corrections in our code: the patterns of the directories that are not watched, and the kind of a change of a file that exists.

Evidence: `crates/ferrobase/tests/dev_watcher.rs`, 9 tests, `9 passed` on the Mac (macOS, FSEvents) and on the Linux machine (inotify). Each test waits for the batch that names a file (`batch_with`, line 44), inside `HANG_GUARD` of `ferrobase_sync::test_support` (a guard against a hang, not a wait).
- `a_file_write_names_the_file` (line 79) and `the_poll_mode_names_a_file` (line 84): a new file is `Create`, its second write is `Update`.
- `a_rename_over_a_file_names_the_file` (line 90), `a_delete_names_the_file` (line 101).
- `a_file_in_a_new_directory_names_the_file` (line 111): `new/deep/x.ts`, made after the start, is `Create` on both systems. The library walks a new directory itself (`push_files_below` of its event map), so a file that the directory held before its watch was added is not lost.
- `a_write_under_node_modules_gives_no_batch` (line 121): no change under `node_modules`; also a package directory made after the start.
- `a_write_under_a_tagged_directory_gives_no_batch` (line 133), `a_write_in_an_ignored_directory_gives_no_batch` (line 153), `a_linked_directory_is_watched` (line 167).
- Mutation checks (Mac): with the pattern `**/node_modules` of the brief, `a_write_under_node_modules_gives_no_batch` fails; with no check for a later `CACHEDIR.TAG` in the handler, `a_write_under_a_tagged_directory_gives_no_batch` fails.

The two corrections (`crates/ferrobase/src/dev/watcher.rs`):
- **A pattern ignores a directory only when it matches every path below it.** The ignore filter of `rolldown_fs_watcher` (`filter.rs`) and of `rolldown-notify` (`Config::with_ignored`) ignore a directory when the glob matches everything below it. `**/node_modules` matches only the path of the directory; FSEvents then reports the files below it. The patterns are `**/node_modules/**`, `**/.git/**`, and `<directory>/**` for each ignored and each tagged directory (the directory as a glob literal, with the glob syntax escaped). Note: the scratch server of the spikes (`examples/dev_spike.rs`) has `**/node_modules`, so it watches `node_modules` on macOS; Task 14 deletes it.
- **On macOS a write of a file can come as `Create`.** FSEvents keeps the flags of a path from earlier events, and the library maps an event with the flag "created" of a file that exists to `Create`. So the second write of a file that was created while the watcher ran was `Create` (the first run of `a_file_write_names_the_file` on the Mac failed so). The session's classes (spec 7) give a full build and a reload for a new route file, so each save of a new route would reload the page. The handler keeps the set of the watched files that exist (a walk at the start, then each event): a `Create` of a file in the set is an `Update`. A rename over a file is then an `Update` too, which is the result of spec 7's merge for an editor that saves by rename.

What the library does not do, and the handler does:
- A directory that gets a `CACHEDIR.TAG` after the start: the patterns are fixed when the watcher starts, so the handler drops a change below a directory that holds a tag (one `is_file` check for each directory, kept in a map; an event of a tag file clears the entry of its directory).

CI: the job `rust` of `.github/workflows/ci.yml` runs `dev_watcher` in its part `rest` (`cargo test --workspace --exclude ferrobase-sync --exclude ferrobase-build`) on the three targets `ubuntu-24.04`, `ubuntu-24.04-arm` and `macos-15`. No change to `ci.yml` was necessary.

The rename of an imported module (review of Task 1, inputs i3, i8 and i9): the watcher gives an editor rename or a git checkout of `lib/y.ts` to `lib/y.tsx` as one batch `[Delete lib/y.ts, Create lib/y.tsx]`. The change source gives the batch as the file system gave it; the merge of spec 7 joins kinds of the same path only, so no change source can make this batch other than a delete and a create. `DevWeb::change` gives `unresolved_entry` ("Cannot resolve entry module lib/y.ts.") for it, where `ferrobase build` gives `missing_export` at `lib/x.ts:1:10` (i3, i9) or builds (i8); the next task gives production's result in each case. The cause: the HMR stage of a task starts the update of a deleted module from its importers, but the build after it scans each changed file again as an entry (`rolldown-1.3.2/src/stages/scan_stage.rs:311`, `resolve_absolute_path`), and a deleted file has no entry. The fix (Task 12): when a batch deletes a module of the engine's graph, `DevWeb::change` keeps the updates of the HMR stage, drops the result of that build, and runs one full build. The test is `a_rename_of_an_imported_module_is_as_production` in `crates/ferrobase-build/tests/dev_facts.rs`; it passes.

Consequence: none for the fallback (D5): the product uses `rolldown_fs_watcher`. A batch that deletes a module costs one full build of the app.

A race of `rolldown-notify` 11.0.1 on Linux (found when `a_file_in_a_new_directory_names_the_file` hung once; confirmed by the review of Task 12): `src/inotify.rs`, `handle_inotify`, gives the event of a new directory (`CREATE` or `MOVED_TO` with `ISDIR`) to the handler at once (:530) and adds its watch only after it read every event that waits (:578). The handler of `rolldown_fs_watcher` walks the new directory when its debounce maps the event (`event_map.rs`, `push_files_below`). A file written after that walk and before the watch gives no event at all. Measured with `a_file_in_each_of_many_new_directories_is_named` (8 threads make 500 directories each, then write one file in each; 8 rounds), debug build on the Linux machine: without the fix, 3 of 3 runs missed files (337, 63 and 141 of 32,000: 0.56 %); one round alone missed files in 3 of 10 runs. With the fix, 0 of 160,000 files in 5 runs. A scratch program in a release build with one directory and its file at once (and with up to 240 busy threads) missed 0 of more than 90,000: the window needs the inotify thread to be busy for longer than the debounce.

The fix: a copy of the package with one change (`third-party/rolldown-notify`, `[patch.crates-io]`; `PATCHED.md` and `LOCAL-CHANGES.patch` there): the watch of a new directory is added at once, before its event goes to the handler; the deferred list stays for files. The copy is removed when an upstream release of `rolldown-notify` (through `rolldown_fs_watcher`) has the fix.

A loss of events on macOS (found by the same test): FSEvents drops events in a burst and sends one event with `MustScanSubDirs` and `UserDropped` (`rolldown-notify` `src/fsevent.rs:219`: `EventKind::Other` with the flag `Rescan`, info "rescan: user dropped"). `rolldown-notify-debouncer-full` keeps it (`add_event`, `rescan_event`) and gives it on. `rolldown_fs_watcher` 1.3.2 drops it (`src/notify/event_map.rs:53`, the arm `_ => {}` of `map_notify_event`). Evidence: a probe of the raw events on the Mac (release build; 8 threads make 500 directories each, then write a file in each, then a last file): in 3 runs, 1 or 2 rescan events came 400 to 750 ms after the start (the writes ended at 210 to 320 ms), and 4,000, 3,872 and 4,000 of 4,000 files got no event; the last file got none either within 20 s. The fix: a copy of `rolldown_fs_watcher` (`third-party/rolldown_fs_watcher`; `PATCHED.md`, `LOCAL-CHANGES.patch`) gives the rescan to the handler (`FsEventHandler::handle_rescan`), and `ferrobase dev`'s watcher walks its roots and gives the differences with the files that it knows (it keeps the size and the time of each). The burst test then passes on the Mac (3 of 3 runs, 8 rounds of 4,000 files). It waits for each file, not for a last file: the rescan comes after the events of files written after the burst.

## U7: the backend starts again in the process

State: Proved on Linux and macOS. A restart of the backend in the process works while sync clients are connected:
- the hub closes each socket and waits for each connection task;
- the writer thread ends;
- the same data directory opens under a new hub on the same listener;
- a client resumes its session and gets a delta.

Evidence: `crates/ferrobase-sync/tests/restart_in_process.rs`, 4 tests, `4 passed` on both machines.
- `close_all_closes_each_socket_with_1012_and_ends_each_task` (line 48): two clients after `hello` and one with no `hello`. Each reads the close frame `(1012, "backend_restart")`. Directly after `Hub::close_all` returns, `open_sockets() == 0` and `connection_count() == 0`, with no wait.
- `after_shutdown_the_same_directory_opens_and_a_client_resumes_with_deltas` (line 65): the sequence of the test, in order:
  - the client holds a snapshot, then a write commits;
  - `TestServer::restart_in_process` runs `close_all`, `Database::shutdown`, `Database::open` of the same directory, and a new hub with the same schema version and limits, which the same port serves from then on;
  - the client reads 1012 and connects again with the `session` of its first `ready`;
  - its `ready` has `resumed: true` and the `seq` of the last commit;
  - its `sub` with `since` gets a `delta` with the row of the commit;
  - a later write reaches it as a `change`: the new hub gets the commits of the database that it opened.
- `a_write_after_shutdown_is_stopped_and_a_read_works` (line 96): after `shutdown`, a write gives `WriteError::Storage("the writer thread has stopped")`, and `seq()` reads the last commit. A second `shutdown` does nothing.
- `a_socket_that_upgrades_during_close_all_is_closed_too` (line 110): `close_all` runs while the end of each connection task is held (`Hub::hold_task_ends`). Meanwhile an upgrade gets 503 and never a socket, and the call is still not finished. After the hold, the first client reads 1012.
- Mutation checks (Mac). Each mutation made a test fail:
  - with no 503 during `close_all`, the last test failed;
  - with no wait for the tasks, `open_sockets` was 3 after the call, and the last test found the call finished;
  - with no watch of the hub's stop in a socket with no `hello`, that socket was closed later with `(4000, "no_hello")`.

How it works (`crates/ferrobase-sync/src/server.rs`, `crates/ferrobase-data/src/database.rs`):
- The hub has a watch channel `stop`, set by `close_all`, and a `JoinSet` of the connection tasks.
  - `upgrade_on` checks `stop` and spawns its task under the lock of the set. So a task starts either before `close_all`, and is waited for, or not at all (503).
  - `register` (at `hello`) checks `stop` under the lock of the connections, which `close_all` takes to drain them. So a `hello` after the call gets no `ready`; its socket closes with the same code.
  - Each connection task selects on `stop` first, also before `hello`.
  - A connection's `closer` carries the code and reason. A dropped closer (a full commit buffer) is still `(1013, "fell_behind")`.
  - Before each upgrade, the set gives up the results of the tasks that ended.
- The brief has a `closing: AtomicBool` beside the watch channel. The value of the watch channel is that state, so there is no second flag.
- `Database::shutdown` sends the stop command after the queued commands, and joins the writer thread. The handle is in a `Mutex<Option<_>>`, so a second call (and the drop) does nothing.
- `upgrade_on(hub, request)` is the endpoint of `router` with the hub as a parameter. `origin_allowed` is public. The test server serves each upgrade through `upgrade_on` with a cell that holds the current hub, so `restart_in_process` keeps the port.

The merge before this task: `origin/main` (PR 19, the connection places come back before the close frame, `--max-closing-sockets`) was merged into `web-dev-5d` first (commit 8e094bb, no conflict). `close_all` closes each socket through the same `close` of that change: the places are given back before the close frame, and the closing budget holds.

Consequence: none. The process model of `ferrobase dev` (Tasks 20, 23, 24, 25) stays one process.
