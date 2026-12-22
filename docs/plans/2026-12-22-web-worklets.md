# Web worklets transform (TinyCld gap G52)

Lane: web-worklets. Branch `web-worklets`, worktree `/Users/nas/code/ferrobase-web-worklets`. Builds and tests run on
brokkr only: `/Users/nas/code/vendor/bin/buri-run /Users/nas/code/ferrobase-web-worklets -- <cmd>` with
`CARGO_BUILD_JOBS=16`. No spec: this plan and the gap text are the authority (rulings below are provisional).

## Gap

The web build (`ferrobase build`, `serve`, and the web dev build of `ferrobase dev`) does not run the Reanimated
worklets transform. Only the native builds do (`native::source_transforms`, G43). On web, `useAnimatedStyle`,
`useAnimatedProps`, `useDerivedValue` and `useAnimatedReaction` with no dependency array get no `__closure` and no
`__workletHash`. Production: the hook runs once and never updates, with no error. Development: `useAnimatedStyle` throws
"was used without a dependency array or Babel plugin". Packages that ship built files (react-native-drax `lib/module`)
cannot add arrays, so every drag-and-drop screen fails on web.

## Facts (checked against origin/main 7bbb5c6f and the installed packages)

- F1. Web transform hook: `web.rs` `OneEntryPlugin::transform`: depfix patches (`depfix::Target::Web`), env scan,
  `react_compiler` `Step::run`, else `OneEntryPlugin::edit` (uniwind suffix, `one-server-only` edit, patches), then the
  dev footer. Rolldown removes TypeScript and JSX after the hook. The dev build (`dev.rs:690-711`) uses the same
  `web::plugin`, so one change covers `build`, `serve` and `dev`.
- F2. Native: `native::compile` (directives before the compiler when `Build::worklet_directives()` and the module
  passes `swc::needs_worklets` and `Step::wants`), then `module_transforms` (codegen, Flow strip, worklets). Gate:
  `swc::needs_worklets(id, code)` (script, not React/React DOM/React Native/`@react-native/*`/react-native-web, text
  has `worklet`, a worklets package name, or `worklet_sites::may_have_sites`). Version: `native::worklets_version(app)`
  (the installed `react-native-worklets/package.json`, searched up from the app). Missing package with a module of
  Reanimated or worklets: `worklets_missing` error. Transform options: `is_release: true`, `plugin_version`, filename.
- F3. `Build::worklet_directives()` is true only for `Native`/`NativeDev` (`react_compiler.rs:851`); `id_text` and
  `key_text` name it. Web keeps compiler outlining on (`Outlining::On`).
- F4. Metro/Expo on web (babel-preset-expo 58, `configs/expo.js:104-117`): the same `react-native-worklets/plugin`,
  with no options, on every file (node_modules included). The plugin has a web option `omitNativeOnlyData`
  (`plugin/index.js:1848`: drops `__initData` and its code string) and `substituteWebPlatformChecks` (folds
  `isWeb()`); Expo sets neither.
- F5. Reanimated 4.7 web runtime: `useAnimatedStyle` reads `updater.__closure` for its inputs and `updater.__workletHash`
  for its deps; dev throws when there are no inputs, no deps and `!isWorkletFunction(updater)`
  (`isWorkletFunction` = `!!fn.__workletHash`). `__initData` is read only in `*.native.js` files of
  react-native-worklets. `__pluginVersion` and `__stackDetails` are read only in `serializable.native.js`.
- F6. `swc_react_native_worklets` 0.4.1 `CommonOptions` has `omit_native_only_data` and
  `substitute_web_platform_checks`.
- F7. Error type: `BuildError::NativeTransform { step, file, reason }`, code `native_transform` (README:650, 681).
- F8. Maps: `native::maps::join` and `swc::worklets_mapped` give the joined map that the native dev build uses; the
  web hook passes the compiler's map as `HookTransformOutputMap`.

## Rulings

- R1. Same gate and same version source as native: `swc::needs_worklets` and `worklets_version(app)`. No transform when
  the app has no `react-native-worklets`. — Brief says "chosen by the same rule". — Cost if wrong: small.
- R2. Web transform options: native's (`is_release: true`, plugin version, filename) plus
  `omit_native_only_data: true`, the plugin's own web option. `__closure` and `__workletHash` stay; the worklet code
  strings (`__initData`) leave the web bundle (F5: web never reads them). Expo does not set it, so our web text differs
  from Metro's only by the missing init data. Checked in the SWC crate (`worklet_factory.rs` near 149–230): the
  option removes only the init-data const, the `__initData` field and the factory's init parameter; `__closure` (when
  the closure is not empty) and `__workletHash` are always written. — Cost if wrong: one option flip.
- R3. Web gets the `'worklet'` directives before the compiler (`Build::worklet_directives()` true for `Web`/`WebDev`),
  so a callback that the compiler moves stays a worklet. Web keeps `Outlining::On`: on web every worklet runs on the JS
  thread, so a worklet that refers to an outlined non-worklet `_temp` still runs. Id and key texts change for web
  (`worklet-directives=on`); old web cache entries miss once. — Cost if wrong: an outlining switch for web.
- R4. Web failures of the directive pass or the worklets transform, and the missing-package case, get a new error
  `BuildError::WebTransform { step, file, reason }`, code `web_transform`, message
  `{file}: the web step {step} failed: {reason}`. `native_transform` is not right for a web build. — Not live, no
  compatibility cost; reversible.
- R5. Order in the web hook: patches, env scan, directives + compiler, worklets transform, then the
  uniwind suffix / `one-server-only` edit on the resulting text (they must not be lost when the worklets step changed
  the module), then the dev footer. Maps: compiler map joined with the worklets map (`native::maps::join`). A later
  edit (uniwind suffix, padded `one-server-only` class) moves no position, so when the worklets step or the compiler
  changed the module, the edit keeps that map; `map: null` only when no earlier step changed the text (as today).
  `edit`'s last branch returns the `patched` text: it must not replace the worklets output (it would drop the
  transform with no error).
- R6. Share code, do not copy: the directive part of `native::compile` and `worklets_version`/`worklets_missing` move to
  a place both builds use (for example `crate::worklets` or `pub(crate)` in `native`), with no behaviour change for
  native. The worklets transform function takes a `web: bool` (or an options value) for R2. Note: `native::compile`
  also returns early for a Flow module (`is_flow_module`, `step.flow(id)`); the web hook has no such skip today, so a
  shared function must keep the web behaviour for Flow modules unchanged (or record a ruling).
- R7. Flow: the web build has no Flow strip; a module that the gate takes and SWC cannot parse fails with R4 (fail
  closed), as Rolldown would fail on it today.

## Security checklist (every implementer brief carries it; every review checks it)

- Threads and races: the transform runs inside Rolldown's hook on its threads; SWC `GLOBALS`/`HANDLER` are set per call
  (as native); no new process-wide state, no new statics, no new `Mutex` held across an await.
- Scope and authority: the transform reads only the module text it gets and the app's `react-native-worklets/package.json`
  (existing reader). `bundle_mode` stays false and `relative_source_location` false: the transform reads no working
  directory and writes no file.
- Limits: no new limits; the transform reads only modules that the bundler already loaded.
- Durability: no on-disk state is added; the compiler cache key changes through `key_text` (R3) and the step version
  test.
- Descriptors and temp files: none new; tests use the crate's private tempdirs (0700).
- Fail-closed: a parse or transform error fails the build (R4, R7); a missing worklets package with Reanimated code
  fails the build (as native); never a silent skip.
- No `unwrap`/`expect`/`unreachable` on production paths; no SQL; no `unsafe`; spawn rules unchanged.

## Global constraints

- TDD: each new test red on an assertion first (on the pre-fix code), then green. Record the red output in the report.
- Mutation check: after green, revert the key production line(s) once, see the test go red, restore.
- Local runs only: the task's new/changed tests, `cargo fmt --all --check`, one `cargo clippy -p ferrobase-build
  --all-targets` (all through buri-run, `CARGO_BUILD_JOBS=16`). Foreground only, Bash timeout 600000.
- No sleeps or timing bounds in tests; no fixed ports; no real network. Tests that list files compare sets.
- Edit files with Edit/Write only. Stage named paths. Each commit compiles. No git stash. No mention of AI in commits.
- Do not edit `vendor/` or any `nb-*` branch.
- README and doc text in ASD-STE100 style, as the existing README.

## Task 1: web build runs the worklets transform (production build)

Files: `crates/ferrobase-build/src/web.rs`, `react_compiler.rs`, `native/mod.rs`, `native/swc.rs`, `error.rs`,
`lib.rs` (test helpers if needed), new or changed tests in `crates/ferrobase-build/tests/` (a web worklets test file,
registered as the crate's tests are registered in `tests/main.rs`).

1. Red tests (web production build, `ferrobase_build::build_web` with `minify: false`), each on a small app with
   React and a fake `react-native-worklets` package (`version` `0.13.0` or `0.14.1`, not `0.5.1`: the SWC crate
   takes 0.4–0.8 through its compat path `Worklets0_4To0_8`, which filters the closure; reuse
   `tests/native.rs` `add_worklets_package` or the same pattern):
   - app code: a route that calls `useAnimatedStyle(() => ({ width: sv.value }))` with no deps (a local stub of the
     hook import from a fake `react-native-reanimated` package is enough); the web output has the worklet's
     `__closure` (naming `sv`) and `__workletHash`, and has no `__initData` (R2). Today: no `__closure`.
   - node_modules package: a fake package (not React/RN) whose built `lib/module/index.js` calls
     `useAnimatedStyle(() => …)` with no deps and no `'worklet'` directive; same checks.
   - app without `react-native-worklets`: no `__workletHash` in the output (R1).
   - a module of `react-native-reanimated` with no worklets package: the build fails with `web_transform` and the
     reason names `react-native-worklets` (R4).
   - a module the gate takes that SWC cannot parse: `web_transform`, step `worklets` or `worklet-directives`, file
     named (R4/R7).
   - compiler on (the fixture default): the compiled component's updater still has `__closure` (R3), and
     `Build::Web.worklet_directives()` is true; update the unit tests that pin the web key/id texts and the step
     version hash test as the crate requires.
2. Implement R1–R7. Use `tests/support/worklets.rs` `check` where it fits.
3. Mutation check: turn off the web worklets call; the first two tests go red.

## Task 2: web dev build and maps

Files: `web.rs` (if needed), tests under `crates/ferrobase-build/tests/` (dev engine tests such as `dev_engine.rs` or
`dev_runtime.rs` show how to run the web dev build).

1. Red test: the web dev build (`Mode::Dev`, Fast Refresh on) of an app with a no-deps `useAnimatedStyle` gives a
   module with `__closure` and `__workletHash` and the dev footer after it.
2. Red test: with source maps, a mapping of a line after the worklet in the app file maps back to its original line
   (the joined map, R5). Use the crate's existing map test helpers.
3. Red test: uniwind suffix or `one-server-only` edit still applies when the worklets transform changed the module,
   if a realistic case exists; else record a ruling why not.

## Task 3: docs

Files: `README.md` (the worklets line near 731 now covers `build`, `serve` and `dev`; the React Compiler section line
486 order text; the error code tables of `build`/dev get `web_transform`; `crates/ferrobase/tests/readme.rs` if it
pins text; today it pins no build error code list). The README has one "Error codes" table (near line 630, the
`native_transform` row at 650) and the `build-native` code list at 681; add `web_transform` to the table. No help
text lists error codes: `crates/ferrobase-build/src/help.rs` checks in-app help topics only. `error.rs` has a test
list of variants (near line 1133) and a match (near 1216) that a new variant must join.

## Task 4: browser proof and cost

1. If the e2e harness (`e2e/`, Playwright, `ferrobase serve` of a copied fixture as `e2e/react-compiler.spec.ts` does)
   can load real `react-native-reanimated` + `react-native-worklets` for web (for example by linking
   `e2e-native/fixture/node_modules`), add a spec: a page whose `useAnimatedStyle` with no deps sets a width from a
   shared value; a button changes the value; the element's width changes. Red on the pre-fix binary. Port from the OS
   or the harness's existing scheme. If the harness cannot, record why in the ledger and the PR.

   Note (checked 2026-12-22): `e2e-native/fixture/package.json` lists `react-native-web` ^0.21.2 (lock: 0.21.4),
   `react-dom`, Reanimated 4.8.1 and worklets 0.14.1, with `nodeLinker: hoisted` and a patch of One. Its
   `node_modules` is not installed in this worktree or in `/Users/nas/code/ferrobase`. The CI `e2e` job installs
   only `example`, `e2e` and `fixture-uniwind`; `e2e-native/fixture` is installed in the `build-numbers` and
   `client` jobs. So a spec that links it needs a new install step in the `e2e` job. The pattern allows a link:
   `react-compiler.spec.ts` links `example/node_modules`, `uniwind.spec.ts` builds a `node_modules` from
   `example/node_modules` and a uniwind copy. Copy only the needed route(s) and a `_layout`, not the whole fixture:
   `app/sqlite.tsx` and `app/queue.tsx` import `@op-engineering/op-sqlite`, `app/native-views.tsx` imports
   `react-native-screens`, and no job has built the fixture for web. For step 2, first build the fixture for web
   with the origin/main binary; if a native-only import fails, measure a copy without those routes and say so.
   Acceptance from TinyCld (coordinator, 2026-12-22; repro: react-native-drax sortable list, dev route shows the
   `useAnimatedStyle ... without a dependency array` error page; production shows no motion during a drag but the
   drop reorders). The spec covers both modes on one fixture page that is equal in mechanics: a
   react-native-gesture-handler `Gesture.Pan()` whose `onUpdate` writes a shared value, and a view whose
   `useAnimatedStyle(() => ({ transform: [{ translateY: y.value }] }))` has no dependency array (as drax's built
   `useViewStyles`). Checks: (a) `ferrobase dev` of the fixture: the route renders, no console error with
   "without a dependency array"; (b) production (`ferrobase serve`/`build`): a Playwright mouse drag (down, moves,
   hold) moves the view while the mouse is held (bounding box y changes before mouse up). Red on the pre-fix code.
   If drax itself can be added to the fixture cheaply, a sortable-list drag is better still; record the choice.
2. Measure web build time on brokkr: `ferrobase build` of `e2e-native/fixture` (has Reanimated 4.8 and worklets 0.14)
   with the origin/main binary and with the branch binary, 3 runs each, release build, report mean and spread in the
   PR and the ledger.
