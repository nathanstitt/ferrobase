# Native spike 2: plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:executing-plans to work this plan task by task. This is a spike: the product is written answers. Code is thrown away.

**Goal:** Answer the questions that block the plans for part 5b (native bundles) and part 5c (OTA updates). Each answer is "yes, this way", "no, because", or "partly", with evidence that another person can run again.

**Why now:** The first spike (`spike/answers/SUMMARY.md`) proved a native bundle on iOS and Android with no Node, on a small app. It left these open: view-config codegen, One's `node_modules` patches without One's build, the two launcher changes for updates, the cause of one failed update run, and native styles beyond 9 classes. A plan for 5b or 5c written before these answers would be a guess.

**Where:** branch `native-spike-2`, directory `spike/` (it exists: the first spike's fixture app, build tool `spike/crates/spike-build`, patches, Maestro flows and check scripts). `spike/README.md` says how to restore the files that were removed for size.

**Tech stack:** as the first spike (`spike/answers/VERSIONS.md`): One 2.24, React Native 0.88, Hermes bytecode 99, rolldown =1.3.2 with the pnpm override that the first spike needed, Xcode with an iOS simulator, an Android emulator, Maestro; pnpm only.

**Parent design:** `docs/specs/2026-11-30-ferrobase-design.md` section 8 ("Hermes bytecode", "OTA", "Port of One's build", "Styling") and section 12 ("Not proved by the spike").

## Rules for this spike

- The output of each task is one file `spike/answers2/Q<n>-<name>.md` with: the question, the answer in the first line (yes / no / partly), what was done, the evidence (commands and their output, file and line references into One or React Native, screenshots where a screen is the proof), what was NOT checked, and the consequence for the plan of 5b or 5c.
- An answer says only what was seen. "It should work" is not an answer. A stop rule applies to each task: when the time box ends, write what is known and what is not, and stop.
- A check that passes because a step was skipped is a failed check. Each check script exits non-zero on failure.
- Apps on a simulator are checked with Maestro flows or with a script that reads the app's log, not by a person who looks at the screen, except where a task says a screenshot is the evidence.
- No Node, Bun or Deno in the build path of the spike's build tool. Node is a tool for the fixture (pnpm) and for reading One's own behaviour as a reference. pnpm only. No Docker.
- No change outside `spike/` and `docs/`. Nothing from this branch merges into `main` except the answers and the plan, with large binary files removed (as after the first spike).
- The human starts the simulators and is present for tasks that need a device screen. Each such task says so in its first line.

## Tasks

### Task 1: Restore the fixture and prove the baseline again

**Time box:** half a day. **Needs the human:** to open the simulator and emulator once.

- [ ] Follow `spike/README.md` to restore the removed files. Install with pnpm. Build the fixture's iOS and Android release binaries as the first spike did.
- [ ] Run the first spike's check scripts for Q2 (native bundle runs), Q3 (bytecode) and Q8 (Maestro). Record the versions in `spike/answers2/VERSIONS.md`.
- [ ] **Answer Q0:** does the first spike's result still hold today, on this machine, with the same pinned versions? If a check fails, find the cause before any other task.

### Task 2: View-config codegen

**Time box:** one day.

The React Native codegen for view configs (the Babel plugin `@react-native/babel-plugin-codegen`) turns `codegenNativeComponent<Props>(...)` calls into static view configs. The first spike did not wire a Rust replacement.

- [ ] Find which packages in the fixture and in a larger sample (react-native itself, react-native-screens, react-native-gesture-handler, reanimated, react-native-svg, safe-area-context) have `codegenNativeComponent` calls, and what happens at run time with NO codegen step on the New Architecture (does React Native fall back to a run-time path, with a warning or an error?). Evidence: the app's log on both platforms.
- [ ] Try the Rust crate that the design names for this step. Record its name, version, licence and maintenance state, and its output for five components against the Babel plugin's output (generate the reference once with Node).
- [ ] **Answer Q1:** is a codegen step necessary for a correct app, and if yes, does a Rust crate do it, or what is the smallest thing Ferrobase must write?

### Task 3: One's `node_modules` patches without One's build

**Time box:** one day.

One's Vite plugins patch some packages in `node_modules` in place when One's own build runs. Ferrobase does not run One's build.

- [ ] List every patch that One 2.24 applies (file and line in One's source; the package, the file and the change), for web and for native.
- [ ] For each: is it necessary for the fixture's native bundle to run, for a larger set of common packages, or only for One's own dev server? Evidence: build with and without it.
- [ ] Decide the form: patches applied by the Ferrobase build in memory (a Rolldown transform on the matching module), never on disk. Prove one such patch end to end on the simulator.
- [ ] **Answer Q2:** which patches must Ferrobase carry, how many lines, and how does a One upgrade show that a patch changed (a check that compares One's patch list with Ferrobase's)?

### Task 4: The failed update run of the first spike

**Time box:** one day. **Needs the human:** a simulator.

In the first spike one update run failed with no known cause (`spike/answers/Q6-update-url.md`).

- [ ] Read that answer and its evidence. Build a script that runs the whole update flow 20 times from a clean install on iOS and on Android (install the binary, start it, point it at a local update server, publish bundle B, restart, assert from the app's log that B runs).
- [ ] If it fails at least once, find the cause (logs of One.Updates' native code, the manifest, the asset hashes, timing of the first check).
- [ ] **Answer Q3:** the cause, or "20 of 20 runs pass on both platforms and the failure did not happen again", with the logs.

### Task 5: "The connected server's bundle wins"

**Time box:** two days. **Needs the human:** a simulator.

One.Updates takes a bundle only when it is newer (`createdAt`) than the one that runs. Ferrobase needs: the app runs the bundle that its server names, also an older one (a change of server, a roll back), and it downloads nothing when it already has that bundle.

- [ ] Read One.Updates' selection code on iOS and Android (file and line). Write down each place that compares `createdAt` or picks the "best" update.
- [ ] Make the smallest patch of the two launchers so that the bundle whose id the server names is the one that runs. Keep it as patch files in `spike/patches/`, with line counts.
- [ ] Prove with the 20-run script of Task 4, extended: server 1 has bundle A; the app runs A; the server publishes B (newer): the app runs B; the server rolls back to A (older): the app runs A; the app is pointed at server 2, which has bundle C that is OLDER than A: the app runs C; the app is pointed back at server 1: it runs A with no download (assert from the server's request log).
- [ ] The bundle id: a hash of the build inputs, in the manifest's `metadata`. Prove that two builds of the same inputs on two machines (this Mac and a Linux CI runner) give the same id, or say what differs.
- [ ] **Answer Q4:** the patch (lines for each platform), what an upstream option in One would need, and every case above with its result. Say what happens when the server is not reachable at start (the app runs the last bundle it has).

### Task 6: Fingerprint and "update the app"

**Time box:** one day. **Needs the human:** a simulator.

- [ ] Compute the runtime fingerprint (native modules and the Hermes bytecode version) from the fixture in Rust, and compare with what Expo's fingerprint tool gives for the same app as a reference. List the inputs that change it.
- [ ] Prove the client report: the app sends its bytecode version (`HermesInternal.getRuntimeProperties()['Bytecode Version']`) and its fingerprint to the server; a server that has no bundle for that pair answers "update the app"; the app shows that text and does not crash.
- [ ] Add a native module to the fixture's JavaScript that the installed binary does not have: the fingerprint changes and the server refuses to send the bundle.
- [ ] **Answer Q5:** the fingerprint's inputs, where the app gets it at run time, and the wire shape of the report and the refusal.

### Task 7: uniwind on native beyond nine classes

**Time box:** two days. **Needs the human:** to look at screenshots.

Part 5a proved uniwind's themes on web, byte-equal to its Vite plugin. Native is open.

- [ ] Run uniwind's native build path (its Metro transformer logic) in QuickJS with the adapter of the first spike, for a fixture screen with: two themes, dark mode that follows the system, the variants `active:` and `disabled:`, a breakpoint, and 40 common classes (spacing, colour, flex, text, border, opacity, a transform).
- [ ] Compare the generated style data with what uniwind's own Metro transformer writes for the same screen (generate the reference once with Node and Metro).
- [ ] On the simulator and the emulator: assert computed styles through the test ids where React Native exposes them, and take screenshots for the rest. A theme switch at run time changes the screen with no reload.
- [ ] **Answer Q6:** equal or the differences; what the native adapter must supply; which uniwind features do not work.

### Task 8: A phone, and the size of the work

**Time box:** one day. **Needs the human:** a real iPhone and a real Android phone, for one hour.

- [ ] Install the release binaries on one real phone of each platform. Run the update flow of Task 5 against a server on the local network with dev TLS (a certificate that the phones trust). Measure the app's start time with bytecode.
- [ ] **Answer Q7:** does everything that passed on the simulators pass on real phones? What does dev TLS need on each platform?
- [ ] Write `spike/answers2/SUMMARY.md`: one line for each question; the decisions that the human must make; the changes to the design's section 8; the risks; and an estimate of parts 5b and 5c in tasks.

## After the spike

- The human reads `SUMMARY.md` and makes the listed decisions.
- The specs and plans for part 5b and part 5c are written from the answers.
- The branch is merged into `main` without images and other large files, as after the first spike.
