partly — 20 of 20 update runs pass on iOS and 20 of 20 on Android, each from a clean install; the first spike's failure did not happen again. In 10 deliberate fault cases on each platform the app never crashed, never ran a partial bundle, kept the old bundle when an update failed, and took a later good update. The cause of the first spike's failure is still not proved: four fault cases give the same picture, and that run left no log.

# Q3: The failed update run of the first spike

## Question
In the first spike one update run failed with no known cause (`spike/answers/Q6-update-url.md`). Does the update flow fail again over 20 runs from a clean install on each platform? If not, which conditions make an update fail, and what does the app do then?

## What was done
- `scripts/update-server.py`: a test update server (Python, a test tool). It serves `<platform>/<runtimeVersion>/manifest.json` and `assets/<hash>`, and writes one line per request (UTC time in ms, path, status, bytes, duration, `CUT` or `CLIENT-CLOSED`). It reads `_faults.json` at each request (delay, slow body, cut body, wrong `Content-Type`, changed bytes).
- `scripts/t4-update-runs.sh <ios|android> [runs]`: each run uninstalls the app, installs the release binary, starts the server with bundle B (label v2, made by `spike-build`, no Node), runs `e2e/maestro/update-a.yaml` (tap "Update": check, fetch, reload), then stops the app and starts it cold. A run passes only when Maestro passes, the server log has the manifest and B's bundle with status 200, B's start marker `[spike-upd] start label=v2` is in the app log after the reload AND after the cold start, and no crash line is in the log.
- `scripts/t4-faults.sh <ios|android> <case>...`: each case starts from a clean install. The embedded bundle is a `spike-build` bundle with label v1, so the old bundle also writes a start marker. The script taps "Update", waits for an end state, then starts the app cold. When the cold start runs v1, it removes the fault and tries again without clearing the app's data (`e2e/maestro/update-again.yaml`); a pass then needs v2.
- The fixture writes a start marker and a line for each update step (`fixture/lib/spike-updates.ts`, `fixture/app/_layout.tsx`, `fixture/app/index.tsx`).
- Binaries (not in git): iOS `reference/bin/Fixture-release.app` from Q0 as it was (it has the update URL patch). Android: the Q0 APK has `usesCleartextTraffic=false` and cannot reach an http test server, so it was built again with cleartext allowed: `reference/bin/fixture-release-t4.apk`. Both have One's stock selection code.

## Evidence: 20 runs
- `evidence/q3-runs-ios.txt`: `ios: passed 20/20` (24 s to 31 s for each run). `evidence/q3-runs-ios-requests.log`.
- `evidence/q3-runs-android.txt`: `android: passed 20/20` (20 s to 27 s). `evidence/q3-runs-android-requests.log`.
- `evidence/q3-ios-timing.txt`: from the manifest request to B's start marker took 0.06 s to 0.07 s in all 20 iOS runs.
- Each run makes 2 manifest requests (check, then fetch), then downloads the assets. iOS downloads only the bundle: `stage()` links the 4 image assets from the app bundle when their hash matches (`OneUpdatesLauncher.swift` 783-793 in One 2.24.0). Android downloads all 5 (comment in `OneUpdatesLauncher.kt` 897-899).

## Evidence: fault cases
`evidence/q3-faults-ios/summary.txt`, `evidence/q3-faults-android/summary.txt`; a request log and an app log for each case. "After" is the bundle of the cold start after the update attempt. "Later good update" is the retry with the fault removed.

| Case | Fault | iOS | Android |
|---|---|---|---|
| nowait | the first spike's flow WITHOUT the end-state wait (`update-a-nowait.yaml`) | success, Maestro exit 0, after = v2 | same |
| ok | none | success, after = v2 | same |
| slow | asset body at 150 KB/s | success (bundle in 31.6 s), after = v2 | success, after = v2 |
| manifest-delay-35 | manifest answered after 35 s | **fails**: `E_UPDATES_CHECK … could not be reached` (iOS request timeout 30 s, `.swift` 600-602), after = v1, later good update = v2 | success (Android read timeout is 120 s, `.kt` 729-730), after = v2 |
| ctype | manifest `text/html`, assets `text/plain` | success, after = v2 (the type is not read) | same |
| corrupt | first byte of each asset changed | **fails**: `E_UPDATES_FETCH … hash check`, after = v1, later = v2 | same |
| cut | connection closed after 100,000 bytes of each asset | **fails**: `E_UPDATES_CHECK Updates.fetch: … could not be reached`, after = v1, later = v2 | same |
| kill | app stopped 4 s into the bundle download (server log: `1830000` / `1860000` bytes, `CLIENT-CLOSED`) | after = v1; `one-updates/` holds only `state.json` (no `.tmp-` directory left); later = v2 | after = v1, later = v2 |
| swap-delete | 12 s into the download the served directory is replaced by bundle C | success, after = v2 | success, after = v2 |
| server-late | the server starts 20 s after the tap | **fails**: `E_UPDATES_CHECK Updates.check: … could not be reached`, after = v1, later = v2 | same |

- In all 20 cases: 0 crash lines, and the cold start ran v1 or the complete v2, never anything else. Each v2 had a full-length 200 for B's bundle in the server log.
- "swap-delete" did not test what it meant to. The server had already read B's bundle into memory, and B's image files have the same content hash in C, so they were still served after the swap. A manifest that changes during a download is therefore not proved.
- The "kill" case's note `no bundle request before the kill` is wrong. The server writes its log line when a request ends, and the line with `CLIENT-CLOSED` shows that the request did happen.

## Which case gives the first spike's picture
The first spike saw: after "Update", `build:v2` was not visible, and later runs passed. Four cases give exactly that picture on a clean install: **server-late** (the server is not yet listening at the first check), **manifest-delay-35** (iOS only: a server answer slower than 30 s), **cut** and **corrupt**. In each, the app stays on v1 and shows `error:…`, and the next attempt works. The first spike's `check-updates.sh` started its two servers in the background with their errors sent to `/dev/null` and did not wait for them to answer. So a server that was not ready (or did not start), or a slow first answer, fits the picture. This is not proved: that run left no log or screenshot. The cause is NOT a Maestro timing problem: the flow with no end-state wait passed on both platforms, because the update takes about 0.06 s on localhost.

## Found on the way (affects 5b)
- **The Android release build failed after the build directories were deleted.** `ld.lld: error: undefined symbol: sqlite3_step` in `libOne.so`. Q0 deleted the `build` directories but kept `fixture/android/.gradle`. Gradle took `:op-engineering_op-sqlite:prefabReleaseConfigurePackage` as UP-TO-DATE although its output was gone, so AGP gave One the header-only prefab of op-sqlite. After `--rerun` of that task, the link passed. Later builds with `.gradle` also deleted passed with no extra step (2 of 2). Rule: clean `android/.gradle` together with the `build` and `.cxx` directories.

## What was NOT checked
- The real cause of the first spike's failed run (no log exists).
- A manifest that changes during a download with assets that are really gone (see "swap-delete").
- 20 runs of each fault case (each was run once per platform).
- A real phone or a remote server (Task 8).

## Consequence for 5c
- The update path is robust against the failures that were tried: no crash, no partial bundle, the old bundle stays, and a later good update works.
- The iOS 30-second request timeout and the Android 120-second read timeout differ. A slow server fails on iOS only. 5c should keep the manifest answer fast (static, cached) and state these limits.
- A failed check looks the same as "no server" to JS (`E_UPDATES_CHECK`). 5c's client should log the error code and retry on the next start; it should not report "no update".
- Test runners: start the update server and wait until it answers before the app starts; assert from the app log and the server log, never only from the screen.
