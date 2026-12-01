partly: stopped early — a launcher patch of 37+/31- lines (iOS) and 37+/28- lines (Android) makes the app run the bundle its server names; on iOS, one scripted run passed every case of the plan (newer, roll back, older server, back with no download, same id, server down); the damaged-bundle case found a defect; Android was built but NOT run.

# Q4: "The connected server's bundle wins"

## Question
Can the app run the bundle that its server names (newer, older, from another server) and download nothing when it already has it? What patch, and what happens when the server is not reachable or a stored bundle is damaged?

## Every place in One.Updates 2.24.0 that compares `createdAt` or picks a winner
Line numbers are in One 2.24.0 as published (before any spike patch). iOS `ios/Nitro/OneUpdatesLauncher.swift`, Android `android/src/main/java/com/margelo/nitro/one/OneUpdatesLauncher.kt`.

| What | iOS | Android |
|---|---|---|
| `select()`: delete downloads of another runtimeVersion OR older than the embedded update | 298 | 407-408 |
| `select()`: winner = newest `createdAt`, id breaks ties; embedded is the start value | 307-331 (compare 326) | 420-444 (compare 437-438) |
| `select()`: skip the just-failed update, skip failed-and-never-proven | 313-314 | 424-425 |
| `select()`: a damaged entry (bundle hash or a missing asset) is marked failed | 320-324, `updateIsComplete` 237-247 | 432-436, `updateIsComplete` 353-360 |
| `runningCreatedAt` (embedded date when no download runs) | 249-256 | 362-369 |
| `reap()`: keep running, "spare" = newest older, "staged" = newest newer; delete the rest | 446-467 | 559-588 |
| `currentStagedJson()` / `getStaged`: newest newer than running | 546-563 | 667-689 |
| `check()`: runtimeVersion must be equal | 675 | 818 |
| `check()`: available only if `createdAt` > running AND not already staged | 690 | 827 |
| `fetch()`: same rule | 742-745 | 876 |

## The patch
`spike/patches/one-2.24.0-updates-server-wins.patch` (applies after `one-2.24.0-updates-runtime-url.patch`): iOS 37 lines added, 31 removed; Android 37 added, 28 removed.
- State file: two new fields, `selected` (the update the server named last) and `previous` (what ran before it).
- `check()`: available when the manifest id is not the running id (no date).
- `fetch()`: none when it is the running id; when the update is on disk and intact, only select it (no download, log `ferrobase: <id> is on disk, selected with no download`); else download as before and select it.
- `select()`: the winner is `selected` if it is a valid candidate, else the embedded bundle. Downloads older than the embedded one are no longer deleted.
- `reap()`: keep running, `selected`, `previous` (not the newest).
- The JS (`fixture/lib/spike-updates.ts`) asks the server at each start: check, fetch, reload.
- Upstream option that would replace the patch: a binary setting "selection = server" that does exactly the above, plus a way for `check()` to return the server's status and body (see Q5).

## The bundle id
- `spike-build bundle-id`: SHA-256 (first 10 bytes, hex) of the app's files outside `node_modules`, `ios`, `android`, `dist`, `e2e` and dot files, with relative `/` paths, plus platform, bytecode version, the Hermes compiler bytes and the tool version. `publish` writes it as the manifest `id` and `metadata.bundleId`.
- `scripts/t5-repro.sh`: two copies of the fixture in `/tmp/spike2-repro-1/fixture` and `/tmp/spike2-repro-two/deeper/app`, each with its own `pnpm install --offline --frozen-lockfile`.
  - First result (`evidence/q4-repro-before-fix.txt`): same id, same JS bundle, same assets, but the **bytecode differed** (21 bytes). Cause: `hermesc` writes the input file path into the bytecode (the path string is in the file; the last 20 bytes are a SHA-1 over the file). Fix in `spike-build`: run `hermesc` in the input's directory with a bare file name.
  - After the fix (`evidence/q4-repro.txt`): id, JS bundle, bytecode and assets equal on both platforms; no absolute app path in the JS bundle.
- **Same id on Linux: NOT CHECKED** (no Linux without Docker on this Mac). What could differ: the Hermes compiler built for Linux could emit other bytes for the same input; path separators (the id code uses `/`); file order (sorted); line endings of checked-out files (CRLF on a Windows checkout); the tool version string does not cover a code change of the tool (use the tool's build hash).

## Evidence (iOS, one run of `scripts/t5-server-wins.sh ios 1`)
Binary `reference/bin/Fixture-release-t5.app` (both patches; runtimeVersion = fingerprint `0351b02325de91f4a17a`). Ids: A=`b323c74f53316cc7d544` (createdAt now), B=`f3c444e3e47a7e8b856c` (now + 1 h), C=`dc32958cbcad66bebd06` (2020-01-01, older than A and than the embedded bundle). Logs in `evidence/q4-ios-run1/`.

| Step | App log (bundle labels at the starts) | Server log | Result |
|---|---|---|---|
| 1 server 1 has A | `v1 A` | A's bundle 200 | ok |
| 2 server 1 publishes B (newer) | `A B` | B's bundle 200 | ok |
| 3 server 1 rolls back to A (older) | `B A` | no asset request | ok |
| 4 app pointed at server 2 with C (older) | `A C` | C's bundle 200 on server 2 | ok |
| 5 back to server 1 (A) | `C A` | manifest requests only, no asset | ok |
| 6 start again, server names A | `A`, `check none` | no asset | ok |
| 7 server 1 stopped, start | `A` + `error` line, no crash | — | ok: the last bundle runs |
| 8 A's `main.jsbundle` overwritten, start | `v1` only | 3 manifest requests, no asset | **FAIL** (see below) |

**Damaged stored bundle:** `select()` finds the hash mismatch, marks A failed, and starts the embedded bundle (v1): no crash. But the new download of A fails at once: `E_UPDATES_FETCH ... a downloaded file failed its hash check`, with no asset request. Cause (from the code, consistent with the log): `stage()` builds its content-addressed sources from every state entry, also failed ones, and checks only that the file exists, not its hash (`.swift` 775-789); it links the damaged file and then fails the final hash check. So a damaged update can never be fetched again until it is deleted. Same code shape on Android (`.kt` 907-919): not run. Fix: skip failed entries as sources, or check the hash before linking.

## What was NOT checked (time stopped)
- Android: the binary `reference/bin/fixture-release-t5.apk` is built and verified (cleartext on, embedded runtimeVersion = fingerprint) but `t5-server-wins.sh android` was not run.
- More than one run on iOS (the plan's 20-run extension).
- A server that names the embedded (store) bundle: its id is a random UUID from One's bundle phase, not a bundle id, so the server cannot name it. The embedded manifest needs the bundle id.
- Same id on Linux (above).

## Consequence for 5c
- The rule "the server's bundle wins" is a small, local change of the two launchers (about 35 lines each). Ferrobase carries it as a patch until One has an option.
- The bundle id must be computed from inputs that are free of absolute paths; the Hermes step must not see the build directory.
- Fix or work around One's re-fetch of a damaged update before 5c relies on it.
- Startup with no server works: the last selected bundle runs.
