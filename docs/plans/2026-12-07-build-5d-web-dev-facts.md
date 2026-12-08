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
  - `u4_a_missing_export_of_a_dependency_is_shimmed_and_one_of_app_code_is_an_error`: the error `"nope" is not exported by "lib/y.ts", imported by "lib/x.ts".` at `lib/x.ts:1:10`, and the warning of the dependency in the same task.
  - `u4_a_missing_export_of_a_dependency_is_the_warning_of_production`: a warning at `node_modules/thirdparty/index.js`, equal to that of `ferrobase build`.
  - `u4_a_namespace_member_that_is_not_exported_is_the_warning_of_production`: `ns.absent` is the warning `import_is_undefined`, as `ferrobase build` gives it; no error.
  - `u4_a_type_only_import_of_a_missing_name_is_no_error`: `import type { T }` and `import { type U }`: nothing in both builds.
  - `u4_two_importers_of_one_missing_name_are_two_errors`, `u4_a_name_missing_behind_export_star_is_an_error_at_the_importer`, `u4_the_importer_fixed_gives_no_error_and_an_update`, `u4_the_exporter_fixed_gives_no_error_and_an_update`.
  - Unit tests of `dev::exports`: a shim of app code with no importer found is an error that names the exporter; a shim of library code with no importer found stays a warning.
- Cost (`u4_the_parses_of_a_missing_export_in_the_app_of_300_routes`, a measurement): one missing name of `lib/m02.ts` in the app of 300 routes gives 34 parses in its first task (the 34 importers of the module), and 1 in a later task that changes the importer again (the cache holds the text of each module that it parsed).

Consequence: none for the later tasks. The plan records the corrections of Task 1 after its Step 6.
