# Q9: What is the binary size, and the start time?

## Answer
yes, measured — `spike-build` with every part of the spike is 50 MB as a normal release build and 17 MB when built for size and stripped; it starts in less than 10 ms, and a full build of the fixture for one native platform takes about 4 s, of which 3.4 s is the Hermes bytecode step.

## Evidence
All numbers are from `spike/target/release/spike-build` on a MacBook Pro M4 Pro (14 cores, 48 GB), macOS, Rust 1.100.1.

### Binary size
| Build | Bytes |
|---|---|
| Release, after Task 3 (Rolldown, Oxc, SWC) | 32,513,296 |
| Release, after Task 4 (+ 2 Hermes compilers, 2.5 MB each) | 37,621,920 |
| Release, at the end (+ QuickJS, Lightning CSS, a second Oxc version for React Compiler, `rolldown_dev`) | 50,009,040 |
| The same, stripped | 39,917,976 |
| Size profile (`opt-level = "z"`, `lto = true`, `codegen-units = 1`) | 25,724,800 |
| Size profile, stripped | 17,217,544 |

- The size profile here is `opt-level = "z"`, `lto = true`, `codegen-units = 1`. The plan also named `panic = "abort"`; it was left out because the React Compiler step uses `catch_unwind`.
- The size profile takes 126 s to build from clean (the normal release build: 42 s after Task 2).
- The size-profile binary runs (`hermes --list` prints both versions). No check script was run with it, and its speed was not measured.
- The dependency tree has 574 crates.
- No per-crate size breakdown was made (`cargo bloat` was not installed).
- The server parts of Ferrobase (SQLite, HTTP, sync, auth) are not in this binary.

### Start time
- `spike-build hermes --list`: `real 0.00` in 3 runs (below the 10 ms resolution of `time`).

### Build steps for the fixture (cold, each a new process, idle machine)
| Step | Time | Peak memory |
|---|---|---|
| Web build | 0.14 s | 157 MB |
| Native bundle, iOS, with uniwind styles | 0.39 s | 391 MB |
| The same, with React Compiler | 0.38 s | 394 MB |
| Tailwind and uniwind styles in QuickJS | 0.11 s | 56 MB |
| Hermes bytecode, `-O`, 3.2 MB of JS | 3.43 s | 410 MB |
| React Compiler on tinycld (3,955 files, cold) | 0.61 s | 114 MB |

- Dev mode: first build 81 ms to 84 ms; file save to new text on the page 184 ms to 296 ms (Q7).

## Measurements
See the tables above.

## What did not work
- **The Linux compile check.** The plan's command was `cargo zigbuild`, which supplies a C cross compiler through Zig. Zig and `cargo-zigbuild` are not installed on this machine, and the executor did not install them; this exact failure is what `zigbuild` is for. What was run in its place: `cargo check --target aarch64-unknown-linux-gnu`, which stops in the first crate with C code: `failed to find tool "aarch64-linux-gnu-gcc"`. The binary has C and C++ dependencies (QuickJS, blake3, and others), so a cross build needs a C cross compiler. None was installed, and Docker was not used.
- **`/usr/bin/time` through the `no-node.sh` wrapper** gave 0.00 s and 1 MB; the measurement uses `env -i` with the same clean `PATH` directly.

## Not checked
- **Linux, all of it:** the Rust build, a Hermes compiler for Linux (the npm package has no Linux arm64 binary), and a run. This is the server's main target.
- Build time and memory for a large app. The fixture has 5 screens. Peak memory of about 400 MB for a small app is a warning for small servers.
- App start time on a device, bytecode against plain JS.
- Which crates make the 50 MB.

## Effect on the design
- Section 8 "Build resources": the fixture needs about 400 MB of memory to build. The minimum server size must come from a measurement with a large app; do not state one yet.
- Section 8: the Hermes step is the slowest part of a build by a factor of about 10. Build it one time for each (platform, fingerprint) and cache it.
- Add to the release process: the size profile (LTO) and `strip`; it cuts the binary from 50 MB to 17 MB.
- Add a first task to sub-project 1 or 5: a Linux build in CI (x64 and arm64), with a C toolchain, and the Hermes compiler for Linux. The spike gives no evidence for Linux.

## Effort estimate for the real sub-project
Small for the release profile. Medium for the Linux build and CI, because of the C and C++ parts.
