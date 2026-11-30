# Spike summary

Date: 2026-11-30. Branch `spike`. Fixture: a One 2.24.0 app (React Native 0.88, Hermes V1) with 5 screens. The build tool `spike-build` is Rust and runs with no Node, Bun or Deno on `PATH`.

**Scope of every result below:** one Mac (macOS, arm64), one iOS simulator, one Android emulator, one small app. Nothing was built or run on Linux, which is the server's main target.

| # | Question | Answer | Effect on the design |
|---|---|---|---|
| 1 | Web SPA with Rolldown and Oxc | **Yes.** 0.14 s to 0.29 s; passes the same Playwright check as One's own build | Section 8 stands. Ferrobase also re-implements some Vite behaviour (`import.meta.glob`, `process.env`, asset URLs, HTML) |
| 2 | Native bundle; One's Rust transforms; Flow | **Partly.** The bundle runs on iOS and Android, with Reanimated and `One.Location`. One's transforms are TypeScript, not Rust | Use SWC crates (Flow strip, Hermes loop fix) and a worklets crate. Ferrobase depends on SWC and on Oxc |
| 3 | Hermes helpers, two versions | **Yes** (macOS). Built from source in 28 s each, embedded, bytecode runs on both platforms | Human decision: one compiler for each Ferrobase version |
| 4 | `oxc_react_compiler` at tinycld's size | **Partly.** 3,955 files in 0.39 s with no error; agrees with Babel on which functions are memoized in two samples. tinycld was not run with the output | Step 4 stands; it runs before Rolldown with its own Oxc version |
| 5 | Tailwind v4 with uniwind | **Partly.** Works on web, iOS and Android for the fixture's 9 classes. Tailwind's compile step is byte-identical to Node in Rust (third-party crate) and in QuickJS. uniwind's build code needs QuickJS | The human selects the Tailwind compile path. QuickJS stays for uniwind. One adapter for each styling library |
| 6 | Run-time update URL | **Partly.** An 8-line patch of each One launcher gives it; a Rust-made update is accepted. One unexplained failed run | A patch or an upstream change, not a native module. One's "newest wins" rule does not fit "many servers" |
| 7 | Fast Refresh from Rust | **Partly.** Full reload on web works (0.2 s to 0.3 s). The dev engine gives HMR patches. No client runtime, no native dev mode | Full reload stays the v1 minimum. Native dev mode needs its own spike |
| 8 | Native e2e tool | **Partly.** Maestro: 10 of 10 on each platform, parallel on iOS, no Node. Detox and Appium not run | Maestro is a working choice. The comparison is not done |
| 9 | Binary size and start time | **Measured** (macOS). 50 MB (17 MB with a size profile and strip); start below 10 ms; a native build about 4 s | Linux is not checked at all |

Times differ a little between answer files, because each was measured when its task ran and the fixture grew; Q9 has the final numbers.

## Gate
Questions 1, 2, 3 and 5 decide whether the design can go on. Each line below is true for macOS arm64 and a small app only.

- **1: yes.**
- **2: yes for the result** (a working native bundle with no Node), with a change: the transforms come from SWC and third-party crates, not from One.
- **3: yes**, on macOS. A Linux build of the Hermes compiler was not tried, and the npm package has no Linux arm64 binary.
- **5: yes for the small case**, with a change: uniwind's build code runs in QuickJS; Tailwind's compile step can be Rust or QuickJS. Themes, variants on native and plugins are open.

The design can go on to sub-project 5 with the changes below. A Linux build is the first thing to prove there.

## Decisions by the human during the spike
- **One Hermes compiler** for each Ferrobase version; the app store version of the app moves in step. No set of embedded compilers.
- **Location** (and One's native modules in general) must work; it was added to the checks and passes.
- **pnpm or npm only**, never Bun, for the fixture and test tools.

After the spike (2026-11-30):
- **Tailwind compile step:** the Rust `tailwind` crate. QuickJS stays for uniwind's build code.
- **A phone with another bytecode version** gets "update the app". No plain JS fallback.
- **No Detox or Appium comparison.** Maestro is the native e2e tool.
- **uniwind is accepted** as the styling library, with Ferrobase's own adapter for native. NativeWind is not tested.
- **Update selection:** the connected server's bundle wins, not the newest one. One's `createdAt` rule must be replaced.

## Decisions that the human must still make
None. All were made on 2026-11-30 (see above).

## Changes to make in the spec
- **Fixed decisions, "Language":** add "Rust 1.97 or later" as the toolchain floor (from Rolldown).
- **Section 8, steps:** replace "Run the React Native transforms in Rust … use One's Rust transforms as crates" with: Flow strip (SWC), worklets (a Rust crate), view-config codegen (a Rust crate; not yet wired), block-scoping lowering for Hermes on the final chunk, including Rolldown's runtime.
- **Section 8, "Port of One's build":** add Metro's native resolve conditions, the `one:ios-sdk` resolver, One's in-place patches of `node_modules`, and the Vite behaviours of Q1.
- **Section 8, "Styling":** replace the text with the two Tailwind options above, QuickJS for the styling library's build code, and Rust for the scanner, Lightning CSS and file access. Name uniwind as the first adapter.
- **Section 8, "Hermes bytecode":** one compiler helper; the client reports `HermesInternal.getRuntimeProperties()['Bytecode Version']`.
- **Section 8, "OTA":** the update URL is a patch of One's launchers. The "same bundle id, no download" rule is app code that is not built yet.
- **Section 8, "Dev mode":** native dev mode is not covered by the spike.
- **Section 8, "Build resources":** no minimum server size yet; the fixture needs about 400 MB.
- **Section 8:** app code should not build with `shim_missing_exports`, or the build must fail on its warning: a wrong import built with a warning and failed at run time (Q2).
- **Section 11, "Native e2e":** Maestro, with a deep link for the server URL.
- **Section 11, "Dev TLS":** confirmed as necessary: an Android release binary refuses plain HTTP.
- **Section 12, sub-projects:** add a Linux build with CI as an early task.
- **New risks to record:** a Rolldown upgrade can break native apps at start with no build error; the worklets crate can stop the process and pins SWC versions; the uniwind adapter depends on uniwind's internal source layout; Ferrobase carries patches of One's native code; `oxc_react_compiler` is marked experimental.

## Deviations from the plan
- **Task 1:** the fixture was written by hand (One's create command is interactive). Debug binaries and a run of One's own dev server were moved to Task 8 and then not done at all. The fixture has no monorepo symlink and no `.cjs` dependency.
- **Task 3:** app start time was not measured. One's own Flow method was not tried (it needs JS).
- **Task 6:** the stop rule was not followed (see "Decisions that the human must still make"). The first version of the answer said that Tailwind in Rust is not possible; the end-of-branch review found that no search had been made, and a search found a working crate.
- **Task 7:** One's own published update was not run in the app. The URL is written by a button with a fixed value, not typed.
- **Task 8:** no Fast Refresh client and no native dev mode.
- **Task 9:** Detox and Appium were not installed or run. The parallel run used no test server.
- **Task 10:** `cargo zigbuild` was not used (not installed), so the Linux check is not done. No per-crate size breakdown.
- **No unit tests** for `spike-build`; the check scripts are the tests.

## Not checked
- **Linux**: no build, no Hermes compiler, no run.
- **Real phones**, and App Store review of an app that downloads its code and changes its update server.
- **A large app** through the whole build (only React Compiler was run on tinycld, and tinycld was not run with its output).
- **Native dev mode**, debug binaries, and the Fast Refresh client.
- **Detox and Appium; two Android emulators in parallel; one test server for each worker.**
- **Styles:** any class beyond the fixture's 9, dark mode and variants on native, uniwind themes and its web CSS visitor, Tailwind plugins, NativeWind, the maturity of the Rust `tailwind` crate.
- **Native style checks are screenshots read by the executor**, not automatic assertions.
- **View-config codegen; source maps; `.env` files; CSS other than Tailwind; One's dependency patches without One's build.**
- **Updates:** roll back, channels, a change to a server with an older bundle, the "same bundle id" rule.
- **App start time on a device**, bytecode against plain JS. A helper executable on a `noexec` data directory.
- **The cause of one failed update run** (Q6) **and of the larger Android bundle** (Q2).

## Effort estimate for sub-project 5
Large. The spike's `spike-build` is about 1,600 lines of Rust and JS shims and covers the main path for one small app on one machine. The real work is in the parts that the spike did not port (see "Not checked"), in the dependencies that change often (One, Rolldown, uniwind, Tailwind), and in Linux.
