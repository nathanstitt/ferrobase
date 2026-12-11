# React Compiler in the Production Build Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** `ferrobase build`, `ferrobase build-native` and the build that `ferrobase serve` does at start run React Compiler on app and package source, through the Rust crate `oxc_react_compiler`, with no Babel in the product.

**Architecture:** A new crate, `crates/ferrobase-react-compiler`, holds the compiler (vendored from Oxc 0.158.0 since Task 3b, D1). It takes the text of one file and gives text, a source map as JSON, and the list of functions that the compiler did not compile. `crates/ferrobase-build` calls it first in the `transform` hook of the web plugin and of the native plugin, before each other transform, and gives its output to Rolldown (web) or to the SWC passes (native). A cache on disk, a report, an option to turn the step off, and the two ids follow from that one call.

**Tech Stack:** Rust 1.100.1, rolldown =1.3.2 (Oxc 0.158), `oxc_react_compiler` from the Oxc tag `crates_v0.158.0` (vendored in `vendor/oxc_react_compiler`, a path dependency; Tasks 1 to 3 used =0.143.0 from crates.io) with `oxc_parser`, `oxc_semantic`, `oxc_codegen`, `oxc_allocator`, `oxc_span`, `oxc_diagnostics` =0.158.0 (Rolldown's), `oxc_sourcemap` =9.0.0 (Rolldown's), React 19.3.0, `babel-plugin-react-compiler` 1.0.0 (a developer tool only), Playwright, Maestro 2.6.1, pnpm.

**Spec:** `docs/specs/2026-11-30-ferrobase-design.md` section 8 (step 4 of "Steps") and section 12; `spike/answers/Q4-react-compiler.md` (the proof of the crate, and its "Not checked" list); `docs/specs/2026-12-01-build-5a-web-build-design.md` (the rules of the web build that stay true: the read rule, the safe write, no absolute path in an id); `docs/plans/2026-12-05-build-5b-native-bundles.md` Task 3 (the pattern of a Babel reference test).

## Global Constraints

- Work in the worktree `/Users/nas/code/ferrobase-rc`, branch `react-compiler`. Use absolute paths. Do not write in a different `/Users/nas/code/ferrobase*` directory or in `/Users/nas/code/tinycld`. Ignore the `CLAUDE.md` of TinyCld.
- Each Cargo command is `CARGO_HOME=$HOME/code/vendor/cargo cargo …`. Do not set `RUSTFLAGS`.
- pnpm only. Never Bun. No Docker. No Node, Bun or Deno in the build path. Node is only a developer tool that writes expected files (`tools/*.mjs`). No Babel in the product: Babel runs only in such a tool.
- Playwright runs with `FERROBASE_E2E_PORT=4400`.
- Pin each new crate with `=`. The compiler (`oxc_react_compiler`, the vendored path dependency) is a dependency of `crates/ferrobase-react-compiler` only. No other crate of the workspace names it. The Oxc crates are at Rolldown's version (0.158.0): the build links one Oxc version.
- Workspace lints stay: `unsafe_code = "forbid"`, `missing_docs`, pedantic clippy. `cargo fmt --all --check` and `cargo clippy --workspace --all-targets` with `CARGO_BUILD_WARNINGS=deny` must pass.
- Each new `BuildError` variant gets a code in `BuildError::code` (no catch-all arm) and a row in the README table.
- The build writes nothing into `node_modules` and nothing outside its output directory, its temporary directory and the cache directory that the caller names.
- No absolute path, time or machine name in a bundle, in a cache key, in a report or in an id.
- Tests are written first. No test asserts an upper bound on elapsed time. No test polls with a deadline: a test waits on an event (a text on the page, a line of the log, the end of a process).
- A check that passes because a step did not run is a failed check. Each test of this plan asserts that the compiler ran (a count that is more than 0, or a state that is `on`).
- A failing check is fixed at its root cause. Never get a pass by a second run, a larger timeout, a skip or a serial run. Do not ask if a failure is older than the task.
- A missing tool (`node_modules`, the Hermes compiler) makes a test fail with a message that names the command to run. It does not skip.
- No backward compatibility: the product is not live. Replace a format outright.
- A commit message names no AI tool. Do not push. Small commits, one for each task.
- Do not edit `spike/`.
- Documents, comments and messages use ASD-STE100 Simplified Technical English.
- An implementer dispatches no subagent.
- The last commands of each task: `cargo test` for the crates that the task touched; `CARGO_HOME=$HOME/code/vendor/cargo cargo fmt --all --check`; `CARGO_BUILD_WARNINGS=deny CARGO_HOME=$HOME/code/vendor/cargo cargo clippy --workspace --all-targets`. Each must pass.

## Facts that this plan starts from

Each fact was read in the files on 2026-12-06. A fact that was not proved is in "Not verified" below.

- `oxc_react_compiler` has one version on crates.io, 0.143.0 (`cargo info oxc_react_compiler`). It needs the Oxc crates at 0.143. Rolldown 1.3.2 needs Oxc 0.158 (`Cargo.lock`). No version of the compiler agrees with Rolldown's Oxc.
- Cargo accepts the two Oxc versions in one build: `spike/Cargo.lock` holds `oxc_allocator` 0.143.0 and 0.158.0, and `oxc_sourcemap` 8.1.2 and 9.0.0. It is not a hard conflict. The cost is binary size and compile time.
- Since Task 3b the two facts above are history: the compiler is vendored from the Oxc tag `crates_v0.158.0` (D1), it uses Oxc 0.158.0 as Rolldown does, and `cargo tree -d` shows no second Oxc version. The call below is the same in the vendored source.
- The call (`oxc_react_compiler-0.143.0/src/lib.rs`): `compile(&program, &semantic, &allocator, PluginOptions) -> CompileResult`; then `output.transform(&mut program)`; then Oxc's printer. It "must run first, on the pristine AST". The default `PanicThreshold` is `None`: the compiler leaves a function that it cannot compile as it is, and gives a diagnostic.
- The runtime module is `react/compiler-runtime` for the target `"19"`, and the package `react-compiler-runtime` for `"17"` and `"18"` (`entrypoint/imports.rs`). React 19.3.0 (the example and the native fixture) has `react/compiler-runtime`.
- `compile` changes nothing in a file that already imports the runtime module.
- The spike (Q4): 3,955 files of TinyCld, 2,017 changed, 1,106 diagnostics, 0 fatal, 0 panics, 389 ms cold on 14 threads, 63 ms from its cache. Against `babel-plugin-react-compiler` 1.0.0 on 300 changed files: 287 with equal memo caches, 13 with an equal number of memoised functions and a larger cache in the Rust output, 0 with another number of functions. The fixture ran on web, iOS and Android with the compiler on. The benchmark ignored parser errors.
- `babel-plugin-react-compiler` 1.0.0: `compilationMode` is `infer`, `panicThreshold` is `none`, and its default `sources` test takes a file only when `filename.indexOf("node_modules") === -1`.
- One 2.24.0 (`@vxrn/compiler/src/transformBabel.ts`): its default filter takes `.ts` and `.tsx` files that are not in `node_modules`, and it sets `environment.enableCustomTypeDefinitionForReanimated: true`. It calls the same Rust port (`oxc-transform-react`).
- The transform order today. Web (`web.rs`, `OneEntryPlugin::transform`): One's dependency patches, the env scan of app code, uniwind's `config.js` suffix or One's server-only edit. Rolldown then removes TypeScript and JSX. Native (`native/mod.rs`, `NativePlugin::transform`): the patches, the env scan, then `module_transforms` (view-config codegen, then the Flow strip or else the worklets transform); block scoping is lowered on the final chunk.
- The build has no cache (`output.rs`: "There is no cache option"). `ferrobase build` and `build-native` have no data directory. `ferrobase serve` has one (`--data`), and builds the web app into `<data>/web` at each start.
- The build id hashes `PIPELINE_VERSION`, the crate version, the options, the public env values and each output file (`output.rs`, `build_id`). The native bundle id hashes the same kind of inputs and the plain JS (`native/output.rs`, `bundle_id`).
- CI builds a generated app of 300 routes on Linux x64, Linux arm64 and macOS arm64 (`build-numbers`), and the jobs `build-id-agree` and `native-id-agree` compare the ids.
- `HookTransformOutput.map` takes an `oxc_sourcemap` 9 map; `tests/facts.rs` makes one from a JSON string.

### Not verified

- That the Rust port gives usable source positions for the code inside a memo block. The spike did not check source maps. Task 4 finds out, and stops when the answer is no.
- That each diagnostic of a successful compile is one function that was not compiled. Task 1 pins this for one violation.
- That the Rust port reports a ref that is written during render (the violation of the lab page). Task 1 finds out.
- That `enable_custom_type_definition_for_reanimated` has the effect in the Rust port that it has in the Babel plugin. The native `smoke` and `gesture` flows are the proof.
- The size and the compile time that the second Oxc version adds to the `ferrobase` binary. Task 1 measures them. (Task 3b removed the second Oxc version.)
- That the printer of the crate's Oxc (0.143 in Task 2, 0.158.0 since Task 3b) and Babel's printer give equal text after one more print. Task 2 counts it, and Task 3b counts it again.
- The exact numbers of checks of `e2e-native/run.sh` after the new step (Task 8 gives the sum; the script itself is the judge).

## Decisions of this plan

Each decision is the owner's to overturn. "Cost" is the effect if the decision is wrong.

| # | Decision | Reason | Cost if wrong |
|---|---|---|---|
| D1 | A new crate, `crates/ferrobase-react-compiler`, holds the compiler. Its interface is text in, text out. Since Task 3b the compiler is `oxc_react_compiler` from the source of Oxc 0.158.0 (the tag `crates_v0.158.0`), vendored in `vendor/oxc_react_compiler` as a copy with two recorded local changes (Task 6 fix round 2: three functions that read the counters, no change of behaviour; owner fixes 2026-12-07: `rename_variables` walks each inner function once, same output; `VENDORED.md`, `LOCAL-CHANGES.patch`, a hash test, and a test that the copy is equal to upstream after the patch file is reversed), and the crate uses Oxc 0.158.0. That is the Oxc version of Rolldown: the build links one Oxc version. Before Task 3b the crate used `oxc_react_compiler` 0.143.0 from crates.io, with Oxc 0.143. | crates.io has no release of the compiler after 0.143.0, and 0.143.0 gives no source places inside a compiled function. The text interface stays, so the build does not depend on the compiler's syntax tree. | The vendored copy does not get fixes by itself: an update is a new copy, with new records of the reference test (`VENDORED.md` has the steps). When Oxc publishes the crate again, the path dependency becomes a version and nothing else changes. |
| D2 | The compiler runs first in the `transform` hook, on the text that the plugin gets: before Rolldown removes TypeScript and JSX (web), and before the view-config codegen, the Flow strip and the worklets transform (native). One's dependency patches and the env scan stay before it; they never apply to the same file (the patches are for `node_modules`, the scan reads only). One exception on native (Task 5, fix round 2): when the worklets transform reads the module after the compiler, the compiler reads the text with a `'worklet'` directive written into each function of an auto-worklet position (`swc::worklet_directives`, a copy of the transform's own detection, pinned to it by a table test). That pass changes nothing else: each edit is an insertion at the start of a function body (or a block around an arrow's expression body), and when the compiler changes nothing the module goes on as the app wrote it. The native id text names it (`worklet-directives=on`). | The compiler needs the original hooks and JSX. The spike ran in this order on the three platforms. The compiler can move a function out of its auto-worklet position (a memo temporary `t0`, an outlined `_temp`), and the transform does not follow a name in every position (not in a layout animation's `withCallback`); a directive makes the function a worklet wherever it goes. | A transform that needs the original text after the compiler gets the compiler's output. The worklets transform is the only one; the directives cover it, and the native flows prove it. |
| D3 | The files: app source and package source. That is a file with the extension `.ts`, `.tsx`, `.js` or `.jsx` that is app code by `web::is_app_code`, or is below a canonical package root (`server_bundle::package_roots`) with no `node_modules` component below that root. A Flow file is not compiled: a file with a `@flow` or `@noflow` pragma in the comments before its first code (`has_flow_pragma`; since Task 4, before it the text `@flow` anywhere). The report counts these files (`flowFiles`). No file of `node_modules` is compiled. | The design says "on package and app source only". It is the default of the Babel plugin (`sources`) and of One. A library ships code that its author did not check against the rules of React. | A library that needs the compiler stays slow. The key that would add it (`sources`) is not in this part. |
| D4 | The compiler's own mode stays `infer`. A function or a file with the directive `"use no memo"` (or `"use no forget"`) is not compiled. `"use memo"` has no effect in this mode. One's comment `// disable-compiler` is not read. | These are the defaults of the Babel plugin and of the crate. One directive is enough. | An app that used One's comment gets the compiler on that file. The README names the directive. |
| D5 | The React target is `"19"`, fixed. The output imports `c` from `react/compiler-runtime`. The build fails with `react_compiler_react_version` when the app's React is older than 19, or when its package has no `react/compiler-runtime` with the export `c` (an early prerelease of 19); the message names the version, what is wrong, and the two ways out (a newer React, or the option off). A prerelease build `0.0.0-…` (experimental, canary) with the runtime is accepted (since Task 4). When the app has no `react` package, the step is off and the report says `off (no react)`. The package `react-compiler-runtime` is not supported. A compiled file whose directory finds another `react` package than the app's (a linked package with its own `node_modules/react`) is the error `react_compiler_other_react` (Task 4): one copy of React. | Ferrobase apps use React 19. A build that silently skips the step on React 18 would be a slower app with no notice. | An app on React 18 must set the option off. |
| D6 | A function that the compiler cannot compile stays as it is, and the build goes on. It is counted, and `--json` lists the first 20 with file, line, column and reason. It is not a warning: the Babel plugin is silent too, and TinyCld has 1,106. A file on which the compiler fails as a whole (its parser rejects the file, the result is `Fatal`, or the crate panics) stays as it is, and the build gives one warning `react_compiler_failed` for the file. A panic is caught and does not end the build. | The behaviour of the Babel plugin with `panicThreshold: none`. A warning for each skipped function would hide the other warnings. A file failure is rare and is a tool defect, so it is loud. | A developer does not see that a component lost its memoisation unless they read the JSON. An ESLint rule is the right tool; it is out of this part. A stack overflow is not a panic and still ends the process. |
| D7 | The option is on by default. Off: the key `"ferrobase": { "reactCompiler": false }` in the app's `package.json` (for `build`, `build-native` and `serve`), or the flag `--no-react-compiler` of `build` and `build-native`. There is no flag that turns it on against the key. `serve` has no flag. | The owner asked for an option to turn it off. The key is a fact of the app, so each command reads it. The flag is for one build. | An app that breaks under the compiler needs one line in `package.json`. |
| D8 | The build id and the native bundle id hash one more field: `no react compiler`, or the compiler's name, version, target and options text. `PIPELINE_VERSION` becomes 2. The manifests (`build.json`, `native.json`) do not change. | An app in which the compiler changes no file must still get another id when the option or the version changes. The format of a manifest stays, so its readers stay. | A reader of `build.json` cannot see if the compiler was on. The command's JSON has it. |
| D9 | The cache is on disk, off by default, in the directory of `--cache <dir>` (`build`, `build-native`). `serve` uses `<data>/cache`. One entry for each file: `<dir>/react-compiler/<2 hex>/<64 hex>.json` (a line with the SHA-256 of the rest, then the entry as JSON). The key (Task 6, `react_compiler/cache.rs`) is a SHA-256 over these fields, each with its length: the text `ferrobase react compiler cache`; `CACHE_FORMAT`; the compiler's crate name and version (`COMPILER_CRATE`, `COMPILER_VERSION`); `VENDORED_HASH` (the `hash:` line of `VENDORED.md`, which the vendored hash test checks: a local change of `vendor/` is another key); `DEPENDENCIES` (the `name version` of each crate in the closure of the crate's dependencies in `Cargo.lock`, which its build script reads: a `cargo update` of `indexmap`, `rustc-hash` or another crate of the compiler is another key); `WRAPPER_VERSION` of the crate (its `src/` and `Cargo.toml`) and `STEP_VERSION` of the build step (`react_compiler.rs`, `react_compiler/cache.rs`, `native/worklet_sites.rs`), each with a test that records the hash of its files and fails when they change and the version does not; the options text of the build, `Build::key_text()` (`options_text(Options)`, which names the fixed options of the crate and each field of `Options`: `jsx-in-js`, `outlining`; then `worklet-directives=on|off`); map or no map; the file's name as the compiler sees it (relative to the app: the extension selects the parser, and the name is in the map and in the diagnostics); and the text that the compiler reads (on native, after the pass that writes the `'worklet'` directives). Since Tasks 3b and 5 the two builds give other options: the web build `jsx-in-js=on outlining=on worklet-directives=off`, the native build `jsx-in-js=on outlining=off worklet-directives=on`. So a web build does not warm the native build, and the reverse. iOS and Android have the same options and read the same text, so they share entries. An entry holds the compiler's whole outcome (the kind: compiled, unchanged, already compiled, failed; the code; the compiler's map; each skipped function and note with place, name and diagnostics; the opted-out count); the step makes the map and the report of a hit with the code of a compile. A failure of the compiler (a parse error, a fatal result) is cached; a caught panic (its place comes from the process's panic hook, and the port has counters for the whole process), a compile outside the process's safe range (`LIMIT_REASON`: the crate reads the compiler's three counters before and after each compile; a counter at or above its bound, half of its range, refuses the compile or discards its result, the process writes no entry, and the build gives `react_compiler_restart`) and a failure to start or join the compiler's thread are not. The directory is created and checked again before the build, and tagged with `CACHEDIR.TAG`; each scan of an app skips a tagged directory, so it may be in the app root. A write locks its temporary file; a later write removes a temporary file with bytes and no lock (a killed write). A Flow file is decided before the key and is no entry. A hit is an entry from before the build: a file that a build compiled in its first bundle run is a miss in its second run. An entry that is damaged, of another format or of another key is a miss with no warning, and the next write replaces it. A write is a temporary file in the entry's directory and a rename. A read error other than a missing file, and a cache that cannot be written, give one warning `react_compiler_cache`, and the build goes on. Nothing deletes old entries. | `build` has no data directory, and the build must not write into `node_modules`. The compiler's output is a function of exactly the key's fields. A unit test of the crate (`each_option_changes_the_options_text`) fails when two different `Options` give one text, and `options_text` destructures `Options` with no `..`, so a new option cannot be left out of the key. The two version tests keep the key complete when our own code changes. | The saving is small (the spike: 389 ms to 63 ms for 3,955 files). The directory grows until the user deletes it. Who can write the cache directory can change the output: the README says to protect it as source. |
| D10 | Proof of the cache: a cold build with a cache, a second build from the cache and a build with no cache give byte-equal output and one id. The test asserts the hit and miss counts, so a build that did not use the cache fails. | The owner's rule. | None. |
| D11 | Determinism: the two numbers tests assert that the compiler was on and changed files, so the ids that `build-id-agree` and `native-id-agree` compare are ids of a build with the compiler on. Each test prints the number of changed files, and the jobs compare that number too. | The id hashes each output byte. Equal ids on three targets are equal bytes. | None. |
| D12 | Web source maps: the compiler step makes a map of its print (Oxc `source_map_path`) only when the build makes maps, and gives it to Rolldown as JSON read by `oxc_sourcemap`. Rolldown joins the chain. Native has no maps (part 5b), so the native step makes none. Since Task 3b each statement, call, hook call, JSX element and name inside a compiled function maps to its exact place, and an outlined `_temp` function maps to the place where the app wrote it. The code that the compiler writes itself (`const $ = _c(n)`, the test and the stores of a memo slot, `else`, the `return` of an arrow with an expression body) maps to no source: the compiler gives it no token, and the step adds a token with no source where Rolldown's lookup would otherwise give it the place of other code (the start of a line whose first token is later, and since Task 4 each `$[i]` of the memo cache, so that `$[1]` in `$[0] !== x || $[1] !== y` does not get the place of `x`). A line with no token stays with no source in Rolldown's join. A name that this code reads (the `x` of `$[0] !== x`) maps to the code that uses it. Before Task 3b (0.143.0) a line inside a compiled function mapped to the first line of the function. | Without the map, each line of a compiled file points at a wrong source line. Rolldown's `SOURCEMAP_BROKEN` warning is already silenced for two other edits, so a test must prove the chain. A token with no source keeps a lookup from the place of other code. | A debugger shows no source line for the compiler's own code. |
| D13 | Equality with the Babel plugin is by class. For each file of the corpus, the two outputs are printed again by one printer (the crate's Oxc codegen, no comments: Oxc 0.143 in Task 2, Oxc 0.158.0 since Task 3b; `reprint` in `crates/ferrobase-react-compiler/src/lib.rs`). Class `equal`: the two texts are equal. Class `same-caches`: the ordered list of memo cache sizes (`_c(<n>)`) is equal. Class `known-difference`: the number of caches is equal, a size differs, and the file is in a reviewed list with its two lists. Class `unchanged`: the two compilers change nothing. Any other file fails the test. | Two printers and a newer compiler source give other text for the same result (the spike: 13 of 300 files with a larger cache). The number of memoised functions never differed. | The class `same-caches` does not compare the code in a memo block. The behaviour test (D14) and the e2e suites cover behaviour. |
| D14 | Behaviour proof: one lab page, the same file in the web fixture, the example app and the native fixture. Three parent components each render a child with fixed props and a child with a changing prop; the children count their commits. The compiled parent must give `fixed=1`; the parent with `"use no memo"` and the parent that breaks a rule of React must give the count of a plain React render. The web spec also runs the page with the option off, where the compiled parent gives the plain count. | The same page proves that memoisation happens, that it is not "never render again", that the directive works, that a violation gets the documented behaviour, and that the test can tell on from off. | None. |
| D15 | The big corpus: CI has the generated app of 300 routes, the reference corpus and the apps of the e2e suites. A local command runs the step and the Babel comparison on every file of a large app (TinyCld). It is a required step of each upgrade of the crate, and the README records its last result. | TinyCld is not in CI. | A defect that only a large real app shows is found at the next local run, not in CI. |
| D16 | Not in this plan: dev mode and Fast Refresh with the compiler (part 5d: `docs/specs/2026-12-07-build-5d-web-dev-design.md`, decision D22), an ESLint rule, a debugger or a view of the compiled code, the options `compilationMode`, `sources` and `gating`, React 17 and 18, source maps of native bundles, removal of old cache entries, a `serve` flag. | Each is a part of its own, or has no user yet. | None. |

## Review Focus

Each line names an input that the spec implies and that no proof in the owner's list covers. The task in brackets has its test.

1. **A file that the compiler's parser rejects.** A syntax error in app code must give Rolldown's `syntax_error` with the file and the line, and exactly that error. The compiler step must not add an error of its own or hide the file. [Task 3, test `a_syntax_error_is_rolldowns_error`]
2. **A file that is already compiled**, or app code that has its own name `_c`. The first stays unchanged. The second gets another local name for the cache function and still runs. [Task 1, tests `a_compiled_file_is_unchanged` and `an_app_name_c_does_not_collide`]
3. **An app with no React, or with React 18.** The first builds with the step off and says so. The second fails with the version in the message. [Task 3, tests `an_app_without_react_builds_with_the_step_off` and `react_18_is_an_error_that_names_the_version`]
4. **A package that is a link to a directory outside the app, and a library in `node_modules` with a component.** The first is compiled. The second is not. [Task 3, test `a_linked_package_is_compiled_and_a_dependency_is_not`]
5. **A cache directory that is damaged, not writable, or inside the output.** The output must be the same bytes as with no cache, or the build must refuse the directory before it writes. [Task 6, three tests]

---

## File structure

| File | Responsibility |
|---|---|
| `crates/ferrobase-react-compiler/Cargo.toml`, `src/lib.rs` | The compiler for one file: text in, text and map out. Uses the vendored `oxc_react_compiler` and Oxc 0.158.0 (Rolldown's version) since Task 3b. |
| `vendor/oxc_react_compiler/` (`VENDORED.md`), `vendor/Cargo.toml`, `vendor/.rustfmt.toml` | The vendored compiler of the Oxc tag `crates_v0.158.0`, a copy with two recorded local changes (`LOCAL-CHANGES.patch`; Task 6: three functions that read the counters for the whole process; owner fixes 2026-12-07: one walk of each inner function in `rename_variables`, and a walk counter), and its workspace (Task 3b). |
| `crates/ferrobase-react-compiler/src/guard.rs` | Catches a panic of the compiler and keeps it off stderr. |
| `crates/ferrobase-react-compiler/tests/babel_reference.rs`, `tests/corpus/`, `tests/fixture-babel-expected/` | The reference test against the Babel plugin. |
| `crates/ferrobase-react-compiler/examples/corpus.rs` | The local run on a large app. |
| `tools/regenerate-react-compiler-expected.mjs`, `tools/react-compiler-corpus-compare.mjs` | Developer tools (Node, Babel). |
| `crates/ferrobase-build/src/react_compiler.rs` | The step of the build: the setting, the file test, the tally, the report. |
| `crates/ferrobase-build/src/react_compiler/cache.rs` | The cache on disk. |
| `crates/ferrobase-build/src/web.rs`, `native/mod.rs`, `output.rs`, `native/output.rs`, `error.rs`, `lib.rs` | The call in each plugin, the options, the ids, the errors. |
| `crates/ferrobase-build/tests/react_compiler.rs`, `tests/react_compiler_cache.rs`, `tests/fixture-react-compiler/` | The tests of the step and the lab fixture. |
| `crates/ferrobase/src/main.rs`, `build_command.rs`, `build_native_command.rs`, `lib.rs` | The flags, the JSON, the cache directory of `serve`. |
| `e2e/react-compiler.spec.ts`, `example/app/memo.tsx`, `example/lib/render-log.ts` | The web behaviour test. |
| `e2e-native/fixture/app/memo.tsx`, `e2e-native/fixture/lib/render-log.ts`, `e2e-native/maestro/memo.yaml`, `e2e-native/run.sh` | The native behaviour test. |

---

### Task 1: The compiler crate

> **Done (4742fb4).** The code of this task is the code of Oxc 0.143.0 from crates.io, as Task 1 wrote it. Later tasks changed the interface. Its state since Task 3b's fix round 1, for Tasks 4, 6, 7, 8 and 9:
>
> - `COMPILER_VERSION` is `"0.158.0"` (the Oxc tag of the vendored source).
> - `Input { name, source, map, options: Options }`, and `Options { jsx_in_js: bool, outlining: Outlining }` with `Outlining::{On, Off}`.
> - `Outcome::{Compiled { code, map, skipped, notes, opted_out }, Unchanged { skipped, notes, opted_out }, AlreadyCompiled, Failed { reason }}`. `Skipped { line, column, name, diagnostics: Vec<CompilerDiagnostic> }`, and `Note` is the same type.
> - `options_text(options: Options) -> String`, for example `"mode=infer target=19 reanimated-types=true eslint-suppressions=none void-use-memo=on jsx-in-js=on outlining=on"` (the web build). It names each field of `Options`.
> - In `crates/ferrobase-build/src/react_compiler.rs`: `Build::{Web, Native}`, `Build::options()` (web: `jsx_in_js: true, outlining: On`; native: `jsx_in_js: true, outlining: Off`), `Step::new(app: &Path, map: bool, build: Build) -> Result<Step, BuildError>`, `ReactCompilerReport::id_text(&self, build: Build) -> String`, and `Module { code: String, map: Option<oxc_sourcemap::SourceMap<'static>> }`.

**Files:**
- Create: `crates/ferrobase-react-compiler/Cargo.toml`, `crates/ferrobase-react-compiler/src/lib.rs`, `crates/ferrobase-react-compiler/src/guard.rs`
- Modify: `crates/ferrobase-build/Cargo.toml`, `crates/ferrobase-build/src/lib.rs` (Step 7 only: the dependency and one hidden function, so that the binary links the crate)
- Test: unit tests in the two source files

**Interfaces (Produces):**

```rust
// crates/ferrobase-react-compiler/src/lib.rs
/// The crate that compiles, and its version. A test compares the version with Cargo.lock.
pub const COMPILER_CRATE: &str = "oxc_react_compiler";
pub const COMPILER_VERSION: &str = "0.143.0";
/// The React version that the output is for, and the module that the output imports.
pub const REACT_TARGET: &str = "19";
pub const RUNTIME_MODULE: &str = "react/compiler-runtime";

/// One file. `name` is the file as the app shows it (`app/index.tsx`): it gives the syntax, and it is the source name of the map.
pub struct Input<'a> { pub name: &'a str, pub source: &'a str, pub map: bool }
/// A function that the compiler did not compile. Line and column are from 1; both are 0 when the compiler gives no place.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Skipped { pub line: u32, pub column: u32, pub reason: String }
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// The compiler changed the file. `map` is a source map (JSON) from `code` to `source`, when `Input::map` is set.
    Compiled { code: String, map: Option<String>, skipped: Vec<Skipped> },
    /// The compiler changed nothing.
    Unchanged { skipped: Vec<Skipped> },
    /// The file cannot be compiled as a whole: a parse error, a fatal result, or a panic. The caller keeps the source.
    Failed { reason: String },
}
pub fn compile(input: &Input<'_>) -> Outcome;
/// The options that change the output, as one line of text: for a cache key and for an id.
pub fn options_text() -> String;   // "mode=infer target=19 reanimated-types=true"
/// Parses and prints `source` with the printer of `compile`, with no comments. For the reference test.
pub fn reprint(name: &str, source: &str) -> Result<String, String>;

// crates/ferrobase-react-compiler/src/guard.rs
/// Runs `work`. A panic in it becomes `Err` with the panic's message, and prints nothing.
pub(crate) fn guard<T>(work: impl FnOnce() -> T + std::panic::UnwindSafe) -> Result<T, String>;
```

- [ ] **Step 1: Record the size before the change**

```bash
cd /Users/nas/code/ferrobase-rc && CARGO_HOME=$HOME/code/vendor/cargo cargo build --release -p ferrobase && ls -l target/release/ferrobase
```
Write the byte count down; Step 7 needs it.

- [ ] **Step 2: Write the manifest**

`crates/ferrobase-react-compiler/Cargo.toml`:

```toml
[package]
name = "ferrobase-react-compiler"
version.workspace = true
edition.workspace = true
rust-version.workspace = true
license.workspace = true

[dependencies]
# React Compiler (a Rust port), and the Oxc version that it needs. Rolldown uses Oxc 0.158: the two versions
# share no type, so this crate takes text and gives text. No other crate of the workspace names these crates.
oxc_react_compiler = "=0.143.0"
oxc_allocator = "=0.143.0"
oxc_parser = "=0.143.0"
oxc_semantic = "=0.143.0"
oxc_codegen = "=0.143.0"
oxc_span = "=0.143.0"
# The type of the compiler's diagnostics.
oxc_diagnostics = "=0.143.0"

[lints]
workspace = true
```

- [ ] **Step 3: Write the failing tests**

In `src/guard.rs`:

```rust
#[cfg(test)]
mod tests {
    use super::guard;

    #[test]
    fn a_panic_is_an_error_with_its_message_and_the_next_call_works() {
        let failed = guard(|| -> u32 { panic!("the compiler broke") });
        assert_eq!(failed, Err("the compiler broke".to_string()));
        assert_eq!(guard(|| 7), Ok(7));
    }

    #[test]
    fn a_panic_outside_the_guard_still_reaches_the_hook_of_the_process() {
        // The guard is quiet only for its own closure: after it, the flag is off again.
        let _ = guard(|| -> u32 { panic!("quiet") });
        assert!(!super::QUIET.with(std::cell::Cell::get));
    }
}
```

In `src/lib.rs`:

```rust
#[cfg(test)]
mod tests {
    use super::*;

    const COMPONENT: &str = "export function Hello({ name }: { name: string }) {\n    const text = `Hello ${name}`\n    return <p>{text}</p>\n}\n";

    fn run(name: &str, source: &str) -> Outcome {
        compile(&Input { name, source, map: false })
    }

    #[test]
    fn a_component_is_compiled_and_imports_the_runtime() {
        let Outcome::Compiled { code, map, skipped } = run("app/hello.tsx", COMPONENT) else { panic!("not compiled") };
        assert!(code.contains(RUNTIME_MODULE), "{code}");
        assert!(code.contains("_c("), "{code}");
        // The output keeps TypeScript and JSX: Rolldown or SWC removes them later.
        assert!(code.contains(": { name: string }") && code.contains("<p>"), "{code}");
        assert_eq!((map, skipped), (None, vec![]));
    }

    #[test]
    fn a_file_with_no_component_is_unchanged() {
        assert_eq!(run("lib/sum.ts", "export const sum = (a: number, b: number) => a + b\n"), Outcome::Unchanged { skipped: vec![] });
    }

    #[test]
    fn use_no_memo_in_a_function_or_at_the_top_of_a_file_stops_the_compiler() {
        let in_function = COMPONENT.replace("{\n    const text", "{\n    'use no memo'\n    const text");
        assert!(matches!(run("app/hello.tsx", &in_function), Outcome::Unchanged { .. }));
        let in_file = format!("'use no memo'\n{COMPONENT}");
        assert!(matches!(run("app/hello.tsx", &in_file), Outcome::Unchanged { .. }));
    }

    #[test]
    fn a_compiled_file_is_unchanged() {
        let Outcome::Compiled { code, .. } = run("app/hello.tsx", COMPONENT) else { panic!("not compiled") };
        assert!(matches!(run("app/hello.tsx", &code), Outcome::Unchanged { .. }));
    }

    #[test]
    fn an_app_name_c_does_not_collide() {
        let source = format!("const _c = 1\nexport const one = _c\n{COMPONENT}");
        let Outcome::Compiled { code, .. } = run("app/hello.tsx", &source) else { panic!("not compiled") };
        assert!(code.contains("const _c = 1"), "{code}");
        // The printed code parses again: no name is declared two times.
        reprint("app/hello.tsx", &code).unwrap();
    }

    #[test]
    fn a_broken_rule_leaves_the_function_and_names_its_place() {
        // The first component writes a ref during render; the second is correct.
        let source = "import { useRef } from 'react'\nexport function Bad() {\n    const renders = useRef(0)\n    renders.current += 1\n    return <p>{renders.current}</p>\n}\n".to_string()
            + COMPONENT;
        let Outcome::Compiled { code, skipped, .. } = run("app/two.tsx", &source) else { panic!("not compiled") };
        assert_eq!(code.matches("_c(").count(), 1, "only Hello has a cache: {code}");
        assert!(code.contains("renders.current += 1"), "Bad stays as written: {code}");
        assert_eq!(skipped.len(), 1, "{skipped:?}");
        assert!((2..=5).contains(&skipped[0].line), "{skipped:?}");
        assert!(!skipped[0].reason.is_empty());
    }

    #[test]
    fn a_parse_error_is_a_failure_with_the_line() {
        let Outcome::Failed { reason } = run("app/x.tsx", "export const = 1\n") else { panic!("not failed") };
        assert!(reason.starts_with("cannot parse: line 1, column "), "{reason}");
    }

    #[test]
    fn the_map_names_the_file_and_holds_no_absolute_path() {
        let Outcome::Compiled { map: Some(map), .. } = compile(&Input { name: "app/hello.tsx", source: COMPONENT, map: true }) else {
            panic!("no map")
        };
        assert!(map.contains("\"app/hello.tsx\""), "{map}");
        assert!(!map.contains("/Users/") && !map.contains("/home/"), "{map}");
    }

    #[test]
    fn two_runs_give_equal_bytes() {
        let input = Input { name: "app/hello.tsx", source: COMPONENT, map: true };
        assert_eq!(compile(&input), compile(&input));
    }

    #[test]
    fn the_version_is_the_version_of_cargo_lock() {
        let lock = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../Cargo.lock")).unwrap();
        let entry = format!("name = \"{COMPILER_CRATE}\"\nversion = \"{COMPILER_VERSION}\"");
        assert!(lock.contains(&entry), "Cargo.lock has another version of {COMPILER_CRATE}: change COMPILER_VERSION");
    }

    #[test]
    fn the_release_profile_does_not_abort_on_a_panic() {
        let manifest = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../Cargo.toml")).unwrap();
        assert!(!manifest.contains("panic = \"abort\""), "with panic = abort the guard catches nothing");
    }
}
```

- [ ] **Step 4: Run the tests; they must fail**

Run: `CARGO_HOME=$HOME/code/vendor/cargo cargo test -p ferrobase-react-compiler`
Expected: a compile error (`guard`, `compile`, `reprint` do not exist).

- [ ] **Step 5: Implement**

`src/guard.rs`:

```rust
//! A panic of the compiler must not end the build and must not print on stderr.
use std::{cell::Cell, panic::UnwindSafe, sync::Once};

thread_local! {
    /// Set while this thread runs the compiler: the panic hook then prints nothing.
    pub(crate) static QUIET: Cell<bool> = const { Cell::new(false) };
}
static HOOK: Once = Once::new();

/// Runs `work`. A panic in it becomes `Err` with the panic's message, and prints nothing.
pub(crate) fn guard<T>(work: impl FnOnce() -> T + UnwindSafe) -> Result<T, String> {
    HOOK.call_once(|| {
        let before = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            if !QUIET.with(Cell::get) {
                before(info);
            }
        }));
    });
    QUIET.with(|quiet| quiet.set(true));
    let result = std::panic::catch_unwind(work);
    QUIET.with(|quiet| quiet.set(false));
    result.map_err(|payload| {
        payload
            .downcast_ref::<&str>()
            .map(ToString::to_string)
            .or_else(|| payload.downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "a panic with no message".to_string())
    })
}
```

`src/lib.rs` (the items of "Interfaces", with a doc comment each, and this body). The code is written against the 0.143.0 sources in `~/code/vendor/cargo/registry/src/*/`; the compiler is the judge of each name.

```rust
mod guard;

use std::path::PathBuf;

use oxc_allocator::Allocator;
use oxc_codegen::{Codegen, CodegenOptions, CommentOptions};
use oxc_parser::Parser;
use oxc_react_compiler::{CompileResult, CompilerTarget, PluginOptions};
use oxc_semantic::SemanticBuilder;
use oxc_span::SourceType;

fn options() -> PluginOptions {
    let mut options = PluginOptions { target: CompilerTarget::Version(REACT_TARGET.to_string()), ..PluginOptions::default() };
    // As One does: the types of Reanimated's hooks, so that a shared value is not frozen.
    options.environment.enable_custom_type_definition_for_reanimated = true;
    options
}

pub fn options_text() -> String {
    format!("mode=infer target={REACT_TARGET} reanimated-types=true")
}

/// The line and column (from 1) of a byte offset of `source`.
fn place(source: &str, offset: usize) -> (u32, u32) {
    let before = &source[..offset.min(source.len())];
    let line = before.matches('\n').count() + 1;
    let column = before.rsplit('\n').next().map_or(0, |last| last.chars().count()) + 1;
    (u32::try_from(line).unwrap_or(u32::MAX), u32::try_from(column).unwrap_or(u32::MAX))
}

pub fn compile(input: &Input<'_>) -> Outcome {
    let (name, source, map) = (input.name.to_string(), input.source.to_string(), input.map);
    guard::guard(move || compile_file(&name, &source, map))
        .unwrap_or_else(|message| Outcome::Failed { reason: format!("the compiler stopped: {message}") })
}

fn compile_file(name: &str, source: &str, map: bool) -> Outcome {
    let Ok(source_type) = SourceType::from_path(name) else {
        return Outcome::Failed { reason: "the file name has no script extension".to_string() };
    };
    let allocator = Allocator::default();
    let parsed = Parser::new(&allocator, source, source_type).parse();
    if parsed.panicked || parsed.diagnostics.has_errors() {
        let first = parsed.diagnostics.into_iter().next();
        let reason = first.map_or_else(
            || "the parser stopped".to_string(),
            |d| {
                let (line, column) = d.labels.first().map_or((0, 0), |label| place(source, label.offset()));
                format!("line {line}, column {column}: {}", d.message)
            },
        );
        return Outcome::Failed { reason: format!("cannot parse: {reason}") };
    }
    let mut program = parsed.program;
    let result = {
        let semantic = SemanticBuilder::new().with_build_nodes(true).build(&program).semantic;
        oxc_react_compiler::compile(&program, &semantic, &allocator, options())
    };
    match result {
        CompileResult::Fatal { diagnostics } => {
            Outcome::Failed { reason: diagnostics.into_iter().next().map_or_else(|| "fatal".to_string(), |d| d.message.to_string()) }
        }
        CompileResult::Success { output: None, diagnostics } => Outcome::Unchanged { skipped: skipped_of(source, diagnostics) },
        CompileResult::Success { output: Some(output), diagnostics } => {
            output.transform(&mut program);
            let options = CodegenOptions { source_map_path: map.then(|| PathBuf::from(name)), ..CodegenOptions::default() };
            let printed = Codegen::new().with_options(options).with_source_text(source).build(&program);
            Outcome::Compiled { code: printed.code, map: printed.map.map(|m| m.to_json_string()), skipped: skipped_of(source, diagnostics) }
        }
    }
}
```

```rust
/// One entry for each diagnostic of a successful compile, sorted, so that the order does not depend on the compiler's passes.
fn skipped_of(source: &str, diagnostics: oxc_diagnostics::Diagnostics) -> Vec<Skipped> {
    let mut skipped: Vec<Skipped> = diagnostics
        .into_iter()
        .map(|d| {
            let (line, column) = d.labels.first().map_or((0, 0), |label| place(source, label.offset()));
            Skipped { line, column, reason: d.message.to_string() }
        })
        .collect();
    skipped.sort();
    skipped.dedup();
    skipped
}
```

`reprint` parses as `compile_file` does and prints with `CodegenOptions { comments: CommentOptions::disabled(), ..CodegenOptions::default() }`; its `Err` is the parse reason.

- [ ] **Step 6: Run the tests**

Run: `CARGO_HOME=$HOME/code/vendor/cargo cargo test -p ferrobase-react-compiler`
Expected: all pass. If `a_broken_rule_leaves_the_function_and_names_its_place` fails because the port gives no diagnostic for a ref written during render, or more than one: stop and report the diagnostics that it gives. The lab page of Task 8 and the corpus of Task 2 use the same violation, and the meaning of "skipped" (D6) rests on this test.

- [ ] **Step 7: Measure the cost of the second Oxc version**

The binary does not use the crate yet, so add the dependency line of Task 3 to `crates/ferrobase-build/Cargo.toml` now (`ferrobase-react-compiler = { path = "../ferrobase-react-compiler" }`) and call `ferrobase_react_compiler::options_text()` in a `#[doc(hidden)] pub fn react_compiler_options_for_tests() -> String` in `crates/ferrobase-build/src/lib.rs`.

```bash
cd /Users/nas/code/ferrobase-rc && CARGO_HOME=$HOME/code/vendor/cargo cargo build --release -p ferrobase && ls -l target/release/ferrobase
CARGO_HOME=$HOME/code/vendor/cargo cargo tree -p ferrobase -d | grep -c '^oxc'
```
Write the two byte counts and the count of doubled Oxc crates into the commit message. Task 9 puts them in the README. They are numbers, not assertions.

- [ ] **Step 8: fmt, clippy, commit**

```bash
CARGO_HOME=$HOME/code/vendor/cargo cargo fmt --all --check
CARGO_BUILD_WARNINGS=deny CARGO_HOME=$HOME/code/vendor/cargo cargo clippy --workspace --all-targets
git add -A && git commit -m "react-compiler: a crate that compiles one file with oxc_react_compiler 0.143.0"
```

---

### Task 2: The reference test against the Babel plugin

**Files:**
- Modify: `example/package.json` (devDependency `"babel-plugin-react-compiler": "1.0.0"`, exact), `example/pnpm-lock.yaml`
- Create: `tools/regenerate-react-compiler-expected.mjs`
- Create: `crates/ferrobase-react-compiler/tests/corpus/` (14 files, below), `crates/ferrobase-react-compiler/tests/fixture-babel-expected/` (`files.txt`, `versions.json`, `counts.json`, `differences.json`, and for line `n` of `files.txt` one of `<n>.expected.txt`, `<n>.expected.unchanged`, `<n>.expected.err`)
- Test: `crates/ferrobase-react-compiler/tests/babel_reference.rs`

**Interfaces:**
- Consumes: `compile`, `reprint`, `Input`, `Outcome` of Task 1.
- Produces: the corpus files, which Task 8's lab page copies one pattern from; `counts.json`, which Task 9 puts in the README.

**The pattern** is that of `tools/regenerate-codegen-expected.mjs` and `crates/ferrobase-build/tests/codegen.rs`: a Node tool writes Babel's output into the repository, a developer runs it, no test and no build runs it, and `versions.json` makes the test say "run the tool again" after an upgrade.

**The corpus** (`files.txt`, one path from the repository root on each line, sorted):
- each file of `crates/ferrobase-react-compiler/tests/corpus/`;
- each `.ts` and `.tsx` file under `example/app`, `example/lib`, `e2e-native/fixture/app`, `e2e-native/fixture/lib`, and `crates/ferrobase-build/tests/fixture-routes/app` and `/lib`.

The 14 hand-written files. Each is one pattern; no file has a comment (the two printers place comments differently).

```tsx
// props.tsx
export function Props({ title, count }: { title: string; count: number }) {
    return <section><h1>{title}</h1><p>{count * 2}</p></section>
}
// state.tsx
import { useState } from 'react'
export function Counter() {
    const [n, setN] = useState(0)
    return <button onClick={() => setN(n + 1)}>{n}</button>
}
// effect.tsx
import { useEffect, useState } from 'react'
export function Title({ id }: { id: string }) {
    const [title, setTitle] = useState('')
    useEffect(() => { setTitle(`item ${id}`) }, [id])
    return <h1>{title}</h1>
}
// list.tsx
export function List({ items }: { items: { id: string; label: string }[] }) {
    const visible = items.filter((item) => item.label !== '')
    return <ul>{visible.map((item) => <li key={item.id}>{item.label}</li>)}</ul>
}
// conditional.tsx
export function Maybe({ on, label }: { on: boolean; label: string }) {
    if (!on) return null
    return <span>{label.toUpperCase()}</span>
}
// children.tsx
import type { ReactNode } from 'react'
export function Frame({ children, wide }: { children: ReactNode; wide: boolean }) {
    const style = { width: wide ? 400 : 200 }
    return <div style={style}>{children}</div>
}
// custom-hook.ts
import { useMemo, useState } from 'react'
export function useToggle(initial: boolean) {
    const [on, setOn] = useState(initial)
    const api = useMemo(() => ({ on, flip: () => setOn((v) => !v) }), [on])
    return api
}
// manual-memo.tsx
import { useCallback, useMemo } from 'react'
export function Manual({ a, b, onPick }: { a: number; b: number; onPick: (n: number) => void }) {
    const sum = useMemo(() => a + b, [a, b])
    const pick = useCallback(() => onPick(sum), [onPick, sum])
    return <button onClick={pick}>{sum}</button>
}
// context.tsx
import { createContext, useContext } from 'react'
const Theme = createContext('light')
export function Themed({ label }: { label: string }) {
    const theme = useContext(Theme)
    return <p className={theme}>{label}</p>
}
// two-components.tsx
function Row({ label }: { label: string }) {
    return <li>{label}</li>
}
export function Rows({ labels }: { labels: string[] }) {
    return <ul>{labels.map((label) => <Row key={label} label={label} />)}</ul>
}
// no-component.ts
export function total(prices: number[]) {
    return prices.reduce((sum, price) => sum + price, 0)
}
// use-no-memo.tsx
export function Plain({ label }: { label: string }) {
    'use no memo'
    return <p>{label}</p>
}
// violation-ref.tsx
import { useRef } from 'react'
export function Bad() {
    const renders = useRef(0)
    renders.current += 1
    return <p>{renders.current}</p>
}
export function Good({ label }: { label: string }) {
    return <p>{label}</p>
}
// worklet.tsx
import Animated, { useAnimatedStyle, useSharedValue } from 'react-native-reanimated'
export function Box({ size }: { size: number }) {
    const width = useSharedValue(size)
    const style = useAnimatedStyle(() => {
        'worklet'
        return { width: width.value }
    })
    return <Animated.View style={style} />
}
```

Each block is one file; its first line (`// props.tsx`) is the file name and is not in the file.

**The tool** (`tools/regenerate-react-compiler-expected.mjs`), with `createRequire(example/package.json)` as the codegen tool has it:
- `--scan` writes `files.txt` again; without it the tool uses `files.txt`.
- For each file: `@babel/core` `transformSync(source, { filename, babelrc: false, configFile: false, plugins: [['babel-plugin-react-compiler', { target: '19', environment: { enableCustomTypeDefinitionForReanimated: true } }], ['@babel/plugin-syntax-typescript', { isTSX: filename.endsWith('x') }]] })`. The two syntax plugins only read: Babel's output keeps TypeScript and JSX, as the crate's output does.
- Output with no `react/compiler-runtime` import: write the empty marker `<n>.expected.unchanged`. A Babel error: write its first line to `<n>.expected.err`. Else write the code to `<n>.expected.txt`.
- `versions.json`: the versions of `@babel/core`, `babel-plugin-react-compiler`, `@babel/plugin-syntax-typescript` and `react` in `example/node_modules`.
- The tool deletes every `<n>.expected.*` file before it writes. It does not write `counts.json` or `differences.json`: the test owns the two (see Step 4).

- [ ] **Step 1: Add the pinned plugin and write the tool**

```bash
cd /Users/nas/code/ferrobase-rc/example && pnpm add -D --save-exact babel-plugin-react-compiler@1.0.0
cd /Users/nas/code/ferrobase-rc && node tools/regenerate-react-compiler-expected.mjs --scan
```
Expected: `files.txt` has 30 lines or more, and each line has one `<n>.expected.*` file.

- [ ] **Step 2: Write the failing test**

`crates/ferrobase-react-compiler/tests/babel_reference.rs`:

```rust
//! React Compiler in Rust (`oxc_react_compiler`) against the Babel plugin (`babel-plugin-react-compiler`).
//!
//! The reference is Babel's output for each file of `tests/fixture-babel-expected/files.txt`, made by
//! `tools/regenerate-react-compiler-expected.mjs` (Node; a developer runs it, never a test). The two outputs are
//! printed again by one printer, so that only the code counts. A file is in one of four classes; any other file fails.
use std::{collections::BTreeMap, path::{Path, PathBuf}};

use ferrobase_react_compiler::{Input, Outcome, compile, reprint};

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}
fn expected() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixture-babel-expected")
}
fn json(file: &str) -> serde_json::Value {
    serde_json::from_str(&std::fs::read_to_string(expected().join(file)).unwrap()).unwrap()
}

/// The sizes of the memo caches of compiled code, in order: each `_c(<n>)` or `_c2(<n>)`.
fn caches(code: &str) -> Vec<u32> {
    let mut found = Vec::new();
    for (at, _) in code.match_indices("_c") {
        let rest = code[at + 2..].trim_start_matches(|c: char| c.is_ascii_digit());
        let before = code[..at].chars().next_back();
        if before.is_some_and(|c| c.is_alphanumeric() || c == '_' || c == '$') {
            continue;
        }
        if let Some(number) = rest.strip_prefix('(').and_then(|r| r.split(')').next()).and_then(|n| n.parse().ok()) {
            found.push(number);
        }
    }
    found
}

#[test]
fn the_versions_of_the_expected_files_are_the_installed_versions() {
    let modules = repo().join("example/node_modules");
    assert!(modules.join("react").is_dir(), "{} is missing: run `pnpm install --frozen-lockfile` in example/", modules.display());
    let versions = json("versions.json");
    let versions = versions.as_object().unwrap();
    assert!(!versions.is_empty());
    for (name, version) in versions {
        let package: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(modules.join(name).join("package.json")).unwrap()).unwrap();
        assert_eq!(&package["version"], version, "{name} changed: run `node tools/regenerate-react-compiler-expected.mjs`");
    }
}

#[test]
fn each_file_is_in_one_class_and_the_counts_are_the_recorded_counts() {
    let files: Vec<String> =
        std::fs::read_to_string(expected().join("files.txt")).unwrap().lines().filter(|l| !l.is_empty()).map(String::from).collect();
    assert!(files.len() >= 30, "files.txt has {} files", files.len());
    assert!(files.iter().filter(|f| f.contains("/tests/corpus/")).count() >= 14, "the hand-written corpus is not in files.txt");
    let known = json("differences.json");
    let mut counts: BTreeMap<&str, u64> = BTreeMap::new();
    let mut failures = Vec::new();
    for (index, file) in files.iter().enumerate() {
        let n = index + 1;
        let source = std::fs::read_to_string(repo().join(file)).unwrap_or_else(|e| panic!("{file}: {e}"));
        let ours = compile(&Input { name: file, source: &source, map: false });
        if expected().join(format!("{n}.expected.err")).is_file() {
            failures.push(format!("{file}: Babel cannot read it; take it out of the corpus"));
            continue;
        }
        if expected().join(format!("{n}.expected.unchanged")).is_file() {
            match ours {
                Outcome::Unchanged { .. } => *counts.entry("unchanged").or_default() += 1,
                other => failures.push(format!("{file}: Babel changes nothing, the crate gives {other:?}")),
            }
            continue;
        }
        let babel = std::fs::read_to_string(expected().join(format!("{n}.expected.txt"))).unwrap();
        let Outcome::Compiled { code, .. } = ours else {
            failures.push(format!("{file}: Babel compiles it, the crate gives {ours:?}"));
            continue;
        };
        let ours = reprint(file, &code).unwrap_or_else(|e| panic!("{file}: reprint of the crate's output: {e}"));
        let babel = reprint(file, &babel).unwrap_or_else(|e| panic!("{file}: reprint of Babel's output: {e}"));
        let (our_caches, babel_caches) = (caches(&ours), caches(&babel));
        assert!(!babel_caches.is_empty(), "{file}: Babel's output has no cache; the scan of `_c(` is wrong");
        let class = if ours == babel {
            "equal"
        } else if our_caches == babel_caches {
            "same-caches"
        } else if our_caches.len() == babel_caches.len()
            && known[file.as_str()]["rust"] == serde_json::json!(our_caches)
            && known[file.as_str()]["babel"] == serde_json::json!(babel_caches)
            && known[file.as_str()]["reason"].as_str().is_some_and(|reason| !reason.is_empty())
        {
            "known-difference"
        } else {
            failures.push(format!("{file}: the crate has the caches {our_caches:?}, Babel has {babel_caches:?}"));
            continue;
        };
        *counts.entry(class).or_default() += 1;
    }
    assert!(failures.is_empty(), "{} files differ from Babel:\n{}", failures.len(), failures.join("\n"));
    assert!(counts.get("equal").copied().unwrap_or(0) + counts.get("same-caches").copied().unwrap_or(0) > 0, "no file was compiled");
    // A file that is in the list and is no longer different must leave the list.
    assert_eq!(counts.get("known-difference").copied().unwrap_or(0), known.as_object().unwrap().len() as u64, "differences.json has an entry that is not used");
    let recorded = json("counts.json");
    assert_eq!(serde_json::to_value(&counts).unwrap(), recorded, "the counts changed: review, then write counts.json again");
}
```

Add `serde_json = { workspace = true }` under `[dev-dependencies]` of the crate. Create `differences.json` as `{}` and `counts.json` as `{}`.

- [ ] **Step 3: Run the test; it must fail**

Run: `CARGO_HOME=$HOME/code/vendor/cargo cargo test -p ferrobase-react-compiler --test babel_reference`
Expected: FAIL in `each_file_is_in_one_class…`: the counts are not `{}`, or files differ.

- [ ] **Step 4: Review each difference, then record**

- A file with another number of caches, or one that only one compiler changes, is a defect or a real difference of the port. Do not add it to a list. Stop and report the file and the two outputs.
- A file with an equal number of caches and another size: read the two outputs. When the Rust output only memoises more values (the spike's 13 files), add it to `differences.json` as `"<file>": { "rust": [..], "babel": [..], "reason": "<one sentence>" }`.
- Then write the counts that the failure message shows into `counts.json`.
- If the class `equal` has 0 files, the second print does not make the two outputs equal for any file, and the test proves little. Stop and report 3 pairs of outputs.

- [ ] **Step 5: Run the tests; all pass. fmt, clippy, commit**

```bash
CARGO_HOME=$HOME/code/vendor/cargo cargo test -p ferrobase-react-compiler
git add -A && git commit -m "react-compiler: a reference test against babel-plugin-react-compiler on a corpus"
```
The commit message gives the count of each class.

---

### Task 3: The option, the file test, and the step in the web build

> **Done (fc65c72).** Changes since then, for the tasks that consume this one: `Step::new(app: &Path, map: bool, build: Build) -> Result<Step, BuildError>` (no package roots parameter: the step reads `<app>/packages` itself); `ReactCompilerReport::id_text(&self, build: Build)`, which gives `"react compiler oxc_react_compiler 0.158.0 " + options_text(build.options())`; the report's `compiler` is `"oxc_react_compiler 0.158.0"`. The text in the code below names 0.143.0 and the options text of Task 1.

**Files:**
- Create: `crates/ferrobase-build/src/react_compiler.rs`
- Modify: `crates/ferrobase-build/Cargo.toml`, `src/lib.rs`, `src/output.rs`, `src/web.rs`, `src/error.rs`, `src/native/mod.rs` (only: `worklets_version` uses the shared `package_version`; each `NativeOptions {` literal gets the new field)
- Modify: each `NativeOptions {` literal of `crates/` (`grep -rn 'NativeOptions {' crates`), `crates/ferrobase/src/build_command.rs:316` (the one `BuildOptions` literal with no `..Default::default()`)
- Create: `crates/ferrobase-build/tests/fixture-react-compiler/` (`package.json`, `app/_layout.tsx`, `app/index.tsx`, `app/memo.tsx`, `lib/render-log.ts`)
- Test: `crates/ferrobase-build/tests/react_compiler.rs`; `crates/ferrobase-build/tests/fixture-routes-build-id.txt` (recorded again)

**Interfaces:**
- Consumes: `ferrobase_react_compiler::{compile, Input, Outcome, Skipped, options_text, COMPILER_CRATE, COMPILER_VERSION, REACT_TARGET}`.
- Produces:

```rust
// output.rs
/// Whether the build runs React Compiler.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ReactCompiler {
    /// On, unless the app's package.json has "ferrobase": { "reactCompiler": false }.
    #[default]
    FromApp,
    /// Off.
    Off,
}
pub struct BuildOptions { /* the fields of today, and: */ pub react_compiler: ReactCompiler }
pub const PIPELINE_VERSION: u32 = 2;
pub(crate) struct ManifestParts<'a> { /* the fields of today, and: */ pub(crate) react_compiler: &'a str }  // ReactCompilerReport::id_text()

// native/mod.rs
pub struct NativeOptions { /* the fields of today, and: */ pub react_compiler: ReactCompiler }

// react_compiler.rs
/// What React Compiler did in one build.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReactCompilerReport {
    /// "on", "off (option)", "off (package.json)" or "off (no react)".
    pub state: String,
    /// "oxc_react_compiler 0.143.0" when the state is "on".
    pub compiler: Option<String>,
    pub compiled_files: u64,
    pub unchanged_files: u64,
    pub failed_files: u64,
    pub skipped_functions: u64,
    /// Each function that was not compiled, sorted by file, line, column and reason.
    pub skipped: Vec<SkippedFunction>,
    /// Both 0 until Task 6.
    pub cache_hits: u64,
    pub cache_misses: u64,
}
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, serde::Serialize)]
pub struct SkippedFunction { pub file: String, pub line: u32, pub column: u32, pub reason: String }
impl ReactCompilerReport {
    /// The field of the build id and of the native bundle id.
    pub(crate) fn id_text(&self) -> String;   // "no react compiler" | "react compiler oxc_react_compiler 0.143.0 mode=infer target=19 reanimated-types=true"
}

/// The setting of one build, read one time before the bundle.
pub(crate) enum Setting { On, Off(&'static str) }   // the str is the report's state
pub(crate) fn setting(app: &Path, option: ReactCompiler) -> Result<Setting, BuildError>;
/// The step of one bundle run. A plugin holds `Option<Arc<Step>>`: `None` when the setting is off.
#[derive(Debug)]
pub(crate) struct Step { /* app, package roots, map, tally */ }
pub(crate) struct Module { pub code: String, pub map: Option<String> }
impl Step {
    pub(crate) fn new(app: &Path, package_roots: BTreeSet<PathBuf>, map: bool) -> Self;
    /// Whether the module `id` is app or package source that the compiler reads (D3).
    pub(crate) fn wants(&self, id: &str, code: &str) -> bool;
    /// Compiles the module. `None`: not wanted, unchanged, or failed (the caller keeps `code`).
    pub(crate) fn run(&self, id: &str, code: &str) -> Option<Module>;
    /// The report and the warnings (`react_compiler_failed`, one for each failed file, sorted by file).
    pub(crate) fn finish(&self) -> (ReactCompilerReport, Vec<Diagnostic>);
}
pub(crate) fn off_report(state: &str) -> ReactCompilerReport;
/// The `version` of the package `name` of the app, found as the bundler finds it (`sources::node_package_root`).
pub(crate) fn package_version(app: &Path, name: &str) -> Result<Option<String>, (PathBuf, String)>;

// web.rs
pub struct WebOutput { /* the fields of today, and: */ pub react_compiler: ReactCompilerReport }

// error.rs
BuildError::ReactCompilerConfig { reason: String }      // code "react_compiler_config"
BuildError::ReactCompilerReact { version: String, problem: String }      // code "react_compiler_react_version" (problem: Task 4)
BuildError::ReactCompilerOtherReact { file: String, other: String, app_react: String }      // code "react_compiler_other_react" (Task 4)
// lib.rs
pub use output::ReactCompiler;
pub use react_compiler::{ReactCompilerReport, SkippedFunction};
```

**Rules:**
- `setting`: `ReactCompiler::Off` → `Off("off (option)")`. Else read `<app>/package.json`: no file, or no `ferrobase` key, or no `reactCompiler` key → continue; `false` → `Off("off (package.json)")`; `true` → continue; any other value, or a `ferrobase` that is no object, or a `package.json` that is not JSON → `ReactCompilerConfig` with `package.json: ferrobase.reactCompiler must be true or false` (or the JSON error). Then the app's `react` package: none → `Off("off (no react)")`; else `react_problem` (since Task 4): a version whose first number is 1 to 18 → `is older than 19`; a version that does not start with a number → `is not a version of React 19 or later`; a version `0.0.0-…` or 19 or later goes on to the module: no `./compiler-runtime` in `exports` (or no `compiler-runtime.js` with no `exports`), or no file → `has no module react/compiler-runtime …`; a module whose text and whose `require('./…')` files define no `c` → `has a module react/compiler-runtime with no export \`c\``; else `On`.
- The message of `ReactCompilerReact`: `React Compiler needs React 19 or later, with the module react/compiler-runtime and its export \`c\`; the app has React {version}, which {problem}. Use React 19, or turn the compiler off: "ferrobase": { "reactCompiler": false } in package.json, or --no-react-compiler`.
- `wants` (D3): the id has no `\0`; its path is the part before `?` (`web::split_query`); the extension is `ts`, `tsx`, `js` or `jsx`; the path is app code (`web::is_app_code`) or starts with a package root and has no `node_modules` component after it; and the code has no Flow pragma (`has_flow_pragma`, Task 4; `run` counts such a file in `flowFiles`).
- `run`: the name of the file is `sources::display(app, path)`. `Compiled` → the tally counts a compiled file and adds the skipped functions; `Unchanged` → an unchanged file and its skipped functions; `Failed` → a failed file and its reason. The tally is behind one `Mutex`; `finish` sorts, so the report does not depend on the order in which Rolldown calls the hook.
- `build_web_in_span` calls `setting` before the first write, with the checks that can refuse the build.
- `bundle()` can run two times (the shim run after a missing export of a dependency). It makes a new `Step` for each run and gives the report and the warnings back in `Bundled`. The second run's report is the build's report.
- `OneEntryPlugin::transform`, after the env scan and before the uniwind suffix and the server-only edit:

```rust
if let Some(module) = self.react_compiler.as_ref().and_then(|step| step.run(args.id, code)) {
    return Ok(Some(HookTransformOutput { code: Some(module.code), ..Default::default() }));
}
```
  The env scan keeps reading the source, not the compiler's output. Task 4 adds the map.
- `build_id` gets the text of `ManifestParts::react_compiler` as one more `put`, after the source maps field.
- Each `NativeOptions {` literal gets `react_compiler: ReactCompiler::FromApp`. The native build reads the field in Task 5.
- `worklets_version` keeps its error type and calls `package_version`.

**The fixture** `tests/fixture-react-compiler/`:

`package.json`: `{ "name": "fixture-react-compiler", "private": true, "version": "0.0.0", "type": "module" }`

`app/_layout.tsx`:
```tsx
import { Slot } from 'one'

export default function Layout() {
    return <Slot />
}
```

`app/index.tsx`:
```tsx
import { Text, View } from 'react-native'

export const LAB_MARKER = 'lab-marker-outside-a-component'

export default function Home() {
    return (
        <View>
            <Text>react compiler fixture</Text>
        </View>
    )
}
```

`lib/render-log.ts`:
```ts
const counts = new Map<string, number>()

export function rendered(name: string) {
    counts.set(name, (counts.get(name) ?? 0) + 1)
}

export function count(name: string) {
    return counts.get(name) ?? 0
}

export function said(_line: string) {}
```

`app/memo.tsx` (the lab page of D14; Task 8 copies it byte for byte):
```tsx
import { useLayoutEffect, useRef, useState } from 'react'
import { Pressable, Text, View } from 'react-native'
import { count, rendered, said } from '../lib/render-log'

function Fixed({ name }: { name: string }) {
    useLayoutEffect(() => {
        rendered(name)
    })
    return <Text>{name}</Text>
}

function Changing({ name, value }: { name: string; value: number }) {
    useLayoutEffect(() => {
        rendered(name)
    })
    return <Text>{`${name} value ${value}`}</Text>
}

function result(who: string) {
    const line = `${who} fixed=${count(`${who}-fixed`)} changing=${count(`${who}-changing`)}`
    said(line)
    return line
}

function Compiled() {
    const [tick, setTick] = useState(0)
    const [report, setReport] = useState('')
    return (
        <View>
            <Pressable testID="compiled-tick" role="button" onPress={() => setTick((n) => n + 1)}>
                <Text>{`compiled tick ${tick}`}</Text>
            </Pressable>
            <Pressable testID="compiled-report" role="button" onPress={() => setReport(result('compiled'))}>
                <Text>compiled report</Text>
            </Pressable>
            <Text testID="compiled-result">{report}</Text>
            <Fixed name="compiled-fixed" />
            <Changing name="compiled-changing" value={tick} />
        </View>
    )
}

function OptedOut() {
    'use no memo'
    const [tick, setTick] = useState(0)
    const [report, setReport] = useState('')
    return (
        <View>
            <Pressable testID="opted-out-tick" role="button" onPress={() => setTick((n) => n + 1)}>
                <Text>{`opted-out tick ${tick}`}</Text>
            </Pressable>
            <Pressable testID="opted-out-report" role="button" onPress={() => setReport(result('opted-out'))}>
                <Text>opted-out report</Text>
            </Pressable>
            <Text testID="opted-out-result">{report}</Text>
            <Fixed name="opted-out-fixed" />
            <Changing name="opted-out-changing" value={tick} />
        </View>
    )
}

function Violator() {
    const renders = useRef(0)
    renders.current += 1
    const [tick, setTick] = useState(0)
    const [report, setReport] = useState('')
    return (
        <View>
            <Pressable testID="violator-tick" role="button" onPress={() => setTick((n) => n + 1)}>
                <Text>{`violator tick ${tick}`}</Text>
            </Pressable>
            <Pressable testID="violator-report" role="button" onPress={() => setReport(result('violator'))}>
                <Text>violator report</Text>
            </Pressable>
            <Text testID="violator-result">{report}</Text>
            <Fixed name="violator-fixed" />
            <Changing name="violator-changing" value={tick} />
        </View>
    )
}

export default function Memo() {
    return (
        <View>
            <Compiled />
            <OptedOut />
            <Violator />
        </View>
    )
}
```

- [ ] **Step 1: Write the failing tests**

`crates/ferrobase-build/tests/react_compiler.rs`. The helpers `repo`, `copy_tree` and `fixture_app` are those of `tests/output.rs` (lines 20-38); copy the three functions. `fixture_app` panics with `run pnpm install --frozen-lockfile in example/` when `example/node_modules/react` is missing (add that assert).

```rust
use std::path::Path;

use ferrobase_build::{BuildError, BuildOptions, ReactCompiler, SourceMaps, build_web};

/// The text of every `.js` file of the output.
fn scripts(out: &Path) -> String {
    let mut text = String::new();
    for entry in walkdir::WalkDir::new(out.join("assets")).sort_by_file_name() {
        let entry = entry.unwrap();
        if entry.path().extension().is_some_and(|e| e == "js") {
            text.push_str(&std::fs::read_to_string(entry.path()).unwrap());
        }
    }
    assert!(!text.is_empty(), "the output has no script");
    text
}

fn plain() -> BuildOptions {
    BuildOptions { minify: false, ..Default::default() }
}

#[tokio::test]
async fn the_lab_page_is_compiled_and_the_report_counts_it() {
    let root = tempfile::tempdir().unwrap();
    let app = root.path().join("app");
    fixture_app("fixture-react-compiler", &app);
    let output = build_web(&app, &root.path().join("out"), &plain()).await.unwrap();
    let report = &output.react_compiler;
    assert_eq!(report.state, "on");
    assert_eq!(report.compiler.as_deref(), Some("oxc_react_compiler 0.143.0"));
    // _layout, index, memo are compiled; render-log has no component.
    assert_eq!((report.compiled_files, report.unchanged_files, report.failed_files), (3, 1, 0), "{report:?}");
    assert!(output.warnings.iter().all(|w| !w.code.starts_with("react_compiler")), "{:?}", output.warnings);
    let code = scripts(&root.path().join("out"));
    assert!(code.contains("react/compiler-runtime") || code.contains("compiler-runtime.js"), "the runtime module is not in the bundle");
}

#[tokio::test]
async fn the_violation_is_reported_with_its_place_and_is_no_warning() {
    let root = tempfile::tempdir().unwrap();
    let app = root.path().join("app");
    fixture_app("fixture-react-compiler", &app);
    let output = build_web(&app, &root.path().join("out"), &plain()).await.unwrap();
    let source = std::fs::read_to_string(app.join("app/memo.tsx")).unwrap();
    let violator = u32::try_from(source.lines().position(|l| l.starts_with("function Violator")).unwrap()).unwrap() + 1;
    let skipped = &output.react_compiler.skipped;
    assert_eq!(output.react_compiler.skipped_functions, 1, "{skipped:?}");
    assert_eq!(skipped[0].file, "app/memo.tsx");
    assert!((violator..=violator + 2).contains(&skipped[0].line), "line {} is not in Violator (line {violator})", skipped[0].line);
    assert!(output.warnings.iter().all(|w| w.code != "react_compiler_failed"));
}

#[tokio::test]
async fn off_by_the_option_and_off_by_the_key_give_one_output_and_another_id() {
    let root = tempfile::tempdir().unwrap();
    let app = root.path().join("app");
    fixture_app("fixture-react-compiler", &app);
    let on = build_web(&app, &root.path().join("on"), &plain()).await.unwrap();
    let option = BuildOptions { react_compiler: ReactCompiler::Off, ..plain() };
    let by_option = build_web(&app, &root.path().join("off1"), &option).await.unwrap();
    std::fs::write(app.join("package.json"), r#"{"name": "fixture-react-compiler", "ferrobase": {"reactCompiler": false}}"#).unwrap();
    let by_key = build_web(&app, &root.path().join("off2"), &plain()).await.unwrap();
    assert_eq!(by_option.react_compiler.state, "off (option)");
    assert_eq!(by_key.react_compiler.state, "off (package.json)");
    assert_eq!((by_option.react_compiler.compiled_files, by_key.react_compiler.compiled_files), (0, 0));
    assert_eq!(by_option.manifest.files, by_key.manifest.files, "the two ways to turn it off give other bytes");
    assert_eq!(by_option.manifest.build_id, by_key.manifest.build_id);
    assert_ne!(on.manifest.build_id, by_option.manifest.build_id);
    assert!(!scripts(&root.path().join("off1")).contains("compiler-runtime"));
}

#[tokio::test]
async fn the_id_changes_with_the_option_when_no_file_changes() {
    // An app in which the compiler changes no file: the output bytes are equal, and the ids are not.
    let root = tempfile::tempdir().unwrap();
    let app = root.path().join("app");
    fixture_app("fixture-react-compiler", &app);
    for file in ["app/_layout.tsx", "app/index.tsx", "app/memo.tsx"] {
        let text = std::fs::read_to_string(app.join(file)).unwrap();
        std::fs::write(app.join(file), format!("'use no memo'\n{text}")).unwrap();
    }
    let on = build_web(&app, &root.path().join("on"), &plain()).await.unwrap();
    let off = build_web(&app, &root.path().join("off"), &BuildOptions { react_compiler: ReactCompiler::Off, ..plain() }).await.unwrap();
    assert_eq!((on.react_compiler.state.as_str(), on.react_compiler.compiled_files), ("on", 0));
    assert_eq!(on.manifest.files, off.manifest.files);
    assert_ne!(on.manifest.build_id, off.manifest.build_id);
}

#[tokio::test]
async fn a_key_of_a_wrong_form_is_an_error() {
    let root = tempfile::tempdir().unwrap();
    let app = root.path().join("app");
    fixture_app("fixture-react-compiler", &app);
    std::fs::write(app.join("package.json"), r#"{"ferrobase": {"reactCompiler": "no"}}"#).unwrap();
    let error = build_web(&app, &root.path().join("out"), &plain()).await.unwrap_err();
    assert_eq!(error.code(), "react_compiler_config");
    assert!(error.to_string().contains("ferrobase.reactCompiler must be true or false"), "{error}");
    assert!(!root.path().join("out").exists(), "the build wrote before it refused");
}

#[tokio::test]
async fn a_syntax_error_is_rolldowns_error() {
    let root = tempfile::tempdir().unwrap();
    let app = root.path().join("app");
    fixture_app("fixture-react-compiler", &app);
    std::fs::write(app.join("app/index.tsx"), "export default function Home() {\n    return <View>\n}\n").unwrap();
    let error = build_web(&app, &root.path().join("out"), &plain()).await.unwrap_err();
    let all = error.diagnostics();
    assert_eq!(all.len(), 1, "{all:?}");
    assert_eq!(all[0].file.as_deref(), Some("app/index.tsx"));
    assert!(!all[0].code.starts_with("react_compiler"), "{all:?}");
}
```

Three more tests in the same file use an app that the test writes, with a stand-in `one` package (the helper `tiny_app` of `tests/output.rs`, line 57; copy it) and stand-in `react` packages:

- `an_app_without_react_builds_with_the_step_off`: `tiny_app` with one component file and no `node_modules/react` → the build passes, `state` is `off (no react)`, `compiled_files` is 0, and no script holds `compiler-runtime`.
- `react_18_is_an_error_that_names_the_version`: the same app with `node_modules/react/package.json` `{"name": "react", "version": "18.3.1"}` → `error.code() == "react_compiler_react_version"`, the message contains `18.3.1`, `reactCompiler` and `--no-react-compiler`, and the output directory does not exist. With `react_compiler: ReactCompiler::Off` the same app builds.
- `a_linked_package_is_compiled_and_a_dependency_is_not`: `fixture_app`; then a directory `<root>/outside/widgets` with `index.tsx` (a component with the text `MARKER_LINKED_PACKAGE`), and a symlink `<app>/packages/widgets` to it. `app/index.tsx` imports that component by the relative path `../packages/widgets/index` and renders it. The dependency is a file that the example already has: `node_modules/react-native-web/dist/exports/Text/index.js` (assert that it exists). Assert: `compiled_files` is 4 (the fixture's three and the package's file), a script of the output holds `MARKER_LINKED_PACKAGE`, and `ferrobase_build::react_compiler_wants_for_tests(&app, id)` is true for the package file through its link, true for its canonical path outside the app, and false for the `react-native-web` file.

Add `#[doc(hidden)] pub fn react_compiler_wants_for_tests(app: &Path, id: &str) -> Result<bool, BuildError>` to `lib.rs` (it makes a `Step` with the app's package roots and reads the file).

- [ ] **Step 2: Run the tests; they must fail**

Run: `CARGO_HOME=$HOME/code/vendor/cargo cargo test -p ferrobase-build --test react_compiler`
Expected: a compile error (`ReactCompiler`, `WebOutput::react_compiler` do not exist).

- [ ] **Step 3: Implement**, in this order: the dependency and `error.rs`; `output.rs` (the option, `PIPELINE_VERSION`, the id field); `react_compiler.rs`; `web.rs`; the literals.

- [ ] **Step 4: Run the crate's tests**

Run: `CARGO_HOME=$HOME/code/vendor/cargo cargo test -p ferrobase-build`
Expected: `tests/output.rs` fails on the recorded build id (the pipeline version and the id field changed, and the routes fixture is now compiled). Read the test at `tests/output.rs:262` for how the id is recorded, record it again, and say so in the commit. Any other failing test is a defect of this task or a real change of the output: find the cause. Do not change an assertion of another test to make it pass without the cause in the commit message.

- [ ] **Step 5: fmt, clippy, commit**

```bash
git add -A && git commit -m "build: React Compiler on app and package source in the web build, with an option and a report"
```

---

### Task 3b: Vendor the compiler crate with source spans

`oxc_react_compiler` 0.143.0 (the last release on crates.io) gives no source place inside a compiled function, so a source map points each line of a compiled function at the function's first line (D12). Oxc 0.145.0 added the places (PR 25462 "Preserve source spans"), but Oxc did not publish the crate again. This task copies the crate's source from the Oxc release of Rolldown's Oxc version, so that the build links one Oxc version (D1) and its maps are exact.

**Files:**
- Create: `vendor/oxc_react_compiler/` (an exact copy of the publish set; since Task 6 fix round 2 a copy with recorded local changes, two since the owner fixes of 2026-12-07, see `VENDORED.md`: `Cargo.toml`, `LICENSE`, `README.md`, `CHANGELOG.md`, `src/`, `examples/`), `vendor/oxc_react_compiler/VENDORED.md`, `vendor/Cargo.toml` (the inherited fields and versions of Oxc's workspace), `vendor/.rustfmt.toml` (Oxc's; since fix round 1 `disable_all_formatting = true`, and the hash covers all of `vendor/`)
- Modify: `Cargo.toml` (`exclude` gets `vendor`), `.gitattributes` (the copy keeps its bytes), `Cargo.lock`
- Modify: `crates/ferrobase-react-compiler/` (`Cargo.toml`, `src/lib.rs`, `src/candidates.rs`, `src/compiled.rs`, `src/group.rs`, `src/guard.rs`); create `tests/vendored.rs`
- Modify: `tools/regenerate-react-compiler-expected.mjs`, `tools/react-compiler-reference/package.json` and its lock file, `tests/fixture-babel-expected/`, `tests/corpus/` (three `.js`/`.jsx` files)
- Modify: `crates/ferrobase-build/src/react_compiler.rs` (`module_map`, `Step::new`), `src/web.rs`, `src/native/mod.rs`, `src/lib.rs`; `tests/output.rs`, `tests/react_compiler.rs`, `tests/native_swc.rs`, `tests/fixture-routes-build-id.txt`

- [ ] **Step 1: Prove the facts.** Fetch the tag `crates_v0.158.0` of `https://github.com/oxc-project/oxc` (shallow) into a scratch directory. Record the commit id and the date. Prove that the tag has the span fix (the count of empty spans in `codegen_reactive_function.rs`, and the call that gives an instruction's span to its value), that each dependency of the crate is published at the version that the tag uses, and that Rolldown 1.3.2 uses Oxc 0.158.0. If a fact is false, stop and report.

- [ ] **Step 2: Vendor the crate.** Copy the publish set with one `rsync`, unchanged. Write `VENDORED.md`: the source, the tag, the commit, the licence, the reason, the copy command, the local changes (none), and the hash of the copy with the command that makes it. Commit the copy alone.

- [ ] **Step 3: Move the crate.** The crate takes `oxc_react_compiler` by path and the Oxc crates at `=0.158.0`. Copy the compile candidates again from the vendored `program.rs`. Keep the earlier behaviour with explicit options: ESLint suppressions do not stop the compiler (`eslint_suppression_rules: Some(vec![])`), and `validate_no_void_use_memo` is on. `options_text` names both (since fix round 1 it is `options_text(Options)`, and it names each field of `Options` too). `COMPILER_VERSION` is `0.158.0`. A test checks that `VENDORED.md` names the tag and that Cargo.lock has one version of each Oxc crate. `tests/vendored.rs` checks the hash. Check each "Known limits of the port" in the crate's documentation against the vendored code.

- [ ] **Step 4: JSX in `.js`.** `Input` gets `jsx_in_js` (since fix round 1 a field of `Options`, and in the options text as `jsx-in-js=on|off`): read `.js` with JSX (since the owner fixes of 2026-12-07 not `.mjs` or `.cjs`, as the bundlers read them). Both steps set it: both bundles read `.js` with JSX (`module_types`; the web build since the owner fixes of 2026-12-07, before which JSX in `.js` was the web build's syntax error). Tests: a `.js` component with JSX is compiled; a `.js` file with no JSX is unchanged with no warning; one build test on the web and one in the native build.

- [ ] **Step 5: The reference records.** The upstream revision stays `facebook/react` 560db51408f4 (the tag has no later vendor commit; the changes of Oxc 0.144.0 to 0.158.0 are Oxc's own). No Babel build is newer than `0.0.0-experimental-a1856f3-20260507`, so the pin stays. Add `.js` and `.jsx` files to the corpus (the tool reads them with `@babel/plugin-syntax-jsx`), run the tool with `--scan`, and review each new or gone difference with its smallest input and whether a stale value is possible. Write `counts.json` again.

- [ ] **Step 6: Exact places in the maps.** First, `the_sources_of_a_map_are_the_apps_files_and_its_packages_with_their_content` must fail with its message (the marker now maps to its own line). Then the step gives the compiler's own code a token with no source (D12). A new test asserts the exact line and column of a marker in a memo block, a JSX element, a hook call, a statement, code after the compiled function, code in a file that the compiler does not change, and an outlined `_temp` function and its body; and no source for the memo cache call, the test and the store of a slot, and `else`.

- [ ] **Step 7: Record the changed values.** Run the build id test with `FERROBASE_BLESS=1`, and give each changed value with its old value, its new value and its cause.

- [ ] **Step 8: Check.** `cargo test -p ferrobase-react-compiler`, `cargo test -p ferrobase-build`, `cargo build --release -p ferrobase --locked` (give the size before and after), `cargo fmt --all --check`, `CARGO_BUILD_WARNINGS=deny cargo clippy --workspace --all-targets`, and `cargo tree -d` (no Oxc crate in two versions).

---

### Task 4: Source maps of the web build

**Files:**
- Modify: `src/web.rs` (`oxc_sourcemap.workspace = true` is already in `[dependencies]` of `crates/ferrobase-build/Cargo.toml` since Task 3)
- Test: `crates/ferrobase-build/tests/react_compiler.rs`

**Interfaces:**
- Consumes: `Step::new(app: &Path, map: bool, build: Build) -> Result<Step, BuildError>` (`Build::{Web, Native}`, Task 5's fix round), and `Module { code: String, map: Option<oxc_sourcemap::SourceMap<'static>> }` of Task 3. Since Task 3b, `Step::run` reads the compiler's JSON map with `module_map` (one source: the module id, with the module's text as its content; a token with no source for the compiler's own code), so `Module::map` is a parsed map, not JSON.
- Produces: no new item. `bundle()` gives `map = !matches!(source_maps, SourceMaps::None)` and `Build::Web` to `Step::new`, and the hook gives the map to Rolldown. Since Task 3b, `web.rs` has this code:

```rust
if let Some(module) = self.react_compiler.as_ref().and_then(|step| step.run(args.id, code)) {
    let map = module.map.map_or(HookTransformOutputMap::Null, Into::into);
    return Ok(Some(HookTransformOutput { code: Some(module.code), map, ..Default::default() }));
}
```
`HookTransformOutputMap` is in `rolldown::plugin` (`rolldown_plugin-1.3.2/src/types/hook_transform_output.rs`). Task 3b's `code_inside_a_compiled_function_maps_to_its_exact_place` (`tests/output.rs`) already asserts exact places in a web map. Step 2 below can therefore pass at once: then show that the test fails when the hook gives `HookTransformOutputMap::Null`, and put the code back.

- [ ] **Step 1: Write the failing test**

Add to `tests/react_compiler.rs`. The helpers `map_of`, `sources_of` and `position` are those of `tests/output.rs` (used at lines 728-750); copy them.

```rust
/// The source line (from 1) that the map gives for the first place of `marker` in the chunk that holds it.
fn source_line_of(out: &Path, marker: &str) -> (String, u32) {
    let chunk = walkdir::WalkDir::new(out.join("assets"))
        .into_iter()
        .filter_map(Result::ok)
        .find(|e| e.path().extension().is_some_and(|x| x == "js") && std::fs::read_to_string(e.path()).unwrap().contains(marker))
        .unwrap_or_else(|| panic!("no chunk holds {marker}"));
    let code = std::fs::read_to_string(chunk.path()).unwrap();
    let (line, column) = position(&code, code.find(marker).unwrap());
    let map_text = std::fs::read_to_string(format!("{}.map", chunk.path().display())).unwrap();
    let map = oxc_sourcemap::SourceMap::from_json_string(&map_text).unwrap();
    let table = map.generate_lookup_table();
    let token = map.lookup_token(&table, line, column).unwrap_or_else(|| panic!("no token at {marker}"));
    (map.get_source(token.get_source_id().unwrap()).unwrap().to_string(), token.get_src_line() + 1)
}

fn line_in(source: &str, marker: &str) -> u32 {
    u32::try_from(source.lines().position(|l| l.contains(marker)).unwrap()).unwrap() + 1
}

#[tokio::test]
async fn the_map_of_a_compiled_file_points_at_the_source() {
    let root = tempfile::tempdir().unwrap();
    let app = root.path().join("app");
    fixture_app("fixture-react-compiler", &app);
    let out = root.path().join("out");
    let options = BuildOptions { minify: true, source_maps: SourceMaps::Served, ..Default::default() };
    let output = build_web(&app, &out, &options).await.unwrap();
    assert_eq!(output.react_compiler.compiled_files, 3, "the files must be compiled, or this test proves nothing");
    let index = std::fs::read_to_string(app.join("app/index.tsx")).unwrap();
    let memo = std::fs::read_to_string(app.join("app/memo.tsx")).unwrap();
    // Outside a component: the compiler only prints this line again.
    assert_eq!(source_line_of(&out, "lab-marker-outside-a-component"), ("app/index.tsx".to_string(), line_in(&index, "lab-marker-outside-a-component")));
    // Inside a memo block of a compiled component.
    assert_eq!(source_line_of(&out, "compiled-fixed"), ("app/memo.tsx".to_string(), line_in(&memo, "\"compiled-fixed\"")));
    // Inside a function that the compiler left as it is.
    assert_eq!(source_line_of(&out, "violator-fixed"), ("app/memo.tsx".to_string(), line_in(&memo, "\"violator-fixed\"")));
    // The map holds the source that the developer wrote, not the compiler's output.
    let mut found = 0;
    for name in output.manifest.files.keys().filter(|name| name.ends_with(".js.map")) {
        let map = map_of(&out, &name[..name.len() - 4]);
        for (at, source) in sources_of(&map).iter().enumerate() {
            if source == "app/memo.tsx" {
                assert_eq!(map["sourcesContent"][at].as_str().unwrap(), memo);
                found += 1;
            }
        }
    }
    assert!(found > 0, "no map names app/memo.tsx");
}
```

- [ ] **Step 2: Run it; it must fail**

Run: `CARGO_HOME=$HOME/code/vendor/cargo cargo test -p ferrobase-build --test react_compiler the_map_of`
Expected: FAIL: a source line is wrong (Rolldown reads the compiler's output as the source of the positions).

- [ ] **Step 3: Implement** the change of "Interfaces".

- [ ] **Step 4: Run the test**

Expected: PASS. If the first assertion passes and the second fails, the port gives no position to the code inside a memo block (D12, "Not verified"). Stop and report the tokens of `app/memo.tsx` in the map. Do not change the assertion.

- [ ] **Step 5: Run the crate's tests, fmt, clippy, commit**

```bash
git add -A && git commit -m "build: the source map of a file that React Compiler changed points at the source"
```

---

### Task 5: The native build

> **Done (14a388b, fix round 006ddf9).** The fix round replaced the `jsx_in_js` flag of `Step::new` with `Build::{Web, Native}`, and turned function outlining off in the native build (`Outlining::Off`). Since Task 3b's fix round 1, `Input` takes `options: Options` (`Build::Native.options()` in the native step), so `Input { name, source, map: false }` in the code below is now `Input { name, source, map: false, options }`.

**Files:**
- Modify: `crates/ferrobase-build/src/native/mod.rs`, `src/native/output.rs`
- Test: `crates/ferrobase-build/tests/react_compiler.rs`, `tests/native_swc.rs`

**Interfaces:**
- Consumes: `setting`, `Step`, `Module`, `off_report`, `ReactCompilerReport::id_text` of Task 3.
- Produces:

```rust
// native/mod.rs
pub(crate) struct NativeBundle { /* the fields of today, and: */ pub react_compiler: ReactCompilerReport }
// native/output.rs
pub struct NativeOutput { /* the fields of today, and: */ pub react_compiler: ReactCompilerReport }
fn bundle_id(options: &NativeOptions, react_compiler: &str, code: &str, files: &BTreeMap<String, FileEntry>, launch: &str) -> String;
```

**Rules:**
- `bundle_native` calls `setting(app, options.react_compiler)` with the first checks. `run()` makes one `Step` for each bundle run (`map: false`), as the web build does, and the second run's report is the build's report.
- `NativePlugin::transform`, after the env scan and the worklets-package check:

```rust
let compiled = self.react_compiler.as_ref().and_then(|step| step.run(args.id, code));
let code = compiled.as_ref().map_or(code, |module| module.code.as_str());
match module_transforms(args.id, code, self.worklets_version.as_deref(), file) {
    Ok(Some(code)) => Ok(Some(HookTransformOutput { code: Some(code), ..Default::default() })),
    Ok(None) => Ok(compiled.map(|m| m.code).or(patched).map(|code| HookTransformOutput { code: Some(code), ..Default::default() })),
    Err(error) => Err(self.fail(file(), error)),
}
```
  So the order for one app file is: the `'worklet'` directives of the auto-worklet positions (only when the worklets transform reads the file; `native::compile`, fix round 2), React Compiler, then the view-config codegen of a spec, then the worklets transform. A file with a Flow pragma is not compiled (D3) and gets the Flow strip as today (the strip keeps its wider test: `@flow` anywhere in a `.js` file); a Flow spec with no pragma does not get to the compiler.
- `bundle_id` puts the id text after the Hermes tag.
- The warnings of `Step::finish` join the warnings of the bundle.

- [ ] **Step 1: Write the failing tests**

`tests/native_swc.rs` (no `node_modules`; `ferrobase_react_compiler` is a dependency of `ferrobase-build`, so the test can name it; `worklets_for_tests` is in `lib.rs`). If the worklets crate marks a worklet with another name than `__workletHash`, use the mark that the worklets tests of this file already assert:

```rust
#[test]
fn the_worklets_transform_reads_the_output_of_react_compiler() {
    let source = "import Animated, { useAnimatedStyle, useSharedValue } from 'react-native-reanimated'\nexport function Box({ size }: { size: number }) {\n    const width = useSharedValue(size)\n    const style = useAnimatedStyle(() => {\n        'worklet'\n        return { width: width.value }\n    })\n    return <Animated.View style={style} />\n}\n";
    let compiled = ferrobase_react_compiler::compile(&ferrobase_react_compiler::Input { name: "app/box.tsx", source, map: false });
    let ferrobase_react_compiler::Outcome::Compiled { code, .. } = compiled else { panic!("not compiled: {compiled:?}") };
    assert!(code.contains("'worklet'") || code.contains("\"worklet\""), "the directive is gone: {code}");
    let out = ferrobase_build::worklets_for_tests("app/box.tsx", &code, "0.13.0").unwrap();
    assert!(out.contains("__workletHash"), "the worklet was not transformed: {out}");
    assert!(out.contains("_c("), "the memo cache is gone: {out}");
}
```

`tests/react_compiler.rs` (the fixture has no native-only package, so it builds for native with the example's `node_modules`; the options are those of `tests/native.rs`, with `Bytecode::PlainJs` and `minify: false`):

```rust
#[tokio::test]
async fn the_native_bundle_is_compiled_for_each_platform_and_the_id_follows_the_option() {
    for platform in [Platform::Ios, Platform::Android] {
        let root = tempfile::tempdir().unwrap();
        let app = root.path().join("app");
        fixture_app("fixture-react-compiler", &app);
        let on = build_native(&app, &root.path().join("on"), &native_options(platform, ReactCompiler::FromApp)).await.unwrap();
        let off = build_native(&app, &root.path().join("off"), &native_options(platform, ReactCompiler::Off)).await.unwrap();
        assert_eq!((on.react_compiler.state.as_str(), on.react_compiler.compiled_files), ("on", 3), "{platform}");
        assert_eq!(on.react_compiler.skipped_functions, 1);
        assert_eq!(off.react_compiler.state, "off (option)");
        assert_ne!(on.manifest.bundle_id, off.manifest.bundle_id);
        let bundle = std::fs::read_to_string(root.path().join("on/bundle.js")).unwrap();
        assert!(bundle.contains("compiler-runtime"), "{platform}: the runtime module is not in the bundle");
        assert!(!std::fs::read_to_string(root.path().join("off/bundle.js")).unwrap().contains("compiler-runtime"));
    }
}

#[tokio::test]
async fn the_native_report_is_the_web_report() {
    // One compiler, one file set: the same counts and the same skipped functions on the three targets.
    let root = tempfile::tempdir().unwrap();
    let app = root.path().join("app");
    fixture_app("fixture-react-compiler", &app);
    let web = build_web(&app, &root.path().join("web"), &plain()).await.unwrap().react_compiler;
    let ios = build_native(&app, &root.path().join("ios"), &native_options(Platform::Ios, ReactCompiler::FromApp)).await.unwrap().react_compiler;
    assert_eq!(web, ios);
}
```
`native_options(platform, react_compiler)` is a helper of the test file that fills each field of `NativeOptions`.

Also add to the unit tests of `native/output.rs`: `the_react_compiler_text_is_an_input_of_the_id` (two calls of `bundle_id` that differ only in the text give two ids).

- [ ] **Step 2: Run; they must fail**

Run: `CARGO_HOME=$HOME/code/vendor/cargo cargo test -p ferrobase-build --test react_compiler --test native_swc`
Expected: a compile error (`NativeOutput::react_compiler`), then, with the field only, `compiled_files` is 0.

- [ ] **Step 3: Implement.**

- [ ] **Step 4: Run the crate's tests** (`cargo test -p ferrobase-build`). The native tests of part 5b now build with the compiler on. A test that fails shows a defect of the order or a real change: find the cause.

- [ ] **Step 5: fmt, clippy, commit**

```bash
git add -A && git commit -m "build-native: React Compiler before the view-config codegen and the worklets transform"
```

---

### Task 6: The cache

**Files:**
- Create: `crates/ferrobase-build/src/react_compiler/cache.rs`
- Modify: `crates/ferrobase-build/src/react_compiler.rs`, `src/output.rs`, `src/native/mod.rs`, `src/web.rs`, `src/native/output.rs`, `src/error.rs`; each `NativeOptions {` literal
- Test: `crates/ferrobase-build/tests/react_compiler_cache.rs`, unit tests in `cache.rs`

**Interfaces:**
- Consumes: `Step` of Task 3, with `Build` and `Build::options()` of Task 5's fix round, and `options_text(Options)` (Task 3b fix round 1).
- Facts since Task 2: a non-failed `Outcome` also has `notes`, `opted_out` and the case `AlreadyCompiled`, and `Skipped` has `name` and `diagnostics`. An `Entry` must give `Step::run` each of them, so that a hit gives the same tally and report as a compile. The `Entry` below shows the first design; give it these fields too.
- Produces:

```rust
// output.rs and native/mod.rs
pub struct BuildOptions  { /* … */ pub cache: Option<PathBuf> }
pub struct NativeOptions { /* … */ pub cache: Option<PathBuf> }
// error.rs
BuildError::CacheDir { path: PathBuf, reason: String }   // code "cache_dir_invalid"
// react_compiler/cache.rs
pub(crate) const CACHE_FORMAT: u32 = 1;
#[derive(Debug)]
pub(crate) struct Cache { dir: PathBuf, error: Mutex<Option<String>> }
/// What the cache holds for one file: the outcome that is not a failure.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct Entry { pub format: u32, pub key: String, pub code: Option<String>, pub map: Option<String>, pub skipped: Vec<(u32, u32, String)> }
pub(crate) fn key(version: &str, options: &str, name: &str, map: bool, source: &str) -> String;   // 64 hex
impl Cache {
    /// Checks the directory against the output and the app, and does not create it.
    pub(crate) fn new(dir: &Path, out: &Path, app: &Path) -> Result<Self, BuildError>;
    pub(crate) fn get(&self, key: &str) -> Option<Entry>;
    pub(crate) fn put(&self, entry: &Entry);
    /// The first error of a read or a write, as the warning `react_compiler_cache`.
    pub(crate) fn warning(&self) -> Option<Diagnostic>;
}
// react_compiler.rs
impl Step { pub(crate) fn new(app: &Path, map: bool, build: Build, cache: Option<Arc<Cache>>) -> Result<Self, BuildError>; }
```

**Rules:**
- (Corrected after Task 6: the key that was built is in D9. It adds `VENDORED_HASH`, `WRAPPER_VERSION` and `STEP_VERSION` after the version, the options text is `Build::key_text()`, and the source is the text that the compiler reads. The entry holds the whole outcome, and a parse or fatal failure is cached; a panic is not.)
- `key`: SHA-256 with `output::put` over, in this order: `ferrobase react compiler cache`, `CACHE_FORMAT`, `COMPILER_CRATE`, the version, the options text, `map` or `no map`, the name, the source. The version and the options are parameters so that a unit test can change them; `Step` gives `COMPILER_VERSION` and `options_text(self.build.options())`. The options text names each field of `Options` (D9), so the key of the web build and the key of the native build differ: a web build does not warm the native build, and iOS and Android share entries.
- The file of a key: `<dir>/react-compiler/<first 2 hex>/<key>.json`, the `Entry` as JSON.
- `get`: no file → `None`, and no error. A file that is not JSON, or whose `format` is not `CACHE_FORMAT`, or whose `key` is not the key asked for → `None`, and no error (the next `put` replaces it). Any other read error → `None`, and the error is recorded.
- `put`: create the two directories, write a `tempfile::NamedTempFile` in the entry's directory, and `persist` it onto the name (a rename: a reader never sees half a file). An error is recorded and is not returned.
- `Step::run` with a cache: compute the key; a hit gives the entry's code, map and skipped functions to the same tally as a compile, and counts `cache_hits`; a miss compiles, counts `cache_misses`, and calls `put` for `Compiled` and `Unchanged`. `Failed` is never stored.
- `Cache::new` refuses, with `CacheDir`: a path that exists and is no directory; a directory that is the output, inside it or around it; a directory inside `<app>/app`, `<app>/lib`, `<app>/packages` or `<app>/public`. It compares normalised absolute paths (`sources::normalize`), and a path that does not exist yet is allowed. The build calls it with the first checks, before any write.
- One `Cache` serves the two bundle runs of one build. The counts of the report are those of the last run.
- The warning joins the build's warnings.

- [ ] **Step 1: Write the failing tests**

Unit tests in `cache.rs`:

```rust
#[test]
fn the_key_changes_with_each_field_and_has_no_other_input() {
    let base = key("0.158.0", "mode=infer", "app/a.tsx", false, "x");
    assert_eq!(base, key("0.158.0", "mode=infer", "app/a.tsx", false, "x"));
    assert_eq!(base.len(), 64);
    for other in [
        key("0.159.0", "mode=infer", "app/a.tsx", false, "x"),
        key("0.158.0", "mode=all", "app/a.tsx", false, "x"),
        key("0.158.0", "mode=infer", "app/b.tsx", false, "x"),
        key("0.158.0", "mode=infer", "app/a.tsx", true, "x"),
        key("0.158.0", "mode=infer", "app/a.tsx", false, "y"),
    ] {
        assert_ne!(base, other);
    }
    // Two fields cannot run together: ("ab", "c") is not ("a", "bc").
    assert_ne!(key("0.158.0", "ab", "c", false, "x"), key("0.158.0", "a", "bc", false, "x"));
    // The web and the native options give two keys.
    let web = options_text(Build::Web.options());
    let native = options_text(Build::Native.options());
    assert_ne!(key("0.158.0", &web, "app/a.tsx", false, "x"), key("0.158.0", &native, "app/a.tsx", false, "x"));
}

#[test]
fn an_entry_comes_back_and_a_damaged_one_is_a_miss_with_no_error() {
    let dir = tempfile::tempdir().unwrap();
    let cache = Cache { dir: dir.path().to_path_buf(), error: Mutex::default() };
    let k = key("0.158.0", "o", "app/a.tsx", false, "x");
    assert_eq!(cache.get(&k), None);
    let entry = Entry { format: CACHE_FORMAT, key: k.clone(), code: Some("y".into()), map: None, skipped: vec![(1, 2, "r".into())] };
    cache.put(&entry);
    assert_eq!(cache.get(&k), Some(entry.clone()));
    let file = dir.path().join("react-compiler").join(&k[..2]).join(format!("{k}.json"));
    for damaged in ["", "{", r#"{"format":99}"#, &serde_json::to_string(&Entry { key: "0".repeat(64), ..entry.clone() }).unwrap()] {
        std::fs::write(&file, damaged).unwrap();
        assert_eq!(cache.get(&k), None, "{damaged}");
    }
    assert!(cache.warning().is_none());
}
```

`tests/react_compiler_cache.rs` (the helpers of `tests/react_compiler.rs`, and `read_tree` of `crates/ferrobase/tests/build_numbers.rs`, lines 24-38; copy them):

```rust
fn with_cache(cache: &Path) -> BuildOptions {
    BuildOptions { minify: true, source_maps: SourceMaps::Served, cache: Some(cache.to_path_buf()), ..Default::default() }
}

#[tokio::test]
async fn a_cold_build_a_cached_build_and_a_build_with_no_cache_give_equal_bytes() {
    let root = tempfile::tempdir().unwrap();
    let app = root.path().join("app");
    fixture_app("fixture-react-compiler", &app);
    let cache = root.path().join("cache");
    let cold = build_web(&app, &root.path().join("cold"), &with_cache(&cache)).await.unwrap();
    let warm = build_web(&app, &root.path().join("warm"), &with_cache(&cache)).await.unwrap();
    let none = build_web(&app, &root.path().join("none"), &BuildOptions { cache: None, ..with_cache(&cache) }).await.unwrap();
    // The four files that the compiler reads: three compiled, one unchanged.
    assert_eq!((cold.react_compiler.cache_hits, cold.react_compiler.cache_misses), (0, 4));
    assert_eq!((warm.react_compiler.cache_hits, warm.react_compiler.cache_misses), (4, 0), "the second build did not use the cache");
    assert_eq!((none.react_compiler.cache_hits, none.react_compiler.cache_misses), (0, 0));
    let bytes = read_tree(&root.path().join("cold"));
    assert_eq!(bytes, read_tree(&root.path().join("warm")));
    assert_eq!(bytes, read_tree(&root.path().join("none")));
    assert_eq!(cold.manifest.build_id, warm.manifest.build_id);
    // The reports are equal but for the two cache counts.
    let strip = |mut r: ferrobase_build::ReactCompilerReport| { r.cache_hits = 0; r.cache_misses = 0; r };
    assert_eq!(strip(cold.react_compiler), strip(warm.react_compiler.clone()));
    assert_eq!(strip(warm.react_compiler), strip(none.react_compiler));
}

#[tokio::test]
async fn the_native_build_does_not_use_the_entries_of_the_web_build_and_gives_the_bytes_of_no_cache() {
    let root = tempfile::tempdir().unwrap();
    let app = root.path().join("app");
    fixture_app("fixture-react-compiler", &app);
    let cache = root.path().join("cache");
    let entries = || walkdir::WalkDir::new(&cache).into_iter().filter_map(Result::ok).filter(|e| e.file_type().is_file()).count();
    // The options of the two builds differ (D9), so the web entries are not the native entries. (The report counts
    // only the last bundle run of a native build, which reads the entries of the first run: count the files.)
    let web = BuildOptions { cache: Some(cache.clone()), ..Default::default() };
    assert_eq!(build_web(&app, &root.path().join("web"), &web).await.unwrap().react_compiler.cache_misses, 4);
    assert_eq!(entries(), 4);
    build_native(&app, &root.path().join("c"), &native_options(Platform::Ios, Some(&cache))).await.unwrap();
    assert_eq!(entries(), 8, "the native build used the entries of the web build");
    // Android has the options of iOS: it uses the entries of the iOS build and adds none.
    let cached = build_native(&app, &root.path().join("a"), &native_options(Platform::Android, Some(&cache))).await.unwrap();
    let plain = build_native(&app, &root.path().join("b"), &native_options(Platform::Android, None)).await.unwrap();
    assert_eq!((cached.react_compiler.cache_hits, cached.react_compiler.cache_misses), (4, 0));
    assert_eq!(entries(), 8);
    assert_eq!(read_tree(&root.path().join("a")), read_tree(&root.path().join("b")));
    assert_eq!(cached.manifest.bundle_id, plain.manifest.bundle_id);
}

#[tokio::test]
async fn one_changed_file_is_one_miss() {
    let root = tempfile::tempdir().unwrap();
    let app = root.path().join("app");
    fixture_app("fixture-react-compiler", &app);
    let cache = root.path().join("cache");
    build_web(&app, &root.path().join("a"), &with_cache(&cache)).await.unwrap();
    let index = std::fs::read_to_string(app.join("app/index.tsx")).unwrap();
    std::fs::write(app.join("app/index.tsx"), index.replace("react compiler fixture", "changed text")).unwrap();
    let second = build_web(&app, &root.path().join("b"), &with_cache(&cache)).await.unwrap();
    assert_eq!((second.react_compiler.cache_hits, second.react_compiler.cache_misses), (3, 1));
    let fresh = build_web(&app, &root.path().join("c"), &BuildOptions { cache: None, ..with_cache(&cache) }).await.unwrap();
    assert_eq!(read_tree(&root.path().join("b")), read_tree(&root.path().join("c")));
    assert_eq!(second.manifest.build_id, fresh.manifest.build_id);
}

#[tokio::test]
async fn damaged_entries_are_misses_and_the_bytes_are_those_of_no_cache() {
    let root = tempfile::tempdir().unwrap();
    let app = root.path().join("app");
    fixture_app("fixture-react-compiler", &app);
    let cache = root.path().join("cache");
    build_web(&app, &root.path().join("a"), &with_cache(&cache)).await.unwrap();
    let mut damaged = 0;
    for entry in walkdir::WalkDir::new(&cache).into_iter().filter_map(Result::ok).filter(|e| e.file_type().is_file()) {
        std::fs::write(entry.path(), "{\"format\":1,\"key\":\"wrong\",\"code\":\"throw 1\",\"map\":null,\"skipped\":[]}").unwrap();
        damaged += 1;
    }
    assert_eq!(damaged, 4);
    let second = build_web(&app, &root.path().join("b"), &with_cache(&cache)).await.unwrap();
    assert_eq!((second.react_compiler.cache_hits, second.react_compiler.cache_misses), (0, 4));
    assert!(second.warnings.iter().all(|w| w.code != "react_compiler_cache"));
    let fresh = build_web(&app, &root.path().join("c"), &BuildOptions { cache: None, ..with_cache(&cache) }).await.unwrap();
    assert_eq!(read_tree(&root.path().join("b")), read_tree(&root.path().join("c")));
    // The damaged entries were replaced: the next build has four hits.
    assert_eq!(build_web(&app, &root.path().join("d"), &with_cache(&cache)).await.unwrap().react_compiler.cache_hits, 4);
}

#[tokio::test]
async fn a_cache_that_cannot_be_written_gives_one_warning_and_the_bytes_of_no_cache() {
    let root = tempfile::tempdir().unwrap();
    let app = root.path().join("app");
    fixture_app("fixture-react-compiler", &app);
    let cache = root.path().join("cache");
    // The directory of the entries is a file: no entry can be written.
    std::fs::create_dir_all(&cache).unwrap();
    std::fs::write(cache.join("react-compiler"), "not a directory").unwrap();
    let output = build_web(&app, &root.path().join("a"), &with_cache(&cache)).await.unwrap();
    assert_eq!(output.warnings.iter().filter(|w| w.code == "react_compiler_cache").count(), 1, "{:?}", output.warnings);
    assert_eq!(output.react_compiler.compiled_files, 3);
    let fresh = build_web(&app, &root.path().join("b"), &BuildOptions { cache: None, ..with_cache(&cache) }).await.unwrap();
    assert_eq!(output.manifest.files, fresh.manifest.files);
}

#[tokio::test]
async fn a_cache_in_or_around_the_output_or_in_the_sources_is_refused_before_a_write() {
    let root = tempfile::tempdir().unwrap();
    let app = root.path().join("app");
    fixture_app("fixture-react-compiler", &app);
    let out = root.path().join("o/out");
    for cache in [out.clone(), out.join("cache"), root.path().join("o"), app.join("lib/cache"), app.join("package.json")] {
        let error = build_web(&app, &out, &with_cache(&cache)).await.unwrap_err();
        assert_eq!(error.code(), "cache_dir_invalid", "{}", cache.display());
        assert!(!out.exists(), "the build wrote before it refused {}", cache.display());
        assert!(!cache.join("react-compiler").exists());
    }
}
```
`native_options(platform, cache)` here fills each field of `NativeOptions` with `Bytecode::PlainJs`, `minify: false`, `react_compiler: ReactCompiler::FromApp`.

- [ ] **Step 2: Run; they must fail**

Run: `CARGO_HOME=$HOME/code/vendor/cargo cargo test -p ferrobase-build --test react_compiler_cache`
Expected: a compile error (`BuildOptions::cache` does not exist).

- [ ] **Step 3: Implement.** Update the doc comment of `BuildOptions` ("There is no cache option" is no longer true).

- [ ] **Step 4: Run the crate's tests, fmt, clippy, commit**

```bash
CARGO_HOME=$HOME/code/vendor/cargo cargo test -p ferrobase-build
git add -A && git commit -m "build: a cache on disk for React Compiler, proved byte-equal to a cold build"
```

---

### Task 7: The commands, `serve`, and CI

**Files:**
- Modify: `crates/ferrobase/src/main.rs`, `src/build_command.rs`, `src/build_native_command.rs`, `src/lib.rs`
- Modify: `crates/ferrobase/tests/build_command.rs`, `tests/build_native.rs`, `tests/build_numbers.rs`, `tests/native_numbers.rs`, `.github/workflows/ci.yml`

**Interfaces:**
- Consumes: `ReactCompiler`, `ReactCompilerReport`, `BuildOptions::cache`, `NativeOptions::cache`.
- Produces:
  - `ferrobase build … [--no-react-compiler] [--cache <dir>]` and `ferrobase build-native … [--no-react-compiler] [--cache <dir>]`.
  - `BuildArgs` and `BuildNativeArgs` get `pub react_compiler: bool` (false with the flag) and `pub cache: Option<PathBuf>`.
  - The `--json` object of each command gets `"reactCompiler"`: the report as JSON (since Tasks 2 to 3b its fields are `state`, `compiler`, `compiledFiles`, `unchangedFiles`, `alreadyCompiledFiles`, `failedFiles`, `flowFiles` (Task 4), `skippedFunctions`, `optedOutFunctions`, `skipped`, `notes`, `failed`, `cacheHits`, `cacheMisses`; `compiler` is `"oxc_react_compiler 0.158.0"`) with at most 20 entries in `skipped` and, when some were left out, `"omittedSkipped": <n>` in the same object.
  - Without `--json`, each command writes one line to stderr when the state is `on`: `React Compiler: <c> files compiled, <u> unchanged, <f> failed, <s> functions not compiled`. With another state: `React Compiler: <state>`.
  - `ferrobase serve` gives `cache: Some(<data>/cache)` to its web build and logs `tracing::info!(state, compiled_files, skipped_functions, "react compiler")`.

**Rules:**
- The clap texts: `--no-react-compiler`: "Do not run React Compiler. The key \"ferrobase\": { \"reactCompiler\": false } of package.json does the same for each command." `--cache <DIR>`: "Keep the output of React Compiler for each file in this directory, and read it in the next build. The directory must be outside --out and outside the app's sources. Protect it as you protect the source."
- The doc comment of `BuildNative` in `main.rs` lists the JSON fields: add `reactCompiler`.
- `BuildReport` gets the report; `render_report` writes it.

- [ ] **Step 1: Write the failing tests**

`crates/ferrobase/tests/build_command.rs` (the helpers of that file run the real binary; use the fixture `crates/ferrobase-build/tests/fixture-react-compiler` with the example's `node_modules`, as the file's other tests copy a fixture):

- `the_json_has_the_react_compiler_report`: `build --json` → `reactCompiler.state == "on"`, `compiledFiles == 3`, `skippedFunctions == 1`, `skipped[0].file == "app/memo.tsx"`, `cacheHits == 0`, no `omittedSkipped` key.
- `no_react_compiler_turns_it_off_and_changes_the_build_id`: with the flag → `state == "off (option)"`, and `buildId` is not the id of the first test's build.
- `the_text_output_names_the_counts_on_stderr`: without `--json`, stderr has the line `React Compiler: 3 files compiled, 1 unchanged, 0 failed, 1 functions not compiled`, and stdout is only the output path.
- `the_cache_flag_fills_the_cache_and_the_second_build_reads_it`: two builds with `--cache <tmp>/c` → the first has `cacheMisses == 4`, the second `cacheHits == 4`, and the two `buildId` values are equal.
- `more_than_20_skipped_functions_are_counted`: the fixture with a file `app/many.tsx` that the test writes: 25 components `Bad0` to `Bad24`, each with the two lines of `Violator` that write a ref → `skipped.length == 20` and `omittedSkipped == 6` (25 and the lab's one).
- `react_18_fails_with_its_code`: the app of Task 3's test → exit 1, `error.code == "react_compiler_react_version"`.

`crates/ferrobase/tests/build_native.rs`: `the_json_has_the_react_compiler_report` (with `--plain-js`; `state == "on"`, `compiledFiles == 3`) and `no_react_compiler_changes_the_bundle_id`.

`crates/ferrobase/tests/serve.rs`: `serve_fills_the_cache_of_its_data_directory`: start `serve` on the fixture as the file's other tests start it, wait for the `ready` line, and assert that `<data>/cache/react-compiler` holds 4 files.

`tests/build_numbers.rs`, after the two builds:

```rust
// The ids that CI compares between the targets are ids of a build with React Compiler on.
for build in [&cold, &second] {
    assert_eq!(build["reactCompiler"]["state"], "on");
    assert_eq!(build["reactCompiler"]["failedFiles"], 0);
    assert!(build["reactCompiler"]["compiledFiles"].as_u64().unwrap() >= ROUTES as u64, "{}", build["reactCompiler"]);
}
assert_eq!(cold["reactCompiler"], second["reactCompiler"]);
println!("reactCompilerFiles: {}", cold["reactCompiler"]["compiledFiles"]);
```
`tests/native_numbers.rs`: the same three assertions for each platform's JSON, and `println!("nativeReactCompilerFiles {platform}: {}", …)`.

- [ ] **Step 2: Run; they must fail**

Run: `CARGO_HOME=$HOME/code/vendor/cargo cargo test -p ferrobase --test build_command --test build_native --test serve`
Expected: FAIL (`reactCompiler` is not in the JSON; the flags are usage errors).

- [ ] **Step 3: Implement.**

- [ ] **Step 4: CI.** In `.github/workflows/ci.yml`, job `build-numbers`:
- after `grep '^buildId: ' …`: `grep '^reactCompilerFiles: ' numbers.txt >> build-id.txt` and `test "$(wc -l < build-id.txt)" = 2`;
- the native `grep -E` becomes `'^(nativeBundleId|bundleHbcSha256|nativeReactCompilerFiles) '`, and one more line: `test "$(grep -c '^nativeReactCompilerFiles ' native-ids.txt)" = 2`.

Job `build-id-agree`: the last line becomes `test "$(cat ids/*/build-id.txt | sort -u | wc -l)" = 2` (one id and one count, equal on the three targets), and one line before it: `test "$(grep -h '^reactCompilerFiles: ' ids/*/build-id.txt | wc -l)" = 3`. Job `native-id-agree`: add `test "$(grep -h '^nativeReactCompilerFiles ' ids/*/native-ids.txt | sort -u | wc -l)" = 2`. Change the two jobs' comments: the build has React Compiler on.

- [ ] **Step 5: Run the numbers tests locally**

```bash
CARGO_HOME=$HOME/code/vendor/cargo cargo test --release -p ferrobase --test build_numbers -- --ignored --nocapture
tools/build-hermesc.sh && CARGO_HOME=$HOME/code/vendor/cargo cargo test --release -p ferrobase --test native_numbers -- --ignored --nocapture
```
Expected: PASS, with a `reactCompilerFiles:` line and two `nativeReactCompilerFiles` lines. Write the build times and the file counts down for the README (Task 9).

- [ ] **Step 6: Run the crate's tests, fmt, clippy, commit**

```bash
CARGO_HOME=$HOME/code/vendor/cargo cargo test -p ferrobase
git add -A && git commit -m "build, build-native, serve: --no-react-compiler, --cache, the report in the JSON; CI compares ids of compiled builds"
```

---

### Task 8: The behaviour tests, web and native

**Files:**
- Create: `example/app/memo.tsx`, `example/lib/render-log.ts` (byte-equal copies of the two fixture files of Task 3)
- Create: `e2e/react-compiler.spec.ts`
- Create: `e2e-native/fixture/app/memo.tsx` (a byte-equal copy), `e2e-native/fixture/lib/render-log.ts`, `e2e-native/maestro/memo.yaml`
- Modify: `e2e-native/fixture/app/index.tsx` (a link), `e2e-native/run.sh`
- Test: `crates/ferrobase-build/tests/react_compiler.rs`

**Interfaces:**
- Consumes: the lab page; the JSON of Task 7; the key `ferrobase.reactCompiler`.
- Produces: the flow name `memo` of `e2e-native/run.sh`.

**The numbers of the lab page.** A step: press `tick` 3 times, press `report`, press `tick` 1 time, press `report`. A child counts one commit for each render of itself.

| Parent | After the first report | After the second report |
|---|---|---|
| compiled by React Compiler | `fixed=1 changing=4` | `fixed=1 changing=5` |
| not compiled (`"use no memo"`, a broken rule, or the option off) | `fixed=4 changing=4` | `fixed=6 changing=6` |

The compiled parent keeps the element of `Fixed`, so React does not render it again. `changing=5`, not 6, proves that the render for the first report did not render `Changing` again. `changing=4` proves that a changed prop still renders.

- [ ] **Step 1: The copies, and the test that keeps them equal**

Add to `tests/react_compiler.rs`:

```rust
#[test]
fn the_lab_page_is_one_file_in_three_places() {
    let fixture = std::fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixture-react-compiler/app/memo.tsx")).unwrap();
    assert!(!fixture.is_empty());
    for copy in ["example/app/memo.tsx", "e2e-native/fixture/app/memo.tsx"] {
        assert_eq!(std::fs::read(repo().join(copy)).unwrap(), fixture, "{copy} differs from the fixture's memo.tsx");
    }
}
```
Run it (FAIL: no such file), make the copies, run it (PASS). `e2e-native/fixture/lib/render-log.ts` is the fixture's file with another `said`:

```ts
import { log } from './app-log'
// (rendered and count as in the fixture)
export function said(line: string) {
    log(`memo ${line}`)
}
```
`e2e-native/fixture/app/index.tsx` gets, after the `go-q6` link:
```tsx
            <Link testID="go-memo" href="/memo">
                <Text>Memo</Text>
            </Link>
```

- [ ] **Step 2: Write the web spec**

`e2e/react-compiler.spec.ts`. It starts two servers of its own, as `routes.spec.ts` does (copy its `beforeAll` and `afterAll` into one function `start(port, edit)` that returns the server and its work directory): the fixture with the default (port base + 7) and the fixture with the key off (port base + 8).

```ts
import { cpSync, mkdtempSync, readFileSync, rmSync, symlinkSync, writeFileSync } from 'node:fs'
import { expect, test, type Page } from '@playwright/test'
// spawn, createInterface, tmpdir, join: as routes.spec.ts

const base = Number(process.env.FERROBASE_E2E_PORT ?? '4200')
const fixture = join(root, 'crates/ferrobase-build/tests/fixture-react-compiler')

/** The lab step for one parent: 3 ticks, a report, 1 tick, a report. Gives the two result lines. */
async function lab(page: Page, who: string): Promise<[string, string]> {
    const tick = page.getByTestId(`${who}-tick`)
    const result = page.getByTestId(`${who}-result`)
    for (let n = 1; n <= 3; n++) {
        await tick.click()
        await expect(tick).toHaveText(`${who} tick ${n}`)
    }
    await page.getByTestId(`${who}-report`).click()
    await expect(result).toHaveText(new RegExp(`^${who} fixed=\\d+ changing=\\d+$`))
    const first = await result.innerText()
    await tick.click()
    await expect(tick).toHaveText(`${who} tick 4`)
    await page.getByTestId(`${who}-report`).click()
    await expect(result).not.toHaveText(first)
    return [first, await result.innerText()]
}

const errorsOf = (page: Page) => {
    const errors: string[] = []
    page.on('pageerror', (error) => errors.push(String(error)))
    page.on('console', (message) => message.type() === 'error' && errors.push(message.text()))
    return errors
}

test('a compiled parent does not render a child with equal props again', async ({ page }) => {
    const errors = errorsOf(page)
    await page.goto(`http://127.0.0.1:${base + 7}/memo`)
    expect(await lab(page, 'compiled')).toEqual(['compiled fixed=1 changing=4', 'compiled fixed=1 changing=5'])
    expect(errors).toEqual([])
})

test('a parent with "use no memo" renders as plain React does', async ({ page }) => {
    await page.goto(`http://127.0.0.1:${base + 7}/memo`)
    expect(await lab(page, 'opted-out')).toEqual(['opted-out fixed=4 changing=4', 'opted-out fixed=6 changing=6'])
})

test('a parent that breaks a rule of React is not compiled and works as written', async ({ page }) => {
    const errors = errorsOf(page)
    await page.goto(`http://127.0.0.1:${base + 7}/memo`)
    expect(await lab(page, 'violator')).toEqual(['violator fixed=4 changing=4', 'violator fixed=6 changing=6'])
    expect(errors).toEqual([])
})

test('with the key off, the compiled parent renders as plain React does', async ({ page }) => {
    await page.goto(`http://127.0.0.1:${base + 8}/memo`)
    expect(await lab(page, 'compiled')).toEqual(['compiled fixed=4 changing=4', 'compiled fixed=6 changing=6'])
})

test('the example app of the other suites is built with the compiler on', async ({ page }) => {
    // baseURL is the server of start-server.sh: the build that every other spec of this directory uses.
    await page.goto('/memo')
    expect(await lab(page, 'compiled')).toEqual(['compiled fixed=1 changing=4', 'compiled fixed=1 changing=5'])
})
```
The second server's `edit` writes `{"name": "fixture-react-compiler", "private": true, "version": "0.0.0", "type": "module", "ferrobase": {"reactCompiler": false}}` to the copy's `package.json`. The `page.goto` calls are the first load of each test; there is no navigation in the app.

- [ ] **Step 3: Run the web spec**

```bash
cd /Users/nas/code/ferrobase-rc && CARGO_HOME=$HOME/code/vendor/cargo cargo build --release -p ferrobase
cd /Users/nas/code/ferrobase-rc/e2e && pnpm install --frozen-lockfile && FERROBASE_E2E_PORT=4400 pnpm exec playwright test react-compiler.spec.ts
```
Expected: 5 passed. To see the spec fail first, run it one time before `example/app/memo.tsx` exists (the last test fails on a 404 page) and say so in the commit.

- [ ] **Step 4: Run every web spec with the compiler on**

```bash
cd /Users/nas/code/ferrobase-rc/e2e && FERROBASE_E2E_PORT=4400 pnpm exec playwright test && FERROBASE_E2E_PORT=4400 pnpm exec playwright test -c playwright.prebuilt.config.ts
```
Expected: all pass. A spec that fails only with the compiler on is a defect of the compiler step or a broken rule of React in app code. Find which with the directive `"use no memo"` on single components, then fix the cause: the app code when it breaks a rule, else stop and report the component and the two outputs.

- [ ] **Step 5: The native flow**

`e2e-native/maestro/memo.yaml`:

```yaml
# React Compiler in the native bundle: a compiled parent does not render a child with equal props again; a
# parent with "use no memo" and a parent that breaks a rule of React render as plain React does.
appId: ${APP_ID}
---
- launchApp:
    clearState: true
- tapOn:
    id: "go-memo"
- repeat:
    times: 3
    commands:
      - tapOn:
          id: "compiled-tick"
- assertVisible: "compiled tick 3"
- tapOn:
    id: "compiled-report"
- assertVisible: "compiled fixed=1 changing=4"
- tapOn:
    id: "compiled-tick"
- assertVisible: "compiled tick 4"
- tapOn:
    id: "compiled-report"
- assertVisible: "compiled fixed=1 changing=5"
- repeat:
    times: 3
    commands:
      - tapOn:
          id: "opted-out-tick"
- assertVisible: "opted-out tick 3"
- tapOn:
    id: "opted-out-report"
- assertVisible: "opted-out fixed=4 changing=4"
- repeat:
    times: 3
    commands:
      - tapOn:
          id: "violator-tick"
- assertVisible: "violator tick 3"
- tapOn:
    id: "violator-report"
- assertVisible: "violator fixed=4 changing=4"
- runFlow: mark.yaml
```

`e2e-native/run.sh`:
- After the bytecode check of the build's JSON, one more check before the device: `reactCompiler.state` is `on`, `compiledFiles` is more than 0 and `failedFiles` is 0 (`record ok "build-native: React Compiler on, <n> files"`, else `record FAIL`).
- `ALL_FLOWS` gets `memo` after `depfix`; the header comment's flow list and the `unknown flow` message get the name.
- `run_flow`: `memo) step memo memo 1 -- 'line:^\[fixture\] memo compiled fixed=1 changing=5$' 'line:^\[fixture\] memo opted-out fixed=4 changing=4$' 'line:^\[fixture\] memo violator fixed=4 changing=4$' ;;`
- `expected_checks`: `memo) echo 7 ;;` (the mark line, the error line, three own checks, two start lines).
- `EXPECTED_STEPS_ALL=22`. `EXPECTED_CHECKS_ALL=189`: the 180 of today, 1 check before the device, 7 log checks and 1 flow check of the new step. Change the comment above the number in the same way. The script fails a whole run on another number: if it reports another sum, read `expected_checks` and the comment again and correct the number from the script's own rule, not from the run.

- [ ] **Step 6: Run the native flows with the compiler on** (macOS; the binaries of `e2e-native/build-binaries.sh` must exist, and the script says when one is missing or stale)

```bash
cd /Users/nas/code/ferrobase-rc/e2e-native/fixture && pnpm install --frozen-lockfile
cd /Users/nas/code/ferrobase-rc && JAVA_HOME=<JDK 17> e2e-native/run.sh ios memo
JAVA_HOME=<JDK 17> e2e-native/run.sh ios
JAVA_HOME=<JDK 17> ANDROID_HOME=<Android SDK> e2e-native/run.sh android
```
Expected: the last line of each whole run is `<platform>: 189 checks ok, 0 failed`. A flow of part 5b that fails only with the compiler on: as Step 4. The `smoke` flow (a Reanimated screen) and the `gesture` flow are the proof of the worklets order and of the Reanimated types.

To prove that the `memo` step can fail: run `e2e-native/run.sh ios memo` one time with `"ferrobase": {"reactCompiler": false, …}` in the fixture's `package.json`. Expected: the new check before the device fails and the flow fails at `compiled fixed=1 changing=4`. Put the key back. Write the result in the commit message.

- [ ] **Step 7: Run the Rust tests, fmt, clippy, commit**

```bash
CARGO_HOME=$HOME/code/vendor/cargo cargo test -p ferrobase-build --test react_compiler
git add -A && git commit -m "e2e: a lab page proves memoisation on web and on the two native platforms"
```
The commit message gives the result line of each run, and says which runs were not possible on the machine (for example no Android SDK). A run that was not made is not a pass: Task 9 lists it under "Not proved".

---

### Task 9: The run on a large app, and the documents

**Files:**
- Create: `crates/ferrobase-react-compiler/examples/corpus.rs`, `tools/react-compiler-corpus-compare.mjs`
- Modify: `README.md`, `docs/specs/2026-11-30-ferrobase-design.md` (section 8, step 4; the "Part 5b did not build" paragraph; section 12), `crates/ferrobase-react-compiler/Cargo.toml` (`serde_json` and `walkdir` as dev-dependencies)
- Test: `crates/ferrobase/tests/readme.rs`

**Interfaces:**
- Consumes: `compile`, `Input { name, source, map, options }`, `Options`, `Outlining`, `Outcome` (see the note at Task 1). The example compiles with `Options { jsx_in_js: false, outlining: Outlining::On }`, the options of the web build and of the Babel plugin's default, so that the Babel comparison compares the same options.
- Produces:
  - `cargo run --release -p ferrobase-react-compiler --example corpus -- <dir> [--report <file>]`: compiles every `.ts` and `.tsx` file under `<dir>`, without `.d.ts`, `*.test.*`, `*.spec.*`, and without the directories `node_modules`, `dist`, `build`, `ios`, `android`, `generated`, `tests`, `e2e`, `__tests__`, `pb_data`, `Pods` and each directory whose name starts with a dot (the file set of the spike, `spike/crates/spike-build/src/compiler_bench.rs`). It uses `std::thread::scope` with one thread for each CPU. Stdout: one JSON line `{"files", "compiled", "unchanged", "failed", "panics", "skippedFunctions", "wallMs"}`. The report file: for each compiled file its list of cache sizes; the list of unchanged `.tsx` files; the list of failed files with the reason. Exit 1 when `panics` is not 0 or `files` is 0; a parse failure is counted and is not an exit 1 (TinyCld has template files that are not TypeScript).
  - `node tools/react-compiler-corpus-compare.mjs <report.json> <node_modules with Babel>`: runs the Babel plugin (the options of the Task 2 tool) on every compiled file and every unchanged `.tsx` file of the report, not on a sample. Stdout: `{"compiled", "sameCaches", "otherSize", "otherCount", "unchanged", "babelOnly", "babelErrors"}` and the paths of the `otherCount` and `babelOnly` files. Exit 1 when `otherCount` or `babelOnly` is not 0, apart from files that Babel cannot parse.

- [ ] **Step 1: Write the example with a test of its own**

In `examples/corpus.rs`, the walk and the counts are functions with unit tests (`cargo test -p ferrobase-react-compiler --examples`): `the_walk_skips_tests_and_dependencies` (a temporary tree with `a.tsx`, `a.test.tsx`, `types.d.ts`, `node_modules/x/b.tsx`, `.hidden/c.tsx` → only `a.tsx`), and `a_tree_with_no_file_is_an_error` (exit code 1 from the function that `main` calls). Run the tests (FAIL: no such function), implement, run (PASS).

- [ ] **Step 2: Run on the large app** (TinyCld is read only; the report goes to a temporary directory)

```bash
cd /Users/nas/code/ferrobase-rc && R=$(mktemp -d) && CARGO_HOME=$HOME/code/vendor/cargo cargo run --release -p ferrobase-react-compiler --example corpus -- /Users/nas/code/tinycld --report "$R/report.json"
node tools/react-compiler-corpus-compare.mjs "$R/report.json" /Users/nas/code/ferrobase-rc/example/node_modules
```
Expected: `panics` is 0. The numbers are near the spike's (3,955 files, 2,017 compiled; the app has changed since). `otherCount` and `babelOnly` are 0 apart from files that Babel cannot parse. A file in `otherCount` or `babelOnly` is a real difference: add a small file with the same pattern to the corpus of Task 2 (the test then fails in CI), and stop and report. Do not assert on `wallMs`.

- [ ] **Step 3: The README**

- "Build for production", the options table: rows `--no-react-compiler` and `--cache <dir>` with the texts of Task 7. The same two rows in the table of "Build a native bundle".
- A new section "### React Compiler" after "### Source maps", in this order: what runs (the crate and its version, on app and package source, first in the transform order); the files (D3) and the directive `"use no memo"`; React 19 (D5); what happens to a function that breaks a rule of React, and how to list them (`--json`, `reactCompiler.skipped`) (D6); how to turn it off (D7); the cache, with the sentence that the directory is an input of the build (D9); source maps (D12); the ids (D8).
- "### What CI proves": the ids of the 300-route app are ids of a build with the compiler on; the reference test with the count of each class from `counts.json`; the lab page on web. And what CI does not prove: a large real app (the local command and its last result, with the date, the commit of TinyCld and the two JSON lines), and the native lab flow (a local command).
- "### Numbers": the size of the release binary before and after (Task 1, and Task 3b: 70,746,752 to 70,157,888 bytes when the second Oxc version went), the build time of the 300-route app with the compiler on and off and with a warm cache (Task 7's test printed the first; run `build --no-react-compiler` and two builds with `--cache` for the others). Numbers, with the machine.
- "### The `ferrobase` key of `package.json`": the example gets `"reactCompiler": false`, and one paragraph says what it does.
- "### Error codes": the rows `react_compiler_config`, `react_compiler_react_version`, `cache_dir_invalid`. The warnings table: `react_compiler_failed`, `react_compiler_cache`. The sentence that lists the codes of `build-native` gets the three codes.
- "### Not supported in this version": the list of D16.
- "### Native e2e (local)": the result line becomes 22 steps and 189 checks, and "Not proved" keeps each line that is still true and gets each run of Task 8 that was not made.

- [ ] **Step 4: A test that keeps the README's codes true**

Add to `crates/ferrobase/tests/readme.rs`:

```rust
#[test]
fn the_readme_names_each_react_compiler_code_and_option() {
    let readme = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../README.md")).unwrap();
    for text in [
        "`react_compiler_config`", "`react_compiler_react_version`", "`cache_dir_invalid`", "`react_compiler_failed`",
        "`react_compiler_cache`", "`--no-react-compiler`", "`--cache <dir>`", "\"reactCompiler\": false", "\"use no memo\"",
    ] {
        assert!(readme.contains(text), "the README does not name {text}");
    }
    assert!(readme.contains("oxc_react_compiler"), "the README does not name the compiler crate");
}
```
Run it before Step 3 (FAIL), and after (PASS).

- [ ] **Step 5: The design**

- Section 8, step 4: replace "Not built: parts 5a and 5b do not have it. It is a small part of its own after 5b, for web and native in one change (decision of 2026-12-06)." with what was built: the crate `ferrobase-react-compiler`, the order, the file set, the option, the cache, the reference test, and the vendored compiler (the Oxc tag `crates_v0.158.0`, one Oxc version with Rolldown, until Oxc publishes the crate again; `vendor/oxc_react_compiler/VENDORED.md`).
- The paragraph "Part 5b did not build": take React Compiler out of the list.
- Section 12: the row of spike question 4 keeps its text; add one sentence under the table: source maps through the compiler step are proved by a test, and a full run of TinyCld with the compiler's output is still not proved.

- [ ] **Step 6: The whole suite, then commit**

```bash
cd /Users/nas/code/ferrobase-rc && CARGO_HOME=$HOME/code/vendor/cargo cargo test --workspace
CARGO_HOME=$HOME/code/vendor/cargo cargo fmt --all --check
CARGO_BUILD_WARNINGS=deny CARGO_HOME=$HOME/code/vendor/cargo cargo clippy --workspace --all-targets
git add -A && git commit -m "docs: React Compiler in the build; a local run on a large app and its result"
```

---

## Self-review

**Coverage of what the owner decided.** Web and native in one change: Tasks 3 and 5. The crate: Task 1. A cache: Task 6. An option to turn it off: Tasks 3 and 7. A test against the Babel plugin: Task 2, and Task 9 for a large app. The web e2e and the native flows with it on: Task 8, Steps 4 and 6. No Babel in the product: Babel is only in `tools/*.mjs` (Global Constraints).

**Coverage of what the plan had to decide.** The order and the files: D2, D3, D4. The runtime import and an older React: D5. A compile failure and a panic: D6, Task 1 (`guard`), Task 3 (the report). The option and the ids: D7, D8, Tasks 3, 5, 7. The cache and its proof: D9, D10, Task 6. Determinism on macOS and Linux: D11, Task 7 Step 4. Source maps: D12, Task 4. Proof (1): D13, Task 2. Proof (2): D14, Task 8. Proof (3): Task 8 Steps 4 and 6. Proof (4): Task 1 (`a_broken_rule…`), Task 3 (`the_violation_is_reported…`), Task 8 (the `violator` parent). Proof (5): D15, Task 9. What is out: D16.

**One Oxc version.** Tasks 1 to 3 used two Oxc versions (0.143 for the compiler, 0.158 for Rolldown): no hard conflict, and Task 1 Step 7 measured the cost. Task 3b vendored the compiler from the Oxc tag `crates_v0.158.0` (D1): the build links one Oxc version, and `cargo tree -d` shows no Oxc crate in two versions.

**Type consistency.** `Outcome::{Compiled, Unchanged, AlreadyCompiled, Failed}`, `Input { name, source, map, options }`, `Options { jsx_in_js, outlining }`, `Outlining::{On, Off}` and `Skipped` are used with these names in Tasks 1, 2, 5 and 9 (the code of Tasks 1, 2 and 5 is older: see the notes at Tasks 1 and 5). `options_text(Options)` gives the options text of the ids (D8) and of the cache key (D9). `ReactCompilerReport` has the same thirteen fields in Tasks 3, 5, 6 and 7, and its JSON names are the camelCase of those fields. `Build::{Web, Native}` is the build kind of the step from Task 5's fix round on. `Step::new(app, map, build)` has three parameters in Tasks 3 to 5 and four from Task 6 on (`cache`): Task 6 changes each call. `ReactCompiler::{FromApp, Off}` is the option in each task. `BuildOptions` gets `react_compiler` in Task 3 and `cache` in Task 6; `NativeOptions` the same.

**Placeholders.** The Rust code of Task 1 Step 5 was written against the 0.143.0 sources and was not compiled (this plan builds nothing): the compiler is the judge of each name. Since Task 3b the code builds against the vendored 0.158.0 source. The three prose tests of Task 3 and the tests of Task 7 name their inputs and each assertion.

**Test rules.** No test of this plan has an elapsed-time bound or a poll. The Playwright spec waits on texts; the Maestro flow waits on texts; the runner reads the log after its end marker, as today. Each proof asserts that the compiler ran: `compiled_files`, `state`, the cache counts, or a number of the lab page that only a compiled parent gives. The lab page runs with the option off too, so the test is known to tell on from off.

**Review Focus.** Five inputs, each with a named test in Tasks 1, 3 and 6.
