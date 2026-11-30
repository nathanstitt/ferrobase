# Q4: Does `oxc_react_compiler` give correct output for an app of tinycld's size, and how long does it take, cold and with the cache?

## Answer
partly — the Rust React Compiler handles all of tinycld's source with no error in 0.39 s, and agrees with the Babel compiler on which functions it memoizes in two samples (300 changed files, 243 unchanged files); the fixture runs with it on web, iOS and Android, but tinycld itself was never run with its output.

## Evidence
- `spike-build compile-bench --root /Users/nas/code/tinycld --cache /tmp/spike-cache`:
  - Cold (389 ms is the compile time that the tool reports; the whole process, with the file walk and start, took 0.61 s in Q9): `{"files":3955,"compiled":2017,"unchanged":1938,"fatal":0,"panics":0,"diagnostics":1106,"wallMs":389,"cacheHits":22,"threads":14}`
  - With the cache: `{"files":3955, …, "wallMs":63,"cacheHits":3955}`
- The file set is every `.ts` and `.tsx` file in the tinycld workspace, without `node_modules`, tests, generated code and native projects.
- Comparison with `babel-plugin-react-compiler` 1.0.0 (`fixture/e2e/react-compiler-oracle.mjs`, every 6th compiled file, 300 files):
  - 287 files: the same memo caches (`_c(<n>)`), in number and in size.
  - 13 files: the same number of memoized functions, but a larger cache in the Rust output (examples: 6 against 4, 18 against 16, 142 against 133).
  - 0 files in this sample where the two compilers memoized a different number of functions.
- The other direction (243 `.tsx` files that the Rust compiler left unchanged, every 6th one): Babel memoized nothing in 237 of them. The other 6 are template files with `{{PKG_SLUG}}` placeholders, which are not valid TypeScript: Babel reports a parse error, and the Rust benchmark ignores parser errors and leaves the file unchanged.
- The comparison is by the number and size of memo caches. It does not compare the code inside them, and the 1,106 skipped functions were not compared one by one.
- Fixture with `--react-compiler`:
  - `scripts/check-web.sh --react-compiler` → `2 passed`.
  - `HBC=99 scripts/check-native.sh ios --react-compiler` → `20 of 20 steps passed`.
  - `HBC=99 scripts/check-native.sh android --react-compiler` → `20 of 20 steps passed`.
  - The output contains `react.memo_cache_sentinel` (the compiler runtime).
- API: `oxc_react_compiler::compile(&program, &semantic, &allocator, PluginOptions)`; then `output.transform(&mut program)` and Oxc codegen. It must run first, on the unchanged AST. In the native build the worklets pass runs on its output.

## Measurements
| | Value |
|---|---|
| Files | 3,955 |
| Files that the compiler changed | 2,017 |
| Diagnostics (functions that the compiler skipped, with a reason) | 1,106 |
| Cold, 14 threads (M4 Pro) | 389 ms |
| With the cache | 63 ms |
| Babel compiler on 300 of the files, one thread | not timed alone; the 300-file comparison script took some seconds |

The spec's old plan (`@babel/standalone` in QuickJS) is not necessary.

## What did not work
- Nothing stopped. Two points to know:
  - `oxc_react_compiler` 0.143.0 uses Oxc 0.143, and Rolldown 1.3.2 uses Oxc 0.158. Cargo builds both Oxc versions. The compiler therefore runs as a separate parse, transform and print before Rolldown, not inside Rolldown's own transform.
  - Rolldown removed its built-in React Compiler integration (binary size), so Ferrobase must call the crate itself.

## Not checked
- **The benchmark ignores parser errors.** A real build must report them.
- That the 13 files with a larger cache behave the same at run time. The Rust port follows a newer compiler source than the Babel plugin 1.0.0; the difference is in cache size, not in which functions are memoized.
- A full tinycld build and run with the compiler on. tinycld is an Expo app, not a One app, so the spike measured the transform only.
- The crate is marked experimental by Oxc.
- Source maps through the extra parse and print step.

## Effect on the design
- Section 8, step 4 stands: React Compiler through the `oxc_react_compiler` crate, on package and app source only.
- Add: it runs as a separate step before Rolldown, with its own Oxc version, until the two versions agree.
- Add: each upgrade of the crate needs the comparison check against the Babel compiler on a large app.
- Remove spike question 5 of the first spec version ("Is a Rust port available?"); it is answered.

## Effort estimate for the real sub-project
Small. One function call for each file, a cache, and the comparison check.
