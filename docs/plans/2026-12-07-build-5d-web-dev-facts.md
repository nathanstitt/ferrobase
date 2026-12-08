# Part 5d: facts that the spikes proved

Each section has the form of the plan `docs/plans/2026-12-07-build-5d-web-dev.md`, part A. The tests are in `crates/ferrobase-build/tests/dev_facts.rs`, run on Linux with `rolldown` and `rolldown_dev` 1.3.2.

## U4: the web plugin of the product runs under the engine

State: Refuted (one part). The engine runs the plugin; a missing export of app code is not found in a run with shims.

Evidence:

- Proved by the tests that pass:
  - `u4_the_first_build_has_the_entry_the_css_stub_and_an_asset`: the virtual entry (One's route table, `registerModule(`), the CSS stub modules (`css_files` is the one CSS file), an asset in the memory sink (`assets/logo-<hash>.png`), and no file written into the app.
  - `u4_r3_a_changed_file_gives_a_patch_and_the_output`: a patch with `seq` 1, `registerFactory(` and the new text, and the output.
  - `u4_r4_the_same_bytes_give_noop`: the same bytes again give `Noop`.
  - `u4_r5_a_syntax_error_then_the_fix`: one `syntax_error` in `app/index.tsx`, line 1; the fix gives a patch with `seq` 2.
  - `u4_the_env_report_is_of_each_task`: `env_not_public` in the task that reads the file, and not in a later task.
  - `u4_with_no_client_the_engine_gives_no_update`: with no registered client, a task gives no update.
  - `u4_a_full_build_in_the_same_engine_reads_a_new_route`: `trigger_full_build` loads the virtual entry again, with the new route.
  - The first half of `u4_a_missing_export_of_a_dependency_is_shimmed_and_one_of_app_code_is_an_error`: a missing export inside a dependency is shimmed, and the task gives it as a `missing_export` warning.
- Refuted by the second half of `u4_a_missing_export_of_a_dependency_is_shimmed_and_one_of_app_code_is_an_error` (it fails). Smallest input: `lib/y.ts` is `export const yes = 1`; `lib/x.ts` is `import { nope } from './y'` and `export const x = nope`; `app/index.tsx` imports `x`. The task builds. Its only report is the warning `Missing export "nope" has been shimmed in module "lib/y.ts".`, with no file. The HMR stage gives no error either.
- Why, in the code: with `shim_missing_exports`, the link stage matches the import to a shim and pushes only `BuildDiagnostic::shimmed_export(exporter, binding)` (`rolldown-1.3.2/src/stages/link_stage/bind_imports_and_exports.rs:2112`, `shim_missing_export` at :2161-2180, the push at :2172). `MISSING_EXPORT` is pushed only for `MatchImportKind::NoMatch` (:1688-1707), which a shim never gives. `ShimmedExport` has no `id()` (`rolldown_error-1.3.2/src/build_diagnostic/events/shimmed_export.rs`), so `BuildDiagnostic::id()` is `None`: no diagnostic names the importer.

Consequence: STOP before Task 2. The rule "a missing export whose importer is app code is an error" cannot be read from Rolldown's diagnostics in dev mode. The owner chooses one of:

1. The fallback of spec 22: in dev mode a missing export of app code is a warning; `ferrobase build` keeps the error.
2. An error when the exporter is app code (`lib/y.ts` above), from the `SHIMMED_EXPORT` alone. An import of a missing name of a dependency by app code (`import { nope } from 'react-native'`) stays a warning.
3. The importer from the module graph: for each shim, the importers of the exporter (`DevEngine::get_module_info(..).importers`) that are app code, each parsed with Oxc to find the import of the name; the error names the importer, its line and column, as the production build does. It costs one parse for each such importer in each task, and an `export *` chain needs its own walk.
