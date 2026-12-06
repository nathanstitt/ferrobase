yes — a codegen step is necessary for a correct app (without it, every `codegenNativeComponent` component that renders fails on iOS, and some fail on Android), and the Rust crate `swc_react_native_codegen` 0.4.1 does it: its output equals the Babel plugin's for 121 of 121 component specs, and with it both apps render every tested component.

# Q1: View-config codegen

## Question
Is a codegen step (the work of `@react-native/babel-plugin-codegen`) necessary for a correct app on React Native 0.88 with the New Architecture? If yes, does a Rust crate do it, or what is the smallest thing Ferrobase must write?

## Answer in short
- **Necessary: yes.** React Native has a run-time path for a `codegenNativeComponent` call that was not transformed: it reads the view config from native view managers. On iOS in React Native 0.88 the core components and react-native-screens have no legacy view manager, so the path finds nothing and the render throws `Invariant Violation: View config not found for component …`. On Android the path works for most components because Android still has a view manager for each, but not for `Modal` (a name mismatch). In a release build there is no warning: the first sign is the error at render.
- **Rust crate: yes.** `swc_react_native_codegen` 0.4.1 (MIT). Wired into `spike-build` as a transform, both apps pass all flows, and no component takes the run-time path.
- The first spike's apps worked without codegen only because no screen rendered such a component (the fixture uses `Slot`, not a native stack).

## What was done
1. Read the run-time path in React Native 0.88 (file and line below).
2. Listed every module in the fixture's native bundle graph (`SPIKE_MODULES_OUT` in `spike-build`), and counted the files with a `codegenNativeComponent` call. Counted the same in a scratch install of common packages.
3. Added `SPIKE_CODEGEN_TRACE=1` to `spike-build`: an in-memory change to `react-native/Libraries/Utilities/codegenNativeComponent.js` that logs `[spike-codegen-fallback] <name>` each time the run-time path builds a component.
4. Added a screen `fixture/app/native-views.tsx` (no new package) with `Switch`, `ActivityIndicator`, `ScrollView` with `RefreshControl`, `SafeAreaView`, react-native-screens `ScreenContainer`/`Screen`, a closed `Modal` and an open `Modal`. Each one is in its own error boundary that shows `ok:<name>` or `err:<name>` and logs the error. Flow: `spike/e2e/maestro/native-views.yaml`.
5. Ran `spike/scripts/q1-codegen-trace.sh <ios|android>` (no codegen) and `CODEGEN=1 spike/scripts/q1-codegen-trace.sh <ios|android>` (Rust codegen) on the simulator and the emulator.
6. Searched for a Rust crate (crates.io, GitHub), added `swc_react_native_codegen = "=0.4.1"` to `spike-build`, generated the Babel plugin's output once with Node (`spike/scripts/q1-babel-reference.cjs`), and compared the two (`spike/scripts/q1-compare-codegen.sh`) for 5 chosen components and then for all 121 spec files found.

## Evidence

### The run-time path, from source (`fixture/node_modules/react-native`, 0.88.0)
- `Libraries/Utilities/codegenNativeComponent.js:32-37`: the comment says this function runs only when codegen did not run at build time. `:42-46`: the warning `Codegen didn't run for ${componentName}. This will be an error in the future…` is printed only when `global.RN$Bridgeless === true && __DEV__`. A release build prints nothing. `:71`: it returns `requireNativeComponent(name)`.
- `Libraries/ReactNative/requireNativeComponent.js:29-34`: registers the name with a callback that calls `getNativeComponentAttributes(name)`.
- `Libraries/ReactNative/getNativeComponentAttributes.js:38-43`: `UIManager.getViewManagerConfig(name)`; `null` when native has no entry.
- `Libraries/ReactNative/BridgelessUIManager.js:29` reads `global.RN$LegacyInterop_UIManager_getConstants`; `:268-285` `getViewManagerConfig` uses it, or logs `'getViewManagerConfig' is not available in the new React Native architecture` when it is not installed.
- The binding is installed only when the feature flag `useNativeViewConfigsInBridgelessMode` is true: iOS `ReactCommon/react/runtime/platform/ios/ReactCommon/RCTInstance.mm:456-460`, Android `ReactAndroid/.../runtime/ReactInstance.kt:219`. The default is false (`ReactNativeFeatureFlagsDefaults.h:344`), but the open-source overrides set it to true on both platforms (`ReactNativeFeatureFlagsOverridesOSSStable.h:18-21`, loaded by `Libraries/AppDelegate/RCTReactNativeFactory.mm:347`; `ReactNativeNewArchitectureFeatureFlagsDefaults.kt:26`).
- iOS data source: `ReactCommon/react/runtime/platform/ios/ReactCommon/RCTLegacyUIManagerConstantsProvider.mm:27-35` returns one entry for each class that is a subclass of `RCTViewManager`. In React Native 0.88 the only view manager left in `React/Views` is `RCTViewManager.m` (no `RCTSwitchManager`, `RCTActivityIndicatorViewManager`, and so on).
- The error: `Libraries/Renderer/shims/ReactNativeViewConfigRegistry.js:115` `invariant(viewConfig, 'View config not found for component `%s`', name)`.
- Which files Babel transforms: `@react-native/babel-preset/src/configs/main.js:149-151` adds the plugin when the source contains `codegenNativeComponent`; the plugin (`@react-native/babel-plugin-codegen/index.js`, 260 lines) replaces the default export `codegenNativeComponent<Props>(…)` with a static view config built by `@react-native/codegen` (Flow and TypeScript parsers, 4,523 lines in `lib/parsers`, and `GenerateViewConfigJs.js`, 243 lines).
- One does this step itself in its native build: `@vxrn/compiler/src/reactNativeCodegen.ts` (181 lines) and `reactNativeViewConfig.ts` (605 lines, oxc for TypeScript, hermes-parser for Flow, "only what a view config needs"), called from `vxrn/src/plugins/rnCodegenPlugin.ts`. Its file test: `/(?:NativeComponent\.[cm]?[jt]sx?$|[/\\]specs?[/\\])/` and `/codegenNativeComponent\s*[<(]/`.

### The run-time path, on the devices (no codegen step)
`spike/scripts/q1-codegen-trace.sh ios` and `… android`. Full lines: `evidence/q1-ios-no-codegen.log`, `evidence/q1-android-no-codegen.log`.

| Component (spec name) | iOS | Android |
|---|---|---|
| `Switch` | `err` — `View config not found for component 'RCTSwitch'` | `ok` (run-time path: `AndroidSwitch`) |
| `ActivityIndicator` | `err` — `… 'ActivityIndicatorView'` | `ok` (`AndroidProgressBar`) |
| `RefreshControl` | `err` — `… 'PullToRefreshView'` | `ok` (`AndroidSwipeRefreshLayout`) |
| `SafeAreaView` | `err` — `… 'SafeAreaView'` | `ok` |
| react-native-screens `ScreenContainer` | `err` — `… 'RNSScreenContainer'` | `ok` |
| `Modal`, closed (no host view rendered) | `ok` | `ok` |
| `Modal`, open | `err` — `… 'ModalHostView'` | `err` — `… 'ModalHostView'` |

- The other flows (`smoke`, `location-<p>`, `styled`) pass on both platforms without codegen, as in the first spike.
- Android's `Modal` fails because the spec's name is `ModalHostView` (`src/private/components/modal/specs/RCTModalHostViewNativeComponent.js:145-150`, no `paperComponentName`) and the Android view manager is named `RCTModalHostView` (`ReactAndroid/.../views/modal/ReactModalHostManager.kt:130`).
- No `Codegen didn't run` warning appears in either log (release build, `__DEV__` is false).

### With the Rust crate (`CODEGEN=1`)
`CODEGEN=1 spike/scripts/q1-codegen-trace.sh ios` → `flow native-views: 12 steps completed, 0 failed`, `ios: exit 0`, 0 trace lines. The same on Android → `android: exit 0`, 0 trace lines. All 7 components show `ok`, and the open modal's `onShow` ran (`modal:onShow`). `smoke`, `location-<p>` and `styled` pass too. Logs: `evidence/q1-{ios,android}-rust-codegen.log`.

### Call sites
- In the fixture's bundle graph (before the `native-views` screen was added): iOS 29 files of 1,854 modules, Android 27 of 1,638; 40 different files together (`evidence/q1-graph-sites-{ios,android}.txt`). iOS: react-native 10, react-native-screens 15, @react-navigation/native 2, react-native-safe-area-context 1, @callstack/liquid-glass 1. Android: react-native 8, react-native-screens 15, @react-navigation/native 1, react-native-safe-area-context 2, react-native-reanimated 1. (`react-native/index.js` matched the text search only because of its `get codegenNativeComponent()` getter; it is not counted.)
- In the packages (all files, distinct spec names): react-native 0.88.0: 16; react-native-screens 4.30.1: 31; react-native-svg 15.16.2: 30; react-native-maps 1.29.11: 12; react-native-gesture-handler 3.5.0: 3; react-native-safe-area-context 5.11.1: 2; @sentry/react-native 8.37.0: 2; react-native-reanimated 4.8.0: 1; react-native-webview 14.0.1: 1; masked-view 0.3.2 and vector-icons 10.3.0: 0.

### The crate
- Search: `cargo search react_native_codegen`, `cargo search codegen_native`, `cargo search viewconfig`, `cargo search "react native"`; GitHub `gh search code codegenNativeComponent --language=Rust` and `gh search repos "react native codegen" --language=Rust`; the local cargo registry. Only one crate implements the transform: `swc_react_native_codegen`. The other GitHub hits (`samuelscheit/native-view-engine`, `OxyHQ/Bloom`, code-graph tools) read specs for other purposes; none is a published transform.
- `swc_react_native_codegen` 0.4.1: MIT; "SWC port of @react-native/babel-plugin-codegen"; repository `rollipop-dev/swc-react-native` (moved from `leegeunhyeok/swc-plugin-codegen`); one author with 58 commits; 5 stars; 0 open issues; 18 releases from 2026-04-30 to 2026-11-12; 1,507 downloads. Same author and same SWC versions as `swc_react_native_worklets`, which the first spike already uses, so it added no new SWC version to `spike-build`.
- Size: 3,121 lines of Rust in `src` (2,093 without the TurboModule parser `native_modules.rs`), 2,254 lines of tests with 19 snapshot files.
- Five chosen components (Flow and TypeScript, colors, events, commands): `ActivityIndicatorViewNativeComponent.js`, `PullToRefreshViewNativeComponent.js` (Flow, commands), `ScreenStackHeaderConfigNativeComponent.ts`, react-native-svg `CircleNativeComponent.ts`, react-native-webview `RNCWebViewNativeComponent.ts` (commands, many events). WebView: byte-equal. The other four differ only in the two points below.
- All 121 spec files (the fixture graph and the scratch sample; list in `evidence/q1-spec-files.txt`): `spike/scripts/q1-compare-codegen.sh` → `files=121 byte-equal=69 equal-after-normalising=52 differ=0 crate-error=0`. Babel: `babel ok 121 error 0`.
- The two differences:
  1. A color prop: the crate writes `require('…/ReactNativeStyleAttributes').colorAttribute ?? { process: processColor }`; React Native 0.88's generator writes `….colorAttribute`. In 0.88 `colorAttribute` is always set (`Libraries/Components/View/ReactNativeStyleAttributes.js:35`), so the right side never runs. The crate keeps it for older React Native versions that have no such export.
  2. Flow commands: the crate writes `readonly` on the members of the `NativeCommands` interface. Types only; removed by the Flow strip.
- Build cost: the iOS bundle build took 0.47 s to 0.48 s with codegen and 0.51 s to 0.56 s without (3 runs each). The bundle grows by 65 KB on iOS (3,184,078 → 3,249,918 bytes, minified).

## What did not work at first
- Babel's Flow syntax plugin cannot parse React Native 0.88's `as` casts (`Missing semicolon`); the reference needs `babel-plugin-syntax-hermes-parser`, as React Native uses.
- `console.log` from a release app does not reach the iOS system log; the trace uses `console.error`.
- An open `Modal` covers the screen (on Android it is its own window), so the first form of the flow saw nothing under it. The screen now closes the modal after 3 s and records `onShow`.

## Not checked
- The scratch sample packages on a device (gesture-handler, svg, maps, webview, Sentry): only their specs were compared with Babel. Their native code is not in the fixture binaries.
- `codegenNativeCommands`: compared in the text (PullToRefreshView and WebView have commands), but no command was called on a device.
- A spec file outside One's file test (`*NativeComponent.*` or a `spec`/`specs` directory). All 121 found pass it. The Babel preset applies the plugin to any file that contains `codegenNativeComponent`, so a package with another file name would get codegen from Metro but not from this filter.
- Source maps of the generated code.
- A debug build, where the run-time path would print `Codegen didn't run for …`.
- The crate's behaviour on React Native versions other than 0.88.

## Consequence for 5b and 5c
- **5b:** view-config codegen is a required build step, not an option. Use `swc_react_native_codegen` (pinned, with the other SWC crates) as a transform that runs before the Flow strip, with One's file test. Add a check in Ferrobase's test suite: generate the view configs of a fixed set of specs with Babel once, keep them as snapshots, and compare on each upgrade of React Native or the crate.
- **5b:** the native e2e fixture must render at least one codegen component on each platform (the `native-views` screen). A fixture with only `View` and `Text` does not catch a missing step: the first spike passed without one.
- **5b risk:** the crate has one maintainer. If it stops, the fallback is a port of One's 786 lines of TypeScript (only what a view config needs) to Rust on Oxc for TypeScript; Flow specs need SWC's Flow parser, which `spike-build` already has. Estimate: 600 to 900 lines of Rust and a snapshot test.
- **5c:** a codegen error in an update bundle fails only when the screen renders, with no warning at build or start. The update check must run the native e2e flows on the update bundle before it is published.
