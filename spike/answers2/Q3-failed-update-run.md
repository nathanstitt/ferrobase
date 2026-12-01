partly: stopped early — 20 of 20 runs pass on iOS and 20 of 20 on Android, each from a clean install; the failure of the first spike did not happen again. The deliberate fault cases were written but NOT run.

# Q3: The failed update run of the first spike

## Question
In the first spike one update run failed with no known cause (`spike/answers/Q6-update-url.md`). Does the update flow fail again over 20 runs from a clean install on each platform, and if yes, why?

## What was done
- `scripts/update-server.py`: a test update server (Python, a test tool). It serves `<platform>/<runtimeVersion>/manifest.json` and `assets/<hash>`, and writes one line per request (UTC time in ms, path, status, bytes, duration). It reads `_faults.json` at each request (delay, slow body, cut body, wrong `Content-Type`, changed bytes, manifest status) and, for Q5, answers 426 for an unknown (bytecode version, fingerprint) pair.
- `scripts/t4-update-runs.sh <ios|android> [runs]`: each run uninstalls the app, installs the release binary, starts the server with bundle B (label v2, made by `spike-build`, no Node), runs `e2e/maestro/update-a.yaml` (tap "Update": check, fetch, reload), then stops the app and starts it cold. A run passes only when Maestro passes, the server log has the manifest and B's bundle with status 200, B's start marker `[spike-upd] start label=v2` is in the app log after the reload AND after the cold start, and no crash line is in the log.
- The fixture now writes a start marker and a line for each update step (`fixture/lib/spike-updates.ts`, `fixture/app/_layout.tsx`, `fixture/app/index.tsx`).
- Binaries: iOS: `reference/bin/Fixture-release.app` from Q0 as it was (it has the update URL patch: the string `ferrobase-updates-url` is in the `Fixture` executable). Android: the Q0 APK has the patch but has `usesCleartextTraffic=false` (checked with `aapt2 dump xmltree`), so it cannot reach an http test server. The generated `AndroidManifest.xml` was set to `usesCleartextTraffic="true"` and the APK was built again: `reference/bin/fixture-release-t4.apk` (not in git).

## Evidence
- `evidence/q3-runs-ios.txt`: `ios: passed 20/20` (24 s to 31 s for each run). `evidence/q3-runs-ios-requests.log`: the server log.
- `evidence/q3-runs-android.txt`: `android: passed 20/20` (20 s to 27 s). `evidence/q3-runs-android-requests.log`.
- `evidence/q3-ios-timing.txt`: from the manifest request to B's start marker: 0.06 s to 0.07 s in all 20 iOS runs (the bundle comes from localhost).
- Each run: 2 manifest requests (check, then fetch), then the bundle. iOS downloads only the bundle (1 asset): `stage()` links the 4 image assets from the app bundle when their hash matches (`ios/Nitro/OneUpdatesLauncher.swift` 783-793 in One 2.24.0). Android downloads all 5 (it does not read APK resources: comment in `OneUpdatesLauncher.kt` 897-899).

## Found on the way (not the cause of the first spike's failure; it affects 5b)
- **An Android release build failed after the build directories were deleted.** `ld.lld: error: undefined symbol: sqlite3_step` in `libOne.so`. Cause: Q0 deleted the `build` directories but kept `fixture/android/.gradle`. Gradle took `:op-engineering_op-sqlite:prefabReleaseConfigurePackage` as UP-TO-DATE although its output `prefab_package_configuration` was gone, so AGP gave One the header-only prefab of op-sqlite (`INTERFACE IMPORTED`, no library). After `--rerun` of that task the file lists the `.so` for each ABI and the link passes. The next build, from a clean tree with `.gradle` also deleted, passed with no extra step. Rule for 5b: clean `android/.gradle` together with the `build` and `.cxx` directories, never only some of them.

## What was NOT checked (time stopped)
- The fault cases. `scripts/t4-faults.sh` is written (cases: `slow`, `manifest-delay-35`, `ctype`, `corrupt`, `cut`, `kill`, `swap-delete`, `server-late`; flows `e2e/maestro/update-fault.yaml`, `update-tap.yaml`, `update-a-nowait.yaml`) but was never run. So it is not known which condition reproduces the first spike's failure.
- From reading the code only (not proved): iOS uses `timeoutIntervalForRequest = 30`, `timeoutIntervalForResource = 120` (`OneUpdatesLauncher.swift` 600-602); Android uses `connectTimeout 30 s`, `readTimeout 120 s` per read (`.kt` 729-730). A hash mismatch rejects with `E_UPDATES_FETCH` and stages nothing (`.swift` 855-858, 884-891). A temp directory left by a killed fetch is deleted at the next selection (`.swift` 274-280).
- The first spike's own log of the failed run does not exist (`answers/evidence` has only two PNG files); only the text of Q6 describes it.

## Consequence for 5c
- The basic update path is stable on both simulators with the current flow (40 of 40). The first spike's failure stays unexplained; run `t4-faults.sh` before 5c's plan is final.
- 5b/5c test runners: start from a clean install, assert from the app log and the server log, never only from the screen.
