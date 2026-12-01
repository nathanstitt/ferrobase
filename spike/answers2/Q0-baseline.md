yes — on 2026-12-01, on the same Mac with the same pinned versions, release binaries built again from a clean `pnpm install` pass the first spike's Q2, Q3 and Q8 checks on the iOS simulator and the Android emulator.

# Q0: Does the first spike's result still hold today?

## Question
Does the result of the first spike (a Rust-built native bundle, plain JS and Hermes bytecode 99, runs in One's release binary and passes the Maestro flows; Maestro is stable over 10 runs) still hold today, on this machine, with the pinned versions?

## What was done
1. `cd spike/fixture && pnpm install --frozen-lockfile` (5.7 s; the same versions as `spike/answers/VERSIONS.md`; see `spike/answers2/VERSIONS.md`). A copy of this clean `node_modules` was kept for Q2, before any One command ran.
2. `patch -p1 < ../../../patches/one-2.24.0-updates-runtime-url.patch` in `node_modules/one` (both files applied).
3. `fixture/ios` and `fixture/android` did not exist. Made again:
   - `pnpm exec one prebuild --platform ios` (57 s, includes `pod install`, 99 pods).
   - `pnpm exec one prebuild --platform android` (1 s).
   - iOS: `xcodebuild -workspace Fixture.xcworkspace -scheme Fixture -configuration Release -sdk iphonesimulator -destination 'generic/platform=iOS Simulator' -derivedDataPath build/dd build` → `** BUILD SUCCEEDED **`, about 11 min.
   - Android: `./gradlew generateCodegenArtifactsFromSchema && ./gradlew assembleRelease` → `BUILD SUCCESSFUL in 13m 29s` (in parallel with the iOS build).
   - The results replace `reference/bin/Fixture-release.app` and `reference/bin/fixture-release.apk`. The first spike's binaries are kept in `reference/bin-spike1/` (not in git).
4. `hermes/bin/hermesc-98` and `hermesc-99` and `fixture/assets/logo.png` were still on disk; they were used as they were, not made again.
5. `cargo build --release -p spike-build` (no error).
6. Both devices were started from the command line, with no person: `xcrun simctl boot 0093DC8B-…` (headless; the Simulator app was not opened) and `emulator -avd Medium_Phone -no-snapshot-save -no-window -no-audio`.
7. The checks, unchanged from the first spike:
   - `HBC=99 scripts/check-native.sh ios` and `… android` (Q2 + Q3: bytecode bundle).
   - `scripts/check-native.sh ios` and `… android` (Q2: plain JS bundle).
   - Wrong bytecode version (Q3): `spike-build hermes --bytecode-version 98` → the bundle in each app.
   - `e2e/run-10.sh` with `smoke.yaml` on each device (Q8).

## Evidence
| Check | iOS | Android | Log |
|---|---|---|---|
| `HBC=99 scripts/check-native.sh <p>` | `bytecode version in the bundle: 99`, `ios: 25 steps passed, maestro exit 0` | `android: 25 steps passed, maestro exit 0` | `evidence/q0-check-native-{ios,android}-hbc99.log` |
| `scripts/check-native.sh <p>` (plain JS) | `ios: 25 steps passed, maestro exit 0` | `android: 25 steps passed, maestro exit 0` | `evidence/q0-check-native-{ios,android}-plainjs.log` |
| Bytecode 98 in a bytecode-99 app | `Unhandled JS Exception: [runtime not ready]: Error: Non-JS exception: Compiling JS failed: Wrong bytecode version. Expected 99 but got 98`; the app stops | `HermesVM: Compiling JS failed: Wrong bytecode version. Expected 99 but got 98, sourceURL: index.android.bundle` | `evidence/q0-wrong-bytecode.log` |
| `spike-build hermes --bytecode-version 1` | `error: no Hermes compiler for bytecode version 1; available: 98, 99`, exit 2 | — | — |
| `run-10.sh` smoke flow | 10/10, 15 s to 18 s each | 10/10, 13 s to 14 s each | `evidence/q0-run10-{ios,android}.txt` |

The 25 steps are the four flows of `check-native.sh`: `smoke`, `location-<platform>`, `styled`, `deep-link`. They are the same steps and the same counts as in the first spike's Q8 answer.

## Differences from the first spike (none changes the result)
- **Binary size.** The new iOS app is 130 MB (arm64 and x86_64, because of `generic/platform=iOS Simulator`); the first spike's was 65 MB. The new APK is 195 MB with four ABIs (`arm64-v8a`, `armeabi-v7a`, `x86`, `x86_64`); the first spike's was 69 MB with `arm64-v8a` only. The first spike did not record its exact release build commands (`docs/plans/2026-11-30-spike.md` Task 1 step 5 says "One's documented prebuild and run commands"; `one run:ios` has no release option). The commands above are now the record.
- **`one prebuild` changes `node_modules`.** It applied two of One's dependency patches in place (it calls `applyBuiltInPatches`, `vxrn/src/exports/prebuild.ts:41`): `react-native-web/dist/index.js` and `react-native/…/RCTTurboModule.mm`. Both have a `.vxrn.original` file next to them. This matters for Q2.
- **The fixture changed during this spike.** Q1 added `app/native-views.tsx` and a link `go-native-views` on the home screen. The Android HBC=99 run and both plain JS runs used the fixture with this link; the iOS HBC=99 run used it without. The 10 iOS smoke runs used the Q1 trace bundle (plain JS with one extra `console.error` line in `codegenNativeComponent`); the 10 Android runs used the plain JS bundle of `check-native.sh`.

## Problems met (each one is for the person or agent who runs this again)
- **The agent's sandbox blocks the simulator.** Inside the sandbox, `xcrun simctl` fails with `CoreSimulatorService connection became invalid` and the emulator fails with `Incompatible processor. This Qt build requires the following features: neon`. Outside the sandbox both work.
- **Maestro needs `JAVA_HOME`.** Without it, `maestro` prints `Unable to locate a Java Runtime`. `export JAVA_HOME=/Library/Java/JavaVirtualMachines/zulu-17.jdk/Contents/Home` fixes it.
- **`no-node.sh` clears `TMPDIR`.** `spike-build uniwind-probe` then writes to the system temp directory, which the sandbox refuses. Pass it through: `scripts/no-node.sh /usr/bin/env TMPDIR=$TMPDIR …`.
- **The disk became full** during the work (120 MB free on a 926 GB volume). The native build directories of this task (about 8.7 GB for iOS derived data and about 9 GB of Android `build` and `.cxx` directories, in `fixture/ios/build/dd` and `fixture/**/android/build`) were deleted after the binaries were copied. A native build of the fixture needs about 18 GB of free disk.

## Not checked
- `hermes/build.sh` was not run again; the compilers built by the first spike were used.
- One's own reference bundles (`reference/ios/main.jsbundle`, `reference/android/index.android.bundle`) and the web checks were not made again. They are not part of Q2, Q3 or Q8.
- A run on the Simulator app with a window (all iOS runs were headless).
- The cause of the first spike's failed update run (Task 4).

## Consequence for 5b and 5c
- The baseline holds; Tasks 2 and 3 were built on it.
- 5b's plan must write down the exact release build commands (above) and the disk need (about 18 GB free for one native build of each platform).
- 5b's test runner should set `JAVA_HOME` for Maestro itself, and should not depend on the Simulator app's window.
- `one prebuild` (and `one patch`, and One's Xcode and Gradle bundle phases, see Q2) writes into `node_modules`. A Ferrobase build that reads `node_modules` after `one prebuild` sees patched files; a build on a fresh install does not. 5b must not depend on that order (Q2).
