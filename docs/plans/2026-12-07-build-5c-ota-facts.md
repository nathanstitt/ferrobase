# Part 5c: the facts of the spikes

The written answer of each spike task of `docs/plans/2026-12-07-build-5c-ota.md` (Tasks 3 to 8). Each row gives the
fact, `true` or `false`, the evidence (file, command, output line), the date, and who ran the device command.

## The device run (Tasks 3 to 6)

Command (one run for both platforms), run on 2026-12-09 by the implementer agent of Tasks 3 to 6 with the owner's
permission; iOS simulator "iPhone 17 Pro Max" (iOS 26.5), Android emulator AVD `Medium_Phone`:

```
JAVA_HOME=/Library/Java/JavaVirtualMachines/zulu-17.jdk/Contents/Home ANDROID_HOME=$HOME/Library/Android/sdk \
  CARGO_HOME=$HOME/code/vendor/cargo e2e-native/ota-spike.sh ios android
```

The binaries have the launcher patch of Task 1 with fix round 2 (`crates/ferrobase/src/ota/one-ota-patch.lock`:
Swift `019b6f79…`, Kotlin `c2658ddb…`). Results: `e2e-native/out/ota-spike-<platform>/` (`result.txt`, the windows
in `steps/`, `server.log`, `aux.log`). The last run (run 4, 22:31 to 23:07) ended with:

```
ios: ota-spike 56 checks ok, 0 failed
android: ota-spike 56 checks ok, 0 failed
```

Earlier runs of the same day, and what they changed:

| Run | Result | Cause and fix |
|---|---|---|
| 1 | setup failed on both | The debug `ferrobase` had no Hermes compiler (environment: `tools/build-hermesc.sh`, then a build). Android: the harness checked the debug keystore before `build-binaries.sh` writes it (fixed: `prepare_binary` checks it) |
| 2 | iOS N1 FAIL, N3 throws FAIL, the run hung in N3 killed (stopped by hand) | N1: `log show` writes a backslash as `\134` (fixed: `assert-log.py oslog-decode`). N3 killed: the reader waited for the column header of `log stream`, which comes only with the first event (fixed: it waits for `Filtering the log data`). **N3 throws: the app process ended with SIGSEGV 10 ms after the launcher's rollback** (see N3) |
| 3 | iOS 55 ok, 1 failed; Android 54 ok, 2 failed | long refusal on both: the device logs cut a line near 1 KB (os_log) and 4 KB (logcat) (fixed: the fixture writes a long message in parts). Android smoke: bash's job notice of the stopped log reader was the last line of the smoke log (fixed: the reader's end is waited for) |
| 4 | 56 ok, 0 failed on each platform | |

## N1: the refusal carrier — true (iOS and Android)

| | |
|---|---|
| Fact | A rejection `E_UPDATES_REFUSED: <JSON>` reaches JavaScript with the code and the whole JSON text |
| Host | Task 1 Step 5: the vectors `refusal` (11) of `crates/ferrobase-build/tests/fixture-ota/ota-vectors.json`; `tools/ota-patch-check.sh` → `swift: 342 checks of 148 vectors ok`, `kotlin: 342 checks of 148 vectors ok`. `refusalMessage` of both files gives the message that JavaScript must get |
| Device | Step `N1` (5 checks): `ios: N1 ok`, `android: N1 ok`. The app line (iOS): `[fixture-ota] error code=E_UPDATES_REFUSED message={"status":426,"body":"{\"error\": \"update-app\", \"bytecodeVersion\": \"99\", …}"}`; `refusal-json: status 426, body.error = "update-app"`; no `fetch` line; the server log has one `GET /hbc-99/ios/d96d929fe17c09bbca08/manifest.json 426` and no request below `/assets/` |
| Date, who | 2026-12-09, the implementer agent (owner's permission) |

## N2: the server names the bundle in the binary — true (iOS and Android)

| | |
|---|---|
| Fact | A server can name the bundle in the binary; the launcher then selects it with no download |
| Host | `python3 -I tools/ota-update-id.py <copy>` on two copies of one build output (`e2e-native/out/<platform>`): iOS `3ea717d4ce8d0ea8906162a82602dea8` twice, Android `fbc18d6b6120a5e7719a6f23db757bf5` twice (the embedded id is a function of the files) |
| Device | Step `N2` (5 checks; first window: the app runs A): `ios: N2 ok`, `android: N2 ok`. After E is published and the app starts: the start lines are `label=A`, then `label=undefined`; the last start line is `updateId=<id of E> embedded=true` (iOS `3ea717d4…`, Android `fbc18d6b…`); `fetch fetched id=<id of E>`; the server log of the window has three `manifest.json 200` (check, fetch, and the check of E) and no request below `/assets/`. Android too downloads nothing (the "files once" fallback of section 5 is not needed) |
| Date, who | 2026-12-09, the implementer agent (owner's permission) |

## N3: the fallback to `previous` and the refused list — true on Android; iOS: true, with one open crash

| | |
|---|---|
| Fact | Section 10, changes 7 and 8, for a JavaScript error before the root layout, a native crash, and a kill before the proof |
| Host | Task 1 Step 5: the vectors `prune` (8) and `selection` (13) on both platforms (`tools/ota-patch-check.sh`) |
| A throw before the root layout (`N3 throws`, then `N3 again`) | Runs 3 and 4: `ios: N3 throws ok`, `android: N3 throws ok`: the start lines `label=A`, `label=T`, `label=A` in one process (3 start lines); `error code=E_UPDATES_BAD_UPDATE` with `{"id":"<id of T>"`; one `200` for T's launch file; the process runs at the end. `N3 again ok` on both: no start of T, `E_UPDATES_BAD_UPDATE` again, no request below `/assets/` |
| **Open defect (iOS, run 2 of 3)** | The launcher logged `[OneUpdates] update 5c7c4a4c… failed before first render, rolling back: Unhandled JS Exception: Error: fixture: throw before the root layout`, and 10 ms later `launchd_sim: [UIKitApplication:org.ferrobase.e2e.fixture …] exited due to SIGSEGV \| sent by exc handler[12357], ran for 780ms`. No crash report was written. The state was saved before the crash: in `N3 again` of the same run the next cold start ran A, refused T (`E_UPDATES_BAD_UPDATE`) and downloaded nothing. So the fallback and the refused list held, but the in-session reload of One's `rollBack` (`RCTTriggerReloadCommandListeners` from the fatal handler) crashed the process one time in three. Not root-caused: the crash is in React Native's reload after a fatal JS error (bridgeless), not in a line of the patch. It needs a backtrace (a run under lldb) before Task 17 trusts the in-session rollback on iOS |
| A kill before the proof (`N3 killed`) | `ios: N3 killed ok`, `android: N3 killed ok` (runs 3 and 4): one `[fixture] hang` line (the runner ended the app on that line of a live reader of the device log); after the next start the last start line is `label=A` and the app has `E_UPDATES_BAD_UPDATE` `{"id":"<id of H>","reason":"the app stopped before the …`; one `200` for H's launch file; the process runs |
| A native crash | Not run; same code path as the kill (plan Decision 9: `launching` set, the process gone). Run 2 above is in fact such a crash (SIGSEGV before the proof), and the next start fell back and refused the update |
| Date, who | 2026-12-09, the implementer agent (owner's permission) |
