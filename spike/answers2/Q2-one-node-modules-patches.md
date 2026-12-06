partly — of One 2.24.0's 13 in-place `node_modules` patches, Ferrobase's native build needs two (react-native-maps, react-native-gesture-handler) and its web build one (react-native-web); one patch is native code that the default iOS build does not compile; the others are not needed with Ferrobase's transforms. The in-memory form works on both devices for one patch, and a no-Node check shows when One's list changes. The maps and gesture-handler patches were not run on a device (their native code is not in the fixture binary).

# Q2: One's `node_modules` patches without One's build

## Question
Which patches does One 2.24 apply to `node_modules`, which ones must Ferrobase carry, how many lines, in what form, and how does a One upgrade show that a patch changed?

## Answer in short
| Must carry | Patch | Form | Lines (Rust, in `spike-build/src/depfix.rs`) |
|---|---|---|---|
| yes, native and web | react-native-maps: `name!:` → `declare name:` | in-memory transform | 21 |
| yes, native (not proved on a device) | react-native-gesture-handler ≥ 3: null guard in `getShadowNodeFromRef` | in-memory transform | 40 (most of it the two source texts) |
| web only | react-native-web: add `export { unstable_batchedUpdates } from 'react-dom'` | in-memory transform | 8 |
| no (native code) | react-native ≥ 0.88: `RCTTurboModule.mm` logs instead of rethrowing | not a bundler patch | — |
| no | the other 9 | — | — |

About 70 lines of Rust carry the three, plus a check script of 50 lines. The fixture itself needs none of them: its native bundle is byte-identical with and without One's patches.

## Where One applies the patches
- The list: `vxrn/src/patches/builtInDepPatches.ts` (227 lines, 13 entries). The engine: `vxrn/src/utils/patches.ts` (426 lines). It writes the patched file in place, keeps `<file>.vxrn.original`, and records size and mtime in `node_modules/.vxrn.patch-stats.json` (`patches.ts:95-111, 361-371`).
- A user can add or turn off patches with `one({ patches })` (`one/src/vite/types.ts:780`, `one/src/vite/one.ts:173, 1096`, `one/src/vite/plugins/fixDependenciesPlugin.ts`); same engine.
- When the patches run:
  1. Every Vite config of One with native on, web and native (`vxrn/src/plugins/applyBuiltInPatchesPlugin.ts:9-13`, added by `vxrn/src/config/getReactNativePlugins.ts:33,43`).
  2. `one prebuild` (`vxrn/src/exports/prebuild.ts:41`) and `one run:<platform>` (`vxrn/src/utils/nativeRun.ts:102`).
  3. `one patch` (`vxrn/src/exports/patch.ts`), which `one prebuild` puts into the Xcode bundle phase and the Gradle task `createBundleReleaseJsAndAssets` (`vxrn/native-project-patches.cjs:483-500, 505-557`). Seen in this spike: both generated projects contain `[vxrn/one] ensure patches are applied`.
- So a machine that has run any One command has a patched `node_modules`, and a fresh `pnpm install` has not. Seen in Q0: `one prebuild` patched `react-native-web/dist/index.js` and `RCTTurboModule.mm`.

## The full list (One 2.24.0)
"Fixture" = in the fixture's native bundle graph. "Sample" = the scratch app below.

| # | `builtInDepPatches.ts` | Package (version rule) | File(s) | Change | Fixture | Result in the sample, Ferrobase native build | Must carry |
|---|---|---|---|---|---|---|---|
| 1 | 15-28 | react-native-maps | `src/*.tsx` | `^(\s*)(context\|getNativeComponent\|getMapManagerCommand\|getUIManagerCommand)!:` → `$1declare $2:` | no | Without it, the bundle has `_defineProperty(this, "getNativeComponent", void 0)` (and the 3 others) in the constructor of 11 map components: an instance field that hides the prototype method. One's comment says the first render throws `this.getNativeComponent is not a function`; not run here | **yes** |
| 2 | 32-41 | react-native-web | `dist/index.js` | append `export { unstable_batchedUpdates } from 'react-dom'` | no (web only) | not in a native graph | **web** |
| 3 | 45-92 | react-native-gesture-handler (`>=3.0.0`) | `lib/module/getShadowNodeFromRef.js`, `src/getShadowNodeFromRef.ts` | null checks around `findHostInstance_DEPRECATED` and `getInternalInstanceHandleFromPublicInstance` ("RNGH crash on RN 0.86+") | no | Both anchors still match in 3.5.0 (One applied both files). Ferrobase resolves `src/` (the `react-native` field). In the probe the function was not used (tree-shaken), so no bundle difference | **yes** (run-time guard; device not checked) |
| 4 | 94-99 | @react-native-masked-view/masked-view | `**/*.js` | Flow strip, then SWC | no | Builds without it; the only bundle difference is the form of one class field initialiser | no |
| 5 | 101-106 | react-native-vector-icons | `**/*.js` | JSX, then Flow strip | no | Builds without it (`.js` is parsed as JSX; `// @flow` files go through the Flow strip). One's own run of this patch fails on `lib/NativeRNVectorIcons.js` (`Flow is not supported`) and skips it. Only difference: `_defineProperty(Icon, "propTypes", …)` against `Icon.propTypes = …` | no |
| 6 | 108-113 | react-native-webview | `**/*.js` | JSX | no | 16 files patched by One; no bundle difference | no |
| 7 | 115-120 | @react-native/assets-registry | `**/*.js` | Flow strip | no (not installed with RN 0.88) | `spike-build` strips Flow for all of `@react-native/` | no |
| 8 | 122-141 | react-native-css-interop | `dist/**/*.js` | JSX | no | not installed; `.js` is parsed as JSX | no (not checked) |
| 9 | 143-149 | @sentry/react-native (`>=5.6.0`) | `dist/**/*.js` | JSX | no | 192 files patched by One; no bundle difference | no |
| 10 | 151-164 | qrcode (`<=1.5.1`) | `lib/server.js` | `require('./renderer/terminal')` → `'./renderer/terminal.js'` | no | not installed; a Node-side file | no (not checked) |
| 11 | 166-181 | whatwg-url-without-unicode | `**/*.js` | `punycode.ucs2.decode/encode` → `(punycode.ucs2decode \|\| punycode.ucs2.decode)` (onejs/one#258) | no | Ferrobase resolves `punycode` to its CommonJS `main`, which has `ucs2.decode`; the app parses URLs correctly without the patch (device result below) | no |
| 12 | 183-195 | @hot-updater/plugin-core (`0.*`) | `dist/index.cjs` | replace `require("mime")` with a stub | no | not installed; a build-tool package, not app code | no (not checked) |
| 13 | 201-226 | react-native (`>=0.88.0`) | `ReactCommon/.../RCTTurboModule.mm` | a void TurboModule method that throws an NSException is logged, not rethrown (iOS crash) | binary, not bundle | Native code. With React Native 0.88's default prebuilt core (`react_native_pods.rb:117` sets `RCT_USE_PREBUILT_RNCORE=1` unless it is `0`), `RCTTurboModule.mm` is not in `Pods.xcodeproj` (0 matches) and is not compiled; React comes from `reactnative-core-0.88.0-release.tar.gz`. The patch changes nothing in the default build | no (for the bundle); a note for 5b's native build |

## What was done
1. Read One's patch list, engine and call sites (above).
2. **The fixture:** built its iOS and Android bundles with `spike-build` from the patched `node_modules` (after `one prebuild`) and from a clean copy (taken right after `pnpm install`, before any One command). Result: byte-identical. iOS `8dcb0478…44f4`, Android `bcd9d21c…1081` (sha256). No patched package is in the fixture's native graph.
3. **A larger set:** a scratch app (the fixture's source and `node_modules`, plus react-native-gesture-handler 3.5.0, react-native-maps 1.29.11, @react-native-masked-view/masked-view 0.3.2, react-native-vector-icons 10.3.0, react-native-webview 14.0.1, @sentry/react-native 8.37.0, react-native-svg 15.16.2, react-native-url-polyfill 2.0.0 with whatwg-url-without-unicode 8.0.0-3). A screen imports and renders one thing from each.
   - A copy was patched once by One's own code with Node, as the reference: `DEBUG=1 node -e "import('…/vxrn/dist/utils/patches.mjs').then(m => m.applyBuiltInPatches({ root }))"` → 298 files patched (maps 11, gesture-handler 2, masked-view 4, vector-icons 70, webview 16, Sentry 192, whatwg 1, react-native-web 1, react-native 1).
   - Both copies were built with `spike-build native --no-minify` (no Node) for iOS and Android. Both build with no error. `diff` of the two iOS bundles: 100 lines, only in maps, masked-view, vector-icons and whatwg-url (table above).
   - The four ports (`SPIKE_DEPFIX=all`) on the unpatched copy: the transforms changed the same 11 maps files, the gesture-handler file and the whatwg-url file; the bundle then differs from One's in 24 lines, all of them the masked-view and vector-icons form differences, which were not ported.
4. **In-memory form, end to end:** `react-native-url-polyfill` 2.0.0 (pure JavaScript) was added to the fixture, with a screen `fixture/app/depfix.tsx` that parses `https://example.com/é?b=1` and a flow `e2e/maestro/depfix.yaml` that asserts `url:/%C3%A9:1`. `spike/scripts/q2-depfix-e2e.sh <ios|android>` builds the bundle without and with `SPIKE_DEPFIX=whatwg-punycode`, checks the bundle text, runs the `depfix` and `smoke` flows on the device, and checks that the file in `node_modules` did not change.
5. **Upgrade check:** `spike/scripts/q2-patch-drift.sh` splits One's `builtInDepPatches.ts` into its array entries, hashes each one, and compares with `spike/patches/one-dep-patches.lock` (written for 2.24.0 with `--write`). No Node.

## Evidence
- `evidence/q2-depfix-e2e-ios.log` and `…-android.log` (both `exit 0`):
  ```
  without patch: occurrences of the patched expression in the bundle: 0; 0 module(s) changed in memory
  without patch: flow depfix pass (3 steps completed)
  without patch: flow smoke pass (10 steps completed)
  with patch: occurrences of the patched expression in the bundle: 6; 1 module(s) changed in memory
  with patch: flow depfix pass (3 steps completed)
  with patch: flow smoke pass (10 steps completed)
  node_modules file unchanged: 6596381f75e0b38d255b4c670b6c22d79c06c4a6c296934363752402ba2c26a3
  ```
  The 6 occurrences are the minified `(x.ucs2decode||x.ucs2.decode)` at the 6 call sites of `url-state-machine.js`. Each URL parse runs one of them (`this.input = punycode.ucs2.decode(this.input)`).
- `evidence/q2-drift-2.24.0.txt`: `One: 13 patches; reviewed: 13; drift: none`, exit 0.
- `evidence/q2-drift-modified.txt` (a copy of the list with the maps regex changed, qrcode removed and one entry added): `REMOVED by One: qrcode`, `CHANGED in One: react-native-maps`, `NEW in One: react-native-new-thing (4 lines)`, exit 1.
- One's engine has a "stale" warning for a function patch that returns its input unchanged (`patches.ts:326-347`). It misfires on glob patches: One's own run printed `[vxrn] patch for whatwg-url-without-unicode matched nothing in ./index.js — it is stale…` for 9 files that never contained the text. Ferrobase's transforms print `depfix: STALE` only when a file that must match does not (`depfix.rs`, gesture-handler); for glob patches a file with no match is not an error.

## The form (decided)
- One Rust transform for each patch, in Rolldown's `transform` hook, keyed on the module path (`/node_modules/<package>/<file>`), before the Flow strip and the other transforms. Nothing is written to disk. Each transform has an anchor: when the anchor is not found in a file that must contain it, the build prints the patch name and the file (the spike prints; Ferrobase should fail the build or warn by configuration).
- Patches by strategy (`['jsx']`, `['flow']`, `['swc']`) need no port: Ferrobase parses `.js` as JSX and runs its Flow strip on `@flow` files and on React Native.
- The patch list is reviewed per One version: `q2-patch-drift.sh` runs in CI against the installed One and fails on any new, removed or changed entry, so a person reads the change and updates the port and the lock.

## Not checked
- **react-native-maps and react-native-gesture-handler on a device.** Their native code is not in the fixture binaries. A maps probe in the fixture binary stops at module load with `TurboModuleRegistry.getEnforcing(...): 'RNMapsAirModule' could not be found`, before the patched code can run. Proof needs binaries built with these packages (about 25 minutes of native builds and 18 GB of disk).
- The web build with and without the react-native-web patch.
- react-native-css-interop, qrcode, @hot-updater/plugin-core and @react-native/assets-registry are not installed; their rows are from the source only.
- An iOS build with `RCT_USE_PREBUILT_RNCORE=0`, where the `RCTTurboModule.mm` patch would compile, and the crash it guards.
- **One's in-memory transforms for single packages** in its native build (`vxrn/src/utils/createNativeDevEngine.ts`, 3,342 lines; it names react-native-reanimated, react-native-worklets, react-native-nitro-modules, nativewind and others). They are not `node_modules` patches and were not listed or compared here. Q1 covered the codegen one.
- One's patches of the generated native projects (Podfile, `MainActivity.kt`, build scripts: `vxrn/native-project-patches.cjs`, 1,062 lines). They change `ios/` and `android/`, not `node_modules`.
- A `STALE` message from a real package upgrade (the drift check was proved with an edited copy of One's list).

## Consequence for 5b and 5c
- **5b:** carry three in-memory transforms (maps and gesture-handler for native, react-native-web for web), about 70 lines of Rust, each with an anchor check. Do not copy One's engine (files on disk, `.vxrn.original`, mtime cache): it makes a build depend on which One command ran before.
- **5b:** add `q2-patch-drift.sh` (or its Rust form) and the lock file to CI. A One upgrade then fails the check until a person has reviewed each changed patch.
- **5b:** the native e2e fixture should include react-native-gesture-handler (very common, and its patch is a crash guard) so that the port is proved on a device. react-native-maps can stay a bundle-text test.
- **5b, binaries:** One's `RCTTurboModule.mm` patch has no effect with React Native's default prebuilt core. If Ferrobase's binaries are built by One's own `prebuild`, nothing changes; if Ferrobase ever builds React Native from source, this native patch must be applied on disk before the build. Tell One upstream that the patch is dead in the default iOS build.
- **5c:** an update bundle is built by Ferrobase, not by One, so it must get the same transforms as the bundle in the binary; the drift check protects both.
