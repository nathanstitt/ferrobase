# Part 5e: facts that the spikes proved

Each section has the form of the plan `docs/plans/2026-12-10-native-dev-5e.md`, part A. A fact task changes its section here and the row of the fact in section 5 of the spec (`docs/specs/2026-12-10-native-dev-5e-design.md`) in the same commit.

The stop gate: N1 and N2 stop the plan when they are false. N3, N4 and N6 have a fallback that removes a stage. N5 gives numbers, and stops only above 20 s or 4 GB for the app of 300 routes on the Mac (question 2 of spec 28).

## N1: a debug binary of the fixture loads a plain JavaScript bundle from ferrobase

State: Not proved (Task 3)
Evidence: none yet. The task records, for the iOS simulator and the Android emulator: the path and the query of the bundle request; if `Accept` has `multipart/mixed`; if the query has `bytecode=hermes`; the `Origin` and `Host` of each request and upgrade; the query and the frames of `/message` and `/hot`; the fields of the JSON error that the native red screen shows.
Consequence: if false, STOP.

## N2: a Rolldown dev build of the native entry runs on Hermes after the lowering step

State: Not proved (Task 2; the device half in Task 3)
Evidence: none yet. The task also records if the build script can make the `hermes` VM for the host.
Consequence: if false, STOP.

## N3: a lowered patch that runs with eval keeps the state of a component on a device

State: Not proved (Task 5; it needs `applyJs` of 5d Task 28 in the base)
Evidence: none yet. The task also records which eval function the device has.
Consequence: if false, stage 2 is not built (Tasks 22 to 25).

## N4: the native preamble runs before React Native's renderer, with one copy of react-refresh

State: Not proved (Task 4; the device half in Task 5)
Evidence: none yet.
Consequence: if false, stage 2 is not built (Tasks 22 to 25).

## N5: the time and the memory of the first native dev build of the app of 300 routes

State: Not proved (Task 6)
Evidence: none yet. A table: the time of the first build, the resident size, the bytes of the chunk, the time of the lowering step, the time and the bytes of one patch, the resident size of three engines after 50 changes, and the time from the bundle request to the first screen of the fixture on each device.
Consequence: the numbers go to the owner. They decide if decision B6 stays, and if bytecode or lazy routes move in.

## N6: the source map of a native dev bundle and of a patch gives the right source line

State: Not proved (Task 7)
Evidence: none yet.
Consequence: if false, stage 3 is not built (Tasks 26 and 27): no map, `/symbolicate` answers 404.

## Other records

- `rcgen`: the pinned version (Task 31).
- uniwind: if its native runtime takes a second registration (Task 24).
