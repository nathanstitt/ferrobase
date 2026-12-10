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
