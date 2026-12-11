# Part 5e: facts that the spikes proved

Each section has the form of the plan `docs/plans/2026-12-10-native-dev-5e.md`, part A. A fact task changes its section here and the row of the fact in section 5 of the spec (`docs/specs/2026-12-10-native-dev-5e-design.md`) in the same commit.

The stop gate: N1 and N2 stop the plan when they are false. N3, N4 and N6 have a fallback that removes a stage. N5 gives numbers, and stops only above 20 s for the first build, or above 4 GB for the whole process with the web engine and both native engines, for the app of 300 routes on the Mac (question 2 of spec 28).

## N1: a debug binary of the fixture loads a plain JavaScript bundle from ferrobase

State: Not proved (Task 3)
Evidence: none yet. The task records, for the iOS simulator and the Android emulator: the path and the query of the bundle request; if `Accept` has `multipart/mixed`; if the query has `bytecode=hermes`; the line of the dynamic import in the device log; the line that the Android watcher saw when the app ended; the `Origin` and `Host` of each request and upgrade; the query and the frames of `/message` and `/hot`; the fields of the JSON error that the native red screen shows.
Consequence: if false, STOP.

## N2: a Rolldown dev build of the native entry runs on Hermes after the lowering step

State: Not proved (Task 2; the device half in Task 3)
Evidence: none yet. The task also records if the build script can make the `hermes` VM for the host, the line that the run-time test of `import()` and `React.lazy` printed, and if the patch half of that test ran in Task 2 or in Task 5.
Consequence: if false, STOP.

## N3: a lowered patch that runs with eval keeps the state of a component on a device

State: Not proved (Task 5; it needs `applyJs` of 5d Task 28 in the base)
Evidence: none yet. The task also records which eval function the device has, and the signature of `applyJs` in `runtime.js`. "Refuted" is only "the patch ran and the state reset" or "eval refused"; a patch that did not run is a defect of the spike.
Consequence: if false, stage 2 is not built (Tasks 22 to 25).

## N4: the native preamble runs before React Native's renderer, with one copy of react-refresh

State: Not proved (Task 4; the device half in Task 5)
Evidence: none yet. The build half: the run order `inject`, `react-native`, `entry`. The device half: the log line `refresh-hook same=<true|false> renderers=<n>`; false is `same=false` or `renderers=0`.
Consequence: if false, stage 2 is not built (Tasks 22 to 25).

## N5: the time and the memory of the first native dev build of the app of 300 routes

State: Not proved (Task 6)
Evidence: none yet. A table: the time of the first build, the resident size, the bytes of the chunk, the time of the lowering step, the time and the bytes of one patch, the resident size of the whole process with three engines after the first builds and after 50 changes (the number of the 4 GB limit), and the time from the bundle request to the first screen of the fixture on each device.
Consequence: the numbers go to the owner. They decide if decision B6 stays, and if bytecode or lazy routes move in.

## N6: the source map of a native dev bundle and of a patch gives the right source line

State: Not proved (Task 7)
Evidence: none yet.
Consequence: if false, stage 3 is not built (Tasks 26 and 27): no map, `/symbolicate` answers 404.

## Other records

- The TLS crates: each name and version that Task 31 Step 1 added to the vendored registry (the pins are `rustls` 0.23.48, `tokio-rustls` 0.26.6, `ring` 0.17.14, `rustls-webpki` 0.103.17, `rustls-pki-types` 1.16.0, `time` 0.3.47, `rcgen` 0.14.12, `x509-parser` 0.18.1; the other crates come from the scratch lock file).
- The commit id of `web-dev-5d` at each merge (the section `## Base`, which Task 1 adds).
- Each test that is a guard with no red run (Tasks 8, 10, 17).
- uniwind: if its native runtime takes a second registration (Task 24).

## Base

- Task 1 (2026-12-10): merged `web-dev-5d` at `e90cf9a2` (it contains the 2c merge `a74dff4c` and `origin/main`) into `native-dev-5e` at `79f1ebc7`, with no conflict. The merge commit is `fc7d596c`.
- The 5d tasks 27 to 31 that the base has: Task 27 only (`947474e3`, the refresh transform, the dev footer and the preamble: `crates/ferrobase-build/src/dev/preamble.rs`, `pub(crate) mod preamble`). Tasks 28 to 31 are not in the base: `grep -n applyJs crates/ferrobase-build/src/dev/runtime.js` gives no line. So the patch half of the run-time test of Task 2 Step 5 moves to Task 5, and Task 5 moves to the start of part C unless a later merge brings 5d Task 28 before the end of Task 4.
