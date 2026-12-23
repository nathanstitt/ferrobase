# Build Pipeline 5e: Native Dev Mode Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** `ferrobase dev --native ios|android` serves an app to a stock React Native debug binary: the binary loads its bundle from the dev server, and a file change shows on the device with no manual step (stage 1: full reload, LogBox errors, the console in the terminal; stage 2: Fast Refresh; stage 3: `/symbolicate`; stage 4: the LAN listener; stage 5: dev TLS).

**Architecture:** `crates/ferrobase-build` gets a native dev build (`native/dev.rs`, `DevNative`): the native plugin of part 5b in a dev mode, run by one `rolldown_dev::DevEngine` for each platform, with the chunk in memory and the lowering step at a bundle request. The dev session of part 5d (`crates/ferrobase/src/dev/session.rs`) gets one native engine for each `--native` platform beside the web engine: the same loop, change source, classes, events and backend procedure. New router paths answer the stock React Native requests (`/status`, `*.bundle`, `/assets`, `/message`, `/hot`, `/symbolicate`). A native shell in the bundle (two plain JavaScript parts) connects the runtime of 5d to the 5d dev socket through React Native's `WebSocket`, `DevSettings` and LogBox. The guard of 5d takes its lists from the listener; a LAN listener adds a peer list, and a session secret in the bundle protects the dev socket and the patches.

**Tech Stack:** Rust 1.100.1, `rolldown` =1.3.2, `rolldown_dev` =1.3.2 (feature `testing`), Oxc 0.158.0, the SWC crates of part 5b, `rquickjs` =0.15.0, axum 0.8, tokio 1, `rustls` =0.23.48 (provider `ring`), `tokio-rustls` =0.26.6, `rcgen` =0.14.12, `rustls-webpki` =0.103.17, `x509-parser` =0.18.1 (no lock file of the base has a TLS crate: Task 31 Step 1 puts each of them into the vendored registry before `cargo add`), One 2.24.0, React 19.3.0, React Native 0.88.0, `react-refresh` 0.14.2 (from the app), Hermes `hermes-v260318099.0.4`, Maestro, Xcode, the Android SDK, pnpm 12, Node 26 (a test tool only).

**Spec:** `docs/specs/2026-12-10-native-dev-5e-design.md` (binding; "spec N" below is its section N). The owner decisions: `.superpowers/sdd/5e-decisions/decisions.md`. Facts file of this plan: `docs/plans/2026-12-10-native-dev-5e-facts.md`. The 5d spec and plan: `docs/specs/2026-12-07-build-5d-web-dev-design.md` and `docs/plans/2026-12-07-build-5d-web-dev.md` (in the tree after Task 1; "5d spec N", "5d Task N").

## Owner questions that this plan assumes

Spec 28 has six questions with a recommendation each. The plan uses each recommendation. If the owner decides otherwise, these tasks change.

| # | Assumed | Tasks that change |
|---|---|---|
| 1 | `--lan` is refused with `--insecure-dev-auth`, so no LAN listener starts in the command before part 1c | Task 28 (the refusal and its test), Task 35 |
| 2 | N5 stops only above 20 s for the first build, or above 4 GB for the whole process (the web engine and both native engines), for the app of 300 routes on the Mac | Task 6 |
| 3 | The rule "a native sign-in over HTTP from loopback or `--device`" is built in `dev` only, after 1c | Task 35 |
| 4 | The checklist on real phones is after stage 4 and part 1c | Task 34, Task 35 |
| 5 | One device lock for the machine, in `~/Library/Caches/ferrobase/` | Task 1 |
| 6 | Device proof on macOS only | Tasks 19, 33 (no Linux device run) |

## Global Constraints

- Work in the worktree `/Users/nas/code/ferrobase-5e`, branch `native-dev-5e`. Use absolute paths in each command: the working directory of the shell resets to another project. READ other worktrees (`/Users/nas/code/ferrobase-5d`, `-5c`, `-1c`); never write in them, in `/Users/nas/code/ferrobase`, or in `/Users/nas/code/tinycld`. Ignore the `CLAUDE.md` of TinyCld.
- **Part 5e builds on the branch `web-dev-5d` until part 5d is merged.** Precondition of Task 1: `web-dev-5d` contains the 2c merge of `main` (`a74dff4c`). The 5d lane merges `origin/main` into `web-dev-5d` before this lane starts; this lane does not do that merge. Task 1 then merges `web-dev-5d`. At the start of each part (B to F) the lane merges the new head of `web-dev-5d` (`git merge web-dev-5d`, no rebase) and writes the merged commit id into the section `## Base` of the facts file. After part 5d is merged into `main`: `git fetch origin && git merge origin/main`, and `web-dev-5d` is not used again. No pull request of part 5e opens before part 5d is merged. An agent does not push.
- **A merge conflict with part 5d.** Both lanes change these files: `crates/ferrobase-build/src/dev.rs`, `crates/ferrobase-build/src/dev/runtime.js`, `crates/ferrobase-build/src/native/prelude.js`, `crates/ferrobase/src/dev/session.rs`, `clients.rs`, `site.rs`, `frames.rs`, `events.rs`, `guard.rs`, `mod.rs`, `crates/ferrobase/src/main.rs`, `crates/ferrobase/src/test_hooks.rs`, `tools/dev-client/types.d.ts`, `README.md`, `.github/workflows/ci.yml`, `Cargo.toml`, `Cargo.lock`. The rule for each conflict hunk:
  1. The hunk is inside a function, a match arm, a field, a test or a document section that part 5e added: the 5e lane resolves it and keeps both sides.
  2. The hunk is in one of the 5d lines that this plan changes by design (the call of `guard::check` and the serve call, Task 14; the parameters of `Clients::upgrade`, Task 14; `DevSite::{set_engine, add_patch, respond}`, Task 14; `Clients::set_state` and the build check of `hello`, Task 15; the two value lines of `prelude.js`, Task 2): the 5e lane resolves it, with the new logic of 5d and the parameters of 5e.
  3. `Cargo.lock`: take the side of 5d, then `$CARGO build $M --offline -p ferrobase` writes the entries of 5e again.
  4. Each other hunk (a line of 5d's logic that this plan does not change, or a file that is not in the list): `git merge --abort`, then **STOP** and report the file and the hunk. The 5d lane resolves it.
  After a merge that the lane resolved, the lane runs the tests of both parts for each file that had a hunk (`dev_session`, `dev_socket`, `dev_backend`, `dev_command`, `dev_engine`, `dev_runtime` of 5d, and the tests of 5e that exist), before the first task of the part.
- **Full suites run on the Mac, because this lane needs devices.** No `buri-run`. The commands:
  - `CARGO="env CARGO_HOME=$HOME/code/vendor/cargo CARGO_INCREMENTAL=0 CARGO_PROFILE_DEV_DEBUG=line-tables-only CARGO_PROFILE_TEST_DEBUG=line-tables-only cargo"` and `M="--manifest-path /Users/nas/code/ferrobase-5e/Cargo.toml"`. Do not set `RUSTFLAGS`.
  - During a task, run only the tests that the task names. The full suites (`$CARGO test $M -p ferrobase-build`, `-p ferrobase`, `-p ferrobase-sync`) run one time at the end of each part.
  - Linux and Windows proofs come from CI, after the pull request opens.
- **Clean-up after every build unit** (a task, a fix round, a review). Delete `/Users/nas/code/ferrobase-5e/target/*/incremental` and each scratch `CARGO_TARGET_DIR`. When `target` is over 30 GB, delete `target/debug`. When the volume has less than 40 GB free, stop and report. After a binary build of the fixture, delete `e2e-native/fixture/ios/build/dd` and `e2e-native/fixture/android/app/build` when the binary is in `e2e-native/bin/`. Stop each simulator and emulator that the task started.
- **Device runs go one at a time, behind the lock.** Each command that uses a simulator, an emulator or a binary build goes through a script that calls `device_lock` (Task 1). A run that gets the exit code 75 did not run: report it and do not start it again in a loop. No agent starts a device command outside those scripts. Each of those scripts uses the `CARGO_HOME` of its caller and stops with a setup failure when the variable is not set: run each as `env CARGO_HOME=$HOME/code/vendor/cargo <script> …`.
- **A device runner cannot wait for ever.** Each blocking read of a runner (the read of an event line, of the `served` line, of a mark line of the device log) ends on its line, and also on each of these: the stream of the server ends (the server exited); a `failed` event comes while the read waits for a good build; the process of the app ends (an exit or a crash). The runner watches the process and not the time: after each start of the app it reads the pid of the app and starts the watcher of `e2e-native/lib/wait.sh` (Task 3), which blocks on the end of that process (a kernel event of the host for a simulator app; an `adb` event line for an Android app) and then writes one line into the stream that the reads use. A read that ends for one of these reasons fails the run: the runner records the failure with the line, stops the server and the device that it started, and exits non-zero, which releases the lock. When the runner itself stops or starts the app again, it stops the watcher first. No runner uses a deadline, a sleep or a poll for this.
- **No unattended test changes the keychain or the trust settings of the user.** No task and no script runs `security add-trusted-cert`, `security remove-trusted-cert` or a command that opens a system dialog. A certificate chain is verified in a unit test with rustls and webpki, with the CA as the only root. The simulator gets a root certificate with `xcrun simctl keychain <udid> add-root-cert`, which opens no prompt. The Android emulator gets a user CA through `adb`, only on the emulator that the run started. The host install (`ferrobase dev trust` on macOS) is a line of the owner's checklist (Task 34).
- **Tests wait on events and hooks, never on time.** No sleep. No poll with a deadline. No assertion on an upper bound of elapsed time. The seams: the change source (`ChannelSource`), the event stream (the JSON lines of spec 6), the frames of the dev socket, the hooks of the feature `test-support`, the server's lines in a device run. A device flow makes its wait on an event line of the server before it changes a file. Maestro's own wait for an element is the tool's; a runner adds no sleep and no deadline of its own. A test of a hang uses `HANG_GUARD` of `ferrobase_sync::test_support`, which is a failure, not a wait.
- A check that passes because a step did not run is a failed check. Each test of a hot update also asserts that the app did not reload (a value that the test put on `globalThis` is still there; in a device flow, the start line of the app is in the log one time). Each test of a build asserts a text or a count that only the build gives.
- Numbers (time, resident size, bundle size) are printed by `#[ignore]` measurement tests. No test asserts a number of this kind.
- Tests are written first. Each task records the failure that the test gave before the code.
- A failing check is fixed at its root cause. Never get a pass by a second run, a skip, a longer time-out, a retry or a serial run. Do not ask if a failure is older than the task.
- No `unwrap()` and no `expect()` on a production path (tests can use them). A poisoned lock is taken with `unwrap_or_else(PoisonError::into_inner)`. No `unsafe` in product code (`unsafe_code = "forbid"` stays). No `any` in TypeScript or in a JSDoc type.
- Workspace lints stay: `missing_docs`, pedantic clippy. Each public item has a doc comment. Library crates return `thiserror` enums; `anyhow` only in `crates/ferrobase`.
- No backward compatibility: nothing is live. Replace a format outright.
- pnpm or npm only. Never Bun. No Docker. No Node, Bun or Deno in the build path or at run time of `ferrobase dev`: the shell files are plain JavaScript in the binary.
- Pin each new crate with `=` in `[workspace.dependencies]`.
- `ferrobase dev` starts no program and writes nothing into the app directory. Only `dev device` and `dev trust` start a program, with an argument list and no shell.
- The session secret is in no event, no log line, no frame from the server, no map and no error answer. An error names a file relative to the app; no event, frame or log line holds an absolute path.
- Each new `BuildError` variant gets a code in `BuildError::code` and a row in the README table.
- Documents, comments and messages use ASD-STE100 Simplified Technical English.
- A commit message and each tracked text name no AI tool and have no attribution line. One commit for each task, with the prefix of the repository (`Dev:`, `Build:`, `Sync:`, `Client:`, `E2E:`, `Docs:`, `CI:`).
- An implementer dispatches no subagent.
- The last commands of each task: the tests that the task names; `$CARGO fmt $M --all --check`; `env CARGO_BUILD_WARNINGS=deny $CARGO clippy $M --workspace --all-targets`. A task that changes a `.js` file of the dev client also runs `sh -c 'cd /Users/nas/code/ferrobase-5e/e2e && pnpm exec tsc --noEmit -p ../tools/dev-client'`. Each must pass.
- **Small PRs.** The line "PR group" after a task says that the branch can go to a pull request there (after part 5d is merged). Before Task 18, `--native` is absent. Task 18 adds it with a help text that starts with "Experimental:". Task 21 removes the word.

## Review Focus

Each line names an input or a failure that can hurt a user and that the proof list of spec 22 does not exercise as written. The task in brackets owns the code and has the test.

1. **A phone that asks for the bundle at a bad moment.** A request during the first build, during a rebuild, after a failed build, two requests at one time, and a request that the phone drops before the answer: each must get one whole bundle of one build or one error, and a dropped request must not stop the loop. [Task 15 `a_bundle_request_during_a_task_gets_the_build_of_that_task`, `two_bundle_requests_get_one_lowering`, `a_dropped_bundle_request_does_not_stop_the_loop`; Task 13 `a_multipart_answer_that_the_client_drops_ends_its_stream`]
2. **An error, then its fix, on a phone that has no JavaScript.** The first build fails, the red screen shows, the developer fixes the file: the app must load with no manual reload. Then the same with a second failure. [Task 16 `a_failed_first_build_then_the_fix_reloads_by_message`, `a_second_failure_after_the_fix_shows_in_logbox`]
3. **A phone that was asleep.** Its dev socket is lost for many builds, or the dev server started again (a new session and a new secret): it must end in exactly one reload, never in an app with mixed code, and never in a loop of reloads. [Task 11 `a_close_with_4003_reloads_one_time`, `a_reconnect_keeps_the_client_id`, `a_reload_frame_is_applied_one_time_for_one_build`; Task 16 `a_native_hello_with_the_secret_of_an_earlier_session_is_closed_with_4003`]
4. **Text from a phone.** A `console.log` with 1 MiB of text, with an escape sequence, with a lone surrogate, in a loop of 10,000 calls: the terminal gets short, safe lines, the socket stays open, and the server's memory stays bounded. [Task 11 `a_long_message_is_cut_and_the_queue_drops_the_oldest`; Task 12 `control_characters_are_escaped`, `a_log_frame_over_the_limit_is_refused`; Task 15 `a_log_frame_over_the_limit_closes_the_socket`]
5. **Two devices of one platform, and a device of each platform, at one time.** Each gets its own client id and its own patches; a change gives one `built` for each engine; a reload of one does not reload the other. [Task 15 `two_clients_of_one_platform_have_their_own_ids_and_seq`, `a_change_gives_one_built_for_each_engine`]

## File structure

| File | Responsibility |
|---|---|
| `crates/ferrobase-build/src/native/dev.rs` | `DevNative`: the native engine, one task, the bundle with the lowering step, the head line |
| `crates/ferrobase-build/src/native/dev_shell_head.js`, `dev_shell.js` | The native shell: phase 1 (in the prelude) and phase 2 (a virtual module) |
| `crates/ferrobase-build/src/native/dev_stubs.rs` | The stub of `HMRClient`, the native preamble (stage 2), the virtual ids of dev mode |
| `crates/ferrobase-build/src/native/maps.rs` | The map chain of the SWC steps and the lowering step (stage 3) |
| `crates/ferrobase-build/src/native/mod.rs`, `swc.rs`, `entry.rs`, `prelude.js`, `env.rs`, `react_compiler.rs` | The dev mode of the native plugin, the dev entry, `Build::NativeDev` |
| `crates/ferrobase-build/tests/native_dev_facts.rs`, `native_dev.rs`, `native_dev_shell.rs`, `native_dev_numbers.rs`, `fixture-native-dev-plain/` | The kept facts, the engine tests, the shell in QuickJS, the measurements |
| `crates/ferrobase/src/dev/native.rs`, `multipart.rs` | The stock endpoints: status, the bundle answer, assets, the refused paths |
| `crates/ferrobase/src/dev/native_sockets.rs` | The `/message` and `/hot` sockets |
| `crates/ferrobase/src/dev/secret.rs`, `native_log.rs` | The session secret; the terminal line of a `log` frame |
| `crates/ferrobase/src/dev/symbolicate.rs` | `/symbolicate` (stage 3) |
| `crates/ferrobase/src/dev/lan.rs`, `guard.rs` | The `--lan` and `--device` values; the lists of the guard by listener (stage 4) |
| `crates/ferrobase/src/dev/ca.rs`, `tls.rs`, `trust.rs` | The CA, the TLS listener, `dev trust` (stage 5) |
| `crates/ferrobase/src/dev/device.rs` | `dev device` |
| `crates/ferrobase/src/dev/frames.rs`, `events.rs`, `clients.rs`, `session.rs`, `site.rs`, `rules.rs`, `mod.rs`, `crates/ferrobase/src/main.rs` | The additions to the files of 5d |
| `crates/ferrobase/tests/dev_native.rs`, `dev_native_socket.rs`, `dev_symbolicate.rs`, `dev_lan.rs`, `dev_tls.rs`, `dev_auth.rs` | The tests of the session and the binary |
| `client/src/dev-server.ts`, `dev-server.native.ts`, `client/tests/dev-restart.test.ts` | `devServerUrl()`; the old-schema store test |
| `e2e-native/lib/lock.sh`, `lock-test.sh`, `lib/wait.sh`, `wait-pid.py`, `wait-test.sh`, `run-dev.sh`, `trust-check.sh`, `maestro/dev-*.yaml`, `fixture/app/dev.tsx`, `fixture/lib/dev-helper.ts`, `fixture/packages/notes/` | The device lock, the reads that end with the app's process, the dev runner, the trust check, its flows and the dev lab screen |
| `crates/ferrobase/examples/native_dev_spike.rs`, `e2e-native/spike/dev-spike.sh` | The scratch server of part A and its runner; Task 21 deletes both (Task 22, when Task 5 moved to part C) |
| `docs/checklists/5e-real-phones.md` | The checklist of spec 21 |

---

## Part A: the facts N1 to N6, with the stop gate

Each fact task ends with one section in `docs/plans/2026-12-10-native-dev-5e-facts.md`, with this form:

```markdown
## N2: a Rolldown dev build of the native entry runs on Hermes
State: Proved | Refuted | Changed
Evidence: <test name, file and line; or the output that was read>
Consequence: <the tasks that change, or "none">
```

Then the task changes the row of the fact in spec 5 to the same state, with the file and line.

**The stop gate.** **STOP** means: commit the facts file, write the question for the owner in the task report, and do no later task until the owner answers. N1 and N2 stop the plan when they are false. N3, N4 and N6 have a fallback that removes a stage: the task records "Refuted", names the tasks that are not built, and the plan goes on. N5 stops only for the limit of question 2.

**The order.** Task 1 is the base. N2 (Task 2) is first, because N1 uses its bundle. Task 2 also sets the development values of the prelude (`__DEV__`, `NODE_ENV`), because the bundles of N1, N2 and N3 run with them. Task 4 (N4, the build half) needs only `dev::preamble` of 5d Task 27, which the base has: it runs in part A. Task 5 (N3, and the device half of N4) needs the function `applyJs` of 5d Task 28 in `crates/ferrobase-build/src/dev/runtime.js`. When the base does not have it at the end of Task 4, Task 5 moves to the start of part C, and part B does not wait for it: its false state does not change stage 1.

### Task 1: The base: the 5d branch, the device lock, the debug binaries

**Files:**
- Create: `e2e-native/lib/lock.sh`, `e2e-native/lib/lock-test.sh`
- Modify: `e2e-native/run.sh`, `e2e-native/build-binaries.sh`, `e2e-native/lib/ios.sh`, `e2e-native/lib/android.sh`, `e2e-native/lib/record.sh`, `.gitignore` (nothing new: `e2e-native/bin` and `out` are ignored already; check it)

**Interfaces:**
- Consumes: `e2e-native/build-binaries.sh <ios|android>` (release only), `e2e-native/run.sh`, `/usr/bin/lockf` of macOS (`lockf -k -s -t 0 <file> <command>`: exit 75 when the file is locked).
- Produces:
  - `device_lock "$@"` (bash, sourced from `e2e-native/lib/lock.sh`): the first call starts the calling script again as a child of `lockf` with `FERROBASE_DEVICE_LOCKED=1` and exits with the child's code; in the child it returns 0. A held lock: the message `error: another device run holds <file>; this run did not start` on stderr and exit 75. The lock file is `${FERROBASE_DEVICE_LOCK_DIR:-$HOME/Library/Caches/ferrobase}/device.lock`.
  - `e2e-native/build-binaries.sh <ios|android> [release|debug]` (default `release`). `debug` gives `e2e-native/bin/Fixture-debug.app` (simulator) and `e2e-native/bin/fixture-debug.apk`, each with a record file `<binary>.record`. The debug binary has no embedded bundle of Ferrobase and keeps the stock dev port 8081.
  - `DEBUG_BINARY` in `lib/ios.sh` and `lib/android.sh`.

- [ ] **Step 1: Check the precondition, then merge the 5d branch.** First `git -C /Users/nas/code/ferrobase-5e merge-base --is-ancestor a74dff4c web-dev-5d` and `git -C /Users/nas/code/ferrobase-5e merge-base --is-ancestor origin/main web-dev-5d` (after `git fetch origin`). When one of them is false: **STOP** before the merge and report "the 5d lane must merge `origin/main` into `web-dev-5d`"; do not merge `main` into `web-dev-5d` from this lane. (Tasks 17 and 30 need files that only `main` has: `client/src/sqlite-queue.ts`, `e2e-native/lib/android-network-config.py`.) Then `git -C /Users/nas/code/ferrobase-5e merge --no-edit web-dev-5d`. A conflict follows the rule of Global Constraints. Then `$CARGO build $M -p ferrobase` must pass. Read `crates/ferrobase/src/dev/mod.rs` and `crates/ferrobase-build/src/dev.rs`, and record in the task report which of 5d Tasks 27 to 31 the base has (`grep -n applyJs crates/ferrobase-build/src/dev/runtime.js`).
- [ ] **Step 2: Write the lock test (it fails: `lock.sh` does not exist).** `e2e-native/lib/lock-test.sh` uses a temporary `FERROBASE_DEVICE_LOCK_DIR` and two FIFOs, and no sleep:
  1. Holder A: a script that calls `device_lock`, writes `locked` to FIFO 1, then reads one line from FIFO 2.
  2. The test reads `locked` from FIFO 1 (A holds the lock).
  3. Run B (a script that calls `device_lock` and then `echo ran`): expect exit 75, no `ran`, and the message on stderr.
  4. Write one line to FIFO 2; `wait` for A; expect exit 0.
  5. Run C (as B): expect exit 0 and `ran`.
  6. Kill case: holder D as A; read `locked`; `kill -9` the `lockf` process and its child; `wait`; run E: expect exit 0 (the lock ended with the process).
  The script prints `lock-test: 6 checks ok` and exits non-zero when a check fails.
- [ ] **Step 2b: Run it; expect the failure.** `bash /Users/nas/code/ferrobase-5e/e2e-native/lib/lock-test.sh`. Expected: `lock.sh: No such file or directory`.
- [ ] **Step 3: Write `lock.sh`.**

```bash
# Sourced. One device run at a time on this machine (spec 21). Call it as the first step: device_lock "$@".
device_lock() {
    [ "${FERROBASE_DEVICE_LOCKED:-}" = 1 ] && return 0
    command -v lockf > /dev/null || { echo "error: lockf not found (macOS has it in /usr/bin)" >&2; exit 1; }
    local dir="${FERROBASE_DEVICE_LOCK_DIR:-$HOME/Library/Caches/ferrobase}" code=0
    mkdir -p "$dir"
    FERROBASE_DEVICE_LOCKED=1 lockf -k -s -t 0 "$dir/device.lock" "$0" "$@" || code=$?
    [ "$code" -ne 75 ] || echo "error: another device run holds $dir/device.lock; this run did not start" >&2
    exit "$code"
}
```

  No script of `e2e-native/` uses the exit code 75 for another failure: `grep -rn 'exit 75' e2e-native` gives only `lock.sh` and its test.
- [ ] **Step 4: Run the lock test.** Expected: `lock-test: 6 checks ok`.
- [ ] **Step 5: Both runners and the binary build take the lock.** In `run.sh` and `build-binaries.sh`, after the usage check: `source "$HERE/lib/lock.sh"` and `device_lock "$PLATFORM" "$@"` (keep the arguments as the script got them). Check by hand that `e2e-native/run.sh ios smoke` in one terminal makes `e2e-native/run.sh android smoke` in a second one stop with 75 at once; put both outputs into the task report.
- [ ] **Step 6: The debug configuration of `build-binaries.sh`.** A second argument `release` (default) or `debug`. For `debug`:
  - iOS: `xcodebuild -workspace Fixture.xcworkspace -scheme Fixture -configuration Debug -sdk iphonesimulator -destination 'generic/platform=iOS Simulator' -derivedDataPath build/dd build`; copy `build/dd/Build/Products/Debug-iphonesimulator/Fixture.app` to `bin/Fixture-debug.app`; no `main.jsbundle` step; `codesign --verify`.
  - Android: `./gradlew assembleDebug` with the same clean rule; copy `app/build/outputs/apk/debug/app-debug.apk` to `bin/fixture-debug.apk`. The network config of the main manifest stays (clear text to `10.0.2.2` and `localhost`); Task 30 adds the debug overlay.
  - The steps that put the bundle of `build-native` into the binary, the embedded manifest and the update checks run only for `release`.
  - The record (`lib/record.sh`): for `debug`, the fingerprint line is `ferrobase fingerprint --platform <p>` with the word `debug` after it. (Task 36 changes it to `--configuration debug` after part 5c.)
  - The disk check, the lock and the clean rule are as for `release`.
- [ ] **Step 7: Build both debug binaries, one after the other.** `JAVA_HOME=<JDK 17> ANDROID_HOME=<Android SDK> e2e-native/build-binaries.sh ios debug`, then `android debug`. Expected: both files in `e2e-native/bin/`, about 16 min in all. Then the clean-up of Global Constraints.
- [ ] **Step 8: The facts file.** It exists (it came with this plan), with one section for each of N1 to N6 and `State: Not proved (Task <n>)`. Add one section `## Base` with the commit id of `web-dev-5d` that Step 1 merged and the list of 5d Tasks 27 to 31 that the base has.
- [ ] **Step 9: Commit.** `git add e2e-native docs/plans/2026-12-10-native-dev-5e-facts.md && git commit -m "E2E: one device lock for the machine, and debug binaries of the native fixture"`.

### Task 2: Fact N2, a Rolldown dev build of the native entry runs on Hermes

**Files:**
- Create: `crates/ferrobase-build/src/native/dev.rs`, `crates/ferrobase-build/src/native/dev_stubs.rs`, `crates/ferrobase-build/tests/native_dev_facts.rs`, `crates/ferrobase-build/tests/fixture-native-dev-plain/` (`index.js`, `loop.js`, `lazy.js`, `klass.js`)
- Modify: `crates/ferrobase-build/src/native/mod.rs` (`pub mod dev;`, a mode in the plugin and in `bundler_options`), `crates/ferrobase-build/src/native/prelude.js` (the two development values become tokens), `crates/ferrobase-build/src/lib.rs` (the re-exports: `mod native` is private), `crates/ferrobase-build/src/dev.rs` (only visibility: the items that `native/dev.rs` uses, and `fast_refresh_state`, become `pub(crate)`), `tools/build-hermesc.sh` (the VM target, when the build can make it)

**Interfaces:**
- Consumes: `native::bundler_options(inputs, shim)` and the native plugin (`native/mod.rs`); `native::swc::lower_block_scoping(code: &str, minify: bool) -> Result<String, BuildError>`; of `dev.rs`: `FileChange`, `ChangeKind`, `ClientUpdate`, `Patch`, `PageChange`, `OBSERVER`, `DEV_RUNTIME`, `CompileWatch`; `env::client_defines(ClientTarget::Native(platform), app_name, public, EnvMode::Development)` (`env.rs`, `pub(crate)`: it gives `__DEV__`, `process.env.NODE_ENV` and the native values for both modes already); `rolldown_dev::DevEngine` as 5d Task 1 names it; `native::hermes::HermesCompiler`.
- Produces (the names are final; Task 9 adds methods and removes `#[doc(hidden)]`):

```rust
// crates/ferrobase-build/src/native/dev.rs
/// The options of the native dev build.
#[derive(Debug, Clone)]
pub struct NativeDevOptions {
    pub platform: Platform, pub env: BuildEnv, pub fast_refresh: bool, pub react_compiler: ReactCompiler,
    pub cache: Option<PathBuf>, pub maps: bool,
    /// The React Compiler compiles that run now (as `DevOptions::watch` of 5d).
    pub watch: CompileWatch,
    /// The number of this engine in the dev session (as `DevOptions::engine` of 5d). It is in the URL of each payload
    /// of this engine (`payload_url(engine, file)`).
    pub engine: u64,
}
/// What one task of a native engine gave.
pub struct NativeTask {
    /// The chunk of the whole app (not lowered), or the errors of the task.
    pub build: Result<NativeDevOutput, Vec<Diagnostic>>,
    /// One update for each registered client. The code of a patch is lowered.
    pub updates: Vec<ClientUpdate>,
    /// What a client of this engine gets (the rule of 5d spec 10 for the observer and each client).
    pub page_change: PageChange,
    pub warnings: Vec<Diagnostic>,
    pub react_compiler: ReactCompilerReport,
    /// The modules for which the plugin's `transform` hook ran, relative to the app, sorted.
    pub transformed: Vec<String>,
}
/// The one chunk of a build and the assets of the engine, by the path that `/assets` serves.
pub struct NativeDevOutput { pub chunk: Arc<str>, pub map: Option<Arc<str>>, pub assets: BTreeMap<String, Arc<[u8]>> }
pub struct DevNative { /* the engine, the plugin's shared state, the step */ }
impl DevNative {
    /// Starts the engine for `app` and runs the first build. `Err` is a failure of the setup; a build error of the
    /// app is `Ok` with `NativeTask::build` an `Err`.
    pub async fn start(app: &Path, options: NativeDevOptions) -> Result<(DevNative, NativeTask), BuildError>;
    /// As `start`, for a directory of plain modules with the entry `entry` (no React Native): the facts tests. With
    /// `fast_refresh`, the entry gets the native preamble as its first import, by the function that `entry_module` uses.
    #[doc(hidden)]
    pub async fn start_plain_for_tests(dir: &Path, entry: &str, options: NativeDevOptions) -> Result<(DevNative, NativeTask), BuildError>;
    pub async fn change(&self, changes: &[FileChange]) -> NativeTask;
    pub async fn register_client(&self, client: &str);
    pub async fn delivered(&self, file: &str);
    pub async fn close(self) -> Result<(), BuildError>;
}
/// The lowering step for a whole chunk or a patch: `native::swc::hermes_dev_text(code)` (the text for Hermes of spec 8,
/// ESM form: no `export`, no `import.meta`, `import()` through the shell's loader, the modules in a function after the
/// marker `swc::MODULE_SCOPE_MARKER`, block scoping lowered), with the notice line first when the chunk starts with it.
pub fn lower(code: &str) -> Result<String, BuildError>;
// crates/ferrobase-build/src/lib.rs (`mod native` stays private; a test imports from the crate root)
#[doc(hidden)]
pub use native::dev::{DevNative, NativeDevOptions, NativeDevOutput, NativeTask, lower};
```

  - **The prelude.** `native/prelude.js` line 10 becomes `globalThis.__DEV__ = __DEV_VALUE__;` and line 49 becomes `process.env.NODE_ENV = "__NODE_ENV_VALUE__";`. The code that replaces `__PLATFORM__` replaces both: `false` and `production` in a production build (the same bytes as today), `true` and `development` in `NativeMode::Dev`. So each bundle of part A runs with development values at run time, not only in the defines.
  - **The ESM form (ruling R18, after the IIFE form was refuted on 2026-12-10).** `experimental.devMode` builds only `OutputFormat::Esm`. The dev intro is the prelude, the stand-in shell, then the line `swc::MODULE_SCOPE_MARKER` (`globalThis.__ferrobase_module_scope__ = true;`: an assignment, because the dead-code step drops a plain string). `minify: DeadCodeEliminationOnly`, and no `post_banner` (the intro keeps the notice line one time). `swc::hermes_dev_text` is one SWC pass: the `export` statements to statements (an import or an export with a source is an error), `import.meta` to `({})`, `import(x)` to `globalThis.__ferrobase_dev__.load(x)`, each statement after the marker into `(function() { … })();` (the marker goes), then block scoping.
  - **The stand-in shell.** In this task the `implement` text is the 5d runtime (`DEV_RUNTIME`), and the prelude of `NativeMode::Dev` sets a stand-in shell, which Task 11 replaces. It has each member of the 5d shell contract (`tools/dev-client/types.d.ts`: `client`, `build`, `send`, `load`, `reload`, `showError`), and its `load` is real: it fetches the URL and evaluates the text.

```js
globalThis.__ferrobase_dev__ = {
    client: globalThis.__FERROBASE_DEV__.client,
    build: 1,
    send() {}, reload() {}, showError() {},
    load(url) {
        const full = (globalThis.__FERROBASE_DEV__.origin || '') + url
        return fetch(full)
            .then((answer) => { if (!answer.ok) throw new Error('load ' + answer.status + ' ' + full); return answer.text() })
            .then((text) => globalThis.globalEvalWithSourceUrl
                ? globalThis.globalEvalWithSourceUrl(text, full)
                : (0, eval)(text + '\n//# sourceURL=' + full))
    },
}
```

  - **The one client id of part A is `spike`.** Each bundle of a facts test and of the scratch server starts with the head line `var __FERROBASE_DEV__={"client":"spike","origin":"<origin, or an empty text in a VM>"};`. The stand-in reads the id from it, and the runtime gets that id. Each test and the scratch server call `register_client("spike")` before the first `change`. No other id is in part A.

- [ ] **Step 1: Write the facts tests (they fail: the crate root has no `DevNative`).** `tests/native_dev_facts.rs`, on a copy of `e2e-native/fixture` (the helper `copy_app` of `tests/dev_facts.rs`; `node_modules` as a link) for `Platform::Ios` and `Platform::Android`:
  - `n2_the_first_dev_build_is_one_chunk_with_each_route`: `build` is `Ok`; `chunk` holds `registerModule(`, the marker text of each of the 12 route files of `e2e-native/fixture/app` (one `MARKER_` constant for each; add the markers to the fixture's route files as a string in each component when a file has none), and no `import(` that names a second file.
  - `n2_the_chunk_has_development_values`: the chunk holds `globalThis.__DEV__ = true;` and `process.env.NODE_ENV = "development";` (the two prelude lines), `react.development` (a path of React's development build in a module id), the call `require_react_development()` and not `require_react_production()` (the dev engine keeps the production module in its graph as a factory that never runs; the dead-code step removes the branch that calls it), none of `__DEV_VALUE__`, `__NODE_ENV_VALUE__`, and the notice of vxrn one time.
  - `n2_the_hermes_text_has_no_module_syntax_and_a_module_scope` (ESM form): the lowered chunk has no line that starts with `export `, no `import.meta`, a `(function() {` after the end of the prelude, and ends with `})();`. And the unit test `swc::tests::the_hermes_text_of_a_dev_chunk` (each rewrite on a small text; a patch has no function scope; an import or an export with a source is an error).
  - `n2_a_changed_file_gives_a_lowered_patch`: register `spike`; change the marker of `app/index.tsx`; `updates` is one `ClientUpdate::Patch { client, patch: Patch { seq, .. } }` (the form of 5d, `dev.rs`) with `client == "spike"` and `seq == 1`; the code holds `registerFactory(` and the new marker.
  - `n2_a_dynamic_import_of_app_code_is_in_the_chunk`: `app/index.tsx` of the fixture has a dynamic import; the text of the imported module is in the chunk. (The run-time proof is Step 5 and Task 3.)
  - `n2_react_lazy_of_app_code_is_in_the_chunk`: the test adds `lib/lazy-part.tsx` and `React.lazy(() => import('../lib/lazy-part'))` to `app/second.tsx` of the copy; the marker of `lazy-part` is in the chunk.
  - `n2_the_lowered_chunk_compiles_with_hermes`: `lower(&chunk)` is `Ok`, and `HermesCompiler` compiles the text to bytecode with no error (the compiler of the build, as `tests/native_hermes.rs` finds it).
  - `n2_a_lowered_patch_has_no_block_scoped_loop_binding`: a module of the copy with `for (let i = 0; i < 3; i++) fns.push(() => i)`; the lowered patch holds no `let i`.
  - `n2_a_syntax_error_then_the_fix`: as `u4_r5` of 5d: `Err` with `syntax_error`, the file relative to the app and line 1; the fix gives a patch.
- [ ] **Step 2: Run; expect the compile error.** `$CARGO test $M -p ferrobase-build --test native_dev_facts`. Expected: `error[E0432]: unresolved import ferrobase_build::DevNative`.
- [ ] **Step 3: Implement.**
  - `native/mod.rs`: `pub(crate) enum NativeMode { Production, Dev { fast_refresh: bool } }` in `NativeInputs` and the plugin. `bundler_options` in `Dev`: `format: Some(OutputFormat::Esm)`, `minify: DeadCodeEliminationOnly`, `keep_names: true`, `post_banner: None`, the intro with `swc::MODULE_SCOPE_MARKER` as its last line, `experimental: Some(ExperimentalOptions { incremental_build: Some(true), dev_mode: Some(DevModeOptions { implement: Some(DEV_RUNTIME.into()), lazy: Some(false), ..Default::default() }), ..Default::default() })`, `code_splitting` stays off, and the defines of `client_defines(ClientTarget::Native(platform), .., EnvMode::Development)` (no local list of defines). In `Dev`, `render_chunk` does NOT lower: `DevNative` lowers.
  - `native/prelude.js` and its replace code: the two tokens.
  - `native/dev.rs`: as `DevWeb::start` of 5d (`dev.rs`), with the native plugin and the native options: `DevEngine::new(BundlerConfig::new(options, plugins), rolldown_dev::DevOptions { on_hmr_updates, on_output, on_additional_assets, rebuild_strategy: Some(RebuildStrategy::Always), watch: Some(DevWatchOptions { enabled: Some(false), skip_write: true, ..Default::default() }), hot_update: None })`; the callbacks fill one `Pending`; a `turn` mutex; `take_task` maps the output (exactly one chunk: more is the error `BuildError::NativeTransform { step: "dev", .. }` with "the native dev build gave <n> chunks") and lowers each patch.
  - `native/swc.rs`: `MODULE_SCOPE_MARKER` and `hermes_dev_text(code)` (the step `hermes-dev`), as the ESM form above says.
  - `dev_stubs.rs`: only the constants `SHELL: &str = "virtual:ferrobase-dev-native-shell"` and its resolved id; Task 9 and Task 11 fill the file.
  - `lib.rs`: the hidden re-exports.
- [ ] **Step 4: Run.** Expected: `9 passed` (one test body runs both platforms; Step 5 adds the tenth), and the unit test. Then `$CARGO test $M -p ferrobase-build --test native`: the recorded bundle ids of the production fixture do not change (the production prelude has the same bytes).
- [ ] **Step 5: `import()` and `React.lazy` at run time, on the host.** Read `tools/build-hermesc.sh`. When its CMake build can also make the target `hermes` (the VM) for the host with no new dependency, add the target and a function `hermes_vm() -> Option<PathBuf>` to the test support (`tests/support`). Write `n2_the_plain_fixture_runs_in_the_hermes_vm`: `start_plain_for_tests` on `tests/fixture-native-dev-plain` (the directory gets a `node_modules` link to the fixture's, for the real `react`), lowered, after the head line of `spike` and a stand-in `fetch` that answers from a map of the test. The entry does this at run time and writes one line with `print`:
  - the three values of the loop closures;
  - the value that `await import('./lazy.js')` gives;
  - the name of the class;
  - the default export through `React.lazy`: `const part = React.lazy(() => import('./lazy.js'))`; the entry calls `part._init(part._payload)` in a `try`, awaits the thenable that the call throws, and calls it again.

  The test adds the line `print('global ' + typeof loopValues);` after the bundle, so the VM prints `global undefined` (a module's function is no global: the module scope works), then `0,1,2 lazy Klass lazy-default`. Then, when the base has `applyJs` (Task 1 recorded it): the test puts the lowered patch of a change of `loop.js` into the `fetch` map and calls `globalThis.__ferrobase_dev__.applyJs({ url, seq, changedIds })` with the values of the `ClientUpdate::Patch`; the VM prints the new values. When the base has no `applyJs`, that second half is the first step of Task 5, and the facts file says so. When the build script cannot make the VM: record "the VM is not built: <reason>" in the facts file, write the same test against QuickJS (`rquickjs`), and the device run of Task 3 is the Hermes proof. Do not write a test that skips itself.
- [ ] **Step 6: Facts file and spec 5.** The IIFE form was refuted on 2026-12-10 (Rolldown's dev mode builds only ESM; ruling R18). If the engine cannot build the native entry with `dev_mode` in the ESM form (no chunk, more than one chunk that `code_splitting: false` does not stop), or one of the 10 tests fails and no change of `hermes_dev_text` can make it pass: **STOP.** If only `import()` or `React.lazy` of app code fails with `lazy` off (in the chunk text, or at run time in Step 5): record "Changed" with the plugin change that made it pass (the native plugin turns a dynamic import of app code into `Promise.resolve().then(() => require-form)` as part 5b does in production); no stop.
- [ ] **Step 7: All checks, then commit.** `git commit -m "Build: fact N2, a Rolldown dev build of the native entry and its lowered text"`.

### Task 3: Fact N1, a debug binary loads the bundle from ferrobase

**Files:**
- Create: `crates/ferrobase/examples/native_dev_spike.rs`, `e2e-native/spike/dev-spike.sh`, `e2e-native/maestro/dev-spike.yaml`, `e2e-native/lib/wait.sh`, `e2e-native/lib/wait-pid.py`, `e2e-native/lib/wait-test.sh`
- Modify: `e2e-native/lib/ios.sh`, `e2e-native/lib/android.sh` (a function `app_pid` in each, from the pid code that each file has), `e2e-native/fixture/app/index.tsx` (one log line for the dynamic import, when it has none), the facts file, spec 5 and spec 7

**Interfaces:**
- Consumes: `DevNative::start`, `lower` (Task 2); the debug binaries and `device_lock` (Task 1); `lib/ios.sh`, `lib/android.sh` (device start, install, log reading with markers, `APP_END_PATTERN`, as `run.sh` uses them); `python3` (a tool of `run.sh` already).
- Produces:
  - The scratch server `target/release/examples/native_dev_spike --app <dir> --platform <p> --port 8081 [--fail]`. It answers `GET /status` and each `*.bundle` (plain and multipart, in the form of spec 7), accepts the upgrades of `/message` and `/hot`, and prints one JSON line on stdout for each request (`{"request": "<method> <path and query>", "accept", "origin", "host", "userAgent"}`), for each frame of a socket (`{"socket": "/message", "frame": "<text>"}`), and for each bundle answer that ended (`{"served": "<platform>", "bytes": <n>}`). With `--fail` each bundle answer is the JSON error of spec 7 with status 500. Not a product path; Task 21 deletes it.
  - `e2e-native/lib/wait.sh` (sourced; `run-dev.sh` of Task 21 and `trust-check.sh` of Task 33 use it too):
    - `stream_open <fifo>`: makes the FIFO into which the server's stdout (through `tee` to `server.jsonl`) and the watcher write, and opens it for reading.
    - `app_watch <ios|android>`: reads the pid of the app with `app_pid` and starts the watcher in the background. The watcher blocks until that process ends, then writes `{"runner":"app-ended","pid":<n>,"detail":"<text>"}` into the FIFO. No pid (the app is not running): it writes the line at once.
      - iOS: a simulator app is a process of the host. `lib/wait-pid.py <pid>` blocks on the kernel event of the end of that process (`select.kqueue`, `EVFILT_PROC` with `NOTE_EXIT`) and exits.
      - Android: a blocking `adb logcat -b events -b main -T 1` stream that ends at the first line of `am_proc_died` or `am_kill` with the pid, or of `APP_END_PATTERN`.
    - `app_unwatch`: stops the watcher. The runner calls it before it stops or starts the app again itself.
    - `wait_event <jq filter> [<jq filter of a failure>]`: reads lines until one matches the first filter (return 0). It returns 1, with the line in `WAIT_FAILURE`, on a line that matches the failure filter, on the `app-ended` line, and at the end of the stream (the server exited). It has no deadline.

- [ ] **Step 1: The reads first (the test fails: `wait.sh` does not exist).** `e2e-native/lib/wait-test.sh` uses no device: a stand-in server (a script that writes the JSON lines that the test gives it through a FIFO) and a stand-in app (a `python3` process that reads its stdin; its pid goes to the watcher through `wait-pid.py`). Checks: (1) a line that matches ends the read with 0; (2) a line of the failure filter ends it with 1; (3) `kill -9` of the stand-in app ends it with 1 and `app-ended`; (4) the end of the stand-in server ends it with 1; (5) a script that holds `device_lock` and whose read failed exits non-zero, and the next `device_lock` run gets the lock. It prints `wait-test: 5 checks ok`. Run it (expect `wait.sh: No such file or directory`), write `wait.sh` and `wait-pid.py`, run it again.
- [ ] **Step 2: Write the runner (it fails: the example does not exist).** `e2e-native/spike/dev-spike.sh <ios|android>`: `device_lock`; build the example (`cargo build --release -p ferrobase --example native_dev_spike`, with the caller's `CARGO_HOME`); start the device as `run.sh` does; install the debug binary clean; iOS: `xcrun simctl spawn <udid> defaults write org.ferrobase.e2e.fixture RCT_jsLocation localhost:8081`; Android: `adb reverse tcp:8081 tcp:8081`; `stream_open`; start the server with `FERROBASE_PUBLIC_E2E_NONCE=<new>` and its stdout in `out/spike-dev-<platform>/server.jsonl`; start the app; `app_watch`; `wait_event` for the `served` line; then Maestro `dev-spike.yaml` (`assertVisible` of the home text); write the end marker and read the device log as `run.sh` does. The checks:
  1. the start line of the app has the nonce of this run (so the app runs this bundle, not an embedded one);
  2. the log has no line of `ERRORS`;
  3. the log has the line `[fixture] dynamic-import <value>` that `app/index.tsx` writes after its dynamic import (`import()` works on the device);
  4. the watcher: the runner starts a `wait_event` for a line that the server never writes, then ends the app (`xcrun simctl terminate`, `adb shell am force-stop`); the read must end with `app-ended`. The runner then starts the app and the watcher again.

  Then the second run with `--fail`: Maestro takes a screenshot (`takeScreenshot`) of the red screen into `out/spike-dev-<platform>/red.png`. The script stops the watcher, the server and the device that it started, in an exit trap, so a failed read also ends there.
- [ ] **Step 3: Run; expect the failure.** `env CARGO_HOME=$HOME/code/vendor/cargo e2e-native/spike/dev-spike.sh ios`. Expected: cargo cannot find the example `native_dev_spike`.
- [ ] **Step 4: Write the example.** axum on `127.0.0.1:8081`. The bundle text: the head line `var __FERROBASE_DEV__={"client":"spike","origin":"http://localhost:8081"};`, then `lower(&chunk)` of `DevNative::start` (the stand-in shell of Task 2 in the prelude). The multipart form: exactly the bytes of spec 7, with no progress part.
- [ ] **Step 5: Run on each platform, one after the other.** `dev-spike.sh ios`, then `android`. Expected for each: `<platform>: 4 checks ok, 0 failed`, and `red.png`.
- [ ] **Step 6: When the app does not start with the dev-engine bundle.** The read of `served` or the check of the start line then fails with a line (the app ended, or the log has an error): it does not wait. Serve instead the production-form chunk of part 5b with the development values (`bundle_native` with the `NativeMode::Dev` defines and prelude values, and no `dev_mode`), to separate N1 from N2. If that bundle starts: N1 is proved and N2's device half is refuted: **STOP** (the N2 rule). If no bundle starts: **STOP** (the N1 rule). Record the last 40 lines of the device log in the facts file.
- [ ] **Step 7: Record what the binary asked.** From `server.jsonl` of each platform, into the facts file: the path and the full query of the bundle request; if `Accept` has `multipart/mixed`; if a query has `bytecode=hermes`; the `Origin` and `Host` of each request and upgrade; the path and query of the `/message` and `/hot` upgrades and each frame that the binary sent; what the red screen shows of the JSON error (read `red.png`: which of `message`, `errors[].description`, `filename`, `lineNumber` are visible); the line that the Android watcher saw at the forced stop. Then correct spec 7 ("The JSON error", the `/message` row) and spec 16 (the `/message` rule) to what was seen, in the same commit.
- [ ] **Step 8: Commit.** `git commit -m "Dev: fact N1, a debug binary loads its bundle from ferrobase on the simulator and the emulator"`.

### Task 4: Fact N4, the native preamble runs before React Native's renderer

*This task needs only `dev::preamble` of 5d Task 27 (`refresh_runtime`, `FOOTER`, the JSX options), which the base has. It does not need `applyJs`, and it runs in part A.*

**Files:**
- Create: `crates/ferrobase-build/tests/fixture-native-dev-order/` (`index.js`, and stand-in packages `node_modules/react-native/index.js` and `node_modules/react-refresh/runtime.js`, `cjs/react-refresh-runtime.development.js`)
- Modify: `crates/ferrobase-build/src/native/dev_stubs.rs`, `native/entry.rs`, `native/mod.rs`, `crates/ferrobase-build/tests/native_dev_facts.rs`, the facts file, spec 5

**Interfaces:**
- Consumes: `dev::preamble::{refresh_runtime, FOOTER}` of 5d Task 27 (`refresh_runtime(app) -> Result<Option<PathBuf>, BuildError>`); `native::entry::entry_module(routes: &[Route]) -> String`; `sources::node_package_root`.
- Produces:

```rust
// native/dev_stubs.rs
/// The id of the native preamble and its resolved id.
pub(crate) const NATIVE_PREAMBLE: &str = "virtual:ferrobase-native-preamble";
pub(crate) const NATIVE_PREAMBLE_RESOLVED: &str = "\0virtual:ferrobase-native-preamble";
/// `react-refresh/runtime` beside `react-native` (the copy that React Native's own set-up loads), or `None`.
pub(crate) fn native_refresh_runtime(app: &Path) -> Result<Option<PathBuf>, BuildError>;
/// The text of the native preamble: imports the runtime at `runtime`, calls `injectIntoGlobalHook(globalThis)`, keeps
/// the hook that the call made in `globalThis.__ferrobase_refresh_hook` (for the check of fact N4), sets
/// `globalThis.$RefreshSig$` and `globalThis.$RefreshReg$`, and calls `__rolldown_runtime__.setRefresh(runtime)`.
pub(crate) fn native_preamble_module(runtime: &Path) -> String;
/// The import line of the preamble, which `entry_module` and `start_plain_for_tests` put first.
pub(crate) fn preamble_import() -> &'static str;
/// The number of modules of the engine's graph whose file is `react-refresh/cjs/react-refresh-runtime.development.js`.
pub(crate) fn refresh_copies(module_files: &BTreeSet<PathBuf>) -> usize;
```

- [ ] **Step 1: Tests (they fail to compile).**
  - `n4_the_preamble_runs_before_react_natives_module`: a run-order test, not a text-position test (the position of a factory in the chunk is not the order in which the factories run). `start_plain_for_tests` on `tests/fixture-native-dev-order` with `fast_refresh: true`: each module of the directory adds its name to `globalThis.__order` when it runs (the stand-in `react-refresh` adds `inject` inside `injectIntoGlobalHook`; the stand-in `react-native` adds `react-native`; `index.js` imports `react-native` and adds `entry`). The lowered chunk runs in QuickJS after the head line. `__order` is exactly `["inject", "react-native", "entry"]`, and `globalThis.__ferrobase_refresh_hook === globalThis.__REACT_DEVTOOLS_GLOBAL_HOOK__`.
  - `n4_the_preamble_is_the_first_import_of_the_native_entry`: the text of `entry_module(routes)` in dev mode with `fast_refresh` starts with `preamble_import()`.
  - `n4_the_bundle_has_one_copy_of_react_refresh`: on the fixture copy, `refresh_copies` of the engine's module files is 1.
  - `n4_the_footer_is_only_in_app_and_package_source`: `ferrobaseEnd()` is in the factory of `app/index.tsx` and in no module of `node_modules`.
  - `n4_with_fast_refresh_off_the_chunk_has_no_refresh_code`: no `$RefreshReg$(` call, no `ferrobaseEnd`, no preamble.
- [ ] **Step 2: Run; expect the compile error.** `$CARGO test $M -p ferrobase-build --test native_dev_facts n4_`.
- [ ] **Step 3: Implement.** In `NativeMode::Dev { fast_refresh: true }`: `jsx: JsxOptions { runtime: automatic, development: true, refresh: true }`; the plugin adds `FOOTER` to each module that `react_compiler::is_source` names, after the compiler step, with `map: null` (5d fact U9); `entry_module` gets the preamble as its first import; `resolve_id` and `load` serve the preamble.
- [ ] **Step 4: Run.** Expected: `5 passed`. The device half is in Task 5.
- [ ] **Step 5: Facts file.** The build half of N4 has two clear false outcomes: `__order` does not start with `inject` (the preamble does not run first), or two copies of `react-refresh` that no resolve rule can join. For each: record "Refuted" for stage 2 (Tasks 22 to 25 are not built). No stop. Else record "Proved (the build half; the device half is Task 5)".
- [ ] **Step 6: Commit.** `git commit -m "Build: fact N4, the native preamble runs before React Native in the dev chunk"`.

### Task 5: Fact N3, a lowered patch keeps the state of a component on a device

*Precondition: `runtime.js` of the base has `applyJs` (5d Task 28: `grep -n applyJs crates/ferrobase-build/src/dev/runtime.js`). Else this task is the first task of part C.*

**Files:**
- Create: `e2e-native/fixture/app/dev.tsx` (the dev lab screen), `e2e-native/maestro/dev-spike-refresh.yaml`
- Modify: `crates/ferrobase/examples/native_dev_spike.rs`, `e2e-native/spike/dev-spike.sh`, `crates/ferrobase-build/tests/native_dev_facts.rs` (the second half of Task 2 Step 5, when it moved here), the facts file, spec 5

**Interfaces:**
- Consumes: `DevNative::change`, `register_client`, `delivered`; `ClientUpdate::Patch`; the stand-in shell of Task 2, with its real `load`; `wait.sh` (Task 3). The contract of 5d for a hot update, as `tools/dev-client/types.d.ts` has it: the runtime sets the function on the shell, and it takes ONE argument:

```ts
applyJs?: (js: { url: string; seq: number; changedIds: string[] }) => Promise<'refresh' | 'none' | 'reload'>
```

  The runtime loads the patch itself through `shell.load(js.url)`. The spike calls `globalThis.__ferrobase_dev__.applyJs(...)` and nothing of `__rolldown_runtime__`. Read `runtime.js` first; when the signature there is not this one, use the one of `runtime.js` and record the difference in the facts file.
- Produces:
  - `e2e-native/fixture/app/dev.tsx`: a screen `Dev lab` with a `Counter` component (a `Pressable` with the test id `dev-count` and the text `count:<n>`), the text `DEV_LAB_TEXT_A` (test id `dev-text`), a line `console.error('[fixture] dev-lab mounted <mount number>')` in an effect with an empty dependency list (it runs one time for each mount), and a line `console.error('[fixture] refresh-hook same=' + (globalThis.__ferrobase_refresh_hook === globalThis.__REACT_DEVTOOLS_GLOBAL_HOOK__) + ' renderers=' + globalThis.__REACT_DEVTOOLS_GLOBAL_HOOK__.renderers.size)` in the same effect.
  - The scratch server: `register_client("spike")` at its start. `POST /spike/change?file=<path relative to the app>`, whose body is the new text of the file: it writes the file into the app copy, runs `DevNative::change`, keeps the lowered patch at its payload URL, and prints `{"changed": "<file>", "url": "<payload URL>", "seq": <n>}`. `GET /spike/next` answers the last update as JSON: `{"url", "seq", "changedIds"}` (the three values of `ClientUpdate::Patch`). `GET <payload URL>` answers the patch text and prints `{"patch": "<url>"}`.
  - The lab screen's button `dev-apply`: `fetch(origin + '/spike/next').then((r) => r.json()).then((js) => globalThis.__ferrobase_dev__.applyJs({ url: js.url, seq: js.seq, changedIds: js.changedIds })).then((result) => console.error('[fixture] spike-apply ' + result), (error) => console.error('[fixture] spike-apply-failed ' + error.message))`, with `origin` from `globalThis.__FERROBASE_DEV__.origin`.

- [ ] **Step 1: The flow (it fails: the screen does not exist).** `dev-spike-refresh.yaml`: open the lab screen; tap `dev-count` three times; `assertVisible: "count:3"`. The runner then posts the changed `app/dev.tsx` (`DEV_LAB_TEXT_A` to `DEV_LAB_TEXT_B`) and reads the `changed` line of the server with `wait_event`; the flow taps `dev-apply`; the runner reads the `patch` line (the device asked for the patch); `assertVisible: "DEV_LAB_TEXT_B"`; `assertVisible: "count:3"`.
- [ ] **Step 2: Run; expect the failure.** `e2e-native/spike/dev-spike.sh ios refresh`.
- [ ] **Step 3: Implement** the screen and the three paths of the scratch server. No scratch shell is added: the stand-in shell of Task 2 is the shell.
- [ ] **Step 4: Run on each platform.** The checks of the runner, in this order:
  1. the server printed the `patch` line, and the log has `[fixture] spike-apply <result>` and no `spike-apply-failed` (the patch was fetched, evaluated, and applied by the runtime);
  2. the result is `refresh`;
  3. the two `assertVisible` passed;
  4. the device log has `[fixture] dev-lab mounted 1` and no `mounted 2` (the component did not mount again);
  5. the start line of the app is in the log one time (no reload);
  6. the log has `[fixture] refresh-hook same=true renderers=<n>` with `n` of 1 or more.
- [ ] **Step 5: Facts file, for N3 and the device half of N4.** Only the runtime on the device can refute N3. Separate these outcomes:
  - **A defect of the spike (not a fact; fix it and run again):** no `patch` line; `spike-apply-failed` with a message of the spike (`applyJs is not a function` when the base has it, a fetch error, a 404 of the payload, a wrong `seq`); check 1 fails for any reason other than the two below.
  - **N3 Refuted, "eval refused":** `spike-apply-failed` with the error of the eval call (the device has no `globalThis.globalEvalWithSourceUrl`, and indirect `eval` throws).
  - **N3 Refuted, "the state reset":** check 1 passes (the patch ran), and the result is `reload`, or the log has `mounted 2`, or the counter shows `count:0`.
  - **N4 Refuted (the device half):** the log has `refresh-hook same=false`, or `renderers=0`.
  - **Proved:** the six checks pass on both platforms.

  For a "Refuted": Tasks 22 to 25 are not built, and stage 1 is the result. No stop. Record which eval function the device has (`globalThis.globalEvalWithSourceUrl` or indirect `eval`).
- [ ] **Step 6: Commit.** `git commit -m "Dev: fact N3, a lowered patch keeps the state of a component on the simulator and the emulator"`.

### Task 6: Fact N5, the cost of the first native dev build

**Files:**
- Create: `crates/ferrobase-build/tests/native_dev_numbers.rs`
- Modify: the facts file, spec 5

**Interfaces:**
- Consumes: the generator of the app of 300 routes of 5d, which is in `crates/ferrobase-build/tests/support/generate_app.rs` already (call it; do not move it); `DevNative::start`, `change`, `lower`.
- Produces: measurement tests only (`#[ignore]`), which print one line each: `n5 <name> <value> <unit>`.

- [ ] **Step 1: Write the measurements.** `n5_the_first_native_dev_build_of_the_app_of_300_routes` (for each platform: the time of `start`, the resident size after it, the bytes of the chunk, the count of modules), `n5_the_lowering_step_of_that_chunk` (the time of `lower`, the bytes after it), `n5_one_change_of_a_shared_component` (the time of `change`, the bytes of the patch, the time of its lowering), `n5_two_native_engines_and_the_web_engine` (the resident size of the whole test process with `DevWeb` and both `DevNative` of the same app, after the three first builds and again after 50 changes; this is the number of the 4 GB limit). Each runs 3 times and prints the median. No assertion on a number; each asserts only that the build is `Ok`.
- [ ] **Step 2: Run, release build.** `$CARGO test $M --release -p ferrobase-build --test native_dev_numbers -- --ignored --nocapture --test-threads 1`.
- [ ] **Step 3: The device number.** With the scratch server of Task 3 and the fixture: the time from the `request` line of the bundle to the start line of the app, from the timestamps of `server.jsonl` and of the device log, one run for each platform. It is a recorded number, not a check.
- [ ] **Step 4: Facts file.** A table of each number, with the machine. **STOP** when the first build of one platform is over 20 s, or when the resident size of the whole process with the three engines (`n5_two_native_engines_and_the_web_engine`, the larger of its two numbers) is over 4 GB (question 2 of spec 28: "the process holds more than 4 GB"). The limit is not for one engine. The report names the two later options (bytecode, lazy routes). Else record "Proved" and one line: "decision B6 stays: `Always`, the lowering step at a bundle request".
- [ ] **Step 5: Commit.** `git commit -m "Build: fact N5, the time and the memory of the first native dev build"`.

### Task 7: Fact N6, source maps through the SWC steps and the lowering step

**Files:**
- Create: `crates/ferrobase-build/src/native/maps.rs`
- Modify: `crates/ferrobase-build/src/native/swc.rs`, `native/mod.rs`, `native/dev.rs`, `crates/ferrobase-build/tests/native_dev_facts.rs`, `crates/ferrobase-build/tests/native_swc.rs`, the facts file, spec 5

**Interfaces:**
- Consumes: the SWC steps of `native/swc.rs` (`codegen`, `strip_flow`, `codegen_and_strip_flow`, `worklets`, `hermes_dev_text` of Task 2), each of which returns only text today; `oxc_sourcemap` =9.0.0 (`SourceMap`, `ConcatSourceMapBuilder`); the map chain of the web build through React Compiler (plan of 2026-12-06, D12); `HookTransformOutput::map`.
- Produces:

```rust
// native/maps.rs
/// The text of a step and its map from the text before the step (`None`: the step did not change the text).
pub(crate) struct Stepped { pub code: String, pub map: Option<oxc_sourcemap::SourceMap> }
/// Joins the map of a later step with the map of the step before it.
pub(crate) fn join(earlier: Option<&SourceMap>, later: Option<&SourceMap>) -> Option<SourceMap>;
/// The map of the lowered text: the map of the lowering step joined with the map of the chunk. `head_lines` lines
/// are added before the first line (spec 8, ESM form: the head line and the notice line, so 2 for a bundle; 0 for a
/// patch, which has neither).
pub(crate) fn lowered_map(chunk_map: &str, lowering: &SourceMap, head_lines: u32) -> Result<String, BuildError>;
// native/swc.rs: each step gets a variant that also gives its map; the production call sites keep the text-only form.
pub(crate) fn strip_flow_mapped(id: &str, code: &str) -> Result<Stepped, BuildError>;
pub(crate) fn codegen_and_strip_flow_mapped(id: &str, code: &str) -> Result<Stepped, BuildError>;
pub(crate) fn worklets_mapped(id: &str, code: &str, plugin_version: &str) -> Result<Stepped, BuildError>;
/// The map of `hermes_dev_text` (the text for Hermes and the lowering of block scoping are one SWC pass, so its map
/// covers the removed exports, the rewrites and the module scope).
pub(crate) fn hermes_dev_text_mapped(code: &str) -> Result<Stepped, BuildError>;
// native/dev.rs
/// The lowered text and its map (when `NativeDevOptions::maps`).
pub fn lower_mapped(chunk: &str, chunk_map: Option<&str>) -> Result<(String, Option<String>), BuildError>;
```

- [ ] **Step 1: Tests (they fail to compile).** `native_dev_facts.rs`, with `maps: true`, on the fixture copy; a helper `source_position(map, generated_line, generated_column) -> (String, u32)`; each test finds the generated position of a marker string in the LOWERED text and asserts the source name (relative to the app) and the source line:
  - `n6_a_throw_in_a_compiled_component_maps_to_its_line` (`app/memo.tsx`, a `throw new Error("N6_COMPILED")` that the test adds on a known line);
  - `n6_a_throw_in_a_worklet_file_maps_to_its_line` (`app/worklet.tsx`);
  - `n6_a_line_of_a_flow_file_maps_to_its_line` (a marker comment cannot be used: a string that the test adds to a copy of a Flow file of the fixture's own `lib/`, `lib/flow-sample.js` with `// @flow` and a typed function);
  - `n6_a_codegen_spec_file_still_maps` (a native component spec of `react-native-screens`: one export name maps into that file);
  - `n6_a_patch_maps_through_the_lowering_step` (a patch of `app/memo.tsx`);
  - `n6_the_head_line_and_the_notice_line_move_each_line_by_two` (ESM form: the notice line is written again before the lowered text);
  - `n6_no_source_name_is_absolute_or_has_two_dots_at_the_start_for_an_app_file`.
  And `native_swc.rs`: `the_production_text_of_each_step_is_unchanged` (the text of each `_mapped` function is equal to the text of the text-only function, for each file of `fixture-flow-strip-expected` and `fixture-codegen-expected`).
- [ ] **Step 2: Run; expect the compile error.** `$CARGO test $M -p ferrobase-build --test native_dev_facts n6_`.
- [ ] **Step 3: Implement.** Each SWC step emits with `swc_ecma_codegen`'s source map output (`Emitter` with a `JsWriter` that has a `srcmap` buffer; `SourceMap::build_source_map`), converted to `oxc_sourcemap::SourceMap` through its JSON text. The plugin returns the joined map of its steps and React Compiler from `transform` (only in `NativeMode::Dev` with `maps`). The lowering step gives its own map; `lowered_map` joins it with Rolldown's chunk map.
- [ ] **Step 4: Run.** Expected: `7 passed`, and `native_swc` passes (production is unchanged: the bundle id test of `tests/native.rs` still passes).
- [ ] **Step 5: Facts file.** A step whose map cannot be made or joined: record "Refuted" with the step; Tasks 26 and 27 are not built; `NativeDevOptions::maps` stays false; `/symbolicate` answers 404 (Task 13). No stop. A step that maps only to the line (no exact column): record "Changed: lines only"; stage 3 is built.
- [ ] **Step 6: All checks, then commit.** `git commit -m "Build: fact N6, source maps of the native dev chunk through the SWC steps and the lowering step"`.

**PR group 1 (Tasks 1 to 7): the base and the facts.**

---

## Part B: stage 1 (native dev on the loopback address, with full reload)

Part B starts only when the facts file has "Proved" or "Changed" for N1 and N2, and N5 did not stop. First step of the part: `git merge web-dev-5d` (Global Constraints).

### Task 8: The dev mode of the native build: env files, `Build::NativeDev`

**Files:**
- Modify: `crates/ferrobase-build/src/native/mod.rs`, `crates/ferrobase-build/src/env.rs` (a unit test, and the env files of dev mode), `crates/ferrobase-build/src/react_compiler.rs`, `crates/ferrobase-build/tests/native_dev.rs` (create), `crates/ferrobase-build/tests/native.rs`

**Interfaces:**
- Consumes: `EnvMode` and `client_defines(target, app_name, public, mode)` of 5d Task 11 (`env.rs`, both `pub(crate)`); `react_compiler::Build::{Web, Native, WebDev}`; `NativeMode` and the prelude tokens `__DEV_VALUE__` and `__NODE_ENV_VALUE__` (Task 2).
- Produces: `react_compiler::Build::NativeDev` (the step's cache key has it; `STEP_VERSION` grows by 1); the native dev build reads the env files of `EnvMode::Development`. No new function for the defines: `client_defines(ClientTarget::Native(platform), .., EnvMode::Development)` is the one place of `__DEV__` and `process.env.NODE_ENV` for native, and Task 2 uses it already. The prelude does not change here (Task 2 did it). Task 2 already reads the env files with `EnvMode::Development` (`DevNative::start`), so `a_dev_build_reads_the_development_env_files` is a guard with no red run: record it so. The chunk is ESM with the dead-code step (ruling R18): a test that reads a value in the chunk reads a value that app code uses (an unused value is dropped).

- [ ] **Step 1: Tests.**
  - A unit test in `env.rs` (`env` and `EnvMode` are `pub(crate)`, so an integration test cannot reach them): `the_defines_of_a_native_target_by_mode` (`client_defines(Native(Ios), .., Development)` has `__DEV__` = `true` and `process.env.NODE_ENV` = `"development"`; `Production` has `false` and `"production"`). This test is a guard: it passes before the code of this task, because the function exists. Record that in the task report; it has no red run.
  - `tests/native_dev.rs` (they fail to compile: `Build::NativeDev` does not exist): `a_dev_build_reads_the_development_env_files` (`.env.development` gives `FERROBASE_PUBLIC_X` in the chunk; `.env.production` does not); `a_secret_of_env_local_is_not_in_the_chunk`; `the_compiler_cache_of_dev_is_not_the_cache_of_production` (a `build-native` run and a `DevNative` start on one cache directory: the second has cache misses for each compiled file).
  - `tests/native.rs`: the recorded bundle ids of the fixture do not change (the test that exists; run it).
- [ ] **Step 2: Run; expect the compile error.** `$CARGO test $M -p ferrobase-build --test native_dev`.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run.** `$CARGO test $M -p ferrobase-build --lib env:: && $CARGO test $M -p ferrobase-build --test native_dev --test native --test native_dev_facts`. Expected: all pass.
- [ ] **Step 5: All checks, then commit.** `git commit -m "Build: the development env files of the native build and Build::NativeDev"`.

### Task 9: `DevNative`, the native engine of the product

**Files:**
- Modify: `crates/ferrobase-build/src/native/dev.rs`, `native/dev_stubs.rs`, `native/mod.rs`, `native/resolve.rs`, `crates/ferrobase-build/src/lib.rs` (re-exports), `crates/ferrobase-build/tests/native_dev.rs`

**Interfaces:**
- Consumes: Task 2's types; `dev.rs` of 5d: `PageChange`, `OBSERVER`, `payload_url(engine: u64, file: &str) -> String`, the asset sink (`AssetSink::memory()`).
- Produces (final):

```rust
// native/dev.rs
/// The lowered text of one build, as a phone gets it after the head line.
pub struct NativeDevBundle { pub build_text: Arc<str>, pub map: Option<Arc<str>> }
/// Why `bundle` has no text.
#[derive(Debug, thiserror::Error)]
pub enum BundleError {
    /// No build of this engine was good. The errors of the last task.
    #[error("the native build failed")] NoGoodBuild(Vec<Diagnostic>),
    #[error(transparent)] Lower(#[from] BuildError),
}
// `NativeTask::page_change` is a field of the struct (Task 2); this task fills it by the rule of 5d spec 10.
impl DevNative {
    pub fn platform(&self) -> Platform;
    /// Reads the routes again and builds everything in the same engine.
    pub async fn full_build(&self) -> Result<NativeTask, BuildError>;
    /// The lowered text of the last good build. The lowering step runs one time for one build: a second call, also
    /// one that comes while the first runs, gets the same `Arc`.
    pub async fn bundle(&self) -> Result<Arc<NativeDevBundle>, BundleError>;
    pub async fn remove_client(&self, client: &str);
    pub fn module_files(&self) -> BTreeSet<PathBuf>;
    pub fn fast_refresh(&self) -> bool;
    /// How many times the lowering step ran for a whole chunk (feature `test-support`).
    #[cfg(feature = "test-support")] pub fn lowerings(&self) -> usize;
}
/// The first line of each bundle answer (spec 8). Each value is written as a JSON string.
pub fn head_line(session: &str, build: u64, platform: Platform, client: &str, secret: &str) -> String;
// native/dev_stubs.rs
pub(crate) const HMR_CLIENT_STUB: &str = "\0ferrobase-hmr-client-stub";
/// True for a resolved path that is React Native's HMR client (`…/react-native/Libraries/Utilities/HMRClient.js`).
pub(crate) fn is_hmr_client(resolved: &Path) -> bool;
/// The text of the stub: a default export with `setup`, `enable`, `disable`, `registerBundle`, `log` and
/// `unstable_notifyFuseboxConsoleEnabled`, each with an empty body.
pub(crate) fn hmr_client_stub() -> &'static str;
```

- [ ] **Step 1: Tests (they fail to compile).** `tests/native_dev.rs`:
  - `the_bundle_is_lowered_one_time_for_one_build`: two `bundle()` calls joined with `tokio::join!` give `Arc::ptr_eq` texts, and `lowerings() == 1`; after a `change`, a new call gives another text and `lowerings() == 2`.
  - `a_change_with_no_bundle_request_runs_no_lowering`: three changes, then `lowerings() == 0`.
  - `a_failed_first_build_has_no_bundle`: a broken `app/index.tsx` at start: `bundle()` is `Err(NoGoodBuild(errors))` with `syntax_error`; after the fix it is `Ok`.
  - `a_failed_later_build_keeps_the_last_good_bundle`: the text of `bundle()` after a failed change is the text before it.
  - `a_syntax_error_then_its_fix`, `a_module_deleted_under_an_importer_fails_and_its_restore_builds` (as 5d Task 12 names them, on the native engine).
  - `a_full_build_reads_a_new_route`: `app/extra.tsx` with `MARKER_EXTRA`; `full_build()`; the bundle holds the marker.
  - `the_stub_replaces_the_hmr_client`: the chunk holds the stub's id and not the text `register-entrypoints` (a string of the stock client).
  - `the_stub_has_each_function_of_the_stock_hmr_client`: an Oxc parse of the fixture's `node_modules/react-native/Libraries/Utilities/HMRClient.js` gives the method names of the exported `HMRClient` object; each is in the stub. A missing file fails the test with "React Native has no module at Libraries/Utilities/HMRClient.js: the stub rule of spec 8 must change".
  - `the_head_line_is_one_line_of_valid_javascript`: `head_line("s\"x", 3, Ios, "c", "k")` has no line end but the last, and QuickJS evaluates it to an object with the five values.
  - `with_no_client_the_task_says_what_a_client_would_get` (the observer client, as 5d Task 12).
  - `an_asset_of_a_changed_module_is_in_the_output` (`assets` has the key that the module's registration names).
- [ ] **Step 2: Run; expect the compile error.** `$CARGO test $M -p ferrobase-build --features test-support --test native_dev`.
- [ ] **Step 3: Implement.** `bundle()`: a `tokio::sync::Mutex<Option<(u64, Arc<NativeDevBundle>)>>` keyed by a counter of good builds; the lowering (`lower` of Task 2: the text for Hermes of the ESM form and block scoping, one SWC pass) runs inside `tokio::task::spawn_blocking` while the mutex is held, so a second caller waits and then reads the kept value. `resolve.rs`: after the normal resolve, `is_hmr_client(&path)` gives `HMR_CLIENT_STUB`; the plugin's `load` answers it. The observer client is registered at start. Remove `#[doc(hidden)]` from `DevNative` and from the re-exports of `lib.rs`, and add `NativeDevBundle`, `BundleError` and `head_line` to them (and `lower_mapped` of Task 7, when N6 is proved). Three parts that Task 2 left out: the assets of `NativeDevOutput` (empty in part A), the importer search of a `SHIMMED_EXPORT` (5d `exports::explain`; in part A a shim is only a warning), and the full build after a deleted module (5d `DevWeb::change`).
- [ ] **Step 4: Run.** Expected: all tests of `native_dev` and `native_dev_facts` pass.
- [ ] **Step 5: All checks, then commit.** `git commit -m "Build: DevNative, the native dev engine with the lowering step at a bundle request"`.

### Task 10: The native style module in dev mode (stage 1)

**Files:**
- Modify: `crates/ferrobase-build/src/native/mod.rs`, `crates/ferrobase-build/src/uniwind.rs`, `crates/ferrobase-build/tests/native_dev.rs`, `crates/ferrobase-build/tests/uniwind_native.rs`

**Interfaces:**
- Consumes: the native style module of part 5b (read `uniwind.rs` and the `load` hook of the native plugin that serves it; record its id and its inputs in the task report before the tests); 5d fact R12 (a changed file maps to each module that named it, or a directory above it, as a transform dependency); `PluginContext::add_watch_file`.
- Produces: in `NativeMode::Dev`, the `load` of the style module names each of its inputs as a watch file: the CSS entry, each file that it reads, and each class-scan directory of Tailwind. So a batch with one of these paths makes the style module again in the same task, with no call of the session. No new public name.

- [ ] **Step 1: Tests (they fail: the patch has no style module).**
  - `a_new_class_in_a_component_makes_the_style_module_again`: register `c1`; add the class `pt-[37px]` to `app/styled.tsx`; the patch's `changed_ids` has the id of the style module, and the patch code holds `37`.
  - `a_change_with_no_new_class_does_not_change_the_style_module`: a text change in the same file: `changed_ids` has no style module id (the same text gives no update, 5d fact R4). This test is a guard: it passes before the code of this task. It has no red run; record that in the task report.
  - `a_css_entry_change_makes_the_style_module_again` (`global.css`: a new theme value is in the next bundle).
  - `a_style_error_is_a_build_error` (a CSS syntax error: `build` is `Err` with the CSS file and line; the fix builds).
  - `uniwind_native.rs`: `the_dev_style_module_is_the_reference_of_uniwinds_metro_dev_mode` (the expected file is made by `tools/uniwind-metro-reference` in dev mode; add the script flag `--dev` and commit the expected file `tests/fixture-uniwind-expected/native-dev.<platform>.js`).
- [ ] **Step 2: Run; expect the failures.** `$CARGO test $M -p ferrobase-build --test native_dev style` and `--test uniwind_native dev`.
- [ ] **Step 3: Implement.** When Rolldown runs the `load` of a virtual module again for a watch file change only through `transform` dependencies, give the dependencies from the `transform` hook of the style module instead; record which hook worked.
- [ ] **Step 4: Run.** Expected: all pass; the production tests of `uniwind_native.rs` do not change.
- [ ] **Step 5: All checks, then commit.** `git commit -m "Build: the native style module follows its inputs in dev mode"`.

### Task 11: The native shell

**Files:**
- Create: `crates/ferrobase-build/src/native/dev_shell_head.js`, `crates/ferrobase-build/src/native/dev_shell.js`, `crates/ferrobase-build/tests/native_dev_shell.rs`
- Modify: `native/dev_stubs.rs`, `native/mod.rs`, `native/entry.rs`, `tools/dev-client/tsconfig.json`, `tools/dev-client/types.d.ts`, `crates/ferrobase-build/tests/native_dev_facts.rs`

**Interfaces:**
- Consumes: the shell contract of 5d (`tools/dev-client/types.d.ts`, `FerrobaseDevShell`: `client`, `build`, `send(frame)`, `load(url)`, `reload(reason)`, `showError(kind, errors)`, and `applyJs`, which the runtime sets in stage 2); the reconnect of the 5d shell (`crates/ferrobase/src/dev/shell.js`: one fixed delay of 1 s, the same client id); the frames of 5d spec 13; `head_line` (Task 9); `react-native`'s `DevSettings`, `LogBox`, `WebSocket`, `fetch`, and `react-native/Libraries/Core/Devtools/getDevServer`.
- Produces:
  - `dev_shell_head.js` (phase 1, added to the prelude after its own text; no import, no React Native): reads `globalThis.__FERROBASE_DEV__`, makes `globalThis.__ferrobase_dev__ = { client, session, build, platform, queue: [], send, reload, load, showError, connect: null }`. So the object has each member that `FerrobaseDevShell` requires, before the runtime runs. `send` pushes to `queue` (at most 256 `log` frames: the oldest `log` frame is dropped; other frames are never dropped). `reload`, `load` and `showError` before phase 2 keep the call and run it at `connect`.
  - `dev_shell.js` (phase 2, the module `virtual:ferrobase-dev-native-shell`): exports nothing; at its top level it calls `globalThis.__ferrobase_dev__.connect = start` and `start({ DevSettings, LogBox, WebSocket: globalThis.WebSocket, fetch: globalThis.fetch, setTimeout: globalThis.setTimeout, origin: getDevServer().url, console })`. `start` takes its parts as one argument, so a test gives stand-ins.
  - What `start` does: opens `ws(s)://<origin host>/__ferrobase/dev/ws`; on open sends `hello` (`client`, `session`, `build`, `platform`, `secret`, and `fingerprint` when `readFingerprint()` gives a text), then the queue; wraps `console.log`, `info`, `warn`, `error`, `debug` (the first function still runs; the text of each argument is joined with a space, an object as `JSON.stringify` in a `try`, cut to 4,096 characters); `reload` calls `DevSettings.reload()` one time for one build number; `load(url)` is `fetch(origin + url, { headers: { 'X-Ferrobase-Dev-Secret': secret } })`, then `globalThis.globalEvalWithSourceUrl(text, origin + url)` when it exists, else `(0, eval)(text + '\n//# sourceURL=' + origin + url)`; frames from the server: `ready` (its `error`, when set, as `error`), `reload`, `error`, `clear`, `update` (stage 1: `reload`); `showError('update', errors)` (the runtime calls it for a module that throws in an update) is `LogBox.addException({ …, isFatal: false })` with the text of the first error (Task 16 gives the full LogBox form; Task 23 uses it); a closed socket: a new socket with the same client id after one fixed delay, `RECONNECT_MS = 1000`, through the `setTimeout` of the parts (the 5d shell has the same one delay; there is no delay table); a close with the code 4003 (the secret of this bundle is not the server's: the dev server started again) is `reload('secret')` and no new socket.
  - `readFingerprint()`: the runtime version of One's updates module (`require('one').Updates?.runtimeVersion` in a `try`); not a text: `undefined`.
  - `native/dev_stubs.rs`: `pub(crate) const SHELL_HEAD: &str = include_str!("dev_shell_head.js"); pub(crate) const SHELL: &str = include_str!("dev_shell.js");` and the resolved id of the module. `entry_module` in dev mode imports `virtual:ferrobase-dev-native-shell` after the entry's React Native set-up import and before the routes.

- [ ] **Step 1: Tests (they fail: the files do not exist).** `tests/native_dev_shell.rs` runs the two files in QuickJS with stand-ins (a `FakeSocket` class that records what was sent and lets the test call `onopen`, `onmessage`, `onclose`; a `fetch` that answers from a map; `DevSettings` and `LogBox` that count calls):
  - `frames_before_the_socket_wait_in_the_queue`: `send({t:'delivered',file:'a'})` before `start`; after `onopen` the socket has `hello` first, then `delivered`.
  - `hello_has_the_platform_the_secret_and_the_build`.
  - `a_console_call_is_a_log_frame_and_still_reaches_the_console`.
  - `a_long_message_is_cut_and_the_queue_drops_the_oldest` (a message of 1,000,000 characters is 4,096 in the frame; 300 `log` frames before the socket leave 256, and a `delivered` frame among them stays).
  - `a_console_call_inside_send_does_not_loop` (the socket stand-in calls `console.log` in `send`: one frame, no stack overflow).
  - `a_reload_frame_calls_devsettings_reload`; `a_reload_frame_is_applied_one_time_for_one_build` (two `reload` frames of build 4: one call).
  - `load_sends_the_secret_and_runs_the_text_with_a_source_url` (the fetched text sets `globalThis.__ran`; the request has the header; an error that the text throws has the URL in its stack).
  - `a_failed_load_rejects` (a 403 answer rejects, and the runtime's caller reloads: assert the rejection).
  - `a_reconnect_keeps_the_client_id` (`onclose`, then the next socket's `hello` has the same `client`; the timer stand-in is called by the test).
  - `a_close_with_4003_reloads_one_time` (`onclose` with the code 4003: one `DevSettings.reload()` call and no new socket; a second close with 4003 gives no second call).
  - `an_update_frame_reloads_in_stage_1`.
  - `the_head_has_each_member_of_the_shell_contract` (after phase 1 only: `client`, `build`, `send`, `load`, `reload` and `showError` have the types of `FerrobaseDevShell`); `show_error_before_phase_2_is_kept_and_runs_at_connect`; `show_error_of_the_kind_update_is_a_logbox_exception_that_is_not_fatal` (one `addException` call with `isFatal: false`, and no `DevSettings.reload()` call).
  - `a_reconnect_uses_the_one_delay` (the `setTimeout` stand-in got one call with 1000; the test calls its function).
  - `native_dev_facts.rs`: `the_shell_module_is_after_react_natives_setup_and_before_the_routes` (the order of three markers in the chunk), `the_prelude_has_the_shell_head_before_the_runtime` (`__ferrobase_dev__ =` is before `new FerrobaseDevRuntime(`).
  The LogBox tests are in Task 16.
- [ ] **Step 2: Run; expect the failure.** `$CARGO test $M -p ferrobase-build --test native_dev_shell`.
- [ ] **Step 3: Write the two files** with JSDoc types and `// @ts-check`; add both to `tools/dev-client/tsconfig.json`; `types.d.ts` gets `FerrobaseDevHead` (`session`, `build`, `platform`, `client`, `secret`), the parts argument of `start`, and the native global as `declare var __ferrobase_dev__: FerrobaseDevShell & FerrobaseNativeShell` (React Native has no `Window`; the `Window` member of 5d stays for the web shell). No `any`: React Native's parts are typed by small local interfaces.
- [ ] **Step 4: Run the tests and the type check.** Expected: all pass; `tsc` has no error.
- [ ] **Step 5: All checks, then commit.** `git commit -m "Build: the native shell of the dev client"`.

### Task 12: The frames, the events, the secret and the terminal line

**Files:**
- Create: `crates/ferrobase/src/dev/secret.rs`, `crates/ferrobase/src/dev/native_log.rs`
- Modify: `crates/ferrobase/src/dev/frames.rs`, `events.rs`, `mod.rs`. No dependency is added: `getrandom` (`=0.3.4`) and `sha2` are dependencies of `crates/ferrobase` already, and `subtle` is NOT added (the comparison is written here)

**Interfaces:**
- Consumes: `ClientFrame`, `ServerFrame`, `PageError`, `parse_client_frame`, `MAX_CLIENT_FRAME` (`frames.rs`); `Event` (`events.rs`); `ferrobase_build::Platform`.
- Produces:

```rust
// frames.rs
/// The platform of a dev client. A `hello` with no `platform` is `Web`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ClientPlatform { #[default] Web, Ios, Android }   // `Ord`: the key of the site's and the clients' maps by engine (Tasks 14, 15)
impl ClientPlatform { pub fn native(self) -> Option<Platform>; pub fn as_str(self) -> &'static str; }
// ClientFrame::Hello gains: #[serde(default)] platform: ClientPlatform, #[serde(default)] secret: Option<String>, #[serde(default)] fingerprint: Option<String>
// New: ClientFrame::Log { level: LogLevel, message: String }
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LogLevel { Log, Info, Warn, Error, Debug }
/// The longest `message` of a `log` frame, in bytes.
pub const MAX_LOG_MESSAGE: usize = 16 * 1024;
/// The longest `fingerprint` of a `hello`, in bytes.
pub const MAX_FINGERPRINT: usize = 128;
// PageError gains: #[serde(skip_serializing_if = "Option::is_none")] frame: Option<String>
// events.rs: Built, Failed, Applied gain `platform: ClientPlatform`; Ready gains `native: Vec<NativeReady>`,
// `addresses: Vec<Address>`, `lan_url`, `tls_url`, `ca_url` (each `Option<String>`, skipped when `None`).
pub struct NativeReady { pub platform: ClientPlatform, pub build: u64, pub state: BuildState }
pub struct Address { pub target: &'static str, pub url: String }
// New events: Event::Bundle { platform, build, bytes: u64, duration_ms: u64, multipart: bool },
// Event::Native { client: String, platform, state: NativeState, fingerprint: Option<String>, warning: Option<String> },
// Event::Log { client: String, platform, level: LogLevel, message: String }
#[serde(rename_all = "lowercase")] pub enum NativeState { Connected, Gone }
// secret.rs
/// The secret of one start of `ferrobase dev` (spec 9): 32 random bytes as base64url text with no padding.
pub struct SessionSecret(String);
impl SessionSecret {
    /// # Errors
    /// The random source of the operating system failed.
    pub fn new() -> std::io::Result<SessionSecret>;
    /// The text, for the head line of a native bundle only.
    pub fn expose(&self) -> &str;
    /// True when `candidate` is the secret. The time does not depend on where the texts differ.
    pub fn matches(&self, candidate: &str) -> bool;
}
impl std::fmt::Debug for SessionSecret { /* prints `SessionSecret(..)` */ }
// native_log.rs
/// The stderr line of a `log` frame: `<platform> <first 8 characters of the client> <level> <message>`, with each
/// control character (also ESC, DEL, U+0080 to U+009F, U+2028, U+2029) as `\x..` or `\u{..}`, and a line end as `\n` text.
pub fn terminal_line(platform: ClientPlatform, client: &str, level: LogLevel, message: &str) -> String;
```

- [ ] **Step 1: Tests (they fail to compile).**
  - `frames.rs`: `a_hello_with_no_platform_is_web`; `a_native_hello_parses_with_its_secret_and_fingerprint`; `a_hello_with_an_unknown_platform_is_refused`; `a_fingerprint_over_the_limit_is_refused`; `a_log_frame_parses`; `a_log_frame_over_the_limit_is_refused` (a message of `MAX_LOG_MESSAGE + 1` bytes is `FrameError`, which closes the socket); `a_log_level_that_is_unknown_is_refused`; `a_page_error_with_a_frame_serializes_it`.
  - `events.rs`: the JSON line of each new event and of `built` with `platform` (the exact text, as the tests of 5d Task 18).
  - `secret.rs`: `two_secrets_differ_and_have_256_bits` (43 characters of the base64url alphabet; 100 secrets are all different); `matches_is_true_only_for_the_secret` (the secret; the secret with one changed character at the start, in the middle and at the end; a shorter text; an empty text; a longer text); `debug_does_not_print_the_secret`.
  - `native_log.rs`: `control_characters_are_escaped` (`"\x1b]0;title\x07"`, `"\x1b[2J"`, `"a\r\nb"`, `"\u{9b}31m"`, `"\u{2028}"`: the line has no byte below 0x20 but none, and no C1 character); `the_line_names_the_platform_the_client_and_the_level`; `a_lone_surrogate_cannot_come_in` (the frame parse refuses text that is not valid UTF-8; assert on `parse_client_frame` with `"\ud800"` in the JSON: serde gives an error or a replacement character, and the line is valid UTF-8).
- [ ] **Step 2: Run; expect the compile error.** `$CARGO test $M -p ferrobase --lib dev::`.
- [ ] **Step 3: Implement.** `matches`: compare the SHA-256 digests of both texts byte by byte with an OR-fold over all 32 bytes (`sha2` is a dependency already), so the length and the place of a difference do not change the time. `ClientFrame` keeps `deny_unknown_fields`.
- [ ] **Step 4: Run.** Expected: all pass, and the frame and event tests of 5d still pass (a web `hello` has no new field).
- [ ] **Step 5: All checks, then commit.** `git commit -m "Dev: the native fields of hello, the log frame, the native events and the session secret"`.

### Task 13: The stock endpoints as pure answers

**Files:**
- Create: `crates/ferrobase/src/dev/native.rs`, `crates/ferrobase/src/dev/multipart.rs`
- Modify: `crates/ferrobase/src/dev/mod.rs`

**Interfaces:**
- Consumes: `guard::protect` (5d); `Diagnostic` (`ferrobase_build`); `Platform`; `axum::body::Body::from_stream`.
- Produces:

```rust
// native.rs
pub const STATUS_BODY: &str = "packager-status:running";
/// True for a path whose last segment ends with `.bundle`.
pub fn is_bundle_path(path: &str) -> bool;
/// The `platform` of a bundle or asset query. `None`: the query has no `platform`.
pub fn query_platform(query: Option<&str>) -> Option<Result<Platform, String>>;
/// The JSON error of spec 7.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BundleErrorBody { #[serde(rename = "type")] pub kind: String, pub message: String, pub errors: Vec<BundleErrorItem> }
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BundleErrorItem { pub description: String, #[serde(skip_serializing_if = "Option::is_none")] pub filename: Option<String>, #[serde(skip_serializing_if = "Option::is_none")] pub line_number: Option<u32>, #[serde(skip_serializing_if = "Option::is_none")] pub column: Option<u32> }
impl BundleErrorBody {
    pub fn bad_platform(given: Option<&str>) -> BundleErrorBody;
    pub fn no_engine(platform: Platform) -> BundleErrorBody;      // the message names `--native <platform>`
    pub fn build_failed(errors: &[Diagnostic]) -> BundleErrorBody; // at most 20 errors
}
/// What a bundle request gets.
pub enum BundleAnswer { Code { head: String, text: Arc<str> }, Error { status: StatusCode, body: BundleErrorBody } }
/// The plain answer.
pub fn plain(answer: BundleAnswer) -> Response;
/// The paths that always answer 404 (spec 7, the last row).
pub fn is_refused_path(path: &str) -> bool;
// multipart.rs
/// The multipart answer: the headers at once; one progress part for each item of `ticks` until `answer` is ready;
/// then the last part. When the client goes, the stream ends and `answer` is dropped.
pub fn multipart(boundary: &str, ticks: impl Stream<Item = ()> + Send + 'static, answer: impl Future<Output = BundleAnswer> + Send + 'static) -> Response;
/// A new boundary: `ferrobase-` and 32 hex characters from the random source.
pub fn boundary() -> std::io::Result<String>;
/// The time between two progress parts of the product.
pub const PROGRESS_INTERVAL: Duration = Duration::from_secs(10);
```

- [ ] **Step 1: Tests (they fail to compile).** Unit tests in both files:
  - `is_bundle_path`: `/index.bundle`, `/.expo/.virtual-metro-entry.bundle`, `/a/b.bundle` are true; `/index.bundle.map`, `/bundle`, `/index.bundlex`, `/x.bundle/y` are false.
  - `query_platform`: `platform=ios&dev=true` is `Some(Ok(Ios))`; `platform=web` and `platform=` are `Some(Err(_))`; `dev=true` is `None`; `platform=ios&platform=android` is `Some(Err(_))` (two values are refused).
  - `the_plain_answer_is_javascript_with_the_head_line_first` (the body is `head` + `text`; `Content-Type: application/javascript; charset=utf-8`; `Cache-Control: no-store`; CORP and `nosniff`).
  - `an_error_answer_is_json_with_its_status`; `a_build_error_body_has_the_file_the_line_and_the_column_relative_to_the_app`; `no_engine_names_the_flag`; `more_than_20_errors_are_cut`.
  - `multipart.rs`: `the_bytes_of_a_multipart_answer_with_no_progress_part` (the exact bytes of spec 7 for a code answer, with a fixed boundary); `one_tick_is_one_progress_part_before_the_last_part` (the test owns the tick channel: it sends one tick, reads the part, then lets the answer future end, and reads the last part and the closing boundary); `an_error_is_a_last_part_with_x_http_status`; `a_multipart_answer_that_the_client_drops_ends_its_stream` (drop the body; a `oneshot` whose sender is inside the answer future reports the drop of the future: the test awaits the receiver's `Err`); `a_boundary_is_new_each_time`.
  - `is_refused_path`: each path of spec 7's last row, with and without a tail; `/ota/v1/manifest` true; `/assets/x.png` false.
- [ ] **Step 2: Run; expect the compile error.** `$CARGO test $M -p ferrobase --lib dev::native dev::multipart`.
- [ ] **Step 3: Implement.** The multipart body is one stream made with `futures_util::stream::unfold` over a `select!` of the tick stream and the answer future. A bundle text that holds the boundary cannot end the part early for React Native's reader only when the boundary line is absent from the text: `boundary()` is random, and `multipart` checks `!text.contains(boundary)`; a hit makes a new boundary impossible after the headers left, so the check is in the caller before the headers: `multipart` takes the boundary, and the session (Task 15) draws one. Keep the check as a `debug_assert!` and a unit test of the caller in Task 15.
- [ ] **Step 4: Run.** Expected: all pass.
- [ ] **Step 5: All checks, then commit.** `git commit -m "Dev: the answers of the stock React Native dev paths"`.

### Task 14: The guard takes lists; the emulator's Host; the site by engine; the secret for native payloads

**Files:**
- Modify: `crates/ferrobase/src/dev/guard.rs`, `crates/ferrobase/src/dev/site.rs`, `crates/ferrobase/src/dev/clients.rs`, `crates/ferrobase/src/dev/session.rs` (the call sites only)

**Interfaces:**
- Consumes: `guard::check(headers: &HeaderMap, port: u16) -> Result<(), StatusCode>` and `guard::protect` (5d); `ferrobase_sync::server::origin_allowed`; `ClientPlatform` and `SessionSecret` (Task 12); of 5d `site.rs`, which holds ONE engine today: `engine: Option<u64>` with one ring of patches, `set_engine(engine)` (it clears all patches), `add_patch(file, code, map)` (no engine), `respond(method, uri, headers)`; `Clients::upgrade(headers, upgrade)` (no peer).
- Produces:

```rust
// guard.rs
/// What one listener accepts (spec 13).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lists {
    /// The port of the listener.
    pub port: u16,
    /// The hosts of `Host` and `Origin`, lowercase, with no port: names, IPv4 literals, IPv6 literals in brackets.
    pub hosts: Vec<String>,
    /// `Some`: only these peer addresses pass (a LAN listener). `None`: each peer passes (the loopback listener).
    pub peers: Option<Vec<IpAddr>>,
}
impl Lists {
    /// The loopback listener: `localhost`, `127.0.0.1`, `[::1]`, and `10.0.2.2` when `android` is true.
    pub fn loopback(port: u16, android: bool) -> Lists;
    /// The origins that the sync upgrade accepts for this listener: `http://<host>:<port>` and `https://<host>:<port>` of each host.
    pub fn sync_origins(&self) -> Vec<String>;
}
/// The checks of 5d spec 17 with the lists of the listener, and first the peer check.
pub fn check(headers: &HeaderMap, lists: &Lists, peer: IpAddr) -> Result<(), StatusCode>;
// site.rs: the site keeps its payloads and its build state BY ENGINE. One engine for each `ClientPlatform`
// (`Web`, `Ios`, `Android`); the session gives each engine its own number, so a payload URL names one engine.
struct EngineSlot {
    /// The number of the engine that runs for this platform (`payload_url(number, file)`).
    number: u64,
    /// The build number of this engine.
    build: u64,
    /// The last `KEPT_PATCHES` (64) patches of this engine, the oldest first.
    patches: VecDeque<Payload>,
    /// The lazy chunks of this engine (web only).
    lazy: BTreeMap<String, Payload>,
}
// DevSite: `engine: Option<u64>` and its ring become `engines: BTreeMap<ClientPlatform, EngineSlot>`.
/// A new engine of `platform`: only the payloads of the old engine of THAT platform go. The payloads of each other
/// platform stay. The number of the engine that runs is no new engine (the rule of 5d).
pub fn set_engine(&mut self, platform: ClientPlatform, engine: u64);
/// Keeps a patch of the engine of `platform`. A patch of a native platform is served only to a request with the
/// header `X-Ferrobase-Dev-Secret` (spec 9).
pub fn add_patch(&mut self, platform: ClientPlatform, file: &str, code: &str, map: Option<(&str, &str)>);
/// The build number of the engine of `platform` (`None`: the session has no such engine).
pub fn build_of(&self, platform: ClientPlatform) -> Option<u64>;
/// Sets the build number of a native engine (the web number comes from `set_build`, as in 5d).
pub fn set_native_build(&mut self, platform: ClientPlatform, build: u64);
pub const SECRET_HEADER: &str = "x-ferrobase-dev-secret";
// clients.rs
/// As 5d, and the peer address of the connection for the guard.
pub async fn upgrade(self: Arc<Self>, headers: HeaderMap, peer: IpAddr, upgrade: WebSocketUpgrade) -> Response;
```

`DevSite::respond` gets the `&SessionSecret`. It finds the slot of a payload path by the engine number of the URL. A payload path of a native slot answers 403 with no header or a wrong one, before it looks for the file (so a wrong secret cannot learn which files exist). The web call sites of 5d become `set_engine(ClientPlatform::Web, n)` and `add_patch(ClientPlatform::Web, ..)`, with no other change. There is no `add_native_patch`.

- [ ] **Step 1: Tests (they fail to compile).** `guard.rs` (the tests of 5d change only in the call: `Lists::loopback(PORT, false)` and a loopback peer, and they still pass):
  - `the_emulator_host_is_only_for_android_on_loopback`: `Host: 10.0.2.2:4320` passes with `loopback(4320, true)` and gets 403 with `loopback(4320, false)`; `Origin: http://10.0.2.2:4320` the same; `10.0.2.2:1` is 403; `10.0.2.20:4320` is 403; `x.10.0.2.2:4320` is 403.
  - `a_listener_with_a_peer_list_refuses_other_peers_first` (a peer outside the list gets 403 also with a good `Host`; a listed peer with a bad `Host` gets 403; a listed peer with a good `Host` passes); `an_ipv4_mapped_peer_is_compared_as_ipv4` (`::ffff:192.168.1.7` is the listed `192.168.1.7`).
  - `the_sync_origins_of_a_listener`.
  - `site.rs` (the tests of 5d change only in the `ClientPlatform::Web` argument, and they still pass): `a_native_payload_needs_the_secret` (no header: 403; a wrong header: 403; the header: 200 and the code; a file that does not exist with no header: 403, not 404); `a_web_payload_needs_no_secret`; `two_secret_headers_are_refused`; `a_web_patch_and_a_native_patch_are_both_served` (engines 1 `Web`, 2 `Ios`, 3 `Android`, one patch each with the same file name `hmr_patch_1.js`: each URL answers its own text); `a_new_native_engine_keeps_the_web_patches` (`set_engine(Ios, 4)`: the iOS URL of engine 2 is 404, and the web and the Android patches still answer 200); `a_new_web_engine_keeps_the_native_patches` (the reverse); `each_engine_has_its_own_ring_of_64` (65 web patches drop the first web patch and no native patch); `the_build_number_is_by_engine` (`set_native_build(Ios, 3)` does not change `build_of(Web)`).
- [ ] **Step 2: Run; expect the compile error.** `$CARGO test $M -p ferrobase --lib dev::guard dev::site`.
- [ ] **Step 3: Implement.** `Host` and `Origin` are parsed as 5d does and then compared with `lists.hosts` (not with `origin_allowed`, whose list is the loopback names only). The router layer of `session.rs` reads the peer from `ConnectInfo<SocketAddr>`: change `axum::serve(listener, router)` in `dev/mod.rs` to `router.into_make_service_with_connect_info::<SocketAddr>()`. The upgrade of `clients.rs` uses the same `check`, with the peer that the router gives it.
- [ ] **Step 4: Run.** `$CARGO test $M -p ferrobase --lib dev:: && $CARGO test $M -p ferrobase --test dev_command --test dev_socket`. Expected: all pass.
- [ ] **Step 5: All checks, then commit.** `git commit -m "Dev: the guard takes the lists of its listener, the site keeps payloads by engine, and a native payload needs the session secret"`.

### Task 15: The session with native engines

**Files:**
- Modify: `crates/ferrobase/src/dev/session.rs`, `clients.rs`, `rules.rs`, `site.rs`, `frames.rs` (the call sites of `page_errors`' file read), `mod.rs`, `crates/ferrobase/src/test_hooks.rs`, `crates/ferrobase/Cargo.toml` (the dev-dependency `tower = "=0.5.3"` with the feature `util`: the version that `Cargo.lock` has already, so the vendored registry has it), `Cargo.toml`
- Create: `crates/ferrobase/tests/dev_native.rs`, `crates/ferrobase/tests/dev_native_socket.rs`

**Interfaces:**
- Consumes: `DevNative` (Task 9), `head_line`; `SessionSecret`, `ClientPlatform`, the new events (Task 12); `native::*`, `multipart::*` (Task 13); `guard::Lists`, the site by engine (`set_engine`, `add_patch`, `build_of`, `set_native_build`) and `Clients::upgrade` with the peer (Task 14); of 5d `clients.rs`, which holds ONE build today: `PageState { build, error, route_errors }` in one `watch::Sender<PageState>`, `set_state(state)`, and the `hello` check `build != state.build`; of 5d: `SessionOptions`, `DevSession::{start, router, events, ready, run, clients, backend_hooks}`, `Clients::{send, ids}`, `rules::{decide, Facts, PageUpdate, Decision}`, `ChannelSource`.
- Produces:
  - `SessionOptions` gains `native: Vec<Platform>` (sorted, no duplicate).
  - `DevSession` holds `BTreeMap<Platform, NativeEngine>` (`engine: DevNative`, `build: u64`, `state: BuildState`, `errors: Vec<Diagnostic>`), the `SessionSecret`, and for each native client its platform.
  - The loop: for one batch, the web task, then one task for each native engine in the order `android`, `ios`, then the styles step of web, then the backend procedure. One `built` or `failed` event for each engine with its `platform`. The classes of 5d decide the work of a native engine as of the web engine: Config makes it new (`DevNative::close`, `start`), Routes is `full_build`, Web is `change`; Public and Server are no work for it.
  - What a native client gets, by `rules::decide` with the facts of its engine. In stage 1, `SessionOptions::fast_refresh` is false for native engines (Task 23 changes it), so a patch is `reload`.
  - Router: `GET /status`; each path with `is_bundle_path`; `/assets/*` with a `platform` in the query; `is_refused_path` (404). `/message`, `/hot` and `/symbolicate` are Tasks 16 and 27; until then they answer 404.
  - The bundle path: takes a lock of the engine that the loop holds while a task of that engine runs (`tokio::sync::RwLock<()>`: the loop writes, a request reads), then `DevNative::bundle()`, then `BundleAnswer::Code { head: head_line(session, build, platform, <a new client id>, secret), text }`, where `build` is the build number of that engine and the client id is made from 16 bytes of `getrandom` in the form that `is_client_id` accepts (lower case hex with four hyphens; no `uuid` crate); the `bundle` event when the body ended.
  - `Clients` keeps the page state BY PLATFORM: `watch::Sender<BTreeMap<ClientPlatform, PageState>>`, `set_state(platform: ClientPlatform, state: PageState)` (the web call sites of 5d give `ClientPlatform::Web`). A `hello` is checked against the state of the platform of ITS client: the `build` of a phone is compared with the build of the engine of its platform, never with the web build. So a phone whose engine has build 3 gets `ready` while the web build is 5; it gets `reload` only when its own engine has another build, and the bundle that it then loads has that build, so the next `hello` gets `ready` (no loop). The error of `ready` is the error of that platform's engine. Each native engine sets its state after each of its tasks. A native `hello` for a platform that has no state cannot come from a bundle of this session: the socket closes with 4003.
  - `Clients`: a `hello` with a native platform is checked with `SessionSecret::matches` before the session and the build; a failure closes the socket with `CLOSE_SECRET = 4003` and registers nothing. A good native `hello` registers the client with the engine of its platform, and gives the `native` event (`connected`; `gone` at the close). A `log` frame gives `native_log::terminal_line` on stderr and the `log` event.
  - `test_hooks.rs` (feature `test-support`): `hold_native_task(platform) -> oneshot::Sender<()>` (the next task of that engine waits for the sender after its build and before the loop lets the lock go); `bundle_ticks() -> mpsc::Sender<()>` (the progress ticks of the next multipart answer come from this channel, not from the interval); `file_reads() -> usize`, the count of files that the dev server read from the disk for a request. Each such read goes through one new function, `dev::read_for_request(path) -> std::io::Result<Vec<u8>>` in `dev/mod.rs`, which adds 1 to the counter in a `test-support` build. The read sites that it replaces: the public file of the web site (`site.rs`), the source lines of `frames::page_errors`, and, in Task 27, the source lines of a code frame of `/symbolicate`. The bundle, a payload and an asset come from memory and have no read site. Tasks 27 and 29 use the same counter.
  - The log has one warning for each platform and each of the query values `dev=false`, `minify=true` and `bytecode=hermes` (spec 7): the session keeps a set of `(platform, value)` that it warned for.

- [ ] **Step 1: Tests (they fail to compile).** `tests/dev_native.rs`, in process, with `ChannelSource`, the event receiver, and an HTTP client on the router (`tower::ServiceExt::oneshot`, from the pinned dev-dependency, with `ConnectInfo` set), on a copy of `e2e-native/fixture` with `native: [Ios, Android]`:
  - `status_answers_the_packager_text`; `with_no_native_engine_status_is_404_and_a_bundle_names_the_flag` (a session with `native: []`).
  - `the_plain_bundle_has_the_head_line_and_the_lowered_text` (line 1 parses as the head; `platform` is the asked one; the body holds `MARKER_HOME`; the `bundle` event has the byte count of the body).
  - `the_multipart_bundle_has_one_progress_part_per_tick` (with `hold_native_task` and `bundle_ticks`: send a change batch, wait for the hook's "held" signal, start the request, send one tick, read the progress part, release the task, read the last part).
  - `a_bundle_request_during_a_task_gets_the_build_of_that_task` (the body has the marker that the held task built).
  - `two_bundle_requests_get_one_lowering` (two requests joined; `lowerings() == 1`; two different client ids in the head lines).
  - `a_dropped_bundle_request_does_not_stop_the_loop` (a request held by the hook is dropped; release; the next batch gives its `built` event).
  - `a_failed_first_build_answers_the_json_error_with_500` (also in the multipart form: `X-Http-Status: 500`); `a_bad_platform_is_400`.
  - `a_change_gives_one_built_for_each_engine` (three events: `web`, `android`, `ios`, each with its build number).
  - `a_new_route_file_is_a_full_build_of_each_engine_and_reload`; `a_config_change_makes_each_engine_new`; `a_style_path_makes_the_native_style_module_again` (the next bundle holds the new value).
  - `an_asset_is_served_by_its_path_with_a_platform_query`; `a_bundle_or_asset_request_cannot_read_a_file` (S13: `/assets/../package.json?platform=ios`, `/assets/%2e%2e/package.json?platform=ios`, an asset name that the engine did not make, `/x.bundle?platform=../ios`: each is 404 or 400, and `file_reads()` is the same before and after the requests).
  - `no_ota_path_is_served` (S21); `the_refused_paths_are_404_not_the_page`.
  - `the_secret_is_only_in_the_head_line` (S7: the test collects every event line, every frame that a web socket and a native socket got, the body of each web file of the site, each error answer, and stderr of the session's log capture: none holds the secret; the head line holds it. Task 26 adds the kept maps of the bundle and of a patch to this test, when stage 3 is built).
  - `the_boundary_is_not_in_the_bundle_text`.
  - `after_a_failed_later_build_a_phone_gets_the_last_good_bundle_and_ready_has_the_error` (spec 16: a good build, then a failed change; the bundle request is 200 with the text of the good build and the head line of the good build number; the `hello` of that client gets `ready` with the `error` of the failed build).
  - `a_production_form_query_gives_one_warning_for_each_platform_and_value` (spec 7: `dev=false`, `minify=true` and `bytecode=hermes` for iOS, each two times, then one for Android: the log capture has three warnings for iOS and one for Android, and each answer is the plain development bundle).
  - `an_asset_request_with_no_platform_goes_to_the_web_site` (spec 7: `/assets/<a file of the web build>` with no `platform` gets the answer of 5d's site, and the same path with `platform=ios` gets the asset of the iOS engine or 404).
  `tests/dev_native_socket.rs` (a WebSocket client of the test on the router):
  - `a_native_hello_with_a_wrong_secret_is_closed` (S5: no secret, a wrong secret, the secret of another session: close code 4003, no frame before it, `Clients::ids()` does not have the client, no `native` event).
  - `a_native_hello_registers_with_the_engine_of_its_platform` (`native` event `connected`; a change gives this client `reload` with the build number of the iOS engine; `applied` from it gives the event with `platform: "ios"`).
  - `two_clients_of_one_platform_have_their_own_ids_and_seq`.
  - `a_native_payload_needs_the_secret` (S6, on the router).
  - `a_log_frame_is_an_event_and_a_safe_line`; `a_log_frame_over_the_limit_closes_the_socket`.
  - `a_web_page_is_not_changed_by_a_native_engine` (a web socket of the same session gets its 5d frames, and `built` of `web` is as before).
  - `a_native_hello_with_the_build_of_its_engine_gets_ready_when_the_web_build_differs` (a unit test of `clients.rs`, with `set_state(Web, build 5)` and `set_state(Ios, build 3)`: an iOS `hello` with build 3 gets `ready`, a web `hello` with build 5 gets `ready`, an iOS `hello` with build 5 gets `reload`, and a web `hello` with build 3 gets `reload`).
  - `a_phone_on_another_engine_build_gets_no_reload_loop` (in the session: a change that only the web engine builds, a file of the class Public, puts the web build ahead of the iOS build; the test plays a phone three times: bundle request, `hello` with the build of the head line: each time `ready`, never `reload`. Then one iOS change while the phone is away: its `hello` with the old build gets exactly one `reload`; the next bundle request has the new build in its head line, and the `hello` with it gets `ready`).
  - Stage 1 has no native patch in the site, so the proof that a web patch and a native patch both stay served is in the site tests of Task 14 here, and in the session test of Task 23.
  - `a_native_client_counts_in_the_limit_of_32_dev_sockets` (spec 9: 31 web sockets and one native socket are open; the next upgrade, web or native, is refused as 5d refuses the 33rd).
- [ ] **Step 2: Run; expect the compile error.** `$CARGO test $M -p ferrobase --features test-support --test dev_native --test dev_native_socket`.
- [ ] **Step 3: Implement,** in the order: options and engines at start (a setup failure of a native engine is a start failure; a build error is `state: failed`); the loop; the router paths; the socket changes. Keep each change of `session.rs` in a new function or a new match arm, so that a merge of `web-dev-5d` has small conflicts.
- [ ] **Step 4: Run.** Also `$CARGO test $M -p ferrobase --features test-support --test dev_session --test dev_socket --test dev_backend` (5d's tests still pass).
- [ ] **Step 5: All checks, then commit.** `git commit -m "Dev: the session runs one native engine for each platform and answers the bundle request"`.

### Task 16: `/message`, `/hot`, reload without JavaScript, and errors in LogBox

**Files:**
- Create: `crates/ferrobase/src/dev/native_sockets.rs`
- Modify: `crates/ferrobase/src/dev/session.rs`, `frames.rs` (`page_errors` fills `frame`), `crates/ferrobase-build/src/native/dev_shell.js`, `crates/ferrobase-build/tests/native_dev_shell.rs`, `crates/ferrobase/tests/dev_native.rs`, `dev_native_socket.rs`

**Interfaces:**
- Consumes: the facts file, N1 (the query of `/message` and `/hot`; if it names the platform); `frames::page_errors(app, errors) -> Vec<PageError>` and `SourceLine` (5d); `Clients`; the shell's `start` parts (`LogBox`).
- Produces:

```rust
// native_sockets.rs
pub const MAX_STOCK_SOCKETS: usize = 32;
/// The text of the reload frame of React Native's packager connection.
pub const RELOAD_FRAME: &str = r#"{"version":2,"method":"reload"}"#;
/// The `/message` and `/hot` sockets of the binaries.
pub struct StockSockets { /* … */ }
impl StockSockets {
    pub fn new() -> Arc<StockSockets>;
    /// Accepts the upgrade of `/message`. `platform` is from the query when N1 found that the query names it.
    pub async fn message(self: Arc<Self>, platform: Option<Platform>, upgrade: WebSocketUpgrade) -> Response;
    /// Accepts the upgrade of `/hot`, sends nothing, and reads and drops each frame.
    pub async fn hot(self: Arc<Self>, upgrade: WebSocketUpgrade) -> Response;
    /// Sends `RELOAD_FRAME` to each `/message` socket of `platform` (and to each socket with no platform). The count.
    pub fn reload(&self, platform: Platform) -> usize;
    /// Resolves when `count` `/message` sockets are open (tests).
    pub async fn until_message_sockets(&self, count: usize);
}
/// The code frame of an error: at most five lines, `> ` before the line of the error, a caret line under the column.
pub fn code_frame(lines: &[SourceLine], line: u32, column: Option<u32>) -> String;
```

  - The session's reload rule (spec 16, ruling R13): a `reload` decision for the engine of platform `p` goes to each dev socket of `p`; when `p` has no dev socket, `StockSockets::reload(p)`.
  - The shell: `error` of the kinds `build` and `backend` calls `LogBox.addException({ message: text, originalMessage: text, name: 'SyntaxError', componentStack: [], stack: [], id: -1, isFatal: true, isComponentError: false })` with `text` = `SyntaxError: <file>: <message> (<line>:<column>)\n\n<frame>` for the first error, and one more line "and <n> more errors" when there are more; `schema` calls `console.warn` with the message and the command; `clear`, `update` and `reload` call `LogBox.clearAllLogs()` when an error entry of the shell is up.

- [ ] **Step 1: Tests (they fail to compile).**
  - `native_sockets.rs`: `the_code_frame_marks_the_line_and_the_column`; `the_33rd_message_socket_is_refused_with_503`; `the_33rd_hot_socket_is_refused_with_503` (the limit of `/hot` is its own 32: 32 `/message` sockets do not use it); `a_message_frame_over_64_kib_closes_the_socket`; `a_hot_frame_over_64_kib_closes_the_socket`.
  - `tests/dev_native.rs`: `a_failed_first_build_then_the_fix_reloads_by_message` (a session that starts with a broken `app/index.tsx`; a `/message` socket of the test; the fix batch; the socket gets `RELOAD_FRAME`; the next bundle request is 200); `a_second_failure_after_the_fix_shows_in_logbox` (a native dev socket is now connected: the failure gives it an `error` frame with `frame` text, and the `/message` socket gets nothing); `reload_goes_to_message_only_when_the_platform_has_no_dev_socket` (iOS has a dev socket, Android has only `/message`: a route change gives `reload` on the iOS dev socket and `RELOAD_FRAME` on the Android `/message` socket, and the iOS `/message` socket gets nothing; when N1 found no platform in the query, each `/message` socket gets the frame and the test asserts that); `the_hot_socket_gets_no_frame` (a `/hot` socket; a change; a second change; then the test closes the socket and reads: no frame came before the close).
  - `tests/dev_native_socket.rs`: `a_native_hello_with_the_secret_of_an_earlier_session_is_closed_with_4003` (two sessions in one test: the second refuses the secret of the first with 4003, sends no frame, and its `/message` sockets get nothing; the shell's answer to that code is Task 11's `a_close_with_4003_reloads_one_time`).
  - `tests/native_dev_shell.rs`, with the real `LogBoxData` of the fixture (`node_modules/react-native/Libraries/LogBox/Data/LogBoxData.js` and `parseLogBoxLog.js`, stripped of Flow by `native::swc::strip_flow`, run in QuickJS with stand-ins for their imports): `a_build_error_is_a_syntax_entry_of_logbox` (after the `error` frame, `LogBoxData` has one log with `level === 'syntax'`, and its `codeFrame.fileName` is the file of the error); `clear_removes_the_entry`; `a_schema_error_is_a_warning`; `an_update_after_an_error_clears_it`. When the stripped modules cannot run in QuickJS, the test runs `parseLogBoxException` of `parseLogBoxLog.js` alone (the function that decides the level) and asserts `level === 'syntax'`; record which form is used.
- [ ] **Step 2: Run; expect the compile error.**
- [ ] **Step 3: Implement.** `page_errors` builds `frame` from the `source` lines that it reads now.
- [ ] **Step 4: Run.** The tests of Tasks 11, 15 and 16.
- [ ] **Step 5: All checks, then commit.** `git commit -m "Dev: the message and hot sockets, reload with no JavaScript, and build errors in LogBox"`.

### Task 17: The backend procedure for phones

**Files:**
- Modify: `crates/ferrobase/src/dev/session.rs` (the origin list of the sync upgrade), `crates/ferrobase/tests/dev_backend.rs`
- Create: `client/tests/dev-restart.test.ts`

**Interfaces:**
- Consumes: `guard::Lists::sync_origins`; `ferrobase_sync::server::upgrade_on` and its origin list (5d Task 10); the backend procedure of 5d Task 24; of the client: `connect`, `sqliteQueue(open)` (`client/src/sqlite-queue.ts`), the SQL adapter over `node:sqlite` that the tests of part 2c use (read `client/tests/` for its helper), and the helper of the client tests that starts a `ferrobase` binary and reads its stdout lines.
- Produces: the sync hub has ONE origin list (`upgrade_on` checks `origin_allowed(origin) || hub.allowed_origins`), so a list for each listener is not possible in the hub. The rule: (1) the guard of each listener runs first and applies the list of that listener to `Host` and `Origin`, also for `/ws`; (2) the hub gets the union of `Lists::sync_origins()` of all listeners of the session. The session gives that union at each new hub, also to the hub that the backend procedure makes after a restart. No `--allow-origin` exists for `dev`. In this task the session has one listener; Task 29 adds the LAN list to the union and has the test of two listeners.

- [ ] **Step 1: Tests (they fail).**
  - `dev_backend.rs`: `a_sync_upgrade_with_the_emulator_origin_is_accepted_with_native_android` (`Origin: http://10.0.2.2:<port>`, `Host: 10.0.2.2:<port>`: 101); `…_is_refused_with_no_native_android` (403); `a_phone_client_resumes_after_a_server_change` (a sync client with no `Origin`: socket closed with 1012, `resumed: true`); `a_schema_version_change_sends_reload_to_a_native_client` (a native dev socket gets `reload`); `the_hub_of_a_restarted_backend_keeps_the_origin_list` (after `backend restarted`, the upgrade with the emulator origin is still 101). Red runs: `a_phone_client_resumes_after_a_server_change` can pass before the code (5d accepts a socket with no `Origin`): it is a guard, and the task report records that it has no red run.
  - `client/tests/dev-restart.test.ts` (Node 26; it starts `target/debug/ferrobase dev` on a copy of `e2e/fixture-dev` with `--port 0`, reads the `ready` line, and waits on `backend` event lines; no timer):
    - `an entry of the old schema that the new schema accepts is applied one time`: connect with a SQLite queue; go offline (close the socket through the client's test seam); write a note; change a rule in `schema.ts` (a new schema version, no table change); wait for `backend restarted`; make a NEW client on the same queue store (the app after its reload); it gets `ready` with `resumed: false`; the note is on the server one time; the store has no entry.
    - `an entry of the old schema that the new schema refuses leaves the store with its code`: as above, but the schema change makes the write invalid (a rule that refuses each insert of `notes`): the new client's write ends as a refusal with the server's code, the app's refusal callback gets it, and the store has no entry.
    - The two client tests can pass at once, because the client of part 2c may have the behaviour already. Then they are guards with no red run: record it, and that the client needed no change.
- [ ] **Step 2: Run; expect the failures.** `$CARGO test $M -p ferrobase --features test-support --test dev_backend` and `sh -c 'cd /Users/nas/code/ferrobase-5e/client && pnpm exec vitest run tests/dev-restart.test.ts'` (the command of the client's test script; read `client/package.json`).
- [ ] **Step 3: Implement** the origin list. The client needs no change when both client tests pass; a failure there is a defect of the rule of spec 18: fix it in `client/src/` at its cause and name the change in the task report.
- [ ] **Step 4: Run.** Expected: all pass.
- [ ] **Step 5: All checks, then commit.** `git commit -m "Dev: the backend procedure for phones, with the store of an old schema"`.

### Task 18: The command `ferrobase dev --native`

**Files:**
- Modify: `crates/ferrobase/src/main.rs`, `crates/ferrobase/src/dev/mod.rs`, `crates/ferrobase/tests/dev_command.rs`, `README.md`

**Interfaces:**
- Consumes: `DevArgs`, `dev(args)` (5d Task 25); `SessionOptions::native`; `Event::Ready` with `native` and `addresses`.
- Produces: `DevArgs` gains `native: Vec<Platform>`. The CLI flag `--native <ios|android>` (repeatable; a platform two times is a usage error). `Ready::addresses`: `{"target": "ios-simulator", "url": "http://localhost:<port>"}`, `{"target": "android-emulator", "url": "http://10.0.2.2:<port>"}`, `{"target": "android-usb", "url": "http://localhost:<port>"}` for the platforms that are set. The log at start names `ferrobase dev device` and, when the port is not 8081, the three ways of spec 12.

- [ ] **Step 1: Tests (they fail: the flag does not exist).** `dev_command.rs` (the binary, on a copy of the fixture, reading stdout lines): `native_ios_gives_a_ready_line_with_the_engine_and_the_addresses`; `status_answers_on_the_binary`; `a_file_write_gives_a_built_line_for_each_engine`; `native_two_times_the_same_platform_is_a_usage_error` (exit 2); `the_help_of_native_starts_with_experimental`; `dev_starts_no_program` (S18: the test runs the binary with `PATH` set to a directory that holds only failing stand-ins named `adb`, `xcrun`, `security`, `open`, `node`, each of which writes a line to a file; after `ready`, a file write and its `built` lines, the file does not exist); `a_host_of_the_emulator_passes_only_with_native_android` (a raw request with `Host: 10.0.2.2:<port>`).
- [ ] **Step 2: Run; expect the failures.** `$CARGO test $M -p ferrobase --test dev_command native`.
- [ ] **Step 3: Implement.** The help text of `--native` starts with "Experimental:". README: a first section "Native dev mode (experimental)" with the flag and the addresses.
- [ ] **Step 4: Run.** Expected: all pass.
- [ ] **Step 5: All checks, then commit.** `git commit -m "Dev: ferrobase dev --native (experimental)"`.

### Task 19: `ferrobase dev device`

**Files:**
- Create: `crates/ferrobase/src/dev/device.rs`
- Modify: `crates/ferrobase/src/main.rs`, `crates/ferrobase/src/dev/mod.rs`, `crates/ferrobase/tests/dev_command.rs`, `README.md`

**Interfaces:**
- Consumes: clap. The `Dev` command becomes a command with an optional subcommand: `#[command(subcommand_negates_reqs = true, args_conflicts_with_subcommands = true)] Dev { #[command(subcommand)] command: Option<DevCommand>, #[command(flatten)] run: DevRunArgs }` (`DevRunArgs` holds the flags that `Dev` has now; `--app` and `--data` stay required with no subcommand).
- Produces:

```rust
// device.rs
/// How `dev device` and `dev trust` run a program: the name and the argument list. No shell.
pub trait Runner { fn run(&self, program: &str, args: &[&str]) -> std::io::Result<Output>; }
pub struct Output { pub status: i32, pub stdout: String, pub stderr: String }
/// The runner of the product (`std::process::Command`).
pub struct SystemRunner;
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DeviceResult { pub platform: &'static str, pub id: String, pub name: String, pub action: String, pub ok: bool, #[serde(skip_serializing_if = "Option::is_none")] pub message: Option<String> }
pub struct DeviceArgs { pub app: Option<PathBuf>, pub port: u16, pub platforms: Vec<Platform>, pub ios_bundle_id: Option<String>, pub json: bool }
/// A serial or a UDID: 1 to 128 characters of `[A-Za-z0-9._:-]`, and the first is not `-`.
pub fn is_device_id(text: &str) -> bool;
/// A bundle id: 1 to 255 characters of `[A-Za-z0-9.-]`, and the first is not `-`.
pub fn is_bundle_id(text: &str) -> bool;
/// The devices of `adb devices` output in the state `device`.
pub fn parse_adb_devices(stdout: &str) -> Vec<String>;
/// The booted simulators of `xcrun simctl list devices booted --json`: (udid, name).
pub fn parse_simctl(stdout: &str) -> Result<Vec<(String, String)>, serde_json::Error>;
/// Does the work of spec 12 with `runner`. The results, in the order android, ios.
pub fn device(args: &DeviceArgs, runner: &dyn Runner) -> anyhow::Result<Vec<DeviceResult>>;
/// The exit code: 0 when each result is ok, else 1.
pub fn exit_code(results: &[DeviceResult]) -> u8;
```

- [ ] **Step 1: Tests (they fail to compile).** Unit tests with a `FakeRunner` that records each call and answers from a table:
  - `adb_reverse_runs_for_each_device_in_the_state_device` (the output of `adb devices` with one `device`, one `offline`, one `unauthorized`: one `reverse` call with the arguments `["-s", "<serial>", "reverse", "tcp:8081", "tcp:8081"]`).
  - `simctl_writes_rct_js_location_for_each_booted_simulator` (the exact argument list: `["simctl", "spawn", "<udid>", "defaults", "write", "<bundle id>", "RCT_jsLocation", "localhost:8081"]`).
  - `with_no_bundle_id_the_simulators_are_skipped_with_a_message`; `the_bundle_id_comes_from_package_json` (`ferrobase.iosBundleId`); `the_flag_wins_over_package_json`.
  - `a_program_that_is_not_installed_is_an_empty_list_with_a_message` (the runner gives `ErrorKind::NotFound` for `adb`: the iOS half still runs).
  - `a_failed_action_is_exit_1`; `no_device_is_exit_0`.
  - `an_argument_with_shell_characters_is_refused` (S17: a serial `emulator-5554; rm -rf ~` from a fake `adb devices` output gives a result with `ok: false` and no `reverse` call; a bundle id `a b`, `$(x)`, `-x` from the flag is a usage error; a UDID with a space is skipped; the `Runner` never gets a program name other than `adb` and `xcrun`).
  - `the_json_output` (the exact text for two results); `the_plain_output_has_one_line_for_each_device` (with no `--json`: the exact lines for one ok result, one failed result with its message, and the line for no device).
  - `dev_command.rs`: `dev_device_with_no_app_and_no_data_is_accepted` (the binary with a `PATH` of two stand-in scripts that print fixed outputs: exit 0 and one JSON object); `dev_with_no_subcommand_still_needs_app_and_data` (exit 2).
- [ ] **Step 2: Run; expect the compile error.** `$CARGO test $M -p ferrobase --lib dev::device`.
- [ ] **Step 3: Implement.** `SystemRunner` uses `Command::new(program).args(args).stdin(Stdio::null())`; never `sh -c`.
- [ ] **Step 4: Run, and one real run.** With the simulator booted by `e2e-native/spike/dev-spike.sh` held open is not possible (the lock); instead add to `run-dev.sh` of Task 21 the call of `target/release/ferrobase dev device --port 8081 --ios-bundle-id org.ferrobase.e2e.fixture --json` in place of the hand-written `defaults write` and `adb reverse`: the device proof of this command is Task 21.
- [ ] **Step 5: All checks, then commit.** `git commit -m "Dev: ferrobase dev device sets up running simulators and Android devices"`.

### Task 20: The client takes its default server from the bundle's origin

**Files:**
- Create: `client/src/dev-server.ts`, `client/src/dev-server.native.ts`, `client/tests/dev-server.test.ts`
- Modify: `client/src/index.ts`, `client/package.json` (the `exports` map, when the native file needs an entry), `e2e-native/fixture/lib/` (the file that makes the connection: read it and name it in the report)

**Interfaces:**
- Consumes: `react-native/Libraries/Core/Devtools/getDevServer` (`{ url: string, bundleLoadedFromServer: boolean }`); `__DEV__`.
- Produces:

```ts
// dev-server.native.ts
/** The dev server that this bundle came from, or null in a production bundle and for an embedded bundle. */
export function devServerUrl(): { http: string; ws: string } | null
// dev-server.ts (web and Node): always null.
export function devServerUrl(): null
/** Pure: the two URLs of a bundle origin (`http://10.0.2.2:8081/` gives `http://10.0.2.2:8081` and `ws://10.0.2.2:8081/ws`). */
export function fromBundleOrigin(url: string): { http: string; ws: string } | null
```

- [ ] **Step 1: Tests (they fail: the files do not exist).** `dev-server.test.ts`: `fromBundleOrigin` for `http://localhost:8081/`, `http://10.0.2.2:8080/`, `http://192.168.1.20:8080/`, `https://192.168.1.20:8443/` (gives `wss`), `http://[fe80::1]:8080/`; `null` for a text that is no URL, for `file:///…` and for a URL with a user part. `devServerUrl()` of `dev-server.ts` is `null`. A test of the native file with a stand-in module for `getDevServer` (the test's module mock helper that the client tests use; read one test that mocks a React Native module): `bundleLoadedFromServer: false` gives `null`.
- [ ] **Step 2: Run; expect the failure.** `sh -c 'cd /Users/nas/code/ferrobase-5e/client && pnpm exec vitest run tests/dev-server.test.ts'`.
- [ ] **Step 3: Implement.** The native function's body is inside `if (__DEV__) { … } return null`, so a production bundle has no `require` of `getDevServer` (the define removes the branch). Add a test in `crates/ferrobase-build/tests/native.rs`: `a_production_bundle_has_no_dev_server_lookup` (the production chunk of a fixture that calls `devServerUrl()` holds no `getDevServer`). The fixture's connection uses `devServerUrl()?.ws ?? <its value of today>`.
- [ ] **Step 4: Run.** The client tests and `$CARGO test $M -p ferrobase-build --test native a_production_bundle_has_no_dev_server_lookup`.
- [ ] **Step 5: All checks (also `pnpm exec tsc --noEmit` in `client`), then commit.** `git commit -m "Client: devServerUrl, the default server of a debug bundle"`.

### Task 21: The device runner of stage 1, CI and the README

**Files:**
- Create: `e2e-native/run-dev.sh`, `e2e-native/maestro/dev-start.yaml`, `dev-reload.yaml`, `dev-error.yaml`, `dev-route.yaml`, `dev-class.yaml`, `dev-server.yaml`, `e2e-native/fixture/lib/dev-helper.ts`, `e2e-native/fixture/packages/notes/` (`schema.ts`, `server.ts`, `migrations/`: a copy of `e2e/fixture-dev/packages/notes`)
- Modify: `e2e-native/fixture/app/dev.tsx` (create it here when Task 5 moved to part C), `e2e-native/fixture/app/_layout.tsx` (a link to the lab screen), `.github/workflows/ci.yml`, `README.md`, `crates/ferrobase/tests/readme.rs`
- Delete: `crates/ferrobase/examples/native_dev_spike.rs`, `e2e-native/spike/`, `e2e-native/maestro/dev-spike*.yaml` (when Task 5 is done; else Task 5 still needs them, and Task 22 deletes them). `e2e-native/lib/wait.sh`, `wait-pid.py` and `wait-test.sh` stay.

**Interfaces:**
- Consumes: `ferrobase dev --native <p> --port 8081`, its event lines; `ferrobase dev device`; the debug binaries; `device_lock`; `lib/wait.sh` (`stream_open`, `app_watch`, `app_unwatch`, `wait_event`; Task 3); `lib/ios.sh`, `lib/android.sh`, `lib/assert-log.py`.
- Produces: `e2e-native/run-dev.sh <ios|android> [flow …]`. The last line is `<platform>: <n> checks ok, <m> failed`; the exit is non-zero when a check failed or a step did not run. The flows of stage 1: `start`, `reload`, `error`, `route`, `class`, `server` (flows 1, 2 in its stage 1 form, 5, 6, 7 in its stage 1 form, 8 of spec 21). Results in `e2e-native/out/run-dev-<platform>/`.

What the runner does:

1. `device_lock`. Builds `target/release/ferrobase` when a source is newer (the caller's `CARGO_HOME`).
2. Makes the app copy `out/run-dev-<platform>/app`: the fixture's sources (not `ios/`, `android/`, `node_modules/`), with `node_modules` as a link to the fixture's. Then the setup check, before a device step: each file that a flow of this run changes or reads is in the copy (`app/dev.tsx`, `lib/dev-helper.ts`, `packages/notes/server.ts`), else `fail_setup "<file> is not in the fixture"`.
3. `stream_open`. Starts `ferrobase dev --app <copy> --data <temp> --port 8081 --native <platform> --insecure-dev-auth --dev-user <the fixture's user>` with `FERROBASE_PUBLIC_E2E_NONCE=<new>`; its stdout goes into the stream. A port in use is `fail_setup` with "another dev server (Metro?) listens on 8081".
4. `wait_event` for `ready`. Starts the device; installs the debug binary clean; runs `ferrobase dev device --port 8081 --platform <p> --ios-bundle-id org.ferrobase.e2e.fixture --json` and checks `ok` of each result.
5. Starts the app, then `app_watch`. `wait_event` for the `bundle` event and the `native` event `connected`.
6. For each flow: the read is started before the file change (`wait_event` runs as a background reader that is started first); then the change (`cp` of a prepared file into the app copy); then the event; then the Maestro flow; then the log window of the step, as `run.sh` reads it. A read for a good build (`built`, `bundle`, `applied`) has the failure filter of the `failed` event of that platform; the flow `error`, which waits for `failed`, has none.
7. Each `wait_event` that returns 1 (the failure filter, `app-ended`, or the end of the server) fails the flow with `WAIT_FAILURE`, and the runner goes to step 8: it does not start the next flow on an app that ended.
8. In an exit trap: `app_unwatch`; stops the server (SIGTERM; its exit code must be 143 in a run with no failure); stops the device that it started; deletes the temp data directory. The exit releases the lock.

- [ ] **Step 1: Write the runner and the flows (the run fails at the setup check of step 2, for the first file that is absent: `lib/dev-helper.ts`, or `app/dev.tsx` when Task 5 moved to part C; no device starts).** The checks of each flow:
  - `start`: the start line has the nonce; the `bundle` event names the platform and `multipart` as N1 found; the `native` event is `connected`; the log has no line of `ERRORS`; the watcher, as in Task 3: a read for a line that never comes ends with `app-ended` when the runner ends the app (the runner then starts the app and the watcher again and waits for `native connected`).
  - `reload` (stage 1 form): change `DEV_LAB_TEXT_A` to `DEV_LAB_TEXT_B`; events `built` (platform, `action: "reload"`), a second `bundle`, `native connected`; `assertVisible: DEV_LAB_TEXT_B`; the start line is in the step's window one time (one reload).
  - `error`: write a syntax error into `lib/dev-helper.ts`; event `failed` with the file and the line; Maestro `assertVisible` of the file name `lib/dev-helper.ts` (LogBox); write the fix; event `built`; `assertNotVisible` of the file name; `assertVisible: "Dev lab"`.
  - `route`: add `app/extra.tsx`; events `built` with `reload`, `bundle`; tap the link `extra` on the lab screen (the screen lists the route names of One's route table); `assertVisible: MARKER_EXTRA`.
  - `class`: add the class `pt-[37px]` to the lab's box; events `built`, `bundle`; the lab screen logs the measured top padding of the box in `onLayout` (`[fixture] dev-pad 37`); the check reads that line.
  - `server`: change the title prefix of `packages/notes/server.ts`; event `backend` with `state: "restarted"`; tap `dev-add-note`; `assertVisible` of a note with the new prefix; a second client (the runner's own script with the client library on Node, as the flow `queue` of `run.sh` does) writes a note, and `assertVisible` shows it (the list is live); the start line is in the window zero times (no reload).
  Each flow ends with `mark.yaml`, as in `run.sh`. The script holds the number of checks of each flow.
- [ ] **Step 2: Run; expect the failure.** `env CARGO_HOME=$HOME/code/vendor/cargo e2e-native/run-dev.sh ios`. Expected: `setup: <that file> is not in the fixture` and a non-zero exit, before the device starts.
- [ ] **Step 3: Write the lab screen's parts** (`dev.tsx`: the counter and the text of Task 5's contract, the helper value of `lib/dev-helper.ts`, the box with `onLayout`, the route list, the notes list and the button `dev-add-note` with the connection of Task 20), `packages/notes`, and add the fixture's package to `ferrobase.nativeFiles` only when a native file changed (none does: no new binary is necessary; the stale check of the debug record must still pass, and the task report says so).
- [ ] **Step 4: Run each platform, one after the other, two times.** `e2e-native/run-dev.sh ios`, `e2e-native/run-dev.sh android`, then both again. Expected: the same number of checks, 0 failed, four times. A flow that passes one time and fails one time is a defect: find its cause.
- [ ] **Step 5: CI.** `ci.yml`: the three Rust targets run `native_dev`, `native_dev_facts`, `native_dev_shell`, `dev_native`, `dev_native_socket` with the feature `test-support`; the fixture's `node_modules` are installed for them as for `tests/native.rs`. No device job.
- [ ] **Step 6: README.** The section "Native dev mode": the flags of spec 25 that exist now, the events, the addresses and the three ways for the port, `dev device`, "what reloads" (stage 1: each change), LogBox, the console lines, the limits (no debugger; a new start for a change in `node_modules`; one engine for each platform and its memory, with the numbers of N5). Remove "Experimental:" from the help of `--native` and from the README title. `readme.rs`: the flags of the README are the flags of the binary.
- [ ] **Step 7: The full suites of part B, then the clean-up, then commit.** `$CARGO test $M -p ferrobase-build --features test-support && $CARGO test $M -p ferrobase --features test-support && $CARGO test $M -p ferrobase-sync`. `git commit -m "E2E: the device runner of native dev mode, stage 1, with CI and the documents"`.

**PR group 2 (Tasks 8 to 14) and PR group 3 (Tasks 15 to 21): stage 1.**

---

## Part C: stage 2 (Fast Refresh on native, and the hot style module)

Part C starts only when (1) the base has stage 2 of part 5d (5d Tasks 27 to 31: `applyJs` in `runtime.js`, `dev/preamble.rs`, the `update` frames of the session), by `git merge web-dev-5d` or `origin/main`, and (2) the facts file has "Proved" for N3 and N4. When Task 5 moved here, it is the first task of this part, and (2) is known after it.

**The order of the stages is 1, 2, 3, 4, 5.** Stage 3 (part D) comes after stage 2: its device step and its patch maps use stage 2. When (1) is not true at the end of part B, the lane does not start part D. It does only the tasks of stages 4 and 5 that share no file with a task of stage 2 (Tasks 22 to 25), and then waits for (1):

| Task | Can it run before stage 2? | Why |
|---|---|---|
| 28 (`--lan`, `--device`) | Yes | `lan.rs` (new), `main.rs`, `dev/mod.rs`, `dev_command.rs`: no task of stage 2 changes them |
| 31 (the CA) | Yes | `ca.rs` (new), `Cargo.toml`, `crates/ferrobase/Cargo.toml`, `dev/mod.rs`: no task of stage 2 changes them |
| 29 (two listeners) | No | `session.rs` is also a file of Task 23 |
| 30 (the network config) | No | `README.md` is also a file of Tasks 22, 24 and 25, and its Step 4 runs `run-dev.sh`, which Task 25 changes |
| 32 (`--tls`) | No | `session.rs` (Task 23) and `README.md` |
| 33 (`dev trust`) | No | `README.md`; it also needs Task 30 |
| 34 (the documents) | No | It is the last task of stage 5 |

When stage 2 is recorded as not built (N3 or N4 "Refuted"), part C has no task of the product, and the lane goes on with part D. When Task 5 ran in this part, the lane first deletes the spike files that Task 22 names, in one commit (`E2E: remove the native dev spike`).

### Task 22: The refresh transform, the dev footer and the native preamble in the product

**Files:**
- Modify: `crates/ferrobase-build/src/native/dev_stubs.rs`, `native/dev.rs`, `native/mod.rs`, `crates/ferrobase-build/tests/native_dev.rs`, `crates/ferrobase-build/tests/native_dev_shell.rs`, `README.md` (the warning code)
- Delete (only when Task 5 ran in this part, so Task 21 did not delete them): `crates/ferrobase/examples/native_dev_spike.rs`, `e2e-native/spike/`, `e2e-native/maestro/dev-spike.yaml`, `dev-spike-refresh.yaml`

**Interfaces:**
- Consumes: Task 4's `NATIVE_PREAMBLE`, `native_refresh_runtime`, `native_preamble_module`, `refresh_copies`; `dev::preamble::FOOTER`; `fast_refresh_state(option: bool, runtime: Option<&Path>) -> (bool, Option<Diagnostic>)` of 5d Task 27 (`dev.rs`; a private `fn` in 5d, which Task 2 made `pub(crate)`).
- Produces: `DevNative::start` computes one `bool` and keeps it in the engine: `options.fast_refresh`, and `native_refresh_runtime(app)?` is `Some` (through `fast_refresh_state`, which also gives the warning), and after the first build `refresh_copies(..) == 1`. `DevNative::fast_refresh(&self) -> bool` only reads that value (it cannot fail, so it has no `?`). The warnings `fast_refresh_unavailable` (no runtime; the text of 5d) and `fast_refresh_two_copies` ("the bundle has two copies of react-refresh (<path 1>, <path 2>), so each JavaScript change reloads the app") are in the first task. `NativeTask::page_change` is `Reload` for a patch when `fast_refresh()` is false.

- [ ] **Step 1: Tests (they fail).** `native_dev.rs`: `two_copies_of_react_refresh_turn_fast_refresh_off_with_one_warning` (the test adds a second copy as `node_modules/other-lib/node_modules/react-refresh` with an import of it in `lib/`); `with_no_fast_refresh_option_the_chunk_has_no_refresh_code`; `the_footer_does_not_move_a_source_position` (with `maps: true`, when N6 is proved; else the test is not written and the report says so). `native_dev_shell.rs`: `the_real_preamble_reaches_the_runtime` (the entry of a dev build of `fixture-native-dev-plain` plus one JSX file, with the real preamble and the real `react-refresh` of the fixture, runs in QuickJS: `$RefreshReg$` reaches `refreshRegister` of the runtime for the component of app code, and no exception goes out).
- [ ] **Step 2: Run; expect the failures.**
- [ ] **Step 3: Implement.** Move what Task 4 wrote in the plugin behind `fast_refresh()`.
- [ ] **Step 4: Run.** `native_dev`, `native_dev_facts`, `native_dev_shell`.
- [ ] **Step 5: All checks, then commit.** `git commit -m "Build: Fast Refresh in the native dev build"`.

### Task 23: Hot updates for native clients

**Files:**
- Modify: `crates/ferrobase/src/dev/session.rs`, `crates/ferrobase-build/src/native/dev_shell.js`, `crates/ferrobase-build/tests/native_dev_shell.rs`, `crates/ferrobase/tests/dev_native_socket.rs`, `client/src/connection.ts` (only when 5d Task 29's call is behind a web check; read it)

**Interfaces:**
- Consumes: the runtime's `applyJs(js, …)` and its result values (5d Task 28: read `runtime.js` for the exact signature and use it as it is); the session's update path of 5d Task 30 (how it builds `ServerFrame::Update` and adds the patch to the site); `DevSite::add_patch(platform, ..)` and `NativeDevOptions::engine` (Tasks 14 and 2); the global that `@ferrobase/client` calls when it opens a sync connection (5d Task 29); `DevArgs::fast_refresh`.
- Produces: a native client whose engine has `fast_refresh()` gets `ServerFrame::Update { build, js: Some(JsUpdate { url: payload_url(engine, file), seq, changed_ids }), css: None }` for a patch; the patch (lowered, with the `payloadDelivered` statement) is added with `add_patch(<the platform of the engine>, ..)`, so it needs the secret header and it is in the ring of its own engine. `engine` is `NativeDevOptions::engine` of that engine. The shell gives the `update` frame to the runtime as the web shell does, sends `applied` with the result, and shows a module that throws as `LogBox.addException({ …, isFatal: false })` (kind `update`).

- [ ] **Step 1: Tests (they fail).**
  - `native_dev_shell.rs` (QuickJS, real patches of `DevNative` on `fixture-native-dev-plain` with JSX files and a stand-in `react-refresh` that counts `performReactRefresh`): `an_update_runs_the_patch_and_refreshes_one_time` (`applied` with `refresh`; `globalThis.__mark` that the test set is still there); `a_seq_gap_reloads`; `a_patch_that_does_not_load_reloads` (the fetch stand-in answers 403); `a_module_that_throws_is_a_logbox_error_and_the_app_stays`; `an_update_during_which_a_sync_connection_opens_reloads` (the patch calls the client's global); `a_patch_with_a_loop_closure_runs_as_lowered_text` (the values are `0,1,2`).
  - `dev_native_socket.rs`: `a_component_change_gives_a_native_client_an_update_with_a_payload_url` (the payload answers 200 with the secret header, and its text holds no `let` in the loop of the fixture file and ends with the delivery statement); `with_no_fast_refresh_a_native_client_gets_reload`; `a_native_client_and_a_web_page_get_their_own_updates_for_one_change`; `a_web_patch_and_a_native_patch_both_stay_served` (one component change gives a web payload URL and an iOS payload URL; both answer 200, the iOS one with the secret header; then a second change: the four URLs answer; no engine's patch removed a patch of the other).
- [ ] **Step 2: Run; expect the failures.**
- [ ] **Step 3: Implement.** The session gives `fast_refresh` to each native engine.
- [ ] **Step 4: Run.** Also the tests of 5d Task 30 (`dev_session`).
- [ ] **Step 5: All checks, then commit.** `git commit -m "Dev: hot updates for native clients"`.

### Task 24: The hot style module

**Files:**
- Modify: `crates/ferrobase-build/src/uniwind.rs`, `native/mod.rs`, `crates/ferrobase-build/tests/native_dev.rs`, `native_dev_shell.rs`, `crates/ferrobase-build/tests/uniwind_native.rs`, `README.md`

**Interfaces:**
- Consumes: the native style module (Task 10); `import.meta.hot.accept()` of the runtime; uniwind's native runtime in the fixture's `node_modules/uniwind` (read how its Metro dev mode registers styles a second time: the module of `tools/uniwind-metro-reference` in dev mode is the reference).
- Produces: in `NativeMode::Dev { fast_refresh: true }`, the generated text of the style module ends with `import.meta.hot.accept();` (after uniwind's registration call). No new Rust name.

- [ ] **Step 1: The fact first (a test that can fail for the fact).** `native_dev_shell.rs`: `uniwinds_native_runtime_takes_a_second_registration`: uniwind's native runtime module of the fixture runs in QuickJS with a stand-in for React Native's `StyleSheet` and `Appearance`; the style module of build 1 runs; then the style module of build 2, with one more class; the store resolves the new class and still resolves an old one.
- [ ] **Step 2: Run it.** When it fails because uniwind's store refuses or loses the second registration: record it in the facts file as "uniwind: a second registration is refused", do NOT add `accept()` (a style change stays a reload), write the README line, commit `Build: the native style module stays a reload (uniwind refuses a second registration)`, and the task ends here.
- [ ] **Step 3: Tests of the product (they fail).** `native_dev.rs`: `the_style_module_accepts_itself` (its factory text ends with the `accept()` call); `an_update_with_the_style_module_and_a_component_runs_the_style_module_first` (in QuickJS with the runtime: the run order that a marker in each module records); `a_new_class_is_refresh_not_reload` (`page_change` is `Refresh`).
- [ ] **Step 4: Implement, run.** The order "style module first" is the import order: the component module does not import the style module, so the runtime runs the boundaries in the order of `changedIds`; the session sorts the style module's id first in `changed_ids` of a native patch (one sort, in `session.rs`, with a unit test `the_style_module_is_first_in_changed_ids`).
- [ ] **Step 5: All checks, then commit.** `git commit -m "Build: the native style module is a hot module"`.

### Task 25: The device flows of stage 2 and the documents

**Files:**
- Modify: `e2e-native/run-dev.sh`, `e2e-native/maestro/dev-reload.yaml` (becomes `dev-refresh.yaml`), `dev-class.yaml`; Create: `e2e-native/maestro/dev-hooks.yaml`, `dev-helper.yaml`; Modify: `README.md`, the spec (the state of stage 2)

**Interfaces:**
- Consumes: the `applied` event with `platform` and `result`; the lab screen (`dev-count`, `dev-text`, the `mounted` line).
- Produces: the flows `refresh`, `hooks`, `helper` (flows 2, 3, 4 of spec 21) and the stage 2 form of `class` (flow 7). With them, a platform has 8 flows: `start`, `refresh`, `hooks`, `helper`, `error`, `route`, `class`, `server`.

- [ ] **Step 1: Write the flows (they fail: stage 1 reloads).**
  - `refresh`: tap `dev-count` three times; change the text; event `applied` with `result: "refresh"`; `assertVisible: DEV_LAB_TEXT_B` and `count:3`; the window has no start line and no `mounted 2`.
  - `hooks`: add a second `useState` to `Counter`; `applied` `refresh`; `assertVisible: "count:0"`; no start line (no reload).
  - `helper`: change the value of `lib/dev-helper.ts`; `applied` `refresh`; the new value shows; `count` keeps its value.
  - `class` (stage 2 form): the counter at 2; add `pt-[37px]`; `applied` `refresh`; the line `[fixture] dev-pad 37`; `count:2`; no start line.
  - `error` gains: the counter at 2 before the error; after the fix `count:2`.
- [ ] **Step 2: Run each platform two times.** Expected: 8 flows, the same number of checks, 0 failed, four times.
- [ ] **Step 3: README.** The table "what the developer sees" of 5d spec 11 for native, the two warnings, `--no-fast-refresh`.
- [ ] **Step 4: The full suites, the clean-up, then commit.** `git commit -m "E2E: Fast Refresh on the simulator and the emulator"`.

**PR group 4 (Tasks 22 to 25): stage 2.**

---

## Part D: stage 3 (source maps and `/symbolicate`)

Part D starts only when (1) the facts file has "Proved" or "Changed: lines only" for N6, and (2) stage 2 is done (Task 25 is committed) or is recorded as not built (N3 or N4 "Refuted"). It does not start while stage 2 waits for part 5d.

When stage 2 is not built, three things of this part change, and each task says so in its report:
- Task 26: the session never adds a native patch, so it never calls `NativeMaps::patch`. The function and its unit tests stay.
- Task 27: the test `a_frame_of_a_patch_maps_to_the_source_line` is not written (no native patch exists in the site).
- Task 27 Step 5: the flow `helper` does not exist. The device step goes into a new flow `dev-stack.yaml` (flow name `stack`), so a platform has 7 flows.

### Task 26: The maps of the native bundle and of patches in the session

**Files:**
- Create: `crates/ferrobase/src/dev/symbolicate.rs`
- Modify: `crates/ferrobase-build/src/native/dev.rs`, `crates/ferrobase/src/dev/mod.rs`, `session.rs`, `crates/ferrobase/tests/dev_native.rs`

**Interfaces:**
- Consumes: `lower_mapped`, `lowered_map` (Task 7); `NativeDevBundle::map`; `Patch::map`.
- Produces:

```rust
// crates/ferrobase/src/dev/symbolicate.rs (created here; Task 27 adds the request)
/// The maps that the session keeps for `/symbolicate`.
pub struct NativeMaps { /* … */ }
pub const KEPT_BUNDLE_MAPS: usize = 4;
impl NativeMaps {
    /// A bundle of `platform` and `build` was served to `peer`. Keeps its map (at most `KEPT_BUNDLE_MAPS` builds for each platform) and the record `peer -> (platform, build)`.
    pub fn served(&mut self, peer: IpAddr, platform: Platform, build: u64, map: Arc<str>);
    /// A patch was added: its payload path and its map (the ring of 64 for each engine).
    pub fn patch(&mut self, path: String, map: Arc<str>);
    /// The map for a frame's `file` (a URL) that came from `peer`: a bundle URL gives the bundle that `peer` loaded last; a payload URL gives the patch.
    pub fn for_frame(&self, peer: IpAddr, file: &str) -> Option<Arc<str>>;
    /// A new engine of `platform`: its patches go.
    pub fn engine_closed(&mut self, platform: Platform);
}
```

  The session starts each native engine with `maps: true`, and calls `served` when a bundle answer ends and `patch` when it adds a native patch. No router path serves a native map.

- [ ] **Step 1: Tests (they fail to compile).** Unit tests of `NativeMaps`: `the_fifth_build_drops_the_first`; `a_bundle_frame_uses_the_bundle_of_its_peer` (two peers, two builds); `a_peer_that_loaded_nothing_has_no_map`; `a_payload_url_of_another_engine_has_no_map`; `a_file_that_is_no_url_of_this_session_has_no_map` (`http://evil/index.bundle`, `/etc/passwd`, an empty text). `dev_native.rs`: `no_path_serves_a_native_map` (`/index.bundle.map?platform=ios`, `/index.map`, the payload path with `.map`: each 404, also with the secret header); and `the_secret_is_only_in_the_head_line` (S7, Task 15) now also reads the kept map of the bundle and of a patch through a `test-support` reader of `NativeMaps`: none holds the secret.
- [ ] **Step 2 to 4: Run (compile error), implement, run.**
- [ ] **Step 5: All checks, then commit.** `git commit -m "Dev: the session keeps the maps of native bundles and patches"`.

### Task 27: `POST /symbolicate`

**Files:**
- Modify: `crates/ferrobase/src/dev/symbolicate.rs`, `session.rs`, `crates/ferrobase/src/dev/native.rs` (`/symbolicate` leaves the 404 answer), `e2e-native/fixture/app/dev.tsx`, `e2e-native/maestro/dev-helper.yaml` (of Task 25; or create `dev-stack.yaml` when stage 2 is not built), `e2e-native/run-dev.sh`, `README.md`
- Create: `crates/ferrobase/tests/dev_symbolicate.rs`

**Interfaces:**
- Consumes: `NativeMaps::for_frame`; `oxc_sourcemap::SourceMap::from_json_string` and its token lookup; the hidden-file rule of the overlay (`frames::page_errors`: the function that decides if a file of the app can give source lines; make it `pub(crate)` and name it `can_show_source(app_path: &str) -> bool`).
- Produces:

```rust
pub const MAX_SYMBOLICATE_BODY: usize = 1024 * 1024;
pub const MAX_STACK_FRAMES: usize = 500;
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StackFrame { pub file: Option<String>, pub line_number: Option<u32>, pub column: Option<u32>, pub method_name: Option<String>, #[serde(skip_serializing_if = "Option::is_none")] pub collapse: Option<bool> }
#[derive(Debug, Deserialize)] pub struct SymbolicateRequest { pub stack: Vec<StackFrame> }   // `extraData` is ignored; other keys are allowed
#[derive(Debug, Serialize)] #[serde(rename_all = "camelCase")] pub struct CodeFrame { pub content: String, pub location: Location, pub file_name: String }
#[derive(Debug, Serialize)] pub struct Location { pub row: u32, pub column: u32 }
#[derive(Debug, Serialize)] #[serde(rename_all = "camelCase")] pub struct SymbolicateAnswer { pub stack: Vec<StackFrame>, pub code_frame: Option<CodeFrame> }
/// Pure: maps each frame for which `map_for` gives a map; each other frame comes back as it is.
pub fn symbolicate(stack: Vec<StackFrame>, map_for: impl Fn(&str) -> Option<Arc<str>>) -> SymbolicateAnswer;
```

  The route: `POST /symbolicate` with a body limit of `MAX_SYMBOLICATE_BODY`; a larger body, a body that is no JSON object with a `stack` array, or more than `MAX_STACK_FRAMES` frames: 400 with `{"error": "<text>"}`. Other methods: 405. The work runs in `spawn_blocking`.

- [ ] **Step 1: Tests (they fail to compile).** `dev_symbolicate.rs`, in process on the fixture copy, after one bundle request from a test peer:
  - `a_frame_of_the_bundle_maps_to_the_source_line` (the generated position of the marker `N6_COMPILED` in the served body, +2 for the head line and the notice line, gives `app/memo.tsx` and its line; `methodName` is kept).
  - `a_frame_of_a_patch_maps_to_the_source_line` (a native client of the test gets an `update` of Task 23; the frame names its payload URL. Only when stage 2 is built).
  - `a_frame_of_node_modules_has_collapse_true`.
  - `the_code_frame_is_of_the_first_frame_inside_the_app` (its `content` has the source line; `location.row` is the line; `fileName` is relative to the app).
  - `a_frame_cannot_name_a_file_to_read` (S11: frames with `file` of `/etc/passwd`, `file:///etc/passwd`, `../../secret`, `<app>/.env`, `http://127.0.0.1:<port>/.env`, a bundle URL with a line far outside the text: each comes back as it is, `codeFrame` is `null`, and `file_reads()` (Task 15) is the same before and after; a `.env.local` that a map names as a source, in a map that the test makes by hand and gives to the pure function, gives a mapped frame with no code frame).
  - `a_body_over_the_limit_is_400`; `more_than_500_frames_is_400`; `a_body_that_is_no_json_is_400`; `get_is_405`.
  - `with_no_bundle_loaded_by_this_peer_each_frame_comes_back`.
  - `the_answer_has_the_guard_headers` (CORP, `nosniff`, no CORS header).
- [ ] **Step 2 to 4: Run (compile error), implement, run.**
- [ ] **Step 5: The device step.** The lab screen gets a button `dev-throw`: it catches `new Error('N6_DEVICE')` thrown in `lib/dev-helper.ts`, calls React Native's `symbolicateStackTrace(parseErrorStack(error.stack))` and logs `[fixture] dev-stack <file>:<line>` of the first frame. The flow `helper` taps it as its last step; the check reads `lib/dev-helper.ts:<the line of the throw>`. No new flow (8 stays the count). When stage 2 is not built: the new flow `stack` opens the lab screen and taps `dev-throw`, with the same check. Run each platform two times.
- [ ] **Step 6: README** (the limit of two simulators of one platform; "no map is served"). **All checks, the full suites, the clean-up, then commit.** `git commit -m "Dev: symbolicate with the maps of the dev session"`.

**PR group 5 (Tasks 26 and 27): stage 3.**

---

## Part E: stage 4 (the LAN listener)

Part E comes after part D. Only Task 28 can run before stage 2 (the table at the start of part C).

### Task 28: The `--lan` and `--device` values

*Order: this task shares no file with a task of stage 2 (Tasks 22 to 25). It can run before stage 2, when stage 2 waits for part 5d.*

**Files:**
- Create: `crates/ferrobase/src/dev/lan.rs`
- Modify: `crates/ferrobase/src/main.rs`, `crates/ferrobase/src/dev/mod.rs`, `crates/ferrobase/tests/dev_command.rs`

**Interfaces:**
- Consumes: `DevRunArgs` (Task 19); `std::net::IpAddr`; the interface addresses of the machine: bind a `std::net::UdpSocket` to `(<address>, 0)`: the bind passes only for an address that an interface has (no new crate, no `unsafe`).
- Produces:

```rust
/// The LAN listener of `ferrobase dev` (spec 13).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lan { pub address: IpAddr, pub devices: Vec<IpAddr> }
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum LanError {
    #[error("--lan needs one or more --device <IP>: the LAN listener answers only the devices that you name")] NoDevice,
    #[error("--device needs --lan <address>")] NoLan,
    #[error("--lan {0}: not an IP address (a name is not accepted)")] NotAnAddress(String),
    #[error("--lan {0}: only a private or link-local address of this machine is accepted, never 0.0.0.0, a loopback or a public address")] NotPrivate(IpAddr),
    #[error("--lan {0}: no interface of this machine has this address")] NotOurs(IpAddr),
    #[error("--device {0}: not a private or link-local IP address")] BadDevice(String),
    #[error("--device: at most 16 addresses")] TooMany,
    #[error("--lan cannot be used with --insecure-dev-auth: an unverified user id must not be reachable from a network. The LAN listener needs sign-in (part 1c)")] InsecureAuth,
}
pub const MAX_DEVICES: usize = 16;
/// True for 10/8, 172.16/12, 192.168/16, 169.254/16, fc00::/7, fe80::/10. An IPv4-mapped IPv6 address is judged as its IPv4 address.
pub fn is_private(address: IpAddr) -> bool;
/// The pure part: parses and judges the texts.
pub fn parse(lan: Option<&str>, devices: &[String], insecure_dev_auth: bool) -> Result<Option<Lan>, LanError>;
/// The part that asks the machine: `Err(NotOurs)` when no interface has the address.
pub fn check_ours(lan: &Lan) -> Result<(), LanError>;
impl Lan { /** The lists of the LAN listener for `port`. */ pub fn lists(&self, port: u16) -> guard::Lists; }
```

- [ ] **Step 1: Tests (they fail to compile).** `lan.rs`: `is_private` over a table (each range at its first and last address, the address before and after each range, `0.0.0.0`, `127.0.0.1`, `8.8.8.8`, `100.64.0.1`, `::`, `::1`, `2001:db8::1`, `::ffff:192.168.1.1`, `::ffff:8.8.8.8`, a multicast and the broadcast address); `parse`: one test for each `LanError` variant but `NotOurs`, and the good case with 1 and with 16 devices; `a_device_can_be_given_two_times_and_is_one_entry`; `the_lists_of_a_lan_listener` (the host is the address as a literal, an IPv6 address in brackets; `peers` is the devices). `check_ours`: `192.0.2.1` is `NotOurs`... that address is not private, so use a private address that the test finds free: the test binds each of `10.255.255.254`, `172.31.255.254`, `192.168.255.254` and uses the first whose bind fails, and asserts `NotOurs` for it. `dev_command.rs`: `the_lan_flags_that_are_refused` (S9: the binary with each bad combination: exit 2 and the message of the variant; with `--insecure-dev-auth` and a good `--lan`: exit 2 and `InsecureAuth`).
- [ ] **Step 2 to 4: Run (compile error), implement, run.** The flags `--lan <address>` and `--device <IP>` (repeatable) in `DevRunArgs`; `DevArgs` gains `lan: Option<Lan>`. Until part 1c is merged, `main.rs` requires `--insecure-dev-auth`, so each start with `--lan` ends in `InsecureAuth`: that is the state of spec 19, and Task 35 opens it.
- [ ] **Step 5: All checks, then commit.** `git commit -m "Dev: the values of --lan and --device"`.

### Task 29: Two listeners, and the guard by listener

*Order: after stage 2 and stage 3 (`session.rs` is a file of Task 23 and of Tasks 26 and 27).*

**Files:**
- Modify: `crates/ferrobase/src/dev/mod.rs`, `session.rs`, `guard.rs`, `events.rs` (the value of `lan_url`), `crates/ferrobase/src/main.rs` (the test flag), `crates/ferrobase/src/test_hooks.rs`, `crates/ferrobase/tests/dev_command.rs`, `.github/workflows/ci.yml`
- Create: `crates/ferrobase/tests/dev_lan.rs`

**Interfaces:**
- Consumes: `Lan`, `Lan::lists` (Task 28); `guard::{Lists, check}` (Task 14); `DevSession::router()`; `ferrobase_sync::server::listener(tcp)`.
- Produces: `SessionOptions` gains `lan: Option<Lan>`. `DevSession::router_for(lists: Lists) -> Router` (the router with the guard layer of one listener; `router()` is `router_for(Lists::loopback(port, android))`). `dev()` binds `127.0.0.1:<port>` and, with `lan`, `<address>:<port>` (the same port; with `--port 0` the LAN listener takes the port that the loopback listener got), and serves each with its own router value. A failure to bind the LAN address is a start failure that names the address. The `ready` event has `lanUrl`, and `addresses` gains `{"target": "lan", "url": "http://<address>:<port>"}`. The log has one line: "the LAN listener <address>:<port> answers only <devices>". The sync hub gets the union of the sync origins of both listeners (Task 17), and the guard of each listener applies its own list first.
  - For in-process tests: `DevSession::serve_on(tcp: TcpListener, lists: Lists)` (feature `test-support`), so a test binds `127.0.0.2:<port>` (a second loopback address; macOS needs `ifconfig lo0 alias`, so the test uses `127.0.0.1` with two ports instead: the "LAN" listener of a test is a second loopback port whose `Lists` has the host `127.0.0.1`, the port, and a peer list that the test sets).

- [ ] **Step 1: Tests (they fail to compile).** `dev_lan.rs`, in process, with a real TCP client (raw HTTP requests, so the test sets each header):
  - `a_peer_that_is_not_listed_gets_403_on_every_path` (S1: the "LAN" listener with `peers: [10.9.9.9]`; the test's peer is `127.0.0.1`: `GET /`, `/status`, `/index.bundle?platform=ios`, `/assets/x?platform=ios`, `POST /symbolicate`, the upgrades of `/ws`, `/__ferrobase/dev/ws`, `/message`, `/hot`, `/__ferrobase/dev/payload/1/x`, `/api/…` of the backend: each 403; the event stream has no `bundle` event; `file_reads()` of Task 15 is the same before and after).
  - `a_listed_peer_passes_with_the_lan_host` (`peers: [127.0.0.1]`: `/status` is 200; the bundle is 200).
  - `the_lan_host_must_be_the_lan_address` (S2, in `guard.rs` as a unit test and here on the socket: `Host: localhost:<port>`, `Host: 10.0.2.2:<port>`, `Host: evil.example:<port>`, no `Host`: 403).
  - `the_browser_rules_hold_on_each_listener` (S4: on both listeners: a foreign `Origin` 403; `Sec-Fetch-Site: cross-site` 403; `same-site` 403; each answer has CORP `same-origin`, `nosniff`, and no `Access-Control-Allow-Origin`; an `Origin` of the loopback listener sent to the LAN listener is 403, and the other way too).
  - `the_secret_rules_hold_on_the_lan_listener` (a native `hello` with no secret: 4003; a native payload with no header: 403).
  - `a_sync_upgrade_on_the_lan_listener_takes_the_lan_origin_only` (the hub has the union of both lists, so the guard of the listener is the check: `/ws` on the LAN listener with the loopback `Origin` is 403); `the_origin_of_the_lan_listener_is_refused_on_the_loopback_listeners_ws` (the reverse: `/ws` on the loopback listener with `Origin: http://<lan address>:<port>` is 403, and with the loopback origin it is 101); `the_hub_of_a_restarted_backend_has_the_union_again` (after `backend restarted`, each listener still accepts its own origin on `/ws`).
  - `no_forwarded_header_changes_the_peer` (`X-Forwarded-For: 10.9.9.9` and `Forwarded: for=10.9.9.9` from a peer that is not listed: 403).
  `dev_command.rs` (the binary; needs a start with `--lan`, which `main.rs` refuses before 1c: these two tests use the hidden flag of the feature `test-support` `--test-allow-lan-with-dev-auth`, which exists only in a build with the feature. A Rust test cannot prove that a release build does not have it: the dev-dependency `ferrobase = { path = ".", features = ["test-support"] }` turns the feature on in each test build, and a test that reads `target/release/ferrobase` "when it exists" can skip itself. The proof is a CI step after the release build, on each target (`ci.yml`, in this task): `target/release/ferrobase dev --help` has no line with `--test-allow-lan-with-dev-auth` (`! … | grep -q`), and `target/release/ferrobase dev --app . --data . --insecure-dev-auth --test-allow-lan-with-dev-auth` exits with 2 and a usage error that names the flag. Task 34 Step 4 runs the same two commands on the Mac):
  - `the_listeners_are_loopback_and_the_lan_address_only` (S10: with `--lan <the machine's first private address> --device 10.9.9.9`: a connection to `127.0.0.1:<port>` and to `<lan>:<port>` opens; the `ready` line has `lanUrl`; the process has exactly two listening TCP sockets, which the test reads through the hook `listening_addresses()` of `test_hooks.rs`, and none is `0.0.0.0` or `::`). When the machine has no private address (a CI runner can have none), the test binds nothing and FAILS with "this test needs a private address"; CI gives one with a dummy interface on Linux (`ip link add dummy0 type dummy; ip addr add 10.77.0.1/24 dev dummy0`) and a `lo0` alias on macOS (`ifconfig lo0 alias 10.77.0.1`), in `ci.yml`; on Windows the test is `cfg`-ed out with a comment that names this line.
  - `a_lan_address_that_cannot_be_bound_is_a_start_failure` (exit 1, the message names the address).
- [ ] **Step 2 to 4: Run (compile error), implement, run.**
- [ ] **Step 5: All checks, then commit.** `git commit -m "Dev: a LAN listener that answers only the named devices"`.

### Task 30: The native network config of the fixture's debug binaries

*Order: after stage 2 (`README.md` is a file of Tasks 22, 24 and 25, and Step 4 runs the flows of `run-dev.sh`).*

**Files:**
- Create: `e2e-native/fixture/e2e-network/debug/network_security_config.xml`, `e2e-native/fixture/e2e-network/debug/AndroidManifest.xml`
- Modify: `e2e-native/build-binaries.sh`, `e2e-native/lib/android-network-config.py`, `e2e-native/fixture/package.json` (`ferrobase.nativeFiles`), `e2e-native/fixture/vite.config.ts` or the iOS plist step of `build-binaries.sh` (`NSLocalNetworkUsageDescription`), `README.md`, `crates/ferrobase-build/tests/fingerprint.rs`

**Interfaces:**
- Consumes: `e2e-native/lib/android-network-config.py set|check` (part 5b/2c); the fingerprint inputs `ferrobase.nativeFiles.android` (read `crates/ferrobase-build/src/fingerprint.rs` for how a file is listed for one build type; when the list has no build type, add the key `ferrobase.nativeFiles.androidDebug`, read only by the debug record of `lib/record.sh` until Task 36).
- Produces: the debug APK has `src/debug/res/xml/network_security_config.xml` (clear text for each host, system and user CAs) through a debug manifest overlay (`src/debug/AndroidManifest.xml` with `android:networkSecurityConfig` and `tools:replace`). The release APK keeps the file of today. The iOS debug and release apps have `NSLocalNetworkUsageDescription` ("The development server of this app is on your local network.").

- [ ] **Step 1: The checks first (they fail).** In `build-binaries.sh`, after the APK is made: `android-network-config.py check-debug <merged debug manifest tree> <the debug APK's res/xml file as text from aapt2 dump xmltree>`: clear text is permitted in the base config, and the trust anchors have `user`; and for `release`: `check` as today plus the new check `release manifest has no debug network config` (S20: the merged release manifest names `@xml/network_security_config`, and the APK's file has no `base-config` with clear text and no `user` anchor). For iOS: `plutil -extract NSLocalNetworkUsageDescription raw` of both apps is not empty. `fingerprint.rs`: `the_debug_network_file_is_not_an_input_of_the_release_fingerprint` (a change of the debug file leaves `fingerprint(app, Android)` as it is).
- [ ] **Step 2: Run the release build check alone on the binary that exists** (it must pass before any change: the release APK of today has no debug config), then `e2e-native/build-binaries.sh android debug`: expect the failure of `check-debug`.
- [ ] **Step 3: Write the two files and the copy steps.** The debug config:

```xml
<?xml version="1.0" encoding="utf-8"?>
<!-- DEBUG BUILD TYPE ONLY. Clear text to each host and user CAs, for a dev server on the LAN (spec 15). A release
     build must never have this file: build-binaries.sh checks the release APK. -->
<network-security-config>
    <base-config cleartextTrafficPermitted="true">
        <trust-anchors>
            <certificates src="system" />
            <certificates src="user" />
        </trust-anchors>
    </base-config>
</network-security-config>
```

- [ ] **Step 4: Build the four binaries again, one after the other** (the Android release fingerprint must not change: `run.sh android smoke` still finds its binary fresh; the iOS fingerprint changes with the plist key when the plist is an input: then both iOS binaries are new, and the report says so). Then `e2e-native/run.sh ios smoke`, `run.sh android smoke`, `run-dev.sh ios start`, `run-dev.sh android start`. The clean-up.
- [ ] **Step 5: README** ("The network config of your debug binary": both files as examples for an app, the warning for release, the iOS key). **Commit.** `git commit -m "E2E: the debug network config of the fixture, and the check of the release binary"`.

**PR group 6 (Tasks 28 to 30): stage 4.**

---

## Part F: stage 5 (dev TLS)

Part F comes after part E. Only Task 31 can run before stage 2 (the table at the start of part C).

### Task 31: The CA and the server certificate

*Order: this task shares no file with a task of stage 2. It can run before stage 2, when stage 2 waits for part 5d.*

**Files:**
- Create: `crates/ferrobase/src/dev/ca.rs`
- Modify: `Cargo.toml`, `Cargo.lock`, `crates/ferrobase/Cargo.toml`, `crates/ferrobase/src/dev/mod.rs`, the facts file (the versions)

**Interfaces:**
- Consumes: `rcgen` =0.14.12 (no default feature; the features `ring`, `pem`, `x509-parser`), `rustls` =0.23.48 with the features `ring`, `std`, `tls12` and no default feature, `rustls-pki-types` =1.16.0, `rustls-webpki` =0.103.17 (a dev-dependency, for the verification in tests), `x509-parser` =0.18.1 (a dev-dependency, to read a certificate back in tests), `time` =0.3.47. None of these is in `Cargo.lock` of the base: Step 1 adds them.
- Produces:

```rust
pub const CA_DAYS: i64 = 730;
pub const SERVER_DAYS: i64 = 90;
pub const CA_WARN_DAYS: i64 = 30;
/// The directory of the CA: `FERROBASE_DEV_CA_DIR`, else `<config>/ferrobase/dev-ca` (spec 14).
pub fn ca_dir(env: impl Fn(&str) -> Option<String>, home: &Path, macos: bool) -> PathBuf;
#[derive(Debug, thiserror::Error)]
pub enum CaError {
    #[error("the key file {0} can be read by other users (mode {1:o}); it must be 0600")] KeyNotPrivate(PathBuf, u32),
    #[error("the development CA in {0} ended on {1}; run `ferrobase dev trust --remove`, then `ferrobase dev trust`")] Ended(PathBuf, String),
    #[error("the development CA in {0} cannot be read: {1}")] Unreadable(PathBuf, String),
    #[error(transparent)] Io(#[from] std::io::Error),
    #[error("cannot make a certificate: {0}")] Make(String),
}
/// The CA of this user.
pub struct DevCa { /* the certificate (PEM and DER), the key pair, the end date */ }
impl DevCa {
    /// Reads the CA of `dir`, or makes it (the directory with mode 0700, `ca.key` with 0600, written through a temporary file and a rename).
    pub fn load_or_create(dir: &Path, now: time::OffsetDateTime) -> Result<DevCa, CaError>;
    /// Reads it; `Ok(None)` when the directory has none.
    pub fn load(dir: &Path, now: time::OffsetDateTime) -> Result<Option<DevCa>, CaError>;
    pub fn cert_pem(&self) -> &str;
    /// The days until the end, for the warning.
    pub fn days_left(&self, now: time::OffsetDateTime) -> i64;
    /// A server certificate for `names` (DNS names and IP addresses), valid for `SERVER_DAYS`, with its new key. Nothing is written.
    pub fn server_certificate(&self, names: &[ServerName], now: time::OffsetDateTime) -> Result<ServerCertificate, CaError>;
    /// Deletes the two files and the directory.
    pub fn remove(dir: &Path) -> std::io::Result<()>;
}
pub enum ServerName { Dns(String), Ip(IpAddr) }
pub struct ServerCertificate { pub chain: Vec<CertificateDer<'static>>, pub key: PrivateKeyDer<'static> }
/// The names of the server certificate of `dev --tls`: `localhost`, `127.0.0.1`, `::1`, `10.0.2.2`, and the LAN address.
pub fn server_names(lan: Option<IpAddr>) -> Vec<ServerName>;
```

- [ ] **Step 1: Put each new crate into the vendored registry, at an exact version, before any `cargo add`.** The vendored registry is `$HOME/code/vendor/cargo`: it is a `CARGO_HOME`, and each crate in it is a file `registry/cache/index.crates.io-*/<name>-<version>.crate` that cargo downloaded with that `CARGO_HOME` (there is no other vendoring tool and no git copy; read the directory to confirm). So the method is one `cargo fetch` with that `CARGO_HOME`, on a scratch manifest, with the network. It is the only network step of this plan.
  1. The provider is `ring`: `ring` 0.17.14 is in the registry, and the one lock file of a ferrobase worktree that has a TLS crate (`/Users/nas/code/ferrobase`, branch `native-spike-2`) has `rustls` with `ring`. `aws-lc-rs` is not used.
  2. Read which files the registry has: `ls $HOME/code/vendor/cargo/registry/cache/*/ | grep -E '^(rustls|tokio-rustls|ring|rustls-webpki|rustls-pki-types|time|rcgen|x509-parser|yasna|pem|asn1-rs|der-parser|oid-registry|rusticata-macros)-'`. On 2026-12-10 it has `rustls-0.23.48`, `tokio-rustls-0.26.6`, `ring-0.17.14`, `rustls-webpki-0.103.17`, `rustls-pki-types-1.16.0`, `time-0.3.47`, and none of `rcgen`, `x509-parser`, `yasna`, `pem`, `asn1-rs`, `der-parser`, `oid-registry`, `rusticata-macros`.
  3. Write a scratch package outside the repository (`$TMPDIR/5e-tls-crates/Cargo.toml`, with an empty `src/lib.rs`) whose dependencies are the exact pins:

```toml
[dependencies]
rustls = { version = "=0.23.48", default-features = false, features = ["ring", "std", "tls12"] }
tokio-rustls = { version = "=0.26.6", default-features = false, features = ["ring", "tls12"] }
rustls-pki-types = "=1.16.0"
rustls-webpki = { version = "=0.103.17", default-features = false, features = ["ring", "std"] }
ring = "=0.17.14"
time = "=0.3.47"
rcgen = { version = "=0.14.12", default-features = false, features = ["ring", "pem", "x509-parser"] }
x509-parser = "=0.18.1"
```

  4. `env CARGO_HOME=$HOME/code/vendor/cargo cargo fetch --manifest-path $TMPDIR/5e-tls-crates/Cargo.toml`. It downloads `rcgen` 0.14.12, `x509-parser` 0.18.1 and their dependencies (on 2026-12-10 the index gives `yasna` 0.6.0, `pem` 4.0.0, `asn1-rs` 0.7.2 with its two macro crates, `der-parser` 10.0.0, `oid-registry` 0.8.1, `rusticata-macros` 4.1.0; the scratch `Cargo.lock` is the record). Copy each name and version of the scratch `Cargo.lock` that the workspace lock does not have into the facts file ("Other records"), and check that the scratch lock has no `aws-lc-rs` and no `aws-lc-sys`.
  5. Prove the registry with no network: `env CARGO_HOME=$HOME/code/vendor/cargo cargo build --offline --manifest-path $TMPDIR/5e-tls-crates/Cargo.toml` must pass.
  6. Only now change the workspace, with no network: write the same eight pins with `=` into `[workspace.dependencies]` (the rule of Global Constraints), and add them to `crates/ferrobase` with `$CARGO add $M --offline -p ferrobase <name> …` (`rustls-webpki` and `x509-parser` with `--dev`; `tokio-rustls` is added in Task 32). Then `$CARGO build $M --offline -p ferrobase`. A command that tries the network here is a failure of step 4: add the missing crate there, with its version in the scratch manifest, and do not run the workspace command without `--offline`.
  7. `$CARGO tree $M --offline -p ferrobase -d` must show no second copy of `ring` or `rustls-pki-types`. `$CARGO tree $M --offline -p ferrobase -i aws-lc-rs` gives the error "did not match any packages". Delete the scratch package.
- [ ] **Step 2: Tests (they fail to compile).** In `ca.rs`, each with a temporary directory and a fixed `now`:
  - `the_ca_is_made_one_time_and_read_again` (two `load_or_create` calls give the same certificate bytes).
  - `the_ca_is_a_ca_with_path_length_0_for_730_days` (parsed back: `basicConstraints`, key usage `keyCertSign`, `notAfter - notBefore`).
  - `the_ca_has_the_name_constraints` (critical; the permitted DNS names `localhost` and `local`; the eight IP ranges of spec 14, exactly).
  - `a_certificate_for_a_public_name_does_not_verify` (S14: with `rustls-webpki` and the CA as the only trust anchor: a server certificate for `localhost`, for `dev.local`, for `192.168.1.20`, for `10.0.2.2` verifies for that name; one that the test signs with the CA key for `example.com`, and one for `8.8.8.8`, does not verify, with a name-constraint error).
  - `the_key_file_is_private` (S15: the mode of `ca.key` is 0600 and of the directory 0700; after `chmod 0644 ca.key`, `load` is `KeyNotPrivate`; `cfg(unix)`).
  - `a_ca_that_ended_is_an_error_that_names_the_command` (`now` is 731 days later); `days_left_is_for_the_warning`.
  - `a_server_certificate_is_for_90_days_with_server_auth_and_its_names`; `two_server_certificates_have_two_keys`; `server_certificate_writes_no_file` (the directory listing is the same before and after).
  - `ca_dir`: the env value wins; macOS gives `<home>/Library/Application Support/ferrobase/dev-ca`; Linux gives `$XDG_CONFIG_HOME/ferrobase/dev-ca`, else `<home>/.config/ferrobase/dev-ca`.
  - `a_damaged_ca_file_is_unreadable_not_a_new_ca` (a `ca.pem` of garbage: `Unreadable`; the file is not replaced).
  - `remove_deletes_the_files`.
- [ ] **Step 3 to 4: Run (compile error), implement, run.** ECDSA P-256 keys (`rcgen::PKCS_ECDSA_P256_SHA256`). `notBefore` is `now` minus one day (a device clock that is a little behind).
- [ ] **Step 5: All checks, then commit.** `git commit -m "Dev: the development CA of a user, with name constraints, and server certificates"`.

### Task 32: `ferrobase dev --tls`

*Order: after stage 2 and stage 4 (`session.rs` is a file of Task 23; the listeners are of Task 29).*

**Files:**
- Create: `crates/ferrobase/src/dev/tls.rs`, `crates/ferrobase/tests/dev_tls.rs`
- Modify: `Cargo.toml` and `crates/ferrobase/Cargo.toml` (`tokio-rustls = "=0.26.6"`, no default feature, with `ring` and `tls12`; it is in the vendored registry since Task 31 Step 1, so `$CARGO add --offline`), `crates/ferrobase/src/main.rs`, `crates/ferrobase/src/dev/mod.rs`, `session.rs` (the path of the CA file), `events.rs` (the values of `tls_url`, `ca_url`), `README.md`

**Interfaces:**
- Consumes: `DevCa`, `server_names`, `ServerCertificate` (Task 31); `axum::serve::Listener` (the trait that `ferrobase_sync::server::listener` implements: read it and follow its form); `DevSession::router_for(lists)` (Task 29).
- Produces:

```rust
// tls.rs
/// A listener that gives TLS streams. The handshake of one connection does not hold the accept of the next.
pub struct TlsListener { /* the TCP listener, the acceptor, a channel of ready streams */ }
impl TlsListener {
    /// # Errors
    /// The certificate or the key is refused by rustls.
    pub fn new(tcp: TcpListener, certificate: ServerCertificate) -> Result<TlsListener, rustls::Error>;
}
impl axum::serve::Listener for TlsListener { type Io = tokio_rustls::server::TlsStream<TcpStream>; type Addr = SocketAddr; /* … */ }
```

  The flags `--tls` and `--tls-port <n>` (default 8443; a usage error with no `--tls`). `DevArgs` gains `tls: Option<u16>`. With `--tls`, `dev()` loads or makes the CA (a warning when `days_left < CA_WARN_DAYS`), makes one server certificate in memory, and adds one `TlsListener` for each HTTP listener, on the TLS port, with `Lists` of that address and the TLS port. `ready` has `tlsUrl` (`https://127.0.0.1:<tls port>`) and `caUrl` (`http://127.0.0.1:<port>/__ferrobase/dev/ca.pem`); `addresses` gains the `https` URLs. `GET /__ferrobase/dev/ca.pem` answers the CA certificate (`application/x-pem-file`, the guard headers) when `--tls` is set, else 404.

- [ ] **Step 1: Tests (they fail to compile).** `dev_tls.rs`, with `FERROBASE_DEV_CA_DIR` in a temporary directory (in process: the session, a `TlsListener` on `127.0.0.1:0`, and a rustls client of the test that trusts only the CA of the directory):
  - (Each client of these tests verifies the chain with rustls and webpki, with the CA of the temporary directory as its only root. No test uses a trust store of the system or of the user.)
  - `https_and_wss_work_with_the_ca` (`GET /status` over TLS for the name `localhost` and for `127.0.0.1`; the dev socket upgrade over TLS with `Origin: https://localhost:<tls port>` is accepted).
  - `a_client_that_does_not_trust_the_ca_fails_the_handshake`.
  - `tls_1_1_is_refused` is not testable with rustls as the client (it has no TLS 1.1): assert instead the config: `the_server_config_has_tls_1_2_and_1_3_only` (the `ServerConfig` of `TlsListener::new` lists exactly these two versions).
  - `a_slow_handshake_does_not_hold_the_next_connection` (client A opens TCP and sends nothing; client B then gets `GET /status` 200; no timer: A is closed by the test at the end).
  - `a_connection_that_sends_plain_http_to_the_tls_port_is_closed_and_the_listener_lives` (then a good TLS request passes).
  - `the_guard_of_the_tls_listener_has_the_tls_port` (`Host: localhost:<http port>` over TLS is 403; `Origin: http://localhost:<tls port>` passes as its own origin with the scheme rule of 5d; `Origin: https://localhost:<http port>` is 403).
  - `the_ca_path_gives_the_certificate_and_not_the_key`; `with_no_tls_the_ca_path_is_404`.
  - `no_key_leaves_the_process` (S16: after a start with `--tls` and one request on each path of the router list (`/`, `/status`, the CA path, a bundle, a payload, an error answer): the directory of the data and of the app have no new `.key` or `.pem` file; the CA directory has only `ca.pem` and `ca.key`; no answer body, event line or log line holds the text `PRIVATE KEY`, or the base64 text of the CA key or of the server key, which the test reads through a hook).
  - `dev_command.rs`: `tls_port_with_no_tls_is_a_usage_error`; `the_ready_line_has_the_tls_url_and_the_ca_url`; `tls_port_0_takes_a_free_port` (`--tls --tls-port 0`: the `tlsUrl` of the `ready` line has a port that is not 0, and a TLS request to it gets `/status`).
- [ ] **Step 2 to 4: Run (compile error), implement, run.** `TlsListener::accept`: a task accepts TCP connections and starts one task for each handshake; a done handshake goes into an `mpsc` channel that `accept` reads; a failed handshake is a `debug` log line. The channel has a bound of 64; the accept task waits when it is full.
- [ ] **Step 5: README** ("Dev TLS": the flags, the CA and its place, the risk of the CA key and the name constraints, the URL of the CA, the steps on an iPhone and an Android phone, "the debug bundle stays on HTTP"). **All checks, then commit.** `git commit -m "Dev: ferrobase dev --tls, an HTTPS listener with the development CA"`.

### Task 33: `ferrobase dev trust`

*Order: after Task 30 (the debug binaries that trust a user CA) and Task 32.*

**Files:**
- Create: `crates/ferrobase/src/dev/trust.rs`, `e2e-native/trust-check.sh`, `e2e-native/maestro/dev-tls.yaml`
- Modify: `crates/ferrobase/src/main.rs`, `crates/ferrobase/src/dev/mod.rs`, `crates/ferrobase/tests/dev_command.rs`, `e2e-native/fixture/app/dev.tsx` (the button `dev-tls`), `README.md`

**Interfaces:**
- Consumes: `Runner`, `SystemRunner`, `DeviceResult`, `is_device_id`, `parse_adb_devices`, `parse_simctl`, `exit_code` (Task 19); `DevCa::{load_or_create, load, remove}`, `ca_dir` (Task 31).
- Produces:

```rust
pub struct TrustArgs { pub remove: bool, pub json: bool }
/// Installs (or with `remove` takes out) the CA of `dir` on the host, each booted simulator and each running emulator.
/// `macos` selects the host commands; on another system the host result has `ok: true`, the action `print`, and the commands in `message`.
pub fn trust(args: &TrustArgs, dir: &Path, macos: bool, login_keychain: &Path, runner: &dyn Runner, now: time::OffsetDateTime) -> anyhow::Result<Vec<DeviceResult>>;
```

  The calls (exact argument lists):
  - host, macOS, install: `security ["add-trusted-cert", "-r", "trustRoot", "-p", "ssl", "-k", <login keychain>, <ca.pem>]` (TLS only, and only the trust stores for TLS: CA review of Task 31, item 2); remove: `security ["remove-trusted-cert", <ca.pem>]`.
  - simulator, install: `xcrun ["simctl", "keychain", <udid>, "add-root-cert", <ca.pem>]`; remove: no simctl command takes one root out, so the result has `ok: true`, the action `skip`, and the message "erase the simulator's trust with: xcrun simctl keychain <udid> reset".
  - emulator, install: `adb ["-s", <serial>, "push", <ca.pem>, "/sdcard/Download/ferrobase-dev-ca.pem"]`, and the message with the steps in the Settings app; remove: `adb ["-s", <serial>, "shell", "rm", "-f", "/sdcard/Download/ferrobase-dev-ca.pem"]`.
  - `--remove` then calls `DevCa::remove(dir)`, also when a device step failed (the result list still has the failure, and the exit code is 1).
  - No hidden flag and no test seam changes the keychain argument: the binary always gives the login keychain of the user to `security`. So no automated run starts the real `ferrobase dev trust` on macOS (Global Constraints). The automated proofs are: the argument lists with `FakeRunner`; the binary with stand-in programs on `PATH`; the chain with rustls and webpki (Tasks 31 and 32); and the device check of Step 5, which installs the certificate with its own commands. The real host install is a line of the owner's checklist (Task 34).

- [ ] **Step 1: Tests (they fail to compile).** With `FakeRunner`: `trust_makes_the_ca_and_installs_it_on_the_host_and_each_device` (the exact calls, in the order host, ios, android); `on_linux_the_host_commands_are_printed_and_not_run` (no call of `security`, `update-ca-certificates` or `trust`; the message has the commands for Debian and Fedora); `remove_takes_it_out_and_deletes_the_directory`; `remove_with_no_ca_is_exit_0_with_a_message`; `a_failed_host_step_is_exit_1_and_the_devices_still_run`; `a_serial_with_shell_characters_is_skipped` (S17, the second half); `the_ca_path_argument_is_the_file_of_the_directory` (a directory with a space in its name is one argument). `dev_command.rs`: `dev_trust_json_with_stand_in_programs` (the binary with a `PATH` that holds ONLY stand-in scripts named `security`, `xcrun` and `adb`, which write their arguments to a file, and `FERROBASE_DEV_CA_DIR`: exit 0, one JSON object, the CA files exist with their modes, and the file has the argument lists. The real `security` program is not on that `PATH`, so the test cannot change a trust setting).
- [ ] **Step 2 to 4: Run (compile error), implement, run.**
- [ ] **Step 5: The device check, behind the lock, with no prompt and no change of the host.** A new script `e2e-native/trust-check.sh <ios|android>` (it calls `device_lock`, and uses `lib/wait.sh`). It never runs `security`, and it never runs `ferrobase dev trust` (on macOS that command changes the trust settings of the user and opens a password dialog, so an unattended run would wait there with the lock held). The steps:
  1. A temporary `FERROBASE_DEV_CA_DIR`, so the user's real CA is not touched. `stream_open`; start `ferrobase dev --native <p> --port 8081 --tls --tls-port 8443` on the fixture copy with `FERROBASE_PUBLIC_E2E_TLS_PORT=8443` (a port in use is `fail_setup`); `wait_event` for `ready`. `dev --tls` makes the CA in the temporary directory. Android: `adb reverse` for 8081 and for 8443, so the app uses `localhost`, which is a name of the server certificate. (Changed by nb-trust-ports: `--port 0 --tls-port 0`, both ports from the `ready` line, no `FERROBASE_PUBLIC_E2E_TLS_PORT`; the app reads the TLS port from `GET /__ferrobase/dev/tls-port`. See spec section 14.)
  2. The host, with no trust store: `curl --cacert <ca.pem> https://localhost:<tls port>/status` is 200, and `curl https://localhost:<tls port>/status` with no CA fails with a certificate error.
  3. The device, before the install: start the device and the debug app (`app_watch`); the lab screen's button `dev-tls` runs `fetch('https://<host of the bundle origin>:<tls port>/status')` and logs `[fixture] dev-tls <status>` or `[fixture] dev-tls-failed`. The flow `dev-tls.yaml` taps it; the check reads `dev-tls-failed` (so the later pass is not a pass for no reason).
  4. The install, with the commands that `dev trust` uses for a device and no other:
     - iOS: `xcrun simctl keychain <udid> add-root-cert <ca.pem>` (no prompt; it changes only that simulator).
     - Android: a user CA through `adb`, only on the emulator that this run started (the serial of `lib/android.sh`; the script refuses another serial): `adb -s <serial> root`; the file name is `<hash>.0`, with `<hash>` from `openssl x509 -subject_hash_old -noout -in <ca.pem>`; `adb -s <serial> push <ca.pem> /data/misc/user/0/cacerts-added/<hash>.0`; then `chown system:system` and `chmod 644` of that file through `adb shell`. When `adb root` is refused (an image of the Play Store): `fail_setup` with a message that names the image; it is not a skip.
  5. `app_unwatch`; stop the app and start it again (a running app does not read its trust store again); `app_watch`; `wait_event` for `native connected`; the flow taps `dev-tls`; the check reads `[fixture] dev-tls 200`.
  6. The clean-up, in the exit trap: iOS `xcrun simctl keychain <udid> reset` (no `simctl` command removes one root); Android `adb -s <serial> shell rm -f /data/misc/user/0/cacerts-added/<hash>.0`; stop the server and the device; delete the temporary CA directory.

  The last line is `<platform>: 4 checks ok, 0 failed`. Run each platform one time, and record the output in the task report. The debug binaries are those of Task 30 (the Android debug config trusts user CAs).
- [ ] **Step 6: README, all checks, the clean-up, then commit.** `git commit -m "Dev: ferrobase dev trust installs the development CA"`.

### Task 34: The documents, the checklist and the final checks

**Files:**
- Create: `docs/checklists/5e-real-phones.md`
- Modify: `README.md`, `docs/specs/2026-11-30-ferrobase-design.md` (sections 8, 11, 12), `docs/specs/2026-12-07-build-5d-web-dev-design.md` (sections 13 and 17: the `hello` fields, the `log` frame, the lists by listener), `docs/specs/2026-12-10-native-dev-5e-design.md` (the status line, each fact row, a section "Corrections after the plan was written" with each change that a task made), `.github/workflows/ci.yml`, `crates/ferrobase/tests/readme.rs`

- [ ] **Step 1: The checklist** (the owner does it; each line has a box, the command, and what must show): the Mac's LAN address and the phone's address; `ferrobase dev --native ios --lan <a> --device <phone>`; the iPhone: write the bundle location, the local network prompt, the app starts, a text change shows; a second device that is not listed gets no bundle (`curl` from another machine: 403); the Android phone: USB with `dev device`, then the LAN with "Change bundle location"; the host install, which no automated test does: `ferrobase dev trust` on the Mac (the password dialog of macOS shows; then `curl https://localhost:<tls port>/status` with no `--cacert` is 200, and Safari on the Mac opens the page with no warning), then `ferrobase dev trust --remove` (the same `curl` fails again, and the CA directory is gone); the CA install on each phone from `caUrl`, with the SHA-256 fingerprint that the phone shows compared to `caFingerprint` of the `ready` line before trust is turned on (TLS review of Task 32, item 1), the full-trust switch on iOS, a browser page over `https` on each; after part 1c: a browser sign-in on the phone over TLS, and a native sign-in over HTTP; the release app of the fixture beside a running `ferrobase dev --native ios` (spec 20: the app starts from its embedded bundle, and the server writes no `bundle` event). The first line says which tasks must be merged (28, 29, 35).
- [ ] **Step 2: The main design and the specs** (spec 29 lists each change). The README test list says that S10 (`the_listeners_are_loopback_and_the_lan_address_only`) is not built on Windows.
- [ ] **Step 3: CI.** The three targets run `dev_lan`, `dev_tls`, `dev_symbolicate` and the unit tests of `dev::` with `test-support`; the private address of Task 29 for Linux and macOS.
- [ ] **Step 4: The whole proof, one time.** The full suites of the three crates; the client tests; `e2e-native/run.sh ios`, `run.sh android`, `run-dev.sh ios`, `run-dev.sh android` (one after the other); `lock-test.sh`; `wait-test.sh`; `trust-check.sh ios`, `trust-check.sh android`; the two commands of Task 29 that prove that `target/release/ferrobase` has no test flag. Then the clean-up. Put the last line of each into the task report.
- [ ] **Step 5: Commit.** `git commit -m "Docs: native dev mode, the checklist for real phones, and the main design"`.

**PR group 7 (Tasks 31 to 34): stage 5 and the documents.**

---

## Part G: tasks that wait for another part

Each task starts only after the named part is in `origin/main` and merged into this branch. Until then the task is open, and the state of part 5e says so.

### Task 35: Auth in dev after part 1c

*Precondition: part 1c is merged (`crates/ferrobase-auth` exists; `--insecure-dev-auth` is gone from `serve`).*

**Files:**
- Modify: `crates/ferrobase/src/main.rs`, `crates/ferrobase/src/dev/mod.rs`, `lan.rs`, `session.rs`, `crates/ferrobase/src/backend.rs`, `e2e-native/run-dev.sh`, `e2e/dev-server.ts`, `README.md`, `docs/checklists/5e-real-phones.md`
- Create: `crates/ferrobase/tests/dev_auth.rs`

**Interfaces:**
- Consumes (read in the merged 1c code; record the exact names in the task report before the tests): the router of `/api/auth` and how `serve` builds it; the public URL setting; the check that refuses a browser sign-in on plain HTTP (`insecure_transport`); how the auth router learns the peer address and the `Origin`; `ferrobase auth create-user`.
- Produces: `ferrobase dev` has no `--insecure-dev-auth` and no `--dev-user`; it has `--public-url <url>` (default: the loopback URL of the listener, set after the bind). `LanError::InsecureAuth`, the `insecure_dev_auth` parameter of `lan::parse` and the test flag `--test-allow-lan-with-dev-auth` are removed. The auth router of `dev` gets a policy value for a request with no `Origin` over plain HTTP: `PlainHttpNative::Peers(Vec<IpAddr>)` (the devices of `--lan`; a loopback peer always passes). `serve` keeps the rule of 1c. When 1c has no seam for such a policy, the task adds the smallest one in `ferrobase-auth` (one enum and one parameter), with its unit test there, and the report names it for the 1c owner.

- [ ] **Step 1: Tests (they fail).** `dev_auth.rs`: `a_native_sign_in_over_http_from_loopback_is_accepted`; `a_native_sign_in_from_a_listed_device_is_accepted` (the "LAN" listener form of Task 29 with the test's peer listed); `a_native_sign_in_from_an_unlisted_peer_is_refused` (S19: the auth router is called directly, with no guard layer before it, and a peer that is not loopback and not listed: the refusal code of 1c for an insecure transport; so the rule does not depend on the guard); `a_browser_sign_in_over_http_on_the_lan_address_is_refused_with_insecure_transport`; `a_browser_sign_in_over_tls_with_a_public_url_of_the_tls_listener_is_accepted`; `a_token_is_accepted_on_a_host_that_is_not_the_public_url` (question 3 of spec 28: a token whose `iss` is the loopback URL is accepted on the LAN listener; when 1c compares `iss` with the `Host`, this test fails: STOP and report to the owner, do not change 1c's check here). `dev_command.rs`: the usage tests without the two removed flags; `the_lan_flags_that_are_refused` loses the `InsecureAuth` case; `lan_starts_with_sign_in`.
- [ ] **Step 2 to 4: Run, implement, run.** The device runner and the browser tests of 5d make their user with `ferrobase auth create-user` before the start and sign in through the client.
- [ ] **Step 5: The full suites, `run-dev.sh` on each platform, the README, the checklist's 1c lines, the clean-up, then commit.** `git commit -m "Dev: real sign-in in ferrobase dev, and the rule for a native sign-in on the LAN"`.

### Task 36: The fingerprint warning after part 5c

*Precondition: part 5c is merged (`ferrobase_build::debug_fingerprint` and `ferrobase fingerprint --configuration debug` exist).*

**Files:**
- Modify: `crates/ferrobase/src/dev/session.rs`, `clients.rs`, `crates/ferrobase-build/src/native/dev_shell.js`, `e2e-native/lib/record.sh`, `e2e-native/build-binaries.sh`, `crates/ferrobase/tests/dev_native_socket.rs`, `crates/ferrobase-build/tests/native_dev_shell.rs`, `README.md`

**Interfaces:**
- Consumes: `ferrobase_build::debug_fingerprint(app, platform)` (read its signature in the merged code); `ClientFrame::Hello::fingerprint`; `Event::Native::warning`; the shell's `readFingerprint()`.
- Produces: at the `hello` of a native client with a `fingerprint` that is not the debug fingerprint of the app for its platform: the `native` event has `warning: "the debug binary was built for another native set (<its value>, now <ours>): build the debug binary again"`, the log has the same line as a warning, and the client gets a new frame `ServerFrame::Warn { message }`, which the shell gives to `console.warn`. The client stays registered. The session computes the debug fingerprint at start and after each Config change. A `hello` with no `fingerprint`: no warning.

- [ ] **Step 1: Tests (they fail).** `a_native_hello_with_another_fingerprint_gets_a_warning_and_stays` (the event, the `warn` frame, then a change still gives this client its frame); `the_same_fingerprint_gives_no_warning`; `no_fingerprint_gives_no_warning`; `a_package_json_change_computes_the_fingerprint_again`; the shell: `a_warn_frame_is_one_console_warn`; `the_fingerprint_of_the_binary_is_in_hello` (the stand-in of One's updates module gives a runtime version).
- [ ] **Step 2 to 4: Run, implement, run.** `record.sh`: the debug record uses `ferrobase fingerprint --platform <p> --configuration debug`; the debug binaries get that value as their runtime version by the binary build step of 5c. Build both debug binaries again; `run-dev.sh` on each platform: the flow `start` gains the check "the `native` event has a `fingerprint` and no `warning`".
- [ ] **Step 5: All checks, the clean-up, then commit.** `git commit -m "Dev: a warning for a debug binary with another fingerprint"`.

### Task 37: One engine wrapper for web and native

*Precondition: part 5d is merged into `main`, so `crates/ferrobase-build/src/dev.rs` has no other lane that changes it.*

**Files:**
- Create: `crates/ferrobase-build/src/dev/core.rs`
- Modify: `crates/ferrobase-build/src/dev.rs`, `crates/ferrobase-build/src/native/dev.rs`

**Interfaces:**
- Consumes: the parts that `DevWeb` and `DevNative` both have: the `Pending` value and the three callbacks, the `turn` mutex, the client table with the observer, `take_task`'s mapping of the engine's results.
- Produces: `pub(crate) struct EngineCore` in `dev/core.rs` with those parts; `DevWeb` and `DevNative` hold one. 5d has a private struct `Core` in `dev.rs` already ("the engine and its state, which the task of each call shares"): this task moves the shared fields of `Core` into `EngineCore`, and `Core` keeps only the fields of the web build (the lazy ids, the stylesheet state). It does not add a second struct with the same parts. No public name changes, and no behaviour changes.

- [ ] **Step 1: The tests exist.** Run `dev_facts`, `dev_engine`, `native_dev_facts`, `native_dev` before the change and keep the counts.
- [ ] **Step 2: Move the code.** One commit; no test changes.
- [ ] **Step 3: Run the same tests.** Expected: the same counts, all pass.
- [ ] **Step 4: All checks, then commit.** `git commit -m "Build: one engine wrapper for the web and the native dev builds"`.

---

## Pre-flight scan

Read before Task 1. Each row was checked in the text of this plan. "Ruling" is the decision for a conflict; the task text above already has it.

### Pairs of tasks that share a file or an interface

| Tasks | Shared | Conflict and ruling |
|---|---|---|
| 2, 9 | `native/dev.rs`: `DevNative`, `NativeTask`, `NativeDevOutput` | A spike type and a second final type would be two names. Ruling: Task 2 makes the types with their final names, hidden; Task 9 only adds (`bundle`, `full_build`, `head_line`) and fills the field `page_change` |
| 2, 8 | The development values | Task 2 takes the defines from `env::client_defines(.., EnvMode::Development)` and sets the two prelude tokens, so each bundle of part A runs with development values. Task 8 adds only the env files of dev mode and `Build::NativeDev` |
| 2, 3, 15 | Who lowers | The plugin does not lower in dev mode. `DevNative` lowers a patch in `take_task`; the chunk is lowered by `lower` (Tasks 2 and 3) and then by `DevNative::bundle` (Task 9), which the session calls (Task 15). No other code calls `lower_block_scoping` for dev output |
| 2, 5, 11 | The shell stand-in in the prelude | Task 2 writes a stand-in object with each member of the 5d contract and a real `load`; Task 5 uses it as it is and calls `applyJs({url, seq, changedIds})` of the runtime; Task 11 replaces it with `dev_shell_head.js`. The client id of part A is `spike` in each of them |
| 3, 5, 21, 22 | The scratch server and the lab screen | Task 3 creates the server, Task 5 adds three paths and creates `app/dev.tsx`, Task 21 adds the product parts of the screen and deletes the server. When Task 5 moves to part C, Task 21 creates the screen, and Task 22 deletes the server |
| 3, 21, 33 | `lib/wait.sh` | Task 3 owns it (with `wait-test.sh`); `run-dev.sh` and `trust-check.sh` source it and add no read of their own |
| 4, 22 | The preamble and the footer in the native plugin | Task 4 writes them for the facts; Task 22 puts them behind `fast_refresh()` and adds the two warnings |
| 7, 26, 27 | `maps: bool`, `lower_mapped` | Task 7 makes the chain; Task 26 turns `maps` on in the session and keeps the maps; Task 27 reads them. When N6 is refuted, `maps` stays false and Task 13's 404 for `/symbolicate` stays |
| 9, 15 | `head_line` and the client id | The build crate writes the line; the session makes the client id (from `getrandom`, in the form of `is_client_id`) and gives the secret. The kept bundle text never holds the head line |
| 12, 14, 15 | `SessionSecret` | Task 12 makes it; Task 14 gives it to `DevSite::respond`; Task 15 makes the one value of a session and gives it to the head line and to `Clients` |
| 12, 14, 15, 23, 26 | The state by engine | `ClientPlatform` (Task 12) is the key. Task 14 changes `DevSite` to one slot for each engine (`set_engine(platform, n)`, `add_patch(platform, ..)`); Task 15 changes `Clients` to one `PageState` for each platform; Task 23 adds native patches with the platform of their engine; `NativeMaps::engine_closed(platform)` of Task 26 follows the same rule |
| 15, 27, 29 | `file_reads()` | Task 15 makes the counter and `dev::read_for_request`; Tasks 27 and 29 only read it |
| 13, 15, 16, 27 | The router paths | Task 13 makes the answers; Task 15 routes status, bundle, assets and the refused list, with 404 for `/message`, `/hot`, `/symbolicate`; Task 16 and Task 27 replace those three |
| 14, 28, 29, 32 | `guard::Lists` | Task 14 makes the type and the loopback value; Task 28 makes the LAN value; Task 29 uses one value for each listener; Task 32 makes the values with the TLS port |
| 19, 33 | `Runner`, `DeviceResult`, the id checks | Task 19 owns them in `device.rs`; Task 33 imports them |
| 19, 28, 32 | `DevRunArgs` in `main.rs` | Each task adds flags to the one struct that Task 19 makes |
| 28, 35 | `LanError::InsecureAuth` and the test flag | Task 28 adds both; Task 35 removes both |
| 1, 36 | The debug record | Task 1 writes the fingerprint with the word `debug`; Task 36 changes it to the debug fingerprint of 5c |
| 5d Tasks 27 to 31, this plan | `runtime.js`, `dev.rs`, `session.rs`, `clients.rs`, `site.rs`, `frames.rs` | The 5d lane still changes these files. Ruling: this plan adds to them in new functions, new match arms and new fields. The lines of 5d that it changes by design are named in the conflict rule of Global Constraints (the guard call, the serve call, `Clients::upgrade`, `DevSite::{set_engine, add_patch, respond}`, `Clients::set_state` and the build check, the two prelude lines). The lane merges `web-dev-5d` at the start of each part and follows that rule |

### Each spec section against its tasks

| Spec section | Tasks |
|---|---|
| 5 (N1 to N6, the gate) | 2 to 7 |
| 6 (the command, the events) | 12, 18, 19, 28, 32, 33 |
| 7 (the stock endpoints) | 13, 15, 16, 27 |
| 8 (the native bundle) | 2, 8, 9 |
| 9 (the shell, the socket additions, the secret) | 11, 12, 14, 15 |
| 10 (Fast Refresh) | 4, 5, 22, 23, 25 |
| 11 (styles) | 10, 24, 25 |
| 12 (how a phone finds the server, `dev device`, `devServerUrl`) | 18, 19, 20 |
| 13 (the LAN listener and the guard) | 14, 28, 29 |
| 14 (dev TLS) | 31, 32, 33 |
| 15 (the network config) | 30 |
| 16 (LogBox and the errors) | 11, 16 |
| 17 (`/symbolicate`) | 7, 26, 27 |
| 18 (the backend restart) | 17 |
| 19 (auth) | 28 (before 1c), 35 (after 1c) |
| 20 (OTA, the fingerprint) | 15 (`/ota/v1` is 404; the `fingerprint` field), 36 |
| 21 (the test layers, the lock, the checklist) | 1, 21, 25, 34 |
| 14 (`dev trust`), the real host install | 34 (the owner's checklist; no automated run) |
| 22 (S1 to S21) | S1, S2, S4: 29; S3: 14; S5, S6, S7, S13, S21: 15 (S6 also 14); S8, S12: 12; S9: 28; S10: 29; S11: 27; S14, S15: 31; S16: 32; S17: 19, 33; S18: 18; S19: 35; S20: 30 |
| 25 (each flag) | 18, 19, 28, 32, 33, 35 |
| 29 (other documents) | 34 |

### Changes from the pre-flight review of 2026-12-10

The review is `.superpowers/sdd/2026-12-10-native-dev-5e/preflight-review.md` (1 BLOCKER, 7 HIGH, 14 MEDIUM, 15 LOW). The task count stays 37. What changed:

| Finding | Where it is fixed |
|---|---|
| B1 | Global Constraints and Task 1 Step 1: the precondition that `web-dev-5d` contains `a74dff4c` |
| H1, M12 | Tasks 2 and 5: the stand-in shell has a real `load`; N3 calls `applyJs({url, seq, changedIds})`; the outcomes of Task 5 Step 5; the one client id `spike` |
| H2 | Task 2: the prelude tokens. Task 8 no longer changes the prelude |
| H3, H4 | Task 14 (the site by engine), Task 15 (`Clients` by platform, the two `hello` tests), Task 23 (`a_web_patch_and_a_native_patch_both_stay_served`) |
| H5 | The start of parts C, D, E and F, and the "Order" line of Tasks 28 to 33 |
| H6 | Task 31 Step 1, the Tech Stack line |
| H7 | Global Constraints, Task 33 (no test seam for the keychain; Step 5), Task 34 Step 1 |
| M1, M3, L1, L2, L7 | Task 2 (`lib.rs`, the two option fields, `page_change`, the patch pattern, `fast_refresh_state`) |
| M2 | Tasks 2 and 8 (`client_defines`) |
| M4 | Task 11 |
| M5, L8 | Task 4 (the run-order test, the kept hook, part A), Task 5 (`refresh-hook same=… renderers=…`) |
| M6 | Task 2 Step 5 and Task 3 check 3 |
| M7 | Global Constraints, Task 3 (`lib/wait.sh`), Tasks 21 and 33 |
| M8 | Task 15 (`file_reads()`, `dev::read_for_request`) |
| M9 | Task 29 (the CI step), Task 34 Step 4 |
| M10 | Global Constraints, the conflict rule |
| M11 | Tasks 17 and 29 |
| M13 | Task 6 Step 4 |
| M14 | Tasks 15 and 16 (the five tests) |
| L3, L4 | Tasks 12 and 15 |
| L5 | The file lists of Tasks 22, 26 and 33 |
| L6 | Task 37 |
| L9 | Task 21 Steps 1 and 2 (the setup check) |
| L10 | Task 6 |
| L11, L12 | Tasks 10 and 17 (guards with no red run) |
| L13 | Task 26 (S7 reads the maps), Task 34 Step 2 (S10 on Windows) |
| L14 | Task 33 Step 5, the clean-up |
| L15 | Task 32 (`tls_port_0_takes_a_free_port`), Task 19 (`the_plain_output_has_one_line_for_each_device`), Global Constraints (`CARGO_HOME` of the scripts) |

### Deferred pre-flight items

These LOW items are not fixed in this plan. Each needs more than a line of a task.

| Item | Why it waits | Where it goes |
|---|---|---|
| L15, spec 20: "a release binary that connects to a dev server keeps its embedded bundle" has no test | The proof needs a release binary and a running `ferrobase dev` on port 8081 in one device run: a new mode of `run.sh` or `run-dev.sh`, and a release build of the fixture that points at the dev port. It is a device run of about the size of a flow | A line of the owner's checklist (Task 34 Step 1 adds it: start `ferrobase dev --native ios`, open the release app of the fixture, and see that no `bundle` event comes). A device flow is a later item (spec 23) |

### Corrections after Tasks 4 and 5 (2026-12-11)

1. **The check of the device half of N4.** `renderers=<n>` of 1 or more is no check: react-refresh 0.14.2 makes its own hook when no DevTools hook exists, and that hook keeps no renderer in `renderers` (facts file, N4). The lab logs the first commit through the hook (`refresh-hook commit renderer=<id>`). Task 25 (the device flows of stage 2) uses that line, not `renderers`.
2. **StrictMode.** A dev build runs a mount effect two times at the mount. A check that a hot update did not mount a component again counts the mount lines after the update, not `mounted 2` (Tasks 21 and 25).
3. **The eval of a payload.** Neither the simulator nor the emulator has `globalThis.globalEvalWithSourceUrl`; the shell's indirect `eval` with `//# sourceURL=` is the path that runs (Task 11). The text for Hermes makes a patch strict (`"use strict";` first) and runs the chunk's modules in a strict function (Review 3).
4. **5d moved the refresh set-up out of a module (`web-dev-5d` `0bf8be89`, not merged yet).** `virtual:ferrobase-preamble` is gone on the web. The refresh set-up is the script `/__ferrobase/dev/refresh.js` (`ferrobase_build::dev::REFRESH_PATH`, `DevWeb::refresh_script()`, `DevSite::set_refresh_script`): it calls `injectIntoGlobalHook(globalThis)`, sets `$RefreshSig$`, and keeps the runtime in `globalThis.__ferrobase_refresh__`, which the dev runtime reads at its start. Other changes of that commit: `dev_index_html` has a fifth argument `refresh: bool`; `SessionOptions.threads: BackendThreads`, and a caller that drops the `DevSession::start` future calls `threads.end().await`. Consequences for this plan:
   - The native preamble of Task 4 (`dev_stubs::native_preamble_module`) calls `__rolldown_runtime__.setRefresh(runtime)` from the first import of the entry. That module runs after the runtime chunk has started. When the runtime reads `__ferrobase_refresh__` only at its start, the native preamble is too late, and the merge that brings `0bf8be89` must change the native path (at the start of part B, or Task 22 at the latest).
   - A native host has no HTML, so the native bundle must set `__ferrobase_refresh__` before the runtime starts and before React Native starts. React Native's own `setUpReactRefresh` requires `react-refresh/runtime` from the chunk, so a second copy in a separate script would break the "one copy" half of N4. The options, for the coordinator: (a) the dev runtime reads `__ferrobase_refresh__` when it first needs it (the first `$RefreshReg$` or `applyJs`), not at its start, and the native preamble module sets it (the smallest change; N4's run order stays as proved); (b) the server puts a script before the chunk that only reserves the global, and the native preamble module fills it before React Native starts. Recommendation: (a).
   - Task 22 ("the refresh transform, the dev footer and the native preamble in the product") takes the decision. Until that merge, Tasks 4 and 5 hold on the base `82fa961b`.
5. **Maps (Task 7, for Tasks 26 and 27).** `lower_mapped` gives the map of the bundle as a phone gets it (the head line, the notice line, then the lowered text: 2 lines before the first mapped line), so the session uses that map as it is. A patch's map is `Patch::map` (no lines before it). The view config that the codegen makes maps to the line and the column of its `export default codegenNativeComponent` statement (Review 7, item 7). A module that only One's dependency patches change has no mappings.
6. **Correction 4 done (during Task 9, 2026-12-11).** The merge of `web-dev-5d` at `10fbf894` (`7bea26c1`) brought the lazy read of `__ferrobase_refresh__`; the native preamble now sets that global (option (a)) and calls no `setRefresh`. Task 22 keeps this; it does not decide it again.
7. **Review 7 (2026-12-11).** The text for Hermes adds no strict mode (the chunk and a patch), as the production IIFE: Rolldown's dev chunk has no factory for an ESM module, so strict mode for ESM modules only has no place to stay. An `async` factory of a patch is a top-level `await` and an error. A computed `import()` of a package becomes a rejected promise. `lib/lock.sh` forwards INT, TERM and HUP to the runner's group, and each adb call runs without descriptor 8. Facts file, N2, "Review 7".
8. **Task 9.** `DevNative` keeps the asset files of each asset module by module id, by the path below `/assets/` that React Native asks for (`NativeAsset::served_paths`; `@<scale>x` on both platforms), and drops the files of a module that no module imports. The missing-export rules of 5d (D35) are a copy of `DevWeb`'s in `native/dev.rs` (`judge_warnings`), because a change of 5d's `collect` is outside the conflict rule; Task 37 makes one wrapper. The stub of `HMRClient` is in the `resolve_id` hook of `native/mod.rs`; `native/resolve.rs` (the resolve options) did not change.
9. **Review 9 (2026-12-11).** A build is good only when the checks of the text for Hermes pass on its chunk (`swc::hermes_dev_check`, at the end of each task, with or without a client): a top-level `await` is a failed build, and the last good build stays. `NativeDevBundle::build` is the build number of the text, and `head_line` takes the bundle. The kept lowered text is replaced only by a higher build. `DevNative::bundle_for(client)` registers the client and takes the build in one step; the session (Task 15) calls it for a bundle request, not `register_client` and then `bundle`. The asset record keeps an asset only when an entry of the graph reaches its module; a module with a file that cannot be read is not recorded and is read again at the next build.
10. **Task 15, `/assets`.** Before the exact match with the keys of `NativeDevOutput::assets`, the handler removes the query (React Native adds `?platform=…&hash=…`) and percent-decodes the path (a file name with a space or a non-ASCII character).
11. **Review 15 (2026-12-11), the log capture of the tests.** A test that reads log lines uses `ferrobase::test_log::Capture` (feature `test-support`): one global `tracing` subscriber whose lines go to the capture of the logging thread, with a rebuild of the interest cache at each capture start. A scoped subscriber (`tracing::subscriber::set_default`) misses its line when another thread hits the call site first while it is the only registered subscriber (`dev_socket::a_warning_that_another_thread_hit_first_is_in_the_capture`). `crates/ferrobase/src/test_log.rs` is a byte-for-byte copy of the file of the 5c lane (`ota-5c`), so the merge of the two lanes keeps one file; a change of it in either lane goes to both. The capture has `INFO` and up: the S7 test (`the_secret_is_only_in_the_head_line`) no longer reads `DEBUG` and `TRACE` lines.
12. **Review 15 (2026-12-11), the native tasks run apart from the web (ruling).** The order of Task 15 ("the web task, then one task for each native engine, then the styles step, then the backend procedure") changes: the loop does the web task, the backend procedure and the web frames and events of a batch, then gives the batch to the native worker (`session/native.rs`, `NativeWorker`), a task of its own that runs the native tasks one at a time (`android`, then `ios`, batch after batch) and sends their frames and events. So a lazy request, a socket event and the web task of the next batch never wait for a native task; the `built` event of the web comes before those of the native engines, as before. A Config batch takes the engine numbers of the new native engines in the loop, so the numbers of a session stay one sequence. A bundle request holds the lock of its engine only to take a handle of the engine; its lowering step runs after the lock is let go. The stop cancels the worker; a build that it left running ends before the engine closes.
