# Package Mounts Implementation Plan (Part 2 of package-imports)

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** The app sets where package routes mount. (1) A directory of the shell holds the routes of each package: with `a/(app)`, the file `packages/notes/routes/x.tsx` is the page `/a/notes/x`, and the layouts of `app/a/(app)/` wrap it. (2) A second route directory of a package, for pages that open with no session, mounts below a second app directory: with `p`, `packages/drive/public-routes/share/[id].tsx` is `/p/drive/share/:id`. `mount` in `ferrobase:packages` gives the real address. `route_conflict_package` and the reserved names compare the full path.

**Architecture:** One new key of the app's `package.json` (`ferrobase.packageRoutes`) and one manifest key (`client.publicRoutes`). The route scan (`crates/ferrobase-build/src/routes.rs`) makes the key of a package route `app/<dir>/<package>/<rel>` in place of `app/<package>/<rel>`, so One's router nests it under the shell layouts of `<dir>` (a group adds no segment). With `dir: "a/(app)"` the page `packages/notes/routes/x.tsx` sits at `app/a/(app)/notes/x` in the route tree, and `app/_layout.tsx`, `app/a/_layout.tsx` and `app/a/(app)/_layout.tsx` wrap it exactly as they wrap an app file `app/a/(app)/notes/x.tsx`. With `publicDir: "p"` a public route sits at `app/p/<package>/…`, under `app/p/_layout.tsx` when it exists, and no session layout wraps it. The same table serves web, native, dev web and dev native.

**Tech Stack:** Rust, TypeScript (`client/src/packages.*`).

**Spec:** TinyCld gap G33 (`/Users/nas/code/tinycld-v1-base/tinycld/FERROBASE-GAPS.md`, line 80): owner decision 2026-12-21, "the prefix `/a` stays, and a config value in Ferrobase is a good way". Packages-4 spec (`docs/specs/2026-12-14-packages-4-design.md`) 14.1 and README "The mount" (README.md:2608-2616) change with it.

**Branch:** `package-imports-2`, made from `origin/main` 09f3e8a6d (after the package-imports PR #125 merged). A second PR.

## Coordinator rulings 2026-12-23

- Owner items 1-5 kept as written. Conflicts C1-C3 resolved as the fact-check recommends (RouteScan carries PackageMounts; `app_package_routes` is one code, a `ManifestError` at load and a `BuildError` in the build; the e2e links `target/release` to the build dir).
- Q6: `client.routes` and `client.publicRoutes` that are the same dir or nested are `manifest_client`. Q7: a `dir`/`publicDir` URL path that overlaps a declared top-level path of an installed Rust package is `app_package_routes`. Q8: `ClientDecl` gains `public_routes`; fbtest is updated. Q9: no downgrade path for stored manifests (not live).
- G77 follows on branch package-imports-3.

## Rulings of this plan

1. Ruling: the app key is `ferrobase.packageRoutes`, an object `{ "dir": "<shell route dir>", "publicDir": "<shell route dir>" }`, both optional. A new `AppKey::PackageRoutes` in `crates/ferrobase-config/src/app_keys.rs` (the one list of app keys; `PACKAGE_KEYS` of `ferrobase-auth/src/settings.rs` is gone, G36) — the app's `package.json` is where the build reads its other app options (`reactCompiler` react_compiler.rs:283, `nativeAppName` native/mod.rs:1635) — owner item 1.
2. Ruling: the manifest key is `client.publicRoutes` (a directory, relative to the package), **with no default directory** (a package must name it), compiled into `ClientParts::public_routes` as the last key of `ClientParts` with `#[serde(default)]`; the Rust `ClientDecl` gets `public_routes: Option<&'static str>` — a default name would turn a directory on in silence — owner item 2.
3. Ruling: no `dir` keeps today's mount `/<package>`. A package with `publicRoutes` in an app with no `publicDir` is the build error `route_public_dir_missing` (names the package and the key) — fail closed: a public page must not get the session layouts by accident.
4. Ruling: a `dir` or `publicDir` is 1 to 8 parts of a route directory: a name of `[a-z0-9-]` (1 to 32) or a group `(<name>)`; no dynamic `[x]`, no `+`, no dot, no `_` first. Its URL path (groups removed) must not be empty for `publicDir`; its first segment must not be in `RESERVED_MOUNTS` (routes.rs:569) or be the first segment of a `CORE_PATH_PREFIXES` entry (`crates/ferrobase/src/http.rs:35-49`; the build crate gets a copy of the first segments, with a test in the `ferrobase` crate that the two lists agree); the URL paths of `dir` and `publicDir` must differ and neither may be a prefix of the other. Else `app_package_routes` at load and in the build.
5. Ruling: the route key of a package file: `app/<dir>/<package>/<rel>` and `app/<publicDir>/<package>/<rel>`. The layout chain of a package page is the chain of an app file with that key (every `_layout` of `app/` down to `<dir>`, then the package's own layouts); no other layout is added or skipped. The mount check compares URL paths: a shell route whose path (groups removed) is the mount path `/<dir path>/<package>` or below it is `route_conflict_package`; so is `/<publicDir path>/<package>`. `RESERVED_MOUNTS` applies to the first segment of the full mount path (with no `dir`: the package name, as today).
6. Ruling: `ferrobase:packages` gives `mount: '/a/notes' | null` (the real path, groups removed) and a new `publicMount: '/p/drive' | null`. `packages_module` (packages_module.rs:52) gets the `PackageMounts` as a third argument (its caller, `PackagesModules::of` :350-399, the call at :398, passes `package_mounts(app)`; see conflict C1 of the fact-check); `mount` comes from `PackageMounts::mount` when `routes` is set, `publicMount` from `public_mount` when `public_routes` is set. The list filter (:57-58) and `ClientPackage::has_client_parts` (client_packages.rs:103-110) both add `public_routes.is_some()`, so a package with only `publicRoutes` is listed. `client/src/packages.d.ts` gets the field; the nav entry `href` stays `mount` (client/src/packages.ts:23-24).
7. Ruling: DAV aliases (README.md:2341). A DAV client keeps the alias path: a request whose method is not `GET` or `HEAD`, or that has `Authorization: Basic`, goes to `dav` as today. Only a browser `GET` or `HEAD` of `/<alias>…` goes to the web shell. With `dir` set the package's web routes are not at `/<alias>`, so that browser request gets the shell's own page for the path (often none). The docs say so; no code change — owner item 3.
8. Ruling: `RouteMounts::of` (routes.rs:441-474) makes one `Mount` for each pair of a package and a route directory: one for `routes` with the key prefix `app/<dir>/<package>/` (or `app/<package>/` with no `dir`), one for `public_routes` with the key prefix `app/<publicDir>/<package>/` and `routes_dir` = the canonical `publicRoutes` directory. `check` (:486-513) then refuses a file outside the directory of its own `Mount`: a public route file cannot be a file of `routes`, and the reverse.

Fact-check resolutions:

- F1 (`RouteMounts` per directory and key prefix): ruling 8; tests in Task 2.
- F2 (`packages_module` argument, list filter, `has_client_parts`): ruling 6; tests in Tasks 1 and 2.

## Fact-check 2026-12-23 (against 09f3e8a6)

Corrections (the text above now has them):

- README refs: "The mount" :2059-2066 → :2608-2616; "The module `ferrobase:packages`" → :2618-2646; DAV alias :1954 → :2341; manifest fields :1167 → :2590-2605; the app keys list is :923 (it does not name `optionalPackages`).
- Spec refs name the file `docs/specs/2026-12-14-packages-4-design.md`: 5.2 :110, 14.1 :529, 14.2 :535, 26 :959.
- `nativeAppName` native/mod.rs:1372 → :1635. `reactCompiler` react_compiler.rs:283 is correct.
- `CORE_PATH_PREFIXES` http.rs:34-48 → :35-49 (13 entries). `RESERVED_MOUNTS` routes.rs:569 is correct.
- `AppKey::ALL` has 10 entries (`optionalPackages` is in); `PackageRoutes` makes 11. `PACKAGE_KEYS` is gone (G36): correct.
- `RouteMounts::of` :441-475 → :441-474; `check` :486-513 correct; `key_prefix` :452 and the key :562 correct; `check_mounts` :575-600 → :576-602; `scan_routes_with` :640-756.
- `packages_module` :45 → :52; filter :51 → :57-58; its caller is `PackagesModules::of` :350-399 (call :398), not ":249"; `lib.rs:60` → :58-66 (`packages_module_for_tests`).
- `has_client_parts` client_packages.rs:79-81 → :103-110. It also counts help, slot types and slots; the list filter does not count slots.
- `ClientParts` manifest.rs:101-116 → :103-122 (last key `slots`); `compile_js` path check :228-229 → :285-286; `check_client` :657-698 → :842-883.
- `ClientDecl` rust.rs:170-185 → :192-207; :261, :277 → :284, :299-300. The fbtest literal :281 → :289. `CLIENT` of rust_decl.rs is no literal (:401); the `bare` decl :433 is.
- `ClientPackage` literal sites: 17 → 19.
- `client_package_of` app.rs:756-790 → :951-1008. The load check beside `optionalPackages` is `shell_optional_of` :505-565 in `package_imports_of` :573, called by `App::load` :1054 and `backend.rs:1578`.
- `client_effect` classify.rs:200-221 → :229-249; `session.rs:1381-1392` → `client_dirs_of` :1460-1481. Two `ClientDirs` literals: session.rs:1463, classify.rs:466.
- client_routes.rs: `a_web_build_has_the_package_routes` :101 → :105; `a_route_file_outside_its_directory_is_refused` :204 → :208. tests/routes.rs layout pattern :85-95 → :84-96.
- `WITH_DEV` and `Mode` exist only in client_imports.rs:20-27.
- Missing files, added to the File Map: `src/packages_module/tests.rs`, `crates/ferrobase/tests/example_slots.rs:83`, `tests/reserved_names.rs`, `tests/base_set.rs`, `backend.rs:1578`, client_packages.rs:201 (`rust_client_path` of a companion), the callers of `scan_routes_with` and of `PackagesModules::of` (web.rs, dev.rs, native/mod.rs, native/dev.rs, native/entry.rs).
- No other code builds a route key or a mount: OTA, `ferrobase types` (`ferrobase-slots.ts`), slots and the native table take keys from `scan_routes_with`. `mount` has one reader, `navigation()` (packages.ts:23-24); help, settings and server links do not read it.
- e2e: `dev-server.ts` :14 is correct; the step 2 path named the old worktree `ferrobase-package-imports`; port offsets +1 to +13 are in use.

Conflicts between a ruling and the code (rulings not changed):

- C1 (ruling 6): `PackagesModules::of` reads `package_mounts(app)` a second time. Its callers (`RouteState::of`, web.rs:1626; native/entry.rs:57) already hold the `RouteScan`. Recommendation: `RouteScan` carries the `PackageMounts`, and the callers pass `&scan.mounts`; one read for each build.
- C2 (ruling 4): the error is "`app_package_routes` at load and in the build". At load, the code of the pattern is a `ManifestError` code (app.rs:519), not a `BuildError`. Recommendation: one code, two types (`ManifestError` at load, `BuildError::AppPackageRoutes` in the build), one check function in the build crate.
- C3 (Global Constraints, Task 3 step 2): the e2e specs run `<repo>/target/release/ferrobase` (generated-app.spec.ts:16), but `$ENV` puts the binary below `CARGO_TARGET_DIR`. Recommendation: build the release binary without `CARGO_TARGET_DIR`, or link it to `target/release/ferrobase` before the run.

## Owner items (hard to reverse)

1. The app key name and form `ferrobase.packageRoutes: { dir, publicDir }` (ruling 1). Apps write it into `package.json`.
2. The manifest key `client.publicRoutes`, with no default directory, as the last key of the compiled `client` object (ruling 2). Packages write it; stored manifests carry it.
3. With `dir` set, a DAV alias path is not the web mount of its package; DAV clients keep the alias (ruling 7). TinyCld's `drive` should check that its share and file links use `/a/drive` or `/p/drive`, not the alias.
4. (Fact-check) The field name `publicMount` of `ferrobase:packages` and of `ClientPackageEntry` (ruling 6), a public client type.
5. (Fact-check) The error codes `route_public_dir_missing` and `app_package_routes` (README error tables).

## Global Constraints

The Global Constraints and the Security checklist form of `docs/plans/2026-12-22-package-imports.md` apply (TDD with a red assertion, one mutation check per task, no sleeps, no fixed ports, 0700 tempdirs, no `unwrap` on production paths, set compares, Edit/Write only, named paths, each commit compiles, `$ENV` for each cargo command, local runs of the task's own tests plus fmt and one clippy). A change under `example/` needs the React Compiler records again.

## Security checklist

- **Scope and authority.** A public page is a page of the package only: `RouteMounts::check` (routes.rs:486-513) refuses each entry import of a file outside the directory of its own `Mount` (ruling 8). A public page gets no session layout by its place (ruling 3), but it is still client code: the rules of each collection decide what it reads. DAV requests keep the alias (ruling 7).
- **Scope: one file, one mount (added 2026-12-23).** `client.routes` and `client.publicRoutes` must not be the same directory, and neither may be inside the other (`manifest_client` in `check_client`, and in `client_of` of rust.rs for a Rust decl). Else one file is in two `Mount`s: `RouteMounts.files` is a map by file, so the last `Mount` wins, and a private page can open as a public page with no session layout. Test: `routes: "routes"`, `publicRoutes: "routes/public"` → `manifest_client`; the reverse too; the same text too.
- **Scope: a declared path of a Rust package (added 2026-12-23).** `check_paths` (rust_runtime.rs:562-586) checks the top-level paths of Rust packages against `CORE_PATH_PREFIXES` only; no check compares them with the web mounts. With `dir: "dav"`, the pages of each package are below the declared path `/dav` and never open. The load refuses a `dir` or `publicDir` URL path that overlaps a declared top-level path of an installed Rust package (`app_package_routes`). A shared path (a DAV alias) is no conflict: a browser `GET` goes to the shell (ruling 7). Test in `crates/ferrobase/tests/base_set.rs` style, with the fbtest decl.
- **Fail-closed defaults.** A missing `publicDir` refuses the build; a bad `dir` refuses the load; a mount that a core path or a dev path would hide is refused. A `ferrobase.packageRoutes` that is `null` is the same as no key (as `optionalPackages`, app.rs:527); any other value that is not an object is `app_package_routes`. An unknown key inside `packageRoutes` (for example `publicdir`) is `app_package_routes`, not ignored.
- **Limits.** `dir` and `publicDir` ≤ 8 parts of ≤ 32 characters (plus 2 for a group). The text of an error repeats at most 40 characters of a bad part, escaped (as `shell_optional_of`, app.rs:545).
- **Threads and races.** One build reads `package.json` for the mounts once: `scan_routes_with` reads `package_mounts(app)` and puts it in `RouteScan`, and `RouteState::of` (web.rs:1626) and the native entry (native/entry.rs:57-65) pass `&scan.mounts` to `PackagesModules::of` and `RouteMounts::of`. A second read in `PackagesModules::of` could see a new `package.json` in dev and give `mount: "/notes"` beside route keys at `app/a/(app)/notes/…` (conflict C1).
- **Durability across restarts.** No new state. The value is read from `package.json` at each load and each build start; dev makes a new engine on a change of the root `package.json` (the `config` class, classify.rs:326, `work` session.rs:3100) and loads the backend again (the `server` class). The stored manifest gains `client.publicRoutes`; `MANIFEST_FORMAT` stays 1 (manifest.rs:13), as for `client.slots`. An older binary refuses a stored manifest with the new key (`deny_unknown_fields`): no downgrade of a data directory. A `--data` prebuilt build (`prebuilt_inputs.rs`) records no input of the app's `package.json`, so a changed `packageRoutes` with an old prebuilt build is not found; the docs say "build again after a change of `packageRoutes`".
- **Descriptors and temp files.** No new file is written. Tests use 0700 tempdirs; the e2e spec removes its copy of the fixture on a failed start (as `startDev`, dev-server.ts:33-45).

## Review Focus

1. A shell route `app/a/(other)/notes.tsx` beside a package `notes` with `dir: "a/(app)"`: the URL is `/a/notes`, a conflict (Task 2).
2. A `publicDir` that is `a/share` while `dir` is `a/(app)`: `/a/share` is below `/a`: refused (Task 1).
3. A package with only `publicRoutes`: it is in `ferrobase:packages` with `mount: null` and its `publicMount` (Task 2).
4. Native and dev native: the route table of each platform has the new keys and the same layout chain as web, and a page opens through `tinycld://a/notes/x` deep links unchanged (Task 2, native mode).
5. A help topic link `help://notes:x` and a settings screen do not use `mount`; they still open (Task 2, the shell's `package-nav.tsx` and help hub in the example).
6. The layouts wrap the page: `app/a/_layout.tsx` and `app/a/(app)/_layout.tsx` around a package page, `app/p/_layout.tsx` (and no `(app)` layout) around a public page, rendered with no session (Tasks 2, 3).

## File Map

- `crates/ferrobase-config/src/app_keys.rs` (enum :12-33, `ALL` :41-52 is 10 entries now → 11, `name` :56-69, module doc :1-6, test `the_names_are_unique` :147).
- `crates/ferrobase-packages/src/manifest.rs` (`ClientParts` :103-122, its last key is now `slots`; `compile_js` :268, the path check :285-286; `check_client` :842-883, the hidden-part loop :847 gains `client.publicRoutes`; `Ctx::path` :409 takes `""` for no default), `src/rust.rs` (`ClientDecl` :192-207, the form check :284, `ClientParts` from the decl :299-300; the one full `ClientDecl` literal is `crates/ferrobase-pkg-fbtest/src/lib.rs:289`; `CLIENT` in `tests/rust_decl.rs:401` is `CLIENT_PROBE_DECL.client.unwrap()`, not a literal; the `bare` decl at rust_decl.rs:433 adds `public_routes: None`), `client/src/manifest.ts` (`client.publicRoutes` beside `routes` :33-34).
- `crates/ferrobase-build/src/client_packages.rs` (`ClientPackage` :55-99, `public_routes` beside `routes` :70-71, `has_client_parts` :103-110; the companion path check :201 (`rust_client_path`) gains `publicRoutes`); every full `ClientPackage` literal (19 sites: `grep -rn 'config_bools:' crates` gives 21 lines, less the field at client_packages.rs:98 and the literal with `..notes(dir)` at tests/packages_module.rs:818) gets `public_routes: None`; `crates/ferrobase/src/app.rs` (`client_package_of` :951-1008).
- `crates/ferrobase/src/app.rs` load check: `shell_optional_of` :505-565 is the pattern (a `ManifestError` with a code, not a `BuildError`); it runs in `package_imports_of` :573-623, which `App::load` (:1054) and the dev backend (`backend.rs:1578`) call. The check of `packageRoutes` goes beside it, so both paths run it.
- `crates/ferrobase-build/src/routes.rs` (`RouteMounts::of` :441-474 with `key_prefix` :452, `check` :486-513, `package_route_files` :539-564 with the key at :562, `RESERVED_MOUNTS` :569, `check_mounts` :576-602, `scan_routes_with` :640-756, its callers web.rs:1990, dev.rs:707 and :930, native/mod.rs:1868, native/dev.rs:499 and :763); `RouteScan` :115 gains `mounts`; new `PackageMounts` and `package_mounts(app) -> Result<PackageMounts, BuildError>`.
- `crates/ferrobase-build/src/packages_module.rs:52-117` (`mount` :64, `publicMount`, the `PackageMounts` argument, the filter :57-58) and its caller `PackagesModules::of` :350-399 (call at :398), which `RouteState::of` (web.rs:1626) and the native entry (native/entry.rs:57) call; the unit tests `src/packages_module/tests.rs` (:123 calls `packages_module`); `lib.rs:58-66` (`packages_module_for_tests`, used by `tests/packages_module.rs` 4 times and `crates/ferrobase/tests/example_slots.rs:83`); `client/src/packages.d.ts:36-43` (`mount` :39); `client/src/packages.ts:23-24`.
- `crates/ferrobase-build/src/error.rs` (`route_public_dir_missing`, `app_package_routes`; `RouteConflictPackage` :177-183, `code()` :1023).
- `crates/ferrobase/src/dev/classify.rs` (`ClientDirs` :17-29, `client_effect` :229-249, the `config` class :326; the test literal :466), `src/dev/session.rs` (`client_dirs_of` :1460-1481).
- `crates/ferrobase/tests/reserved_names.rs` (:150-167 already checks `RESERVED_MOUNTS` against `CORE_PATH_PREFIXES`; `the_core_first_segments_agree` goes here).
- Tests: `crates/ferrobase-packages/tests/manifest.rs` (`the_compiled_form` :86), `tests/rust_decl.rs`; `routes.rs` unit tests (the conflict tests `r4_a_shell_route_at_a_mount_is_refused` :1139, `r4_a_platform_file_of_the_shell_at_a_mount_is_refused_on_every_target` :1244, `r4_the_first_conflict_in_key_order_is_reported` :1270, `r6_a_mount_cannot_hide_a_core_path` :1336); `crates/ferrobase-build/tests/{client_routes.rs,routes.rs,packages_module.rs,client_imports.rs}` (`routes.rs` :84-96 is the layout-chain pattern; the `Mode` enum and `WITH_DEV` are local to client_imports.rs:20-27, so client_routes.rs copies them or they move to `tests/support/`; client_routes.rs `the_dev_native_entry_has_the_mount` :486 checks the key `"/app/notes/index.tsx"` in the chunk); `crates/ferrobase/tests/dev_session.rs` (`a_config_file_that_is_broken_then_fixed_gives_a_new_engine` :522 is the pattern); `crates/ferrobase/tests/base_set.rs:394-425` (the pattern of a load test of an app key); `client/tests/packages.test.ts` (it exists); new `e2e/package-mounts.spec.ts` and fixture `e2e/fixture-mounts/` (build and serve as `e2e/generated-app.spec.ts`; dev as `e2e/dev-server.ts`, which gets a fixture argument in place of the fixed `fixture-dev`, :14, and changes the callers dev.spec.ts and dev-harness.spec.ts; or own serve and dev starts as `e2e/worklets.spec.ts:96-97` on `fixture-worklets`). Port offsets +1 to +13 of `FERROBASE_E2E_PORT` are in use; the new spec takes +14 and +15.
- Docs: `README.md:2608-2616` ("The mount"), :2618-2646 ("The module `ferrobase:packages`"), :2341 (DAV alias: "so it is also the mount of the web routes of the package" changes), :2590-2605 (the `client` field of the manifest), :917-927 (the top keys of `"ferrobase"`; the list at :923 does not name `optionalPackages` either), the error tables :728 and :761; spec `docs/specs/2026-12-14-packages-4-design.md` 5.2 (:110), 14.1 (:529), 14.2 (:535) and 26 (:959).

## Names that the tasks share

```rust
// routes.rs
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PackageMounts { pub dir: Option<String>, pub public_dir: Option<String> }
impl PackageMounts {
    /// `/<dir path>/<package>` (groups removed), or `/<package>` with no `dir`.
    pub fn mount(&self, package: &str) -> String;
    /// `Some("/<publicDir path>/<package>")`, or `None` with no `publicDir`.
    pub fn public_mount(&self, package: &str) -> Option<String>;
}
/// Reads and checks `ferrobase.packageRoutes` of `<app>/package.json` (ruling 4).
/// # Errors `BuildError::AppPackageRoutes`.
pub fn package_mounts(app: &Path) -> Result<PackageMounts, BuildError>;
// ClientPackage
pub public_routes: Option<String>,   // client.publicRoutes, relative to dir
// packages_module.rs (ruling 6)
pub(crate) fn packages_module(packages: &[ClientPackage], topics: &BTreeMap<String, Vec<HelpTopic>>, mounts: &PackageMounts) -> String;
```

---

### Task 1: The keys: `ferrobase.packageRoutes` and `client.publicRoutes`

**Files:** `app_keys.rs`, `manifest.rs`, `rust.rs`, `client/src/manifest.ts`, `client_packages.rs` (`ClientPackage::public_routes`, `has_client_parts`), the `ClientPackage` literal sites, `app.rs` (`client_package_of`), `routes.rs` (`PackageMounts`, `package_mounts`), `error.rs`; the binary checks `package_mounts` at load beside `optionalPackages` (`app.rs`).

- [ ] **Step 1: Write the failing tests.**
  - manifest.rs `public_routes_is_a_path_with_no_default`: `client.publicRoutes: "public-routes"` (the directory exists) → `client.public_routes == Some("public-routes")`; a package with a `public-routes` directory and no key → `None`; `"../x"` → `manifest_path`; the compiled text of `the_compiled_form` gains `"publicRoutes":null` as the last key of `client`; an old stored text reads with `None`.
  - rust_decl.rs: a `ClientDecl` with `public_routes: Some("public")` compiles to `client.public_routes`.
  - client_packages.rs unit `public_routes_are_a_client_part`: a `ClientPackage` with only `public_routes` → `has_client_parts()` is true.
  - routes.rs unit `the_mounts_of_the_app`: no key → `mount("notes") == "/notes"`, `public_mount == None`; `{"dir": "a/(app)", "publicDir": "p"}` → `/a/notes`, `Some("/p/notes")`; refused with `app_package_routes`: `{"dir": "[x]"}`, `{"dir": "a/.b"}`, `{"dir": "_a"}`, `{"dir": "api"}`, `{"dir": "status/x"}`, `{"publicDir": "(g)"}` (empty path), `{"dir": "a/(app)", "publicDir": "a/share"}` (Review Focus 2), `{"dir": "a", "publicDir": "a"}`, 9 parts, a 33-character part, `"packageRoutes": "a"`.
  - app_keys.rs `the_names_are_unique` gains `packageRoutes`; a `ferrobase` crate test `the_core_first_segments_agree` in `tests/reserved_names.rs` (the build crate's copy equals the first segments of `CORE_PATH_PREFIXES`).
  - base_set.rs `a_bad_package_routes_stops_the_load` (as :394-425): `{"packageRoutes": {"dir": "[x]"}}` → the load stops with `app_package_routes`; `null` → no key; `{"dir": "dav"}` with the `dav` package installed (its decl declares `/dav`, ferrobase-pkg-dav/src/lib.rs:129) → `app_package_routes` (Security checklist).
- [ ] **Step 2: Add the names with wrong bodies** (`package_mounts` → default; `public_routes` not parsed). Run `$ENV cargo test -p ferrobase-packages --test integration -- manifest:: rust_decl::`, `$ENV cargo test -p ferrobase-build --lib routes:: client_packages::`, `$ENV cargo test -p ferrobase-config --lib`. Expected: FAIL on the assertions (`left: None right: Some("public-routes")`, `left: "/notes" right: "/a/notes"`, `has_client_parts` false).
- [ ] **Step 3: Implement** rulings 1, 2, 4, and the `has_client_parts` part of ruling 6.
- [ ] **Step 4: Run**; PASS. fmt; clippy `-p ferrobase-config -p ferrobase-packages -p ferrobase-build -p ferrobase`.
- [ ] **Mutation check:** drop the "neither path is a prefix of the other" check → the `a/share` row passes → the test fails.
- [ ] **Step 5: Commit** (named paths) `feat(packages): the app key packageRoutes and the manifest key client.publicRoutes`.

### Task 2: Mounts in the route table, `ferrobase:packages`, web, native and dev

**Files:** `routes.rs` (`scan_routes_with` reads `package_mounts(app)`; `package_route_files` makes the key from the mount dir (ruling 5) for `routes` and for `public_routes`; `RouteMounts::of` makes one `Mount` per directory with its own key prefix (ruling 8); `check_mounts` compares URL paths and `RESERVED_MOUNTS` on the first segment of the full mount; `route_public_dir_missing`), `packages_module.rs` and its caller (ruling 6), `client/src/packages.d.ts`, `client/src/packages.ts` (type only), `dev/classify.rs` + `dev/session.rs` (`ClientDirs::public_routes`: a route file that comes or goes there is a `routes` change).

- [ ] **Step 1: Write the failing tests.**
  - client_routes.rs (web, native, dev web, dev native, as `client_imports.rs` `WITH_DEV`): app `package.json` `{"ferrobase": {"packageRoutes": {"dir": "a/(app)", "publicDir": "p"}}}`, `app/_layout.tsx` (`MARKER_ROOT_LAYOUT`), `app/a/_layout.tsx` (`MARKER_A_LAYOUT`), `app/a/(app)/_layout.tsx` (`MARKER_APP_LAYOUT`), `app/p/_layout.tsx` (`MARKER_P_LAYOUT`), an app file `app/a/(app)/home.tsx`, `notes` routes `x.tsx` (`MARKER_X`) and `public-routes/share/[id].tsx` (`MARKER_SHARE`):
    - `a_package_mounts_below_the_app_dir`: the route table has the keys `app/a/(app)/notes/x` and `app/p/notes/share/[id]`.
    - `the_app_layouts_wrap_a_package_page`: in each mode the layout chain of `/a/notes/x` is `["app/_layout.tsx", "app/a/_layout.tsx", "app/a/(app)/_layout.tsx"]` (outermost first, as `tests/routes.rs` :84-96), equal to the chain of `app/a/(app)/home.tsx`; the chain of `/p/notes/share/[id]` is `["app/_layout.tsx", "app/p/_layout.tsx"]`, with no `(app)` layout; the output of each mode holds `MARKER_A_LAYOUT`, `MARKER_APP_LAYOUT` and `MARKER_P_LAYOUT` in the layout modules that the route entry names for those pages. No `app/p/_layout.tsx`: the public chain is `["app/_layout.tsx"]`.
    - `a_public_route_file_outside_its_directory_is_refused` (ruling 8): `public-routes/share/[id].tsx` is a link to a file of `routes/` → `file_refused` (as `a_route_file_outside_its_directory_is_refused`, client_routes.rs:208).
    - `one_file_is_in_one_mount` (Security checklist): `routes: "routes"` with `publicRoutes: "routes/public"`, the reverse, and the same text → `manifest_client` (in `manifest.rs` and `rust_decl.rs`, Task 1).
  - `a_shell_route_at_a_mount_is_a_conflict` (Review Focus 1): `app/a/(other)/notes.tsx` → `route_conflict_package` naming `/a/notes`; `app/p/notes/y.tsx` → the same for `/p/notes`; `app/notes.tsx` with `dir` set is no conflict.
  - `public_routes_need_a_public_dir`: no `publicDir` → `route_public_dir_missing` naming `notes` and `ferrobase.packageRoutes.publicDir`.
  - The existing tests with no key (`a_web_build_has_the_package_routes` :105, `the_dev_native_entry_has_the_mount` :486, the conflict tests of routes.rs at :1139, :1244, :1270 and :1336) stay green unchanged.
  - packages_module.rs (through the new `mounts` argument): `mount: "/a/notes"`, `publicMount: "/p/notes"`; a package with only `publicRoutes` (no routes, nav, settings or help) → listed, `mount: null` (Review Focus 3); with no key → `mount: "/notes"`, `publicMount: null`.
  - classify unit: a Create of `packages/notes/public-routes/z.tsx` → `routes`.
  - dev_session.rs `a_change_of_package_routes_is_a_new_engine`: an edit of the root `package.json` `packageRoutes` → the `config` class and a full build with the new keys.
- [ ] **Step 2: Run** `$ENV cargo test -p ferrobase-build --test integration -- client_routes:: packages_module::`, `$ENV cargo test -p ferrobase-build --lib routes::`, `$ENV cargo test -p ferrobase --lib dev::classify`, `$ENV cargo test -p ferrobase --test integration -- dev_session::a_change_of_package_routes`. Expected: FAIL (`left: "app/notes/x" right: "app/a/(app)/notes/x"`).
- [ ] **Step 3: Implement** rulings 3, 5, 6, 8.
- [ ] **Step 4: Run**; PASS. `pnpm exec tsc --noEmit -p .` (in `client/`; the repo root has no `package.json`). fmt; clippy.
- [ ] **Mutation check:** compare the first non-group segment only (the old `check_mounts`) → `app/a/(other)/notes.tsx` passes → `a_shell_route_at_a_mount_is_a_conflict` fails.
- [ ] **Step 5: Commit** (named paths) `feat(build): package routes mount below an app directory, and public routes`.

### Task 3: Example, docs, spec

**Files:** `example/package.json` gets no `packageRoutes` (the client suites and e2e use `/notes`); a fixture app in `crates/ferrobase/tests/` serves `/a/notes/x` and `/p/notes/share/1` (built and served with `start_app`, GET returns the shell page and the table has both routes); new `e2e/fixture-mounts/` (the app of Task 2's client_routes tests; each layout renders a `testID` box (`layout-root`, `layout-a`, `layout-app`, `layout-p`) around its `Slot`; `layout-app` holds the session gate, which sends a signed-out visit to the sign-in page) and `e2e/package-mounts.spec.ts`; `e2e/dev-server.ts` (a fixture argument); `README.md:2608-2646` (the mount, `publicMount`, the conflict rule by URL path), :2341 (ruling 7), :2590-2605 (`client.publicRoutes`), :923 (the top keys of `"ferrobase"`: add `packageRoutes`, and `optionalPackages`, which the list does not name), the error tables (:728, :761); spec `docs/specs/2026-12-14-packages-4-design.md` 5.2, 14.1, 14.2 and section 26.

- [ ] **Step 1: Write the tests.** `a_served_app_answers_at_the_mounts` in `crates/ferrobase/tests/client_packages.rs`. `e2e/package-mounts.spec.ts`, once on the built app (`ferrobase build` + `serve --prebuilt`, as `generated-app.spec.ts`) and once in dev web (`dev-server.ts` on the fixture): signed in, `/a/notes/x` shows `page.getByTestId('layout-root').getByTestId('layout-a').getByTestId('layout-app').getByText('MARKER_X')`; signed out, `/p/notes/share/1` shows `getByTestId('layout-root').getByTestId('layout-p').getByText('MARKER_SHARE')`, `getByTestId('layout-app')` has count 0, and the URL stays `/p/notes/share/1` (no sign-in redirect). Native has no render harness in CI; native and dev native are covered by the layout chains of Task 2.
- [ ] **Step 2:** run `$ENV cargo test -p ferrobase --test integration -- client_packages::a_served_app` and `cd <the worktree of branch package-mounts>/e2e && pnpm exec playwright test package-mounts.spec.ts` (after `$ENV cargo build --release -p ferrobase`; the specs run `<repo>/target/release/ferrobase`, but `$ENV` sets `CARGO_TARGET_DIR` to `/Volumes/builds/…`, so the binary is not there: see conflict C3); FAIL before the fixture has the key (404 or the old path), PASS after.
- [ ] **Step 3:** Docs (ASD-STE100, short sentences).
- [ ] **Mutation check:** remove `dir` from the fixture → both tests fail on `/a/notes/x`.
- [ ] **Step 4: Commit** (named paths) `docs: package mounts`.

### Task 4: Whole-branch review, PR, CI, merge

- [ ] Whole-branch review against G33, this plan, the security checklist and Review Focus. Push; PR (short description); `gh pr checks` until green; fix a red at its root; merge with a merge commit.

## Self-review

- G33 (1) the shell directory → Tasks 1-2; the shell layouts wrap the page → Task 2 (layout chains, four modes), Task 3 (web and dev web render); (2) the public route directory and its mount → Tasks 1-2; `mount` gives the real address → Task 2 (`ferrobase:packages`); the conflict check and the reserved names on the full path → Task 2; web, native, dev → Task 2 (`WITH_DEV` modes, classify, session); help, settings, nav → Review Focus 5 (they read no path but `mount`, client/src/packages.ts:23-24); server-side links: no server code makes a package page URL (`grep 'format!("/{' crates/ferrobase/src`), and the auth links of G48 use `{page}` templates of the app; DAV aliases → ruling 7.

## SDD ledger

(Filled by the controller: commits, review results, rulings.)
