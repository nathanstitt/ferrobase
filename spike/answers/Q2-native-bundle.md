# Q2: Can Rolldown and Oxc build a native bundle that runs in a real app? Can Ferrobase use One's Rust transforms as crates? How does the Rolldown path strip Flow from `react-native`?

## Answer
partly — yes, a native bundle built by Rust with no Node runs in One's release binaries on iOS and Android, with Reanimated and One's location module; but One's transforms are TypeScript, not Rust crates, so Ferrobase must supply each one from other Rust crates or write it.

## Evidence
- `spike/scripts/check-native.sh ios` → `ios: 14 of 14 steps passed, maestro exit 0`.
- `spike/scripts/check-native.sh android` → `android: 14 of 14 steps passed, maestro exit 0`.
- The script builds through `scripts/no-node.sh`, puts the bundle (plain JS, minified) in One's release binary (`reference/bin/`), and runs two Maestro flows: `smoke.yaml` (text, image, platform file, CommonJS dependency, dynamic import with JSON and a circular import, navigation, a Reanimated animated view) and `location-<platform>.yaml`.
- Code: `spike/crates/spike-build/src/native.rs` and `swcx.rs`, 315 lines together at the time of this task. Neither file starts a process.

### Location (asked by the human during the spike)
- One exposes `One.Location` from the `one` package. It is a Nitro HybridObject; the permissions come from `native.app.location` in `vite.config.ts`, which `one prebuild` writes into `Info.plist` and `AndroidManifest.xml`.
- The flow grants the permission, sets the device position to 52.37, 4.9 (Maestro `setLocation`), presses a button that calls `One.Location.requestWhenInUsePermission()` and `One.Location.getCurrentPosition()`, and asserts the text `52.37,4.90`.
- Result: passes on the iOS simulator and the Android emulator, with One's own bundle and with the Rust bundle.
- The JS side of a Nitro module needs no special build step. A new native module still needs a new app binary.

### One's "Rust transforms" are not Rust crates
| Transform | Where One has it | Rust option found | Used in the spike |
|---|---|---|---|
| Flow strip | `@vxrn/compiler` `transformFlow.ts`: hermes-parser (JS) for Flow enums, then `@swc/core` | `swc_ecma_parser` with the `flow` feature, then SWC's TypeScript strip pass | yes |
| Worklets (Reanimated) | `@vxrn/compiler/src/worklets/*`, about 1,800 lines of TypeScript on `oxc-parser` | `swc_react_native_worklets` 0.4.1 (MIT, third party, a port of the official plugin). The official `react-native-worklets/plugin-oxc` is Rust, but ships only as a Node addon | yes |
| View-config codegen | `reactNativeViewConfig.ts` and `reactNativeCodegen.ts`, about 800 lines of TypeScript | `swc_react_native_codegen` 0.4.1 (same author) | no; the fixture ran without it |
| Hermes loop fix | `transformHermesLoops.ts`, 453 lines of TypeScript | SWC `block_scoping` pass | yes, on the whole chunk |
| Class and async lowering | SWC (classes) and esbuild (async) through Node | SWC compat passes | no; Hermes V1 in React Native 0.88 ran the bundle without them |
| React Compiler | `oxc-transform-react` (Node addon over the `oxc_react_compiler` crate) | `oxc_react_compiler` crate | Task 5 |

### How Flow is stripped
- One: only for a `.js` file that `oxc-parser` cannot parse, in `react-native` or `@react-native`, or with `@flow`. It lowers Flow enums with hermes-parser and strips the rest with SWC.
- Spike: every `.js` or `.jsx` file in `node_modules/react-native` and `node_modules/@react-native`, or with `@flow`, goes through SWC's Flow parser (`FlowSyntax { jsx, all, enums, components, pattern_matching }`) and SWC's TypeScript strip pass. All of React Native 0.88 that the fixture reaches parsed and ran.

## Measurements
| | spike-build (Rust) | One 2.24.0 (Node) |
|---|---|---|
| iOS bundle build, cold, 3 runs (before the location screen) | 0.32 s, 0.29 s, 0.29 s | 1.90 s |
| Android bundle build, cold, 3 runs | 0.28 s, 0.28 s, 0.28 s | 1.43 s |
| iOS bundle size, minified, before the location screen | 1,902,155 | 2,201,524 |
| iOS bundle size, minified, with the location screen | 3,074,579 | 2,206,742 |
| Android bundle size, minified, with the location screen | 2,701,206 | 2,209,045 (before the screen) |

The Rust bundle is larger when the app imports the `One` namespace. On iOS it contains One's full `UIKit` facade (167 matches of `UIKit`, 0 in One's bundle): One's `one:ios-sdk` plugin resolves `one/ios/<Framework>` imports to a smaller generated module, and the spike does not port that plugin. The cause of the remaining difference on Android was not found in the time box.

## What did not work
- **Rolldown's runtime and Hermes loops (found in Task 1 with One's own build):** Hermes gives a `for (let …)` loop one binding. Rolldown 1.3.4 changed its `__copyProps` helper to make getters in such a loop, and every app built with One 2.24.0 and Rolldown 1.3.4 stops at start with `TypeError: true is not a function`. One's loop fix does not cover Rolldown's injected runtime. The spike runs the fix on the whole chunk in `render_chunk`, which covers it. With `--no-lower-loops` the Rust bundle does not start.
- **SWC adds `export {}`** when its strip pass removes the last type import. This turned `react-native/index.js` (CommonJS) into an ES module and Rolldown shimmed every export (`View`, `Text`, …). Corrected with `no_empty_export: true`.
- **Flow `match` syntax** in React Native 0.88 needs `pattern_matching: true`.
- **SWC thread-local state:** the parser and passes need `GLOBALS`, `HANDLER` and `HELPERS` scopes, and the `inline-helpers` feature; without it the output calls `require("@swc/helpers/…")`.
- **`swc_react_native_worklets` stops the process (trap, no message)** on a TypeScript file: it lowers syntax inside worklets and reaches `unreachable` on a TypeScript node. TypeScript must be stripped before it. The crate also pins older SWC versions (swc_common 26, swc_ecma_ast 29), so all SWC crates in the build must use those versions.
- **`shim_missing_exports` hides real errors:** a wrong import (`import { Location } from 'one'`) built with a warning only and failed at run time. One sets this option too. Ferrobase should run a type check, or turn the warning into an error for app code.
- **Maestro:** the location permission value is `inuse` on iOS and `allow` on Android, and variables are not substituted there.

## Not checked
- **The plan's "method (a)" for Flow** (One's own method: hermes-parser for Flow enums, then SWC). It needs JS, so only SWC alone was tried; no Flow enum was met in the files that the fixture reaches.
- **App start time** to the first screen (plan step 6) was not measured.
- **Where the image files come from.** The bundle only registers each image; in `check-native.sh` the image files themselves are the ones that One's build put in the app binary. `spike-build` writes asset files for an update (Q6) but that path was not checked for images on screen.
- **One's in-place patches of `node_modules`** were present when `spike-build` ran (see Q1). For native, One patched `RCTTurboModule.mm` (native code, in the binary) and no JS file that the bundle reads.
- Images are asserted as visible, not as rendered pixels. Only the 1x scale is handled; the asset hash is a constant.
- One's 13 dependency patches, its dedupe plugins, `use dom`, Swift and Kotlin inline plugins, and `.env` handling are not ported.
- Source maps. A debug binary with a dev server (Task 8).
- A real phone.

## Effect on the design
- Section 8, step 5 ("Run the React Native transforms in Rust … from the spike"): replace "use One's Rust transforms as crates" with a list of Rust crates: SWC for Flow strip and block scoping, a worklets crate, a codegen crate. Ferrobase then depends on SWC and on Oxc.
- Add a build step: "lower block scoping for Hermes on the final chunk, including Rolldown's runtime".
- Add a risk: third-party transform crates (worklets, codegen) pin SWC versions and can stop the process. Ferrobase needs a test for each Reanimated and React Native release, and should run transforms so that a crash becomes a build error.
- Add to "Port of One's build": the `one:ios-sdk` resolver, and One's dependency patches.
- Section 8 "Rolldown": a Rolldown upgrade can break native apps at start with no build error. Each upgrade needs the native e2e check.

## Effort estimate for the real sub-project
Large. The bundle itself is quick to build, but each transform is a separate dependency with its own version limits, and One adds or changes native build plugins in most releases.
