# Q3: Does the Hermes compiler build from source as a helper executable? Does its bytecode run in an app built with the same React Native version? Can two compiler versions be embedded and run? What is the state of Hermes V1?

## Answer
yes — two Hermes compiler versions built from source are embedded in `spike-build`, written to the data directory and run on demand; bytecode from the matching one runs in One's release binaries on iOS and Android, and bytecode from the other one is refused by the app with a clear message.

## Evidence
- `spike/hermes/build.sh hermes-v260318099.0.4` → `built hermesc-99 … in 28 s, 2529656 bytes`.
- `spike/hermes/build.sh hermes-v250829098.0.19` → `built hermesc-98 … in 25 s, 2496296 bytes`.
- The build is `cmake -G Ninja -DCMAKE_BUILD_TYPE=Release` and the target `hermesc`. It needs only CMake, Ninja and a C++ compiler; no other dependency.
- `spike-build hermes --list` → `98`, `99`. Both are embedded with `include_bytes!` (`crates/spike-build/src/hermes.rs`).
- `spike-build hermes --bytecode-version 1 …` → `error: no Hermes compiler for bytecode version 1; available: 98, 99`, exit code 2.
- First use writes `/tmp/spike-data/hermes/hermesc-98` and `hermesc-99` with mode 0755 and runs them as child processes. macOS ran the copied executables with no signing step.
- `HBC=99 spike/scripts/check-native.sh ios` → `bytecode version in the bundle: 99`, `ios: 15 of 15 steps passed`.
- `HBC=99 spike/scripts/check-native.sh android` → `android: 15 of 15 steps passed`.
- Wrong version (98) in the same apps:
  - iOS: the app stops at start. Log: `Unhandled JS Exception: [runtime not ready]: Error: Non-JS exception: Compiling JS failed: Wrong bytecode version. Expected 99 but got 98`.
  - Android: `HermesVM: Compiling JS failed: Wrong bytecode version. Expected 99 but got 98, sourceURL: index.android.bundle`.
- The client can report its version: `HermesInternal.getRuntimeProperties()['Bytecode Version']` gives `99` on both platforms (asserted in `smoke.yaml` as `hbc:99`).

### Hermes V1 state
- React Native 0.88 uses Hermes V1. `react-native/sdks/.hermesv1version` is `hermes-v260318099.0.2`, and the npm package `hermes-compiler` is 260318099.0.4, which ships `hermesc` for macOS, Linux x64 and Windows (no Linux arm64).
- The Hermes repository has a tag for each release, `hermes-v<release>`. The last 3 digits of the release number are the bytecode version: `250829098` → 98, `260318099` → 99.
- The bytecode version is in each compiled file as a little-endian u32 at byte offset 8.
- A plain JS bundle also runs in a release binary (Task 3), so plain JS is a working fallback for a binary with no matching compiler.

## Measurements
| | Value |
|---|---|
| Build of one compiler from source (M4 Pro) | 25 s to 28 s |
| Size of one compiler, stripped | 2.5 MB |
| Growth of `spike-build` with two compilers | 32.5 MB → 37.6 MB |
| Bytecode compile time with `-O`, 3.07 MB minified JS | 3.2 s (version 99), 3.3 s (version 98). Q9 measured 3.43 s for the later 3.2 MB bundle |
| Bytecode size against plain JS (Rust bundle) | 4,225,590 against 3,074,633 (1.37x) |
| Bytecode size against plain JS (One's bundle) | 2,730,480 against 2,206,742 (1.24x) |
| App start time, bytecode against plain JS | not measured |

The bytecode step takes about 10 times longer than the bundle step (0.3 s).

## What did not work
- Nothing in this task stopped. One point to know: `apksigner` needs the keystore that signed the release APK (`fixture/android/app/debug.keystore`), not `~/.android/debug.keystore`.

## Not checked
- A Linux build of the helpers (Task 10), and Linux arm64 in particular, because the npm package has no binary for it.
- Whether a helper runs when the data directory is on a `noexec` mount.
- Real phones.

## Effect on the design
- Section 8 "Hermes bytecode" stands as revised: embedded helper executables, selected by the bytecode version of the app binary.
- Add: the client sends `HermesInternal.getRuntimeProperties()['Bytecode Version']` to the server (it is part of the fingerprint).
- Add: the Ferrobase release build compiles each supported Hermes tag for each server target (Linux x64, Linux arm64, macOS arm64). About 30 s for each one.
- Add: the server maps a bytecode version to a Hermes tag; a table in the Ferrobase source, updated with each React Native release.
- Add to section 8 "Build resources": bytecode compile is the slowest build step, and it runs one time for each (platform, fingerprint).
- Keep the fallback: when no compiler matches, serve plain JS or tell the app to update. The app's error for a wrong version is fatal at start, so the server must never send a wrong version.

## Effort estimate for the real sub-project
Small. The compiler builds with no changes, and the helper code is about 60 lines.

## Decision after the spike (human, 2026-11-30)
Ferrobase does not need several Hermes compilers. One compiler version is in each Ferrobase version, and the app store version of the app is raised in step with a Hermes upgrade.

- The design keeps one embedded helper executable, not a set.
- The server still reads the client's bytecode version. For a phone with another version (a user who has not updated the app yet), the server sends plain JS or tells the app to update; which one is a decision for the sub-project 5 spec. Plain JS in a release binary is proved in Task 3.
- The two-version test stays as evidence that the app refuses a wrong version with a fatal error at start.
