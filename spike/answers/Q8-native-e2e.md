# Q8: Which tool can run native e2e against a Ferrobase test server on an iOS simulator and an Android emulator?

## Answer
partly — Maestro does it on both platforms, with no Node and no special app binary, and passed 10 of 10 runs on each; Detox and Appium were not run, so this is a result for one tool and not a comparison.

## Evidence
- Every native check of this spike is a Maestro flow against One's release binary: `smoke.yaml`, `location-ios.yaml` / `location-android.yaml`, `styled.yaml`, `update-a.yaml`, `update-b.yaml`, `deep-link.yaml` (in `spike/e2e/maestro/`).
- `HBC=99 spike/scripts/check-native.sh ios` and `… android` → 25 steps passed on each.
- Stability (`spike/e2e/run-10.sh`, the smoke flow, 10 steps):
  - iOS simulator: 10 of 10 passed.
  - Android emulator: 10 of 10 passed.
- Parallel: 2 iOS simulators ran the smoke flow at the same time, each from its own `maestro --device <id>` process. Both passed. The smoke flow needs no server, so "one test server for each worker" (plan step 5) was not exercised.
- Server URL for a test: `deep-link.yaml` starts the app with `fixture:///?server=<url>`; the app reads it with `Linking.getInitialURL()` and shows it. Passed on both platforms. The scheme comes from `native.app.scheme` in `vite.config.ts`.
- What a flow can control: clear app state, grant permissions, set the device location, open a link, wait for text with a timeout, take a screenshot.

| | Maestro 2.6.1 | Detox | Appium |
|---|---|---|---|
| Run in this spike | yes | no | no |
| iOS simulator and Android emulator | yes, both | not run | not run |
| Needs Node | no (it needs a JVM) | yes (from the executor's memory, not checked) | yes (from the executor's memory, not checked) |
| Needs a special app binary | no; it used One's normal release binary | yes, its own test build (from memory, not checked) | not checked |
| Test language | YAML | JavaScript | JavaScript and others |
| Setup steps done | install the CLI; no change to the app | — | — |
| Time for one run of the smoke flow | iOS 14 s to 17 s; Android 20 s to 33 s, one run 65 s | — | — |
| Passes of 10 | iOS 10, Android 10 | — | — |
| Parallel | yes on iOS (2 simulators); Android not checked | — | — |
| How an agent reads a failure | One line for each step (`… COMPLETED` / `… FAILED`), and a folder with logs for each run | — | — |

## Measurements
See the table. The two parallel iOS runs took 35 s together, on a new simulator (first use).

## What did not work
- **Detox and Appium were not installed or run.** The session's time went to the gate questions. The table rows for them are from memory of their docs, not from a test.
- **iOS asks "Open in <app>?"** for a custom URL scheme; Android does not. The flow taps "Open" only when the dialog is visible. A dialog that stays open (I left two from a manual test) makes every later flow fail at its first step, with no clear message.
- **Permission values differ by platform** (`location: inuse` on iOS, `allow` on Android) and Maestro does not substitute variables there, so the location flow has one file for each platform.
- **Maestro did not keep a screenshot for a failed step** in the one failed update run (Q6). A flow must take its own screenshot before the last assertion.
- **A flow cannot write a file in the app or call the server.** Test set-up that the UI cannot do needs the test server's control endpoints, called by the script around the flow.
- **Maestro asserts that an element is visible, not what it looks like.** Style checks in this spike are screenshots read by a person or an agent.

## Not checked
- Detox and Appium, as said.
- Two Android emulators in parallel.
- A debug binary. Launch arguments (the deep link was used in their place).
- Real phones, and CI machines.
- Maestro's own cloud service was not used.

## Effect on the design
- Section 11 "Native e2e": Maestro is a working choice; write it as "Maestro, unless a later comparison finds a reason against it".
- "The app accepts a launch argument or deep link": use the deep link, with a URL scheme from the app configuration. Note the iOS dialog.
- Add: `ferrobase test native` must clear leftover system dialogs before a run, take a screenshot on each failure, and pass the platform to the flow (one flow file for each platform where values differ).
- The plan to compare three tools is not done; decide whether it is still necessary.

## Effort estimate for the real sub-project
Small for a Maestro runner around the test server. Not known for the other tools.
