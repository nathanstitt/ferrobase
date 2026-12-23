# Imports Between Packages Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A package imports the published modules (`exports` of its `package.json`) of a peer by its npm name, on the client and on the server, and its own files by its own npm name. An optional peer is imported with `?optional`: the value is the namespace of the entry, or `undefined` when the peer is not installed. The build checks the peer rule, the entry, the permitted uses and each member. On the server an entry that a server file imports must be pure (no `ferrobase:server` in its closure).

**Architecture:** The manifest does not change. The binary reads `name` and `exports` of each package's `package.json` and makes one value `PackageImports` (npm name → package, exports map, peers, `peerSources`, the shell's `optionalPackages`) at each load of the package set. The build gets it through `CompileWatch` (client) and a new server entry function. A new module `crates/ferrobase-build/src/package_imports/` judges each import by its npm name before `node_modules` resolution, rewrites `?optional` imports in the transform hook, checks the permitted uses and the members from the entry's own export list, and walks the server graph for the pure rule. A server chunk is named by the set of packages that reach it.

**Tech Stack:** Rust (edition 2024), Rolldown 1.3.2, Oxc (parser, semantic), TypeScript (`client/`, vitest 5.1, vite 8.4).

**Spec:** `docs/specs/2026-12-14-packages-4-design.md` section 14.4 (decided). Research: `/Users/nas/code/ferrobase-control/prep/package-imports.md` (its line numbers are of 9d72e487; this plan cites the worktree at `0ef3daa8`, each line checked). TinyCld gaps: G25 (client imports, dev Fast Refresh) and G50 (pure server imports) of `/Users/nas/code/tinycld-v1-base/tinycld/FERROBASE-GAPS.md`. Part 2 (package mounts, G33) is a second PR: `docs/plans/2026-12-22-package-mounts.md`.

**Order (controller):** the `package.json` map and the name map, then required client imports with dev Fast Refresh (G25, TinyCld's longest blocker), then pure server imports (G50), then optional imports, the member check, the shell, types and the vite plugin, the operation test, the example, docs.

## Rulings of this plan

Format: `Ruling: <what> — <why> — <cost if wrong>`.

1. Ruling: the map is `exports` of the package's `package.json` (spec 14.4.1). The manifest, the compiled manifest and the stored row do not change. The binary reads the field where it reads the npm name (ruling 5), at each load of a package set (start, the candidate set of an operation, a dev change): `<dir>/package.json` of a local package; the file in the canonical directory of an npm package, which is `node_modules/<npm>` of the base set (`npm_package_dir`, app.rs:640-660) or the module tree of an operator package (`npm_operator_package`, app.rs:305-336), whose files are those of the tarball in the store (modules.rs:1-6). No `exports` field: the package publishes nothing (ruling 7 still holds). A bad map stops the load with the `ManifestError` `package_exports` (file `<label>/package.json`, field `exports` or `exports["<key>"]`), beside `npm_name_failures` (app.rs:483) — spec — none.
2. Ruling: the shape (`parse_exports`, new `package_imports/exports_map.rs`). The value is an object of keys `.` or `./…`; a string, an array or a conditions object at the top stands for `{".": value}` (Node); a mix of `./` keys and other keys is refused. A target is a string `./…`, an array (≤ 16 items, tried in turn), or a conditions object: `import` then `default` give targets in that order; `types`, `require` and `node` are ignored; any other condition is refused; nesting ≤ 4. A key whose value gives no target (only ignored conditions) publishes nothing. At most one `*` in a key and in each target; a `*` target under a key with no `*` is refused; a key that ends in `/` (the old folder form) is refused. A key and the static text of a target: 1 to 255 bytes, no `\`, `?` or `#`, no empty, `.` (but the leading `./`), `..`, dot-first or `node_modules` part. ≤ 256 keys. Each refusal is `package_exports` — Node's rule, with fewer conditions — a wider rule later is no break.
3. Ruling: the match and the file. Exact key first; else a pattern whose prefix and suffix enclose the specifier with at least one byte between; the longest prefix wins, then the longest key, then byte order (Node). The `*` captures any text, `/` included, and replaces the `*` of each target. The substituted path is checked part by part again (no empty, `.`, `..`, dot-first or `node_modules` part, no `\`, ≤ 1024 bytes), and the canonical file must be inside the canonical package directory; a failure is `package_export_missing`. A target whose last part ends in `.ts`, `.tsx`, `.js`, `.jsx` or `.mjs` names that file; on the client a platform file of the same stem (`<stem>.<platform>` with the source extensions, in the mode's order) wins, as for an app file. A target with no source extension resolves with the extension and `index` rules; the file wins over the directory. The first target of the list that resolves wins; none is `package_export_missing` — the capture is text of the importer — none.
4. Ruling: `PackageImports` is its own value, not fields of `ClientPackage` — the server build needs packages with no server code and no client part (a pure library) — one more setter beside each `set_client_packages`.
5. Ruling: the npm name of an installed package: `PackageSource::Npm { npm }` (app.rs:31-36); for `PackageSource::Local` (app and operator directories) the `name` of `<dir>/package.json` when it has one (none: the package cannot be imported by name); for a Rust package the companion's npm name with no entries. An invalid name stops the load with the code of `NpmName::parse`. The same read gives `exports` (ruling 1).
6. Ruling: the map is read before `node_modules`. A name that the map lacks resolves as today, and the old rules refuse a file of another package (`client_cross_package_import`, `server_cross_package_import`) — fail closed.
7. Ruling: self-import: `<own npm name>/<path>` reads any own file with the same extension and `index` rules, on the client and on the server, with no `exports` (TinyCld: `packages/core` imports `@tinycld/core/lib/emoji/parse`).
8. Ruling: the implicit client entry `schema` maps to the manifest `schema` path with no extension, unless `exports` has the key `./schema`. The server has no implicit entry.
9. Ruling: the shell keeps its plain imports as today (no map). Only its `?optional` imports use the map, through `ferrobase.optionalPackages`. The key is optional (ruling 20). A bad value stops the load with `app_optional_packages`. The key is `AppKey::OptionalPackages` in `crates/ferrobase-config/src/app_keys.rs` (the brief's `PACKAGE_KEYS` of `ferrobase-auth/src/settings.rs:589` is gone; G36).
10. Ruling: the `?optional` rewrite runs in the transform hook of each build (web, native, dev, server), after `depfix` and before React Compiler, and keeps the line count (the `depfix` precedent, web.rs:200-203). C installed: `import x from '<s>?optional'` → `import * as x from '<s>?optional'`, and each presence test of `x` → `true`. C absent: `const x = undefined;`. JSX is still in the text at this step (Rolldown removes it after the hook, web.rs:898): `<x.Picker />` is a member use of `x` (a `JSXMemberExpression` whose object is the binding). `resolve_id` then sees `?optional` only in the rewritten form and resolves it to the canonical entry file (no query in the id).
11. Ruling: the member check reads the export list of the entry with the build's own Oxc parse: declarations, `export { … }`, `export { … } from`, `export default`, `export * as n from`, and `export * from '<relative>'` followed inside the package (at most 64 files, cycle-safe). A bare `export *` or CommonJS exports make the list unknown: not checked (owner item 4).
12. Ruling: in dev, a later edit of a peer file that removes a used member reaches the user through `dev/exports.rs`: an `IMPORT_IS_UNDEFINED` whose exporter belongs to another package than the importer becomes `package_export_missing`.
13. Ruling: server `Owner` (server_module.rs:325-328) gets `input: bool`. `Owners` also holds each map package that is not an input (`input: false`; a package that is both is one owner with `input: true`). Only input owners make roots and entries: `roots()` (:396-398), the `input` list (:1489-1493), the "Rolldown made no entry module" check (:1575-1579) and `is_entry` (:1580) filter on `input`. Ownership (`owner_of`, `name`) covers all. A server chunk is `<p>_[hash].js` when it holds a file of `p` and only `p` reaches it; else `chunk-[hash].js`.
14. Ruling: `ferrobase types` writes `tsconfig.ferrobase.json` and `ferrobase-optional.d.ts` in each package directory that needs them and in the app, and `<app>/ferrobase-installed.json`. Paths are relative to the file. TypeScript replaces `paths` on `extends`, so the file holds the app's own `paths` (rebased) and then the peer entries (owner item 2).
15. Ruling: `@ferrobase/client/vite` exports `ferrobaseOptional(options?: { app?: string })`; `app` defaults to the vite `root`; it reads `ferrobase-installed.json` and fails with "run ferrobase types" without it (owner item 3).
16. Ruling: the new build codes are `BuildError` variants. One npm name for two packages is the new code `package_npm_name_taken` (from `PackageImports::new`), not the solver's `package_name_taken` (solve.rs:327), so no code has two meanings. Spec 14.4.2 (:559) and 14.4.5 (:598) still say `package_name_taken`; Task 9 changes them. `app_optional_packages` and `package_exports` are `ManifestError`s of the binary, as `package_list` (app.rs:586-596).
17. Ruling: `npm_dependency_is_package` stays; its text (deps.rs:486) becomes `<name> is a Ferrobase package; name it in peerDependencies and in peerVersions, and import its exports by its npm name`.
18. Ruling: type-only imports (spec 14.4.4). The order in Rolldown is: the plugin `transform` hooks (`load_source`, module_task.rs:122 → transform_source :307), then Oxc's TypeScript and JSX transform (`create_ecma_view` → pre_process_ecma_ast.rs:192), then `resolve_id` of the import records (`resolve_dependencies`, module_task.rs:157). The client builds drop `import type …` and an import whose names are all `type` in Oxc (oxc_transformer 0.158 annotations.rs:128-137), so `resolve_id` never sees them. The server build sets `only_remove_type_imports` (server_module.rs:1531-1532), and Oxc then keeps `import { type X } from '<s>'` as `import '<s>'` (annotations.rs:130-133). So the step of ruling 10 itself blanks each type-only import of a specifier that names a map package, in every build, before the rule; the line count stays. An import with one value name is not type-only.
19. Ruling: server purity is judged for each import in a server file (spec 14.4.3), not for the map. A wildcard can cover a file that imports `ferrobase:server`; only a server file's import of an entry whose closure reaches it is `package_import_not_pure`. A client file's import of such an entry is refused by the client guard as today (`server_code_imported`, web.rs:677).
20. Ruling: `ferrobase.optionalPackages` is optional. No key is an empty map. No build step reads it except the shell's `?optional` judge.

Fact-check resolutions:

- F1 (the map moved to `package.json`): rulings 1-3, Task 1 redone; Tasks 2, 6, 7, 8 and the checklist read `package.json`; owner items 1 and 7 removed.
- F2 (type-only imports): ruling 18; tests in Task 4.
- F3 (JSX member use): ruling 10; rows in Tasks 4 and 5.
- F4 (`Owners` with non-input packages): ruling 13 (`input` flag); a test in Task 3.
- F5 (`package_name_taken` with two meanings): ruling 16, new code `package_npm_name_taken`; the spec text changes in Task 9.

## Owner items (hard to reverse)

1. The generated file names `ferrobase-optional.d.ts` and `ferrobase-installed.json` (ruling 14); apps will name them in configs and `.gitignore`.
2. The vite plugin name and options (ruling 15).
3. A bare `export *` makes an entry unchecked (ruling 11); a stricter rule later gives new errors in apps.
4. The format of `ferrobase-installed.json` (`formatVersion`, `installed`, `optional`; Task 6), which the vite plugin reads.
5. The public codes (README error tables): the eight build codes, `package_npm_name_taken` among them (ruling 16), and the `ManifestError`s `package_exports` and `app_optional_packages`.

## Global Constraints

- TDD: red on an assertion first (each step shows the assertion that fails), then green. Each task names one mutation that a test must catch; the implementer makes it, sees the red, and reverts it with Edit.
- No sleeps or time bounds except `HANG_GUARD`. No fixed ports (`--port 0`). No real network. Tempdirs 0700 (`ferrobase_testlog::private_tempdir()` in tests; the crate's `private_tempdir` helper in production code).
- No `unwrap`/`expect`/`unreachable` on production paths. Never build SQL text from a variable. No new process-wide state (caches are fields of one plugin value). Spawn tasks only through `ferrobase_spawn` helpers. `unsafe` stays forbidden.
- Tests that list keys, codes or files compare sets.
- Edit only with Edit/Write. Stage named paths only. Each commit compiles. Never `git stash`. No mention of Claude or AI in commits or the PR.
- Every command in the foreground. Local runs: the task's own new or changed tests, `cargo fmt --all --check`, one `cargo clippy -p <changed crates> --all-targets -- -D warnings`. CI runs the rest.
- `$ENV` below means, typed out in the same command: `CARGO_HOME=$HOME/code/vendor/cargo CARGO_INCREMENTAL=0 CARGO_PROFILE_DEV_DEBUG=line-tables-only CARGO_PROFILE_TEST_DEBUG=line-tables-only RUSTC_WRAPPER=sccache SCCACHE_DIR=/Volumes/builds/cargo/sccache SCCACHE_CACHE_SIZE=300G CARGO_TARGET_DIR=/Volumes/builds/cargo/ferrobase-package-imports/target CARGO_BUILD_JOBS=6`.
- One test binary per crate (`autotests = false`, `tests/main.rs`). Run: `cargo test -p <crate> --test integration -- <module>::<test>`.
- Client: `source ~/.nvm/nvm.sh && nvm use 26 && cd /Users/nas/code/ferrobase-package-imports/client && pnpm vitest run …`; `pnpm exec tsc --noEmit -p .`.
- A change of a `.js`, `.ts`, `.jsx` or `.tsx` file (not `.d.ts`) under `example/app` or `example/lib` needs the React Compiler records again (`node tools/regenerate-react-compiler-expected.mjs`, then `cargo test -p ferrobase-react-compiler --test integration -- babel_reference::`). The tool reads no file under `example/packages`, so a change there needs no new records (README, "Rules for contributors").

## Security checklist (every implementer brief carries it; every review checks it)

- **Scope and authority.** Only a declared entry of a declared peer, or an own file by the own npm name. The rule uses the canonical owner of the importer, never the specifier text. A relative path or a link into another package stays refused. Server: the closure of each entry that a server file imports never reaches `ferrobase:server`, so no instance of A runs for B (`package_import_not_pure`, judged per import, ruling 19); a `chunk-*.js` module imports no `ferrobase:server/<x>` (the `allowed` set of `output_imports`, server_module.rs:1616-1624, plus a test). A server export of A runs with the rights of its caller's own `ctx` only.
- **Path escape.** The static text of keys and targets is checked at the load (ruling 2); the substituted path again at the import, and the canonical file must be inside the canonical package directory (ruling 3); the server-code guard and `check_package_file` run on it.
- **Fail-closed defaults.** An unknown npm name gets no package rights. No `exports`: nothing published. `?optional` with no `peerSources` entry (or, in the shell, no `optionalPackages` entry) is `package_import_unknown`, also when installed. Two packages with one npm name stop the load. A bad map stops the load. Each use of the optional binding outside the permitted list is an error.
- **Limits.** `exports` ≤ 256 keys, each key and target 1 to 255 bytes, arrays ≤ 16, conditions nesting ≤ 4; a substituted path ≤ 1024 bytes; `optionalPackages` ≤ 256; a match is one pass over ≤ 256 keys; the export walk reads ≤ 64 files for one entry.
- **Threads and races.** Hooks run in parallel: the export-list cache and the recorded uses are `Mutex` fields of the plugin (poison: `into_inner`). A build reads `PackageImports` once at its start; dev replaces it only between builds.
- **Durability across restarts.** Nothing new is stored: `package.json` is read again at each load (ruling 1). Generated files go through `write_if_changed` (types_command.rs:419); no temp file or descriptor stays open.

## Review Focus

1. A capture that tries to leave its pattern: `@t/notes/ui/../server/x`, `@t/notes/ui/.hidden`, `@t/notes/ui//x`, `@t/notes/ui/node_modules/x`, a link out of the package — `package_export_missing` on every mode (Tasks 1, 2).
2. A server entry that re-exports a private file whose closure reaches `ferrobase:server` — `package_import_not_pure` with the whole path; the same wildcard over that file, with no server import of it, is no error (Task 3).
3. A local parameter or variable with the name of the optional binding is no use of the import (Task 4).
4. An optional peer that is installed but has no `peerSources` entry — `package_import_unknown` (Tasks 1, 4).
5. A dev dependency in `node_modules` with the npm name of an absent optional peer — `undefined`, and none of its text in the output (Task 4).
6. `import { type X } from '<absent optional peer>/api'` in a server file: Oxc would keep `import '<s>'` (ruling 18) — the build must pass with no text of the peer (Task 4).

## File Map

- No change to `crates/ferrobase-packages/src/manifest.rs` or `client/src/manifest.ts` (the manifest has no `exports`). `crates/ferrobase-packages/src/npm/deps.rs:484-486`.
- `crates/ferrobase-config/src/app_keys.rs` (enum :11-30, `ALL` :38-48, `name` :52-64, test :143-147).
- New `crates/ferrobase-build/src/package_imports/{mod.rs,exports_map.rs,optional.rs,exports_list.rs}`; `src/lib.rs`; `src/error.rs` (beside :324-330, `code()` :796-, places :954, tests :1051-); `src/react_compiler/watch.rs:25-104`.
- `crates/ferrobase-build/src/web.rs` (`resolve_id` :652, after `packages_step` :673; `transform` :899; `package_file` :479-510 is the resolve pattern), `src/native/mod.rs` (`resolve_id` :715, after `packages_step` :735; `transform` :943), `src/dev/exports.rs:390` (`import_is_undefined`; `explain` :257) and its callers: `exports::explain` at `dev.rs:1306` and `native/dev.rs:924` (reached from `dev.rs:1215` and `native/dev.rs:886`), and the unit tests of `dev/exports.rs` (:440-485).
- `crates/ferrobase-build/src/server_module.rs` (`Owner` :325-328, `Owners` :332-399, the `input` list :1489-1493, the entry check :1575-1580, the TypeScript option :1531-1532, `chunk_filenames` :401-420, `resolve_id` :572-708 with the cross refusal :658-671, `register_hook_usage` :715, `import_chain` :1083, `reached_other_package` :1120-1150, `build_server_bundle_with_files` :1227, options :1499-1510, chunk owner check :1583-1600).
- `crates/ferrobase/src/app.rs` (`PackageSource` :22-37, `npm_operator_package` :305-336, `npm_name_failures` :405 and `installed_set` :441-483 (where `package_exports` is reported), `npm_package_dir` :640-660, reader pattern `check_package_sources` :573-622, `client_packages_of` :709, `App::load` :835-840). Map setters beside the client set: `backend.rs:1538-1552` (`set_watch_packages`, `watch_packages_at`), `backend.rs:1499-1519` (`build_server_bundle`), `dev/session.rs:2622-2630`, `ota/at_start.rs:262-272` and `NativeBuildInputs` (`operation/live.rs:1333-1340`, `lib.rs:1660-1668`).
- `crates/ferrobase/src/types_command.rs` (`write_types` :476, `write_if_changed` :419); `crates/ferrobase/src/dev/classify.rs` (`ClientDirs` :15-25, `client_effect` :200-221); `dev/session.rs:1381-1392`.
- `client/src/vite.ts`, `client/package.json`, `client/vitest.vite.config.ts`, `client/tests/vite-optional.test.ts` (new).
- Tests: `crates/ferrobase-build/tests/{client_imports.rs,server_packages.rs,dev_engine.rs}`; `crates/ferrobase/tests/{base_set.rs,types_packages.rs,dev_session.rs,operation_direct.rs}`; fixtures `crates/ferrobase/tests/fixtures/ops/`.
- `example/packages/{notes,drive}`; `README.md` (:678, :1167, :1475, :2030-2140, :2216, :4260-4266, :4504); spec 14.1 (:522), 16.2 (:673-685), section 26.

## Names that the tasks share

```rust
// crates/ferrobase-build/src/package_imports/mod.rs
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportingPackage {
    pub name: String, pub npm: Option<String>, pub dir: PathBuf, pub schema: Option<String>,
    pub exports: PackageExports, pub required_peers: Vec<String>,
    pub optional_peers: Vec<String>, pub peer_sources: BTreeMap<String, String>,
}
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PackageImports { /* packages by name; shell_optional: BTreeMap<package, npm> */ }
impl PackageImports {
    /// # Errors `PackageNpmNameTaken`: two packages with one npm name; a shell entry whose package is installed with
    /// another npm name.
    pub fn new(packages: Vec<ImportingPackage>, shell_optional: BTreeMap<String, String>) -> Result<Self, BuildError>;
    pub fn packages(&self) -> &[ImportingPackage];
    pub fn shell_optional(&self) -> &BTreeMap<String, String>;
    pub(crate) fn owner_of(&self, canonical: &Path) -> Option<&ImportingPackage>;
    /// `None`: no package of the map (ruling 6).
    pub(crate) fn judge(&self, importer: Importer<'_>, specifier: &str, side: Side) -> Option<Result<Judged, BuildError>>;
}
pub(crate) enum Importer<'a> { Package { name: &'a str, label: &'a str }, Shell { label: &'a str } }
pub(crate) enum Side { Client, Server }
pub(crate) enum Judged { Entry { package: String, dir: PathBuf, targets: Vec<String>, optional: bool }, Absent }
/// The substituted targets of `entry` (`"."` or `"./…"`), in order; `None`: no key, or a substituted path refused (ruling 3).
pub(crate) fn match_export(exports: &PackageExports, entry: &str) -> Option<Vec<String>>;
/// Ruling 3: each target in turn (named file with its platform file on the client, or
/// `ctx.resolve("<target>", Some("<dir>/package.json"), Import)`); the canonical file inside `dir`; a miss is `package_export_missing`.
pub(crate) async fn resolve_entry(ctx: &PluginContext, judged: &Judged, side: Side) -> Result<String, BuildError>;

// package_imports/exports_map.rs (Task 1)
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PackageExports { pub entries: Vec<(String, Vec<String>)> } // key → targets after conditions, in order
pub struct ExportsError { pub key: Option<String>, pub message: String }      // code `package_exports`
pub fn parse_exports(value: &serde_json::Value) -> Result<PackageExports, ExportsError>;

// error.rs — each message names the importer, the import, and the package or peer
pub struct PackageImportFacts { pub importer: String, pub import: String, pub package: String, pub peer: String }
pub struct ExportMissing { pub importer: String, pub import: String, pub peer: String, pub entry: String, pub member: Option<String> }
pub struct OptionalUse { pub importer: String, pub import: String, pub binding: String, pub line: u32, pub column: u32, pub form: String }
BuildError::PackageNotAPeer(Box<PackageImportFacts>)           // package_not_a_peer          (Task 1)
BuildError::PackageImportOptional(Box<PackageImportFacts>)     // package_import_optional     (Task 1)
BuildError::PackageImportUnknown(Box<PackageImportFacts>)      // package_import_unknown      (Task 1)
BuildError::PackageExportMissing(Box<ExportMissing>)           // package_export_missing      (Task 1)
BuildError::PackageNpmNameTaken { npm: String, first: String, second: String } // package_npm_name_taken (Task 1)
BuildError::PackageImportNotPure { entry: String, path: Vec<String> }      // package_import_not_pure (Task 3)
BuildError::PackageImportOptionalForm(Box<PackageImportFacts>) // package_import_optional_form (Task 4)
BuildError::PackageImportOptionalUse(Box<OptionalUse>)         // package_import_optional_use  (Task 4)

// react_compiler/watch.rs
impl CompileWatch {
    pub fn with_package_imports(self, imports: crate::PackageImports) -> Self;
    pub fn set_package_imports(&self, imports: crate::PackageImports);
    pub fn package_imports(&self) -> crate::PackageImports;
}
// server_module.rs (build_server_bundle_with_files keeps its signature and passes PackageImports::default())
pub async fn build_server_bundle_with_imports(app: &Path, packages: &[ServerPackageInput<'_>],
    imports: &PackageImports, app_argument: &str) -> (Result<ServerBundle, BuildError>, Vec<PathBuf>);

// package_imports/optional.rs (Task 4)
pub(crate) struct MemberUse { pub binding: String, pub specifier: String, pub member: String, pub line: u32, pub column: u32 }
pub(crate) struct Rewritten { pub code: String, pub members: Vec<MemberUse> }
/// `presence(specifier)`: Some(true) installed, Some(false) absent. `None`: nothing to do.
pub(crate) fn rewrite(id: &str, label: &str, code: &str, presence: &dyn Fn(&str) -> Result<bool, BuildError>)
    -> Result<Option<Rewritten>, BuildError>;
pub fn optional_specifiers(id: &str, code: &str) -> Vec<String>;   // for ferrobase types
// package_imports/exports_list.rs (Task 5)
pub(crate) enum ExportList { Known(BTreeSet<String>), Unknown }
pub(crate) fn export_list(entry: &Path, package_dir: &Path, read: &dyn Fn(&Path) -> std::io::Result<String>) -> std::io::Result<ExportList>;

// crates/ferrobase/src/app.rs
pub(crate) fn package_imports_of(dir: &Path, packages: &[Package]) -> anyhow::Result<ferrobase_build::PackageImports>;
impl App { pub fn package_imports(&self) -> ferrobase_build::PackageImports; } // computed in load
```

---

### Task 1: The `package.json` map and the npm name map **[Security]**

**Files:** `app_keys.rs`, new `package_imports/{mod.rs,exports_map.rs}`, `lib.rs`, `error.rs` (Task 1 variants), `watch.rs`, `app.rs` (rulings 1, 5, 20; `package_exports` beside `npm_name_failures`) and the map setters of the File Map. Tests: unit tests in `exports_map.rs`, `package_imports/mod.rs` and `app_keys.rs`; `crates/ferrobase/tests/base_set.rs`.

- [ ] **Step 1: Write the failing tests.**
  - Unit `a_map_parses_as_node_reads_it` (exports_map.rs): `{"./ui/*": "./ui/*.tsx", "./forms": "./forms/index.ts", "./lib/*": "./lib/*"}` → those entries; `"./index.ts"` and `{"import": "./a.ts"}` at the top → key `.`; `{"./x": ["./x.tsx", "./x.ts"]}` → two targets in order; `{"./x": {"types": "./x.d.ts", "require": "./c.cjs", "node": "./d.js", "import": "./a.ts", "default": "./b.ts"}}` → `["./a.ts", "./b.ts"]`; `{"./x": {"import": {"default": "./a.ts"}}}` → `["./a.ts"]`; `{"./t": {"types": "./t.d.ts"}}` → no entry; `{"./old/*": "./legacy.ts"}` → kept.
  - Unit `a_bad_map_is_package_exports`: each of key `ui/x`, key `""`, target `ui/x`, `../x`, `/x`, `./a/../b`, `./a/./b`, `./a//b`, `./.h/x`, `./node_modules/x`, `./a\\b`, `./a?x`, `./a#x`; key `./a/*/*`; target `./b/*/*`; `{"./a": "./b/*"}`; key `./ui/`; condition `browser`; nesting 5; an array of 17; 257 keys; a 256-byte key; a number or `null` target; `{".": "./a.ts", "import": "./b.ts"}` → `package_exports`, naming the key.
  - Unit `a_specifier_matches_as_in_node`: `./ui/*` with `./ui/a/b` → `["./ui/a/b"]` (a capture holds `/`); `{"./ui/*-icon": "./ui/icons/*.tsx", "./ui/*": "./ui/*.tsx"}`: `./ui/x-icon` → `["./ui/icons/x.tsx"]`; an exact key wins over a pattern; `./ui/` (empty capture) → `None`; `./old/a` with `{"./old/*": "./legacy.ts"}` → `["./legacy.ts"]`.
  - Unit `a_capture_cannot_leave_the_package` (Review Focus 1): `./ui/../server/x`, `./ui/./x`, `./ui//x`, `./ui/.h/x`, `./ui/node_modules/x`, `./ui/a\\b`, a 1025-byte path → `None`.
  - Unit `the_rule_of_each_import` (one table) over `notes` (`@t/notes`, exports `{"./ui/*": "./ui/*", "./forms": "./forms/index"}`, schema), `cal` (`@t/cal`, exports `{"./api": "./api"}`), `bare` (`@t/bare`, no `exports`), `extra` (`@t/extra`, requires `notes` and `bare`, optional `cal` and `gone`, `peerSources {"cal": "@t/cal", "gone": "@t/gone"}`), `lone` (`@t/lone`), `core` (`@t/core`, no `exports`): `extra`: `@t/notes/ui/card/row` → `Entry{notes, ["./ui/card/row"], false}`; `@t/notes/forms` → `["./forms/index"]`; `@t/notes` (no `.` key) → `package_export_missing`; `@t/bare/x` → `package_export_missing` (nothing published); `@t/notes/schema` Client → the schema path, Server → `package_export_missing`; `@t/notes/nope` → `package_export_missing`; `@t/cal/api` → `package_import_optional`; `@t/cal/api?optional` → `Entry{optional: true}`; `@t/gone/api?optional` → `Absent`; `@t/notes/ui/x?optional` → `package_import_unknown`; `left-pad/x` → `None`. `lone`: `@t/notes/forms` → `package_not_a_peer`; `@t/cal/api?optional` → `package_import_unknown`. `core`: `@t/core/lib/emoji/parse` → `Entry{core, ["./lib/emoji/parse"]}` on Client and Server (ruling 7). Shell: `@t/notes/forms` → `None`; with `shell_optional {"cal": "@t/cal", "gone": "@t/gone"}`: `@t/cal/api?optional` → `Entry`, `@t/gone/x?optional` → `Absent`, `@t/lone/x?optional` → `package_import_unknown`. A twin with no `peerSources` for `cal`: `@t/cal/api?optional` → `package_import_unknown` (Review Focus 4).
  - Unit `two_packages_with_one_npm_name_are_refused`: `new` → `package_npm_name_taken`, naming both packages and the name; a shell `{"cal": "@t/other"}` with `cal` installed as `@t/cal` → `package_npm_name_taken`, naming both names.
  - `the_names_are_unique` (app_keys.rs:143-147) gains `optionalPackages`.
  - base_set.rs `the_map_has_the_npm_name_and_exports_of_each_package`: `notes` with `package.json` `{"name": "@t/notes", "exports": {"./ui/*": "./ui/*.tsx"}}`, `extra` with no `package.json`, a base-set npm package `node_modules/@t/cal` with `exports {"./api": "./lib/api.ts"}` → `{("notes", Some("@t/notes"), 1 entry), ("extra", None, 0), ("cal", Some("@t/cal"), 1)}`. `a_bad_exports_map_stops_the_load`: `{"./a": "../x"}` in `packages/notes/package.json` → `package_exports`, file `packages/notes/package.json`; the same in `node_modules/@t/cal/package.json` → `package_exports`. `two_local_packages_with_one_npm_name_stop_the_load` → `package_npm_name_taken`. `optional_packages_must_be_a_map_of_npm_names` (`["cal"]` and `{"cal": "Not A Name"}` → `app_optional_packages`). `no_optional_packages_is_an_empty_map` (ruling 20): no `ferrobase` key → the load passes, `shell_optional()` is empty.
- [ ] **Step 2: Add the names with wrong bodies** (`parse_exports` → empty map; `match_export` → `None`; `judge` → `None`; `new` never refuses; `package_imports_of` → default). Run `$ENV cargo test -p ferrobase-build --lib package_imports`, `$ENV cargo test -p ferrobase-config --lib`, `$ENV cargo test -p ferrobase --test integration -- base_set::the_map base_set::a_bad_exports base_set::two_local base_set::optional_packages base_set::no_optional_packages`. Expected: FAIL on the assertions (`left: [] right: [("./ui/*", …)]`, `left: None right: Some(Entry …)`); `no_optional_packages_is_an_empty_map` passes (a guard).
- [ ] **Step 3: Implement** rulings 1-9, 16 and 20: `parse_exports`; `match_export`; `judge` (split the `?optional` query, `sources::package_name` (sources.rs:132) for the npm name, the importer's rule of spec 14.4.3, then `peerSources`/`shell_optional`, then `match_export` with `.` or `./<entry>`, ruling 7 or 8); `package_imports_of` (rulings 1, 5; the `package.json` read gives `name` and `exports`; peers from `required_peers()`, `optional_peers`, `peer_sources`; `optionalPackages` by `ferrobase_config::app_key`, absent → empty, ≤ 256 entries, key a package name, value an `NpmName`); `App::load` keeps it; each setter site of the File Map sets it.
- [ ] **Step 4: Run** the Step 2 commands; PASS. fmt; clippy `-p ferrobase-build -p ferrobase-config -p ferrobase`.
- [ ] **Mutation check:** drop the part check of the substituted path in `match_export` → `a_capture_cannot_leave_the_package` fails.
- [ ] **Step 5: Commit** (named paths) `feat(packages): the exports map of package.json and the npm name map`.

### Task 2: Required client imports, self-imports and dev (G25) **[Security]**

**Files:** `web.rs`, `native/mod.rs` (a `package_entry` step in `resolve_id`), `package_imports/mod.rs` (`resolve_entry`), `error.rs` (only the text of `ClientCrossPackageImport`, :324-328, which `may_read` of `client_packages.rs:336` returns: it now says "or the exports of a peer by its npm name"), `crates/ferrobase/src/dev/classify.rs` and `dev/session.rs` (full-build triggers). Tests: `client_imports.rs`, `dev_engine.rs`, classify unit tests, `dev_session.rs`.

- [ ] **Step 1: Write the failing tests.** In `client_imports.rs` add `run_with(mode, root, packages, imports, marker)` (`run` calls it with the default map), `built_with`, `refused_with`, and `importing(root, name, npm, exports: serde_json::Value, required, optional, sources) -> ImportingPackage` (through `parse_exports`). No `node_modules` link to a package in these tests. Each `for mode in WITH_DEV`:
  - `a_required_import_by_npm_name_builds`: `notes` exports `{"./ui/*": "./ui/*"}` with `ui/card/row.tsx` (`MARKER_ROW`), `ui/button/index.tsx` (`MARKER_BUTTON`), `ui/both.tsx` (`MARKER_FILE`) and `ui/both/index.tsx` (`MARKER_DIR`); `extra` (requires `notes`) imports the three → output has `MARKER_ROW`, `MARKER_BUTTON`, `MARKER_FILE`, not `MARKER_DIR`.
  - `a_platform_file_of_an_entry_is_taken`: `ui/x.web.tsx` / `ui/x.native.tsx` → each mode has only its own marker; the same with the target `./ui/*.tsx` and a third file `ui/x.tsx` (`MARKER_PLAIN`): the platform file wins, `MARKER_PLAIN` is in no output.
  - `a_target_with_an_extension_names_that_file`: `{"./forms": "./forms/main.tsx"}` with `forms/main.tsx` and `forms/main.ts` → the `.tsx` marker only.
  - `an_array_and_a_conditions_target`: `{"./a/*": ["./a/*.tsx", "./a/*.ts"]}` with only `a/x.ts` → built; `{"./c": {"types": "./c.d.ts", "import": "./c-import.ts", "default": "./c-default.ts"}}` → the `import` marker only.
  - `a_link_out_of_the_package_is_refused` (Review Focus 1): `ui/out.tsx` is a link to a file outside `notes` → `package_export_missing`; its marker is in no output.
  - `a_package_imports_its_own_files_by_its_npm_name`: package `core` (`@t/core`, no `exports`) with `lib/emoji/index.ts` importing `@t/core/lib/emoji/parse` (`MARKER_PARSE`) → built; a linked twin (`link(root, "core", …)`) too.
  - `an_entry_reads_its_own_private_files`: `ui/card.tsx` imports `../private/fmt` (`MARKER_PRIVATE`) → built.
  - `the_refusals_of_a_client_import`: `@t/lone/x` → `package_not_a_peer`; `@t/cal/api` (optional peer) → `package_import_optional`; `@t/notes/private/x` → `package_export_missing`; each names `packages/extra/routes/index.tsx` and the import, and the target marker is in no output.
  - `a_capture_cannot_leave_its_pattern` (Review Focus 1): `@t/notes/ui/../server/x`, `@t/notes/ui/.hidden`, `@t/notes/ui//x`, `@t/notes/ui/node_modules/x` → `package_export_missing`.
  - `a_client_import_of_an_impure_entry_is_the_server_guard` (ruling 19): `notes` exports `./lib/*`, `lib/db.ts` imports `ferrobase:server`; `extra`'s route imports `@t/notes/lib/fmt` (pure) → built; a route that imports `@t/notes/lib/db` → `server_code_imported`, not a map code.
  - `a_relative_path_to_an_entry_stays_refused`: `../../notes/ui/card/row` → `client_cross_package_import`.
  - Update `a_package_cannot_reach_another_package_by_its_name` (:373-392): with the map naming `@acme/notes` (no `exports`) the first code is `package_export_missing`; with the default map it stays `client_cross_package_import` (ruling 6).
  - `dev_engine.rs` `an_edit_of_a_linked_peer_entry_reaches_its_importer_by_fast_refresh`: a DevWeb session (Fast Refresh on, as `fast_refresh_is_the_option_of_the_start` :684) with `notes` linked from outside the app and `extra` importing `@t/notes/ui/card`; after `register_client` and the lazy route, rewrite `ui/card.tsx` (`MARKER_V2`) and call `dev.change(&[update(path)])` (dev.rs:438): the client update (`client_of`, :269) has `MARKER_V2`, is an HMR update (no reload), and the module id is the canonical path of `ui/card.tsx` (one module; no second id through the link). A DevNative twin.
  - classify unit `a_new_export_target_is_a_full_build`: `ClientDirs::exports = ["./ui/*", "./forms/index", "./lib/*.ts"]`: Create `packages/notes/ui/x.tsx` → `routes`; Delete `packages/notes/forms/index.ts` → `routes`; Create `packages/notes/lib/y.ts` → `routes`; Create `packages/notes/lib/y.css` → no `routes`; Create `packages/notes/private/y.ts` → no `routes`; Update `ui/x.tsx` → no `routes`.
  - dev_session.rs `a_change_of_exports_is_a_full_build`: an edit of `packages/notes/package.json` that adds an `exports` key, and twin an edit of its `name` → the next batch is a full build.
- [ ] **Step 2: Run** `$ENV cargo test -p ferrobase-build --test integration -- client_imports:: dev_engine::an_edit_of_a_linked_peer`, `$ENV cargo test -p ferrobase --lib dev::classify`, `$ENV cargo test -p ferrobase --test integration -- dev_session::a_change_of_exports`. Expected: FAIL (`unresolved_import` for `@t/notes/ui/card/row`; `left: "client_cross_package_import" right: "package_export_missing"`; `routes: false`).
- [ ] **Step 3: Implement.** The step (both plugins) skips a `\0` or non-script importer; the importer kind from `PackageImports::owner_of(canonical importer)`, else the shell when `ClientOwners::in_app` (client_packages.rs:399; private today, and true for package files too, so test it after `owner_of`); `judge(.., Side::Client)`; a refusal is recorded with the others (key `"<label>\0<specifier>"`) and returned; `Entry` → `resolve_entry` (ruling 3), the server-code guard, `check_package_file` (hidden files), `record`, then `Ok(Some(with_facts(.., canonical)))` before `client_rule`. The canonical id is what keeps one module for a linked package. `ClientDirs::exports` holds the targets (from `App::package_imports()`); `client_effect` sets `routes` for a Create or Delete whose path matches a target: a target with a source extension by the full path (a platform part removed); one with none by the path with no extension, no platform part and no `/index`; `session.rs` after `client_packages` (:2625-2630): when `package_imports` differs, `set_package_imports` and `client_moved = true`.
- [ ] **Step 4: Run** the Step 2 commands; PASS. fmt; clippy `-p ferrobase-build -p ferrobase`.
- [ ] **Mutation check:** drop the platform-file step for a target with an extension → `a_platform_file_of_an_entry_is_taken` finds `MARKER_PLAIN` on web.
- [ ] **Step 5: Commit** (named paths) `feat(build): client imports of the exports of a peer, and dev`.

### Task 3: Pure server imports (G50) **[Security]**

**Files:** `server_module.rs` (all items of the File Map), `error.rs` (`PackageImportNotPure`), `crates/ferrobase/src/backend.rs:1499-1519` (`build_server_bundle` → `build_server_bundle_with_imports` with `app.package_imports()`). Tests: `server_packages.rs` (helper `build_imports(app, names, imports)`).

- [ ] **Step 1: Write the failing tests** (`a` is `@t/a`, exports `{"./lib/*": "./lib/*"}`, `lib/norm.ts` pure with `MARKER_NORM`):
  - `a_pure_entry_shared_by_two_packages_is_a_shared_chunk`: `a/server/index.ts` (by `../lib/norm`) and `b/server/index.ts` (requires `a`, by `@t/a/lib/norm`) → built; one module `server/chunk-*.js` holds `MARKER_NORM`; no `server/a_*.js` holds it; no `server/chunk-*` module has the text `ferrobase:server`.
  - `a_pure_entry_only_b_reaches_is_inlined`: `MARKER_NORM` is in `server/b.js`.
  - `a_package_with_no_server_code_exports_a_pure_module` (ruling 13): `a` has no `server/` and is not an input → built; there is no `server/a.js`, and no "made no entry module" error.
  - `a_package_imports_its_own_server_files_by_its_npm_name`: `core` (`@t/core`) `server/index.ts` imports `@t/core/lib/emoji/parse` → built, in `server/core.js`.
  - `an_entry_that_reaches_the_instance_is_not_pure` (Review Focus 2): `lib/norm.ts` re-exports `../private/db.ts`, which imports `ferrobase:server` → `package_import_not_pure`; message has `packages/a/lib/norm.ts -> packages/a/private/db.ts`.
  - `a_wildcard_may_cover_an_impure_file` (ruling 19): `a/lib/db.ts` imports `ferrobase:server` and is under `./lib/*`; `b/server/index.ts` imports only `@t/a/lib/norm`, and a client route of `b` imports `@t/a/lib/fmt` (pure, under the same wildcard) → the server build passes. Twin: `b/server/index.ts` imports `@t/a/lib/db` → `package_import_not_pure`, path `packages/a/lib/db.ts`.
  - `the_server_refusals`: not a peer, a plain import of an optional peer, a missing entry → each code, naming `packages/b/server/index.ts`.
  - `a_seed_imports_a_pure_entry`: `b/seed.ts` (input `seed: Some("seed.ts")`) imports `@t/a/lib/norm` → built.
  - `a_reach_through_an_npm_file_stays_refused`: `left-pad-fixture` changed to import `../../packages/a/lib/norm.ts`, `b` imports it → `server_cross_package_import`.
  - `an_import_across_packages_is_refused` (:110) and `a_lazy_import_of_a_package_file_that_uses_the_instance_builds` (:380) stay green.
- [ ] **Step 2: Run** `$ENV cargo test -p ferrobase-build --test integration -- server_packages::`. Expected: FAIL (`server_cross_package_import` for `@t/a/lib/norm`; `unresolved_import` with no link).
- [ ] **Step 3: Implement.** `Owners::new(app, inputs, imports)` (ruling 13); the plugin's map step before `ctx.resolve` (after the `importer_package` line, :611), so the cross refusal (:658-671) never sees an entry, recording `seen.entry_edges` and, in `instance_import`, `seen.instance_importers`; `chunk_filenames` gets the `Seen` handle and names by reach set (ruling 13); `reached_other_package`: a step into a file of another package is allowed only along an `entry_edges` edge, and the walk goes on as that package; `fn check_pure(owners, seen) -> Result<(), BuildError>` after the bundle (`import_chain` from the target of each entry edge that a server file made, to a module in `instance_importers` or with a `ferrobase:server/<x>` external; no check of the map itself, ruling 19).
- [ ] **Step 4: Run** Step 2 and `step_modules:: seed_entry:: server_module::`; PASS. fmt; clippy `-p ferrobase-build -p ferrobase`.
- [ ] **Mutation check:** name a chunk by its first owner again → `a_pure_entry_shared_by_two_packages_is_a_shared_chunk` fails.
- [ ] **Step 5: Commit** (named paths) `feat(build): pure server imports of the exports of a peer`.

### Task 4: Optional imports, client, server and shell **[Security]**

**Files:** new `package_imports/optional.rs`; `error.rs` (form, use); the transforms of `web.rs` (:899), `native/mod.rs` (:943) and a new `transform` hook of `ServerModulePlugin` (`register_hook_usage` :715 adds `Transform`); the resolve steps of Tasks 2-3 accept the rewritten `?optional` (ruling 10); the shell kind (ruling 9). Tests: unit tests in `optional.rs`, `client_imports.rs`, `server_packages.rs`.

- [ ] **Step 1: Write the failing tests.**
  - Unit `the_permitted_uses` (installed): `x ? x.a : 0`, `if (x) {}`, `!x`, `x && x.b()`, `x || 1`, `x === undefined`, `x != null`, `x?.c`, `x?.d?.()`, `<x.Picker />`, `x ? <x.Row /> : null`, `{x && <x.Cell a={1} />}` → output has `import * as x from`, `true ? x.a`, `if (true)`, `!true`, `true ? <x.Row />`; `members` = `{a, b, c, d, Picker, Row, Cell}`; line count unchanged.
  - Unit `a_type_only_import_is_dropped` (ruling 18): `import type { X } from '@t/cal/api'` and `import { type X, type Y } from '@t/cal/api'` → each line blank, line count unchanged; `import { type X, y } from '@t/cal/api'` unchanged (a value name); `import type { X } from 'left-pad'` unchanged (no map package).
  - Unit `each_other_use_is_refused`: `const { a } = x`, `x[name]`, `f(x)`, `export { x }`, `export default x`, `x = 1`, `x.a = 1`, `typeof x`, `` `${x}` `` → `package_import_optional_use` with line and column.
  - Unit `each_other_form_is_refused`: named, `import * as`, default plus named, `export *`, `export { a } from`, `import()` with `?optional` → `package_import_optional_form`.
  - Unit `a_shadowing_name_is_no_use` (Review Focus 3): `function f(x) { return x[0] }` passes and stays unchanged.
  - Unit `absent_gives_undefined`: `const x = undefined;`, same line count, no specifier text left.
  - client_imports.rs (`WITH_DEV`), `extra` with optional `cal` (`peerSources`), route `import cal from '@t/cal/api?optional'` and `cal ? cal.used() : 'MARKER_NONE'`; `cal/api.ts` exports `used` (`MARKER_USED`) and `unused` (`MARKER_UNUSED`): `an_absent_optional_peer_is_undefined` (`MARKER_NONE`, no `MARKER_USED`); `an_installed_optional_peer_is_its_namespace` (`MARKER_USED`; on Web and Native no `MARKER_UNUSED`); `a_dev_dependency_is_absent` (Review Focus 5: `node_modules/@t/cal/api.js` with `MARKER_USED`, `cal` not installed → `MARKER_NONE` only); `an_optional_peer_with_no_source_is_unknown` (Review Focus 4); `a_wrong_use_stops_the_build` (`const { used } = cal` → `package_import_optional_use`, line 2, `cal`); `a_jsx_member_of_an_optional_peer` (`cal ? <cal.Picker /> : null`, `Picker` exported with `MARKER_PICKER`: installed → `MARKER_PICKER`; absent → built, no `MARKER_PICKER`); `a_type_only_import_needs_no_optional` (`cal` absent; a route with `import type { Ev } from '@t/cal/api'` and `import { type Ev2 } from '@t/cal/api'`, no `?optional`, both names used in type positions → built, no diagnostic, no text `@t/cal` and no `cal` marker in the output).
  - `no_app_key_is_needed_for_package_optional_imports` (ruling 20): an app `package.json` with no `ferrobase` key, `PackageImports::new(.., BTreeMap::new())`, `extra` with `?optional` of `cal`, installed and absent → built in each mode.
  - Shell (`WITH_DEV`), `app/index.tsx` with the same import: `the_shell_gets_undefined_for_a_declared_absent_package`; `the_shell_gets_an_installed_declared_package`; `an_undeclared_package_is_unknown_for_the_shell` (`package_import_unknown`, names `app/index.tsx`); `the_shell_can_import_a_package_file` (:430) stays green.
  - server_packages.rs `an_optional_server_import`: absent → built, no text of `c`; installed and pure → `MARKER_USED` in `server/b.js` or a chunk; installed and impure → `package_import_not_pure`. `a_type_only_server_import_needs_no_optional` (Review Focus 6): `b/server/index.ts` with both type-only forms of an absent optional peer → built, no text of `c` (without the step, `only_remove_type_imports` keeps `import '@t/c/api'`, which `judge` refuses).
- [ ] **Step 2: Run** `$ENV cargo test -p ferrobase-build --lib package_imports::optional` and `$ENV cargo test -p ferrobase-build --test integration -- client_imports:: server_packages::an_optional server_packages::a_type_only`. Expected: FAIL (`unresolved_import` for `@t/cal/api?optional`; `package_import_optional` for the server's kept `import '@t/c/api'`; unit tests on `rewrite` returning `Ok(None)`). The client rows of `a_type_only_import_needs_no_optional` pass before the change (Oxc drops them); they are guards.
- [ ] **Step 3: Implement** `rewrite` with Oxc parse and semantic (the symbol walk of `dev/exports.rs:93-116`), with JSX on for `.tsx`/`.jsx`. Presence positions: test of a conditional, `if`/`while`/`for` test, operand of `!`, left of `&&`/`||`/`??`, operand of `==`/`!=`/`===`/`!==` against `undefined` or `null`. Member positions: a static member, an optional member, and a `JSXMemberExpression` object. The type-only drop of ruling 18. Edits apply from the end of the text. The transforms call it for app code only, with `presence` from `judge` (`Absent` → false, `Entry` → true, a refusal fails the transform).
- [ ] **Step 4: Run** Step 2; PASS. fmt; clippy.
- [ ] **Mutation check:** keep the presence test (no `true`) → `an_installed_optional_peer_is_its_namespace` finds `MARKER_UNUSED` on Web.
- [ ] **Step 5: Commit** (named paths) `feat(build): optional imports of packages`.

### Task 5: The member check **[Security]**

**Files:** new `package_imports/exports_list.rs`; the transforms of Task 4 check `Rewritten::members` (also the members of an `import * as` of a peer entry) against `export_list` of the resolved entry (cache: `Mutex<HashMap<PathBuf, Arc<ExportList>>>` in each plugin); `dev/exports.rs:390` (ruling 12; `explain` gets `&PackageImports`), callers `dev.rs:1306`, `native/dev.rs:924` and the unit tests of `dev/exports.rs`. Tests: unit tests, `client_imports.rs`, `server_packages.rs`.

- [ ] **Step 1: Write the failing tests.**
  - Unit `the_export_list_of_each_form`: `export const a`, `export function b`, `export class C`, `export { d, e as f }`, `export { g } from './g'`, `export default 1`, `export * as ns from './n'`, `export * from './more'` (`more.ts`: `m`, and `export * from './more'`: a cycle) → `Known({a, b, C, d, f, g, default, ns, m})`; a type-only export is not in it. `an_unknown_list`: `module.exports = {}`, `export * from 'left-pad'`, a chain of 65 files → `Unknown`.
  - client_imports.rs (`WITH_DEV`): `a_missing_member_of_an_optional_import_stops_the_build` (`cal ? cal.gone() : null` → `package_export_missing`, names the file, `gone`, `cal`); `a_missing_member_of_a_required_namespace_stops_the_build` (`import * as n from '@t/notes/forms'`, `n.gone`); `the_check_holds_in_the_run_with_shims` (plus a library in `node_modules` with a missing export, so Web and Native run again with shims, web.rs:1198-1217); `a_commonjs_entry_is_not_checked` (built); `a_dev_edit_that_removes_a_member_is_package_export_missing` (DevWeb, DevNative: first build passes; rewrite `cal/api.ts` without `used`; the change step, as `a_dev_build_takes_the_new_exports_file_of_an_aliased_package` :1114, gives `package_export_missing`).
  - client_imports.rs (`WITH_DEV`) `a_missing_jsx_member_stops_the_build`: `cal ? <cal.Gone /> : null` → `package_export_missing`, names `Gone`.
  - server_packages.rs `a_missing_member_on_the_server` → `package_export_missing`.
- [ ] **Step 2: Run** `$ENV cargo test -p ferrobase-build --lib package_imports::exports_list` and `$ENV cargo test -p ferrobase-build --test integration -- client_imports::a_missing_member client_imports::a_missing_jsx_member client_imports::the_check_holds client_imports::a_commonjs_entry client_imports::a_dev_edit_that_removes server_packages::a_missing_member`. Expected: FAIL (Web: "the build took a refused import"; Rolldown gives only `IMPORT_IS_UNDEFINED`).
- [ ] **Step 3: Implement** rulings 11, 12.
- [ ] **Step 4: Run** Step 2; PASS. fmt; clippy.
- [ ] **Mutation check:** make a relative `export *` give `Unknown` → `the_export_list_of_each_form` fails.
- [ ] **Step 5: Commit** (named paths) `feat(build): check each member of a package import`.

### Task 6: `ferrobase types` and the vite plugin

**Files:** `types_command.rs` (`write_types` :476 calls `write_import_types(app) -> anyhow::Result<Vec<PathBuf>>`; `write_if_changed` :419; `optional_specifiers`); new `client/src/vite.ts`, `client/vitest.vite.config.ts` (no global setup, as `vitest.updates.config.ts`), `client/tests/vite-optional.test.ts` and fixtures under `client/tests/fixtures/vite-optional/`; `client/package.json` (`"./vite"`, `vite` an optional peer). Tests: `crates/ferrobase/tests/types_packages.rs`, the vitest file.

- [ ] **Step 1: Write the failing tests.** App: `notes` (`package.json` `@t/notes`, exports `{"./ui/*": "./ui/*", "./forms": "./forms/index", "./card/*": "./card/*.tsx"}`), `extra` (requires `notes`, optional `cal` with `peerSources`, a route with `import cal from '@t/cal/api?optional'`), app `tsconfig.json` `paths {"~/*": ["./*"]}`, `optionalPackages {"cal": "@t/cal"}`:
  - `types_write_the_paths_of_peer_entries`: `packages/extra/tsconfig.ferrobase.json` `paths` keys = `{"~/*", "@t/notes/ui/*", "@t/notes/forms", "@t/notes/card/*", "@t/extra/*"}`; `@t/notes/ui/*` = `["../notes/ui/*.ts", "../notes/ui/*.tsx", "../notes/ui/*/index.ts", "../notes/ui/*/index.tsx"]` (no extension); `@t/notes/card/*` = `["../notes/card/*.tsx"]` (named file); an array target gives its targets in order, a conditions target those of `import` then `default`; `~/*` = `["../../*"]`.
  - `types_declare_an_absent_optional_import`: `cal` absent → `ferrobase-optional.d.ts` has `declare module '*?optional'` with `unknown`, no `typeof import`.
  - `types_declare_an_installed_optional_import`: `cal` installed → `declare module '@t/cal/api?optional' { const m: typeof import('@t/cal/api') | undefined; export default m }`; none when `extra` declares that module itself.
  - `types_write_the_installed_set`: `ferrobase-installed.json` = `{"formatVersion":1,"installed":{"@t/notes":{"package":"notes","dir":"packages/notes"},…},"optional":{"cal":"@t/cal"}}` (key sets); a second run writes no file. The shell files at the app root by the same rules.
  - vitest `vite-optional.test.ts` (a 0700 `mkdtemp` copy of the fixture; `createServer` + `ssrLoadModule`): installed → an object whose `used()` gives `MARKER_USED`; declared absent → `undefined`; undeclared → rejects with `package_import_unknown`; no JSON → rejects with `run ferrobase types`.
- [ ] **Step 2: Run** `$ENV cargo test -p ferrobase --test integration -- types_packages::types_write types_packages::types_declare` and (after an empty `ferrobaseOptional` that returns a plugin with no hooks) `pnpm vitest run --config vitest.vite.config.ts`. Expected: FAIL (`No such file … tsconfig.ferrobase.json`; `expected undefined to be an object`).
- [ ] **Step 3: Implement** rulings 14, 15 (the plugin from the spike sketch `optional-plugin.ts`, reading the JSON; presence only from the JSON). The sketch is only in a temporary scratchpad (`/private/tmp/claude-501/-Users-nas-code-tinycld/aaee955e-6f7e-439a-b6e8-38d1da4af555/scratchpad/spike-tools/optional-plugin.ts`); copy it into the plan or the research file before it is cleared..
- [ ] **Step 4: Run** Step 2; PASS. `pnpm exec tsc --noEmit -p .` (in `client/`; the repo root has no `package.json`). fmt; clippy `-p ferrobase`.
- [ ] **Mutation check:** write absolute directories into `paths` → the relative-path assertion fails.
- [ ] **Step 5: Commit** (named paths) `feat(types): paths, optional declarations and the vite plugin for package imports`.

### Task 7: One operation test

**Files:** new fixtures `crates/ferrobase/tests/fixtures/ops/{calendar-1.0.0,calendar-1.1.0,planner-1.0.0}/` (`package.json` names `@ops/calendar`, `@ops/planner`; `calendar`'s `package.json` has `exports {"./api": "./lib/api.ts"}`, read from the module tree of the operator package (ruling 1), `lib/api.ts` pure, 1.0.0 exports `count`, 1.1.0 does not; `planner`: `optionalPeers: ['calendar']`, `peerSources: { calendar: '@ops/calendar' }`, `server/index.ts` with `import cal from '@ops/calendar/api?optional'` and a route that answers `cal ? cal.count() : -1`). The fixture app has no `ferrobase.optionalPackages` (ruling 20). Test: `operation_direct.rs`.

- [ ] **Step 1: Write the test** `an_optional_peer_comes_and_goes_and_a_removed_export_stops_the_build`: install `planner-1.0.0` → `done`, the route answers `-1` (`start_app`, as :183-208); install `calendar-1.0.0` → `done`, the route answers the count; uninstall `calendar` → `done`, `-1`; install `calendar-1.0.0` again; `fixture.state()`; upgrade to `calendar-1.1.0` → `state == "failed"`, `error.code == "build_failed"`, message has `package_export_missing` and `count`; the database and backups equal the earlier state but the new `_package_ops` row (`failed`); `package_row(.., "calendar")[0][3] == "1.0.0"`.
- [ ] **Step 2: Run** `$ENV cargo test -p ferrobase --test integration -- operation_direct::an_optional_peer_comes`. Expected: PASS after Tasks 1-5 (a guard; the implementer reports so). If it fails, fix only what it shows.
- [ ] **Mutation check:** make `build_step` (operation/steps.rs:1043-1044) ignore a `package_export_missing` diagnostic → the upgrade ends `done` → the test fails.
- [ ] **Step 3: Commit** (named paths) `test(packages): install, uninstall and upgrade of an optional peer`.

### Task 8: The example app: one pure module, four users

**Files:** new `example/packages/notes/package.json` (`{"name": "@ferrobase-example/notes", "exports": {"./lib/emoji/*": "./lib/emoji/*.ts"}}`; `notes/manifest.ts` does not change), `example/packages/notes/lib/emoji/{normalize,tones}.ts` (a short real normalizer after `/Users/nas/code/tinycld-v1-base/tinycld/lib/emoji/normalize.ts`: U+FE0F canonical form, tone strip, a small allow table; no `Intl`, no DOM); a notes route and `notes/server/index.ts` (by own npm name); `drive/manifest.ts` (`notes` a required peer); a drive route and `drive/server/index.ts` (by `@ferrobase-example/notes/lib/emoji/normalize`); the example tsconfig `extends` of `tsconfig.ferrobase.json`; `.gitignore` for the generated files. Test: a new test in `crates/ferrobase/tests/dav_example.rs`, on `common::example_copy()` (`client_packages.rs` only loads manifests; no test there builds or serves the example); `dav_example.rs` stays green.

- [ ] **Step 1: Write the test** `the_example_shares_the_emoji_normalizer`: a served copy of the example; the drive server route answers `normalize('❤')` as `❤️`; the web output has the allow table once. **Step 2:** run; FAIL (`unresolved_import` or 404).
- [ ] **Step 3: Implement**; run `ferrobase types` on the example; regenerate the React Compiler records.
- [ ] **Step 4: Run** the test, `dav_example::`, `babel_reference::`; PASS.
- [ ] **Mutation check:** remove `notes` from drive's `peerVersions` → `package_not_a_peer`.
- [ ] **Step 5: Commit** (named paths) `feat(example): notes shares its emoji normalizer with drive`.

### Task 9: Docs and the spec

**Files:** `README.md` (error table :678 with the eight build codes, `package_exports` and `app_optional_packages`; :1167 the manifest fields (no `exports`) and a note that `exports` of `package.json` is the map; :1475 and ruling 17; :2030-2140 a section "Imports between packages": the `exports` map of `package.json` (keys, `*`, arrays, conditions, extensions), the rule table, self-import, type-only imports, `?optional`, permitted uses, the hooks note (choose at module level), `optionalPackages`, types and tool set-up of spec 14.4.6; :2216 dev; :4260-4266 the pure rule and "a server export runs with the caller's `ctx`"; :4504 a JS registry is an exported function); spec 14.1 (:522), 14.4.2 (:559) and 14.4.5 (:598) (`package_npm_name_taken`, ruling 16), 16.2 (a row for imports), section 26 (rulings 1-3, 9, 11, 13-16, 18-20); `deps.rs:486` and `tests/npm_deps.rs:345`.

- [ ] **Step 1:** `npm_deps.rs:345` also asserts the text has `peerVersions`; run `$ENV cargo test -p ferrobase-packages --test integration -- npm_deps::`; FAIL on the text.
- [ ] **Step 2:** Change the text; PASS. Write the docs (ASD-STE100, short sentences).
- [ ] **Step 3: Commit** (named paths) `docs: imports between packages`.

### Task 10: Whole-branch review, PR, CI, merge

- [ ] Whole-branch review (most capable model) against spec 14.4, this plan, the security checklist and Review Focus.
- [ ] Push; open the PR (short description); `gh pr checks` until green; fix a red at its root; merge with a merge commit. On conflict: merge `origin/main`, push, green, merge. Then Part 2 starts (`docs/plans/2026-12-22-package-mounts.md`).

## Self-review

- Spec 14.4.1 → Task 1 (shape, match, load), Task 2 (files, platform, arrays, conditions). 14.4.2 → Task 1 (map, `peerSources`, `package_npm_name_taken`), Tasks 2-3 (no link, self-import). 14.4.3 → Tasks 1-3 (purity per import: Task 3). 14.4.4 → Tasks 4-5 (web, native, dev, server; type-only, JSX). 14.4.5 → Tasks 1, 4, 7 (the key is optional). 14.4.6 → Task 6, tool set-up text in Task 9. 14.4.7 → Task 2 (`package.json` edits). 14.4.8 → Task 7 (a direct operation builds only the server in step 3, operation/steps.rs:1033-1067; a live operation also builds web, operation/live.rs:1559). 14.4.9 → facts.
- G25 (client imports, dev Fast Refresh of a linked package) → Task 2. G50 (pure modules, client and server) → Tasks 2-3, Task 8.
- Names: `PackageImports`, `ImportingPackage`, `Judged`, `Importer`, `Side`, `resolve_entry`, `rewrite`, `export_list`, `build_server_bundle_with_imports` are used with the same names in each task.

## SDD ledger

(Filled by the controller: commits, review results, rulings.)
