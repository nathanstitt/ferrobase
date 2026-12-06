# Versions used in spike 2

Date: 2026-12-01. One Mac (macOS 27.2.1, build 26B131, arm64). Branch `native-spike-2`.

## App side (the fixture), from `pnpm install --frozen-lockfile`
Same lockfile as the first spike, so the same versions as `spike/answers/VERSIONS.md`:

| Item | Version |
|---|---|
| One / vxrn | 2.24.0 |
| React Native | 0.88.0 (New Architecture, Hermes V1, bytecode 99) |
| `@react-native/babel-plugin-codegen` / `@react-native/codegen` | 0.88.0 |
| react-native-screens | 4.30.1 |
| react-native-reanimated / worklets | 4.7.2 / 0.13.1 |
| Rolldown (npm, One's own build) | 1.3.3 (pnpm override) |

## Scratch sample of common packages (Q1 only; not in the fixture)
Installed with `pnpm add --ignore-scripts` into a scratch directory: react-native-gesture-handler 3.5.0, react-native-svg 15.16.2, react-native-safe-area-context 5.11.1, react-native-screens 4.30.1, react-native-reanimated 4.8.0, react-native-worklets 0.14.0, react-native-webview 14.0.1, react-native-maps 1.29.11, @react-native-masked-view/masked-view 0.3.2, react-native-vector-icons 10.3.0, @sentry/react-native 8.37.0.

## Build tool (`spike-build`)
As the first spike (`spike/Cargo.lock`), plus:

| Item | Version |
|---|---|
| swc_react_native_codegen | =0.4.1 (MIT), same SWC versions as the worklets crate (swc_common 26, swc_ecma_ast 29, swc_ecma_parser 45.1.6, swc_ecma_codegen 32) |
| Rust | 1.100.1 (`spike/rust-toolchain.toml`) |

## Tools
| Item | Version |
|---|---|
| Xcode | 27.2 (27B52) |
| iOS simulator runtime / device | iOS 26.5 (23F77) / iPhone 17 Pro Max, UDID 0093DC8B-A6DC-4CCF-90E3-DB6FDB777FEB (the first spike's device) |
| CocoaPods | 1.16.2 |
| Android emulator | 36.6.11.0 (build 15507667) |
| Android system image / AVD | android-37.0 `google_apis_playstore_ps16k` arm64-v8a, revision 6 / AVD `Medium_Phone` (serial emulator-5554) |
| Android build-tools / NDK | 37.0.0 (used by `android-try.sh`) / 27.1.12297006 |
| Gradle (wrapper written by `one prebuild`) | 9.4.1 |
| JDK for Gradle and Maestro | Zulu 17.0.17 (`JAVA_HOME` must be set; see Q0) |
| adb | 1.0.41 |
| Node / pnpm (fixture, references and Maestro-free tooling only) | 25.2.0 / 12.9.1 |
| Maestro | 2.6.1 |

## Q6 (uniwind on native)
| Item | Version |
|---|---|
| uniwind (fixture) | 1.14.0 (the version that part 5a pins) |
| tailwindcss (the app's) / Tailwind that uniwind's native path compiles with | 4.3.5 / 4.3.3 (uniwind's own `@tailwindcss/node` 4.3.3 depends on `tailwindcss` 4.3.3) |
| lightningcss npm that uniwind's native processor uses | 1.30.1 (Rust crate 1.0.0-alpha.67) |
| Metro / `@react-native/metro-config` (reference generator only) | 0.87.3 / 0.88.0 |
| `tailwind` crate / `tailwind-scanner` crate | =0.6.1 with `default-features = false` / =0.6.0 (as part 5a) |
| `lightningcss` crate / `serde-content` / `rquickjs` | 1.0.0-alpha.72 / =0.1.2 / 0.15.0 |
