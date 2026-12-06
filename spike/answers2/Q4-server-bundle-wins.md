yes — with a patch of the two One.Updates launchers (iOS +39/-32 lines, Android +39/-29), the app runs the bundle whose id its server names: newer, older (roll back), from another server with an older `createdAt`, and with no download when the bundle is on disk. 3 of 3 scripted runs pass on iOS and 3 of 3 on Android, every case asserted from the app log and the server log. The same bundle id on Linux is NOT checked.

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
| `stage()`: files already on disk are reused by hash; only existence is checked | 768-782, reuse 832 | 899-911, reuse 921 |

## The patch
`spike/patches/one-2.24.0-updates-server-wins.patch` (applies after `one-2.24.0-updates-runtime-url.patch`). iOS +39/-32, Android +39/-29.
- State file: two new fields, `selected` (the update the server named last) and `previous` (what ran before it).
- `check()`: available when the manifest id is not the running id (no date).
- `fetch()`: none when it is the running id; when the update is on disk and intact, only select it (no download; log `ferrobase: <id> is on disk, selected with no download`); else download as before and select it.
- `select()`: the winner is `selected` if it is a valid candidate, else the embedded bundle. Downloads older than the embedded one are no longer deleted.
- `reap()`: keep running, `selected`, `previous` (not the newest).
- `stage()` (a defect fix, +2/-1 on each platform): a file on disk is reused only when its bytes still have the hash; else it is downloaded.
- The JS (`fixture/lib/spike-updates.ts`) asks the server at each start: check, fetch, reload.
- Upstream option that would replace the patch: a binary setting "selection = server" with the behaviour above, the hash check in `stage()` (a plain bug fix), and a way for `check()` to return the server's status and body (Q5).

## The bundle id
- `spike-build bundle-id`: SHA-256 (first 10 bytes, hex) of the app's files outside `node_modules`, `ios`, `android`, `dist`, `e2e` and dot files, with relative `/` paths, plus platform, bytecode version, the Hermes compiler bytes and the tool version. `publish` writes it as the manifest `id` and `metadata.bundleId`.
- `scripts/t5-repro.sh`: two copies of the fixture in `/tmp/spike2-repro-1/fixture` and `/tmp/spike2-repro-two/deeper/app`, each with its own `pnpm install --offline --frozen-lockfile`.
  - First result (`evidence/q4-repro-before-fix.txt`): same id, same JS bundle, same assets, but the **bytecode differed** (21 bytes). Cause: `hermesc` writes the input file path into the bytecode (the path string is in the file; the last 20 bytes are a SHA-1 over the file). Fix in `spike-build`: run `hermesc` in the input's directory with a bare file name.
  - After the fix (`evidence/q4-repro.txt`): id, JS bundle, bytecode and assets equal on both platforms; no absolute app path in the JS bundle.
  - The ids of A, B and C were the same in two publishes 20 minutes apart (with different `createdAt` and a different runtimeVersion): `evidence/q4-ios-run1/ids.txt` and `evidence/q4-ios-fixed/ids.txt`.
- **Same id on Linux: NOT CHECKED** (no Linux without Docker on this Mac). What could differ: the Hermes compiler built for Linux could emit other bytes for the same input; path separators (the id code uses `/`); file order (sorted); line endings (CRLF on a Windows checkout); the tool version string does not cover a code change of the tool (use the tool's build hash).

## Evidence
`scripts/t5-server-wins.sh <platform> <runs>`: each run starts from a clean install. A = createdAt now, B = now + 1 h (newer), C = 2020-01-01 (older than A and than the embedded bundle). Server 1 (port 4180) serves A or B, server 2 (4181) serves C.

| Step | App log (bundle labels at the starts) | Server log | iOS 3 runs | Android 3 runs |
|---|---|---|---|---|
| 1 server 1 has A | `v1 A` | A's bundle 200 | ok | ok |
| 2 server 1 publishes B (newer) | `A B` | B's bundle 200 | ok | ok |
| 3 server 1 rolls back to A (older) | `B A` | no asset request | ok | ok |
| 4 app pointed at server 2 with C (older) | `A C` | C's bundle 200 on server 2 | ok | ok |
| 5 back to server 1 (A) | `C A`, `ferrobase: <A> is on disk, selected with no download` | manifest requests only | ok | ok |
| 6 start again, server names A | `A`, `check none`, no fetch, no reload | no asset | ok | ok |
| 7 server 1 stopped, start | `A` + `error` line, no crash | — | ok | ok |
| 8 A's `main.jsbundle` overwritten, start | `v1 A` (embedded, then A downloaded again) | A's bundle 200 | ok | ok |

- With the fix: `evidence/q4-ios-fixed/` and `evidence/q4-android-fixed/` (`ios: 3/3 runs pass`, `android: 3/3 runs pass`). Binaries `reference/bin/Fixture-release-t5b.app` and `fixture-release-t5b.apk` (not in git), runtimeVersion = fingerprint `5e9a21c0075632d98638`.
- Before the fix (binaries without the `stage()` change): iOS 1 run (`evidence/q4-ios-run1/`), Android 3 runs (`evidence/q4-android-old-binary/`). Steps 1 to 7 behaved as in the table on both. (The Android script then counted each log line twice, because logcat writes `console.error` under two tags; that made steps 6 and 7 read "FAIL" with labels `A A`. The script now drops the second tag.) Step 8 failed on both platforms, 4 of 4 runs:

**The damaged-file defect (in One's stock code).** After A's bundle file is overwritten, `select()` finds the hash mismatch, marks A failed and starts the embedded bundle: correct, no crash. But the new download of A fails at once with `E_UPDATES_FETCH Updates.fetch: a downloaded file failed its hash check` and no asset request (server log: 3 manifest requests only). Cause: `stage()` takes every file of every stored update as a source for its hash after checking only that the file exists (iOS 768-782, Android 899-911), so it links the damaged file and then fails the final hash check. A damaged update could never be fetched again. The fix hashes a source before reusing it. With the fix, step 8 downloads the bundle again (Android: the bundle only; the 4 intact image files are reused) and runs A.

## What was NOT checked
- The same bundle id on Linux (above).
- A server that names the embedded (store) bundle: its id is a random UUID from One's bundle phase, not a bundle id, so a server cannot name it. The embedded manifest would need the bundle id.
- 20 runs of the full flow (3 per platform were run; each run has 8 steps).
- A crash of a server-named bundle before the first render (One's rollback with `skipOnce`); in the patched `select()` it falls back to the embedded bundle (from the code, not run).

## Consequence for 5c
- "The server's bundle wins" is a small change of the two launchers (about 35 lines each). Ferrobase carries it as a patch until One has an option; send the `stage()` hash check upstream as a bug fix.
- The bundle id comes from the build inputs and must not depend on the build directory: the Hermes step must not see absolute paths.
- At start with no server, the last selected bundle runs.
- The rebuild of the iOS binary failed once because the iOS `build` directory, which also holds the codegen output of `pod install` (`build/generated`), was deleted. Delete only `build/dd` (derived data), or run `pod install` again.
