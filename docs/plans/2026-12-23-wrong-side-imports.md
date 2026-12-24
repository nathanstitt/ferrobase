# Wrong-Side Imports (Server Code That Imports Client Code) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** The server build refuses server code that imports client code, with the new error code `client_code_imported`. Client code is: the modules `one`, `react-native`, `react-dom` and `ferrobase:packages` (each with its submodules, except `react-dom/server` and `react-dom/static` and their own forms, which stay allowed: Q13), and each file in a folder that a manifest names in `client.only`, of the own package or of a peer. The refusal follows each chain (server → `shared/` → client file). The message names the importing file and the full import chain from the entry. A type-only import is no import for this rule. Plain `react` stays allowed. `shared/` stays open to both sides.

**Architecture:** One new manifest key, `client.only` (a list of folders, relative to the package). The compiled manifest stores it in `ClientParts::only`. The binary copies it into `ImportingPackage::client_only` of the map `PackageImports`, which each server build already gets (PR #125). `Owners::new` (server_module.rs) gives each owner its canonical client-only folders. The resolve hook of the server plugin judges each import before the target loads: a fixed client module by its specifier (before `ctx.resolve`), and a file by its canonical path (after `ctx.resolve`, and after the entry resolves in `entry_of`). Each refusal goes to a new list `Seen::client_imports`. After the bundle run, `build_in_span` reads that list first and makes the chain with the server `import_chain` (the helper of `server_node_builtin`), so the error comes before each other error of the build. The `?optional` step blanks a type-only import of client code, because `only_remove_type_imports` keeps `import { type X } from 's'` as `import 's'`. The client guard (`ServerCode`) stops its walk at a type-only import and at a client-only folder. The manifest key goes after `publicRoutes` (PR #148 is merged), and `AppKey::ClientOnly` after `AppKey::PackageRoutes` (Q11: in this PR).

**Tech Stack:** Rust (edition 2024), Rolldown 1.3.2, Oxc, TypeScript (`client/src/manifest.ts`).

**Gap:** G77 of `/Users/nas/code/tinycld-v1-base/tinycld/FERROBASE-GAPS.md` (lines 118 and 171). Part (1) of G77 (the chain of `server_code_imported` in the client direction) is in the base already: `ServerCodeImported` has `chain` (error.rs:490-501), made by `web::import_chain` (web.rs:251) through `chain_to` (web.rs:368). This plan does part (2).

**Base:** origin/main `8e7d1781c` (PR #148 G33 package mounts, #146, #141, #129 merged). Drafted at `09f3e8a6d`; each line number below is of `8e7d1781c`, checked by the fact-check of 2026-12-23 (see the section at the end).

**Order with PR 2 (G33, `docs/plans/2026-12-22-package-mounts.md`):** merged (#148). `ClientParts::public_routes` is now the last key of `ClientParts` (manifest.rs:163-166), and `AppKey::PackageRoutes` the last of `AppKey` (app_keys.rs:34-36, `ALL` :45-57). This plan adds `ClientParts::only` after `public_routes`, and `AppKey::ClientOnly` after `PackageRoutes` (ruling 14).


## Coordinator rulings 2026-12-23 (override the text below where they differ)

- Q10 `client.only` as written. Q11 `ferrobase.clientOnly` (AppKey::ClientOnly) is in this PR (Task 4 is not gated). Q12 scope as written.
- Q13: `react-dom/server` and `react-dom/static` (and their own submodules) stay ALLOWED in server code (HTML rendering, e.g. mail bodies). The rest of `react-dom` is refused. Tests: `react-dom/server` from a package file and from an npm module builds; `react-dom`, `react-dom/client` are refused. Owner item 7 is closed.
- Q14: a relative value import of `shared/` from server code still makes that file server code for the client guard. Recorded as a gap ("shared folders key"), not in this PR.
- Branch: package-imports-3 from origin/main after PR 2 (G33) merges; this plan's manifest key and AppKey go last.

## Rulings of this plan

Format: `Ruling: <what> — <why> — <cost if wrong>`.

Given rulings (final, not reopened):

- G1. The server build refuses, with `client_code_imported`, server code that imports `one`, `react-native`, `react-dom` or `ferrobase:packages` (and their submodules: `react-dom/client`, `react-native/Libraries/…`, `one/…`, `ferrobase:packages/…`), or a file in a `client.only` folder of its own package or of a peer. By Q13, `react-dom/server` and `react-dom/static` (and their own submodules) stay allowed.
- G2. The refusal follows each chain, also server → `shared/` → client-only file. The message names the importing file and the full import chain from the entry.
- G3. `import type` / `export type` (erased) is no import for this rule.
- G4. The check runs at resolve time, before the target is parsed, so `client_code_imported` comes before "Flow is not supported" and before `server_node_builtin`.
- G5. Plain `react` stays allowed in server code. `shared/` stays importable from both sides.

Rulings of this plan:

1. Ruling: the fixed client modules are judged by the package name of the specifier (`crate::sources::package_name`, sources.rs:132): `one`, `react-native`, `react-dom`. For `react-dom`, the subpath decides (Q13): `react-dom/server`, `react-dom/static` and their own forms (the first subpath part is `server`, `static`, or starts with `server.` or `static.`: the `exports` of react-dom 19 has `./server.browser`, `./server.bun`, `./server.edge`, `./server.node`, `./static.browser`, `./static.edge`, `./static.node`) are allowed; `react-dom`, `react-dom/client`, `react-dom/profiling`, `react-dom/test-utils` and each other subpath are refused. `ferrobase:packages` and each `ferrobase:packages/…` are judged by text (the existing `crate::packages_module::PACKAGES_MODULE`, packages_module.rs:31). The test is right after `let Some(importer)` (server_module.rs:869), before the `ferrobase:` externals branch (:871) and before `entry_step` (:904) and `ctx.resolve` (:908) — a name that is not installed also gives `client_code_imported`, not `unresolved_import` — cost: none.
2. Ruling: a resolved file whose npm package is one of the three names is also refused (the part after the last `node_modules` path part, `@scope/name` aware). This covers a tsconfig alias or a `package.json` `imports` entry that leads to `react-native` — the specifier text can hide the package — a second check of one path per import. By Q13, a file of `react-dom` is not refused by this check when the specifier is an allowed `react-dom/server…`/`react-dom/static…` form, or when the importer is itself a file of the `react-dom` package (see ruling 3a).
3. Ruling: each importer in the server graph is judged: a package file, a shell file, a data step, the seed, and an npm module. An npm module that imports `react-native` fails today too (Flow), so this is no new refusal for it. For `react-dom` the refusal is new; by Q13 an npm module that imports `react-dom/server` or `react-dom/static` builds — the purpose of G4 is the clear error, wherever the import is — owner item 7 is closed by Q13.
3a. Ruling (fact-check, needed by Q13): an import whose importer is a file of the npm package `react-dom` itself is not judged by rulings 1 and 2. Reason: each `react-dom/server` and `react-dom/static` build of react-dom 19.3 does `require("react-dom")` (for example `cjs/react-dom-server.browser.production.js:37`, the file that the server's `browser` condition picks), and `server.browser.js` requires `./cjs/…` files of react-dom. Without this, Q13's `react-dom/server` test is refused by its own internals. The exemption is by the importer's npm package (the canonical path, after the last `node_modules` part), so a file of another package cannot use it.
4. Ruling: a file is in a client-only folder when its **canonical** path starts with the canonical folder (`Path::starts_with`, part by part). The owner of the folder is the owner of the folder's package, not of the importer. The rule judges the real file, never the specifier text: a link from `shared/` into `client/` is refused, a link from `client/` to a file outside is judged where that file is — a link cannot hide a client file — none.
5. Ruling: where the file check runs: (a) in `entry_of` after `check_package_file` (server_module.rs:784) — an own or peer entry by npm name, `?optional` too; (b) in `resolve_id` after the cross-package refusal (:949-964) and before `own_file` (:965) — a relative, alias or npm path. There `target` is `canonicalize().ok()` (:947): a `None` target is never read as "not client code"; the read rule that follows (`check_package_file`/`check_script`/`check_read`, :969-978) refuses a file that cannot be made canonical, and the folder check must run on the same canonical path that the read rule returns, or refuse. The cross-package refusal stays first for a relative import into another package: the older, more basic error wins — none.
6. Ruling: each refusal pushes `(importer id, import as written, target, why)` to the new `Seen::client_imports`, and the hook returns an error, so Rolldown does not load the target. `build_in_span` (server_module.rs:1811) reads `client_imports` first (before `seen.refused`, :1917-1920), sorted by (importer name, import), and makes the chain after the bundle run with `import_chain(owners, &seen.edges, roots, |id| id == importer)` (fn :1399-1434; `roots` is `owners.roots()`, :1855; the same call as the `server_node_builtin` chain, :2126), then pushes the target name (a file as `Owners::name` names it, else the import as written). The importer is in the graph by an edge that resolved before it loaded, so the chain is whole (the argument of web.rs:243-249) — a chain made inside the hook would depend on the order of parallel resolves — none.
7. Ruling: the new variant `BuildError::ClientCodeImported { importer, import, why, chain }`, code `client_code_imported`, file of the diagnostic `importer` (as `ServerCodeImported`, the arm in `BuildError::diagnostics`, error.rs:1196). Message: `{importer} imports {import}: client code cannot be imported by server code ({why}); import chain: a > b > c`. `why` is one of: `react-native is a client module` (and the same for `one` and `react-dom`), `ferrobase:packages is a client module`, `packages/<p>/<dir> is a client-only folder of the package <p> (client.only)`, and (Q11) `<dir> is a client-only folder of the app (ferrobase.clientOnly)`. The chain text uses `chain_text` (error.rs:1253) — the same shape as the client direction — none.
8. Ruling: type-only imports (G3). Oxc removes `import type …` and `export type … from` in the server build, but `only_remove_type_imports` (server_module.rs:1907) keeps `import { type X } from 's'` as `import 's'` (ruling 18 of PR #125). So the `?optional` step (`optional::rewrite`, called by the server `transform`, server_module.rs:1002-1029) blanks a type-only import declaration, and an `export { type X } from 's'` whose names are all `type`, when `s` is client code: a fixed client module (ruling 1), or a relative specifier that, joined as text to the importer's directory (the `names_fields_module` method, server_module.rs:590-607), lands in a client-only folder. A new method `OptionalJudge::is_client_code(specifier) -> bool` (trait at optional.rs:60-68); the client judge (`LentOwners`, client_packages.rs:610) returns `false`, and the test judge (optional.rs:440-455) gets the method too. Today `Step::import` (optional.rs:196-245) blanks a type-only import only when `names_package` is true (:199-203), and `rewrite` (:76-135) touches an `ExportFromDeclaration` only for a `?optional` form (`no_form`, :109-111): the `export { type X } from` blank is new code. The server `transform` gives no step to an npm file (server_module.rs:1008-1011), so the blank is for package and shell files only. `wants_optional_step` (package_imports/mod.rs:186-195) is also true for a text that names a fixed client module or the last part of a client-only folder. An alias to a client file in a type-only import is not blanked and is refused (fail closed; the remedy is `import type`) — owner: none.
9. Ruling: `import { X } from 'react-native'` with `X` used only as a type is a value import by syntax, and is refused. The server build keeps unused value imports on purpose (server_module.rs:1904-1905) — TypeScript's `verbatimModuleSyntax` reads it the same way — a TinyCld file must write `import type`.
10. Ruling: the client guard (`ServerCode`, server_module.rs:160-245, `load` :196-236, which already gets the map `imports`; walk `import_graph` :313-339, called through `server_graph`) does not follow a type-only import or export (`ImportScan::visit_import_declaration`, :2094-2096, and `visit_export_from_declaration` :2102-2104, get the `is_type_only` test of optional.rs:320-331; that function is private to optional.rs today, so it becomes `pub(crate)`, and an export form needs its own test: `export_kind.is_type()` or each specifier `type`), and does not enter a client-only folder. `ImportScan` is also the scan of the output modules (server_module.rs:2116 onward): the type-only skip is harmless there (the output is JS with no type imports), but keep it a flag of the source walk, not a change of each scan. `ServerCode::load` is also called by the native build (native/mod.rs:1340), so the native guard gets the same change. Without this, a server file's allowed `import type { P } from '../client/p'` makes `client/p` server code for the web build, and the web build refuses the client's own import of it with `server_code_imported`; a refused value import would also give that second, wrong error — G3 would not hold in practice — a type-only import no longer marks a file outside `server/` as server code; the code of that file never runs on the server, and each file under `server/` stays server code by `roots`.
11. Ruling: the manifest key. `client.only` is a list of folders, relative to the package. A text may end with one `/`; the compiled form has no `/` (`client/` → `client`). Each entry: `ctx.check_path(root, "client.only[i]", text, true)` (manifest.rs:496-511: plain relative, exists, a directory, inside the package; it takes the text with no trailing `/`, so strip the one `/` first), no hidden or `node_modules` part (`has_hidden_part`, :813), not twice, not inside another entry, at most 16 entries. An entry may not be `server` or inside it, and may not hold the `server` entry, the `seed`, the `schema` file, the `migrations` folder or `server/`: the server build must never refuse its own starts. The nesting and the server-start tests run on the text (in `check_client`, :947) and also on the real directories, as `check_routes_apart_on_disk` (:936-945) does for the routes: a link inside the package (`ui` → `server`) can give one directory two names. No globs. Error code `manifest_client`, field `client.only` or `client.only[i]` — owner items 1, 2.
12. Ruling: no key gives no folder (owner item 6). The fixed modules of ruling 1 apply to each app.
13. Ruling: the server code of a package is each module of its server graph: the `server` entry, the `seed` (default `seed.ts`), and each data step `migrations/*.data.ts` (`server_entries`, server_module.rs:255-283; the generated entry, `generated_entry` :1149), and each stored step module (`StepBuild::Step`, built by the same plugin). All get the same rule. The schema bundle (`schema_bundle.rs`, its own plugin: only `@ferrobase/client/schema` and own files) and the manifest bundle are not in scope — owner item 5.
14. Ruling: key order. PR 2 (#148) is merged, so `ClientParts::only` is the **last** key of `ClientParts`, after `public_routes` (manifest.rs:163-166). The compiled text of `the_compiled_form` (tests/manifest.rs:86-107, the text at :91, which now also has `"csp":{"connectSrc":[]}`) gets `…"slots":{},"publicRoutes":null,"only":[]},"nativeModules":[]}`; the same change is in `the_client_directories_have_defaults` (:110-120, text at :117) and in the `publicRoutes` test (:133-152, text at :140: `"publicRoutes":"public-routes","only":[]}`). For `AppKey`: `ClientOnly` after `PackageRoutes`, and `ALL` (app_keys.rs:45-57) goes from `[AppKey; 11]` to `[AppKey; 12]` with `ClientOnly` last — the compiled text is stored in `_packages.manifest` (backend.rs:1449, operation/steps.rs:292), so its key order is visible — none.
15. Ruling: a Rust package. `ClientDecl` (rust.rs:191-209) gets no `only` field: the whole companion is client code (ruling of fix round 1 of Task 10b, `/Users/nas/code/ferrobase-control/ledgers/package-imports.md:104`: a companion's `server/` stays client code). The companion publishes no entry (app.rs:617-620, `PackageExports::default()`), and a relative import into it is `server_cross_package_import`, so no server file reaches it. The one `ClientParts` literal is in `client_of` (rust.rs:305, in `client_of` :282-326, called by `compile_rust` :233): it gives `only: Vec::new()` — none.
16. Ruling: the folders come from the map only (`ImportingPackage::client_only`), not from `ServerPackageInput`. The map holds each installed package, also a peer that is no input; each production server build gets it (`backend::build_server_bundle`, backend.rs:1545-1565, which passes `app.package_imports` to `build_server_bundle_with_imports`; its callers in the binary: build_command.rs:660, lib.rs:743, backend.rs:1513, operation/steps.rs:1070). The default map of `build_server_bundle_with_files` (server_module.rs:1571-1577) has no manifests, so no folders. The directory fallback (`build_directory_packages`, server_module.rs:1684) gets the map of the web build (web.rs:1499, :2078), so it has the folders when that map has them. The fixed modules apply in each case — one place for the folders — a caller that passes no map gets no folder rule (none in production).
17. Ruling: a client-only folder that cannot be made canonical at the start of a build: `NotFound` holds no file, so it is skipped; any other error is `BuildError::Io` (fail closed). The manifest load already refused a folder that does not exist.
18. Ruling: dev. A change of `manifest.ts` is already class `server web style` (dev/classify.rs:362, test rows :534 and :560), which loads the package set again, and so the map and the guard. A refused target never loads, so it is in no `server_read`; the importer is, and its fix builds again. No change to `classify.rs`.
19. Ruling: `react/jsx-runtime` and each other `react/…` submodule stay allowed (G5), and so do `react-dom/server…` and `react-dom/static…` (Q13, ruling 1). `react-native-web`, `expo-*`, `lucide-react-native` and the other view libraries are not in the fixed list: they fail as before, or build. A longer list later is a new refusal, not a break of a rule.

## Owner items (hard to reverse)

1. The key name and shape `client.only: string[]` (ruling 11). Recommendation: as proposed.
2. The value form (ruling 11): folders relative to the package; one trailing `/` allowed and removed in the compiled form; no globs; at most 16; no nesting; the starts of the server may not be inside. Recommendation: as written.
3. The app shell key. G77 says "a package or the app can name its client folders". Shell files reach server code by a tsconfig alias (`check_script`, server_module.rs:974) — TinyCld's `lib/` is shared for this reason. Recommendation: add `ferrobase.clientOnly: string[]` (relative to the app; same value rules; not `packages`, `node_modules`, `.`, `public`, or inside `packages/`), as `AppKey::ClientOnly`, in this PR (Task 4). **Closed by Q11: in this PR; Task 4 is not gated.**
4. The error code `client_code_imported` and its message shape (ruling 7). Recommendation: as given.
5. The scope of "server code": the seed and the data steps get the same rule; the schema and manifest bundles do not (ruling 13). Recommendation: as written.
6. The default when `client.only` is absent: no folders (ruling 12). Alternative: `['client']` when that folder exists, as `routes` and `help` have defaults (manifest.rs:285-286). Recommendation: no default. `client/` is a convention of TinyCld, not of Ferrobase; a default would refuse existing server imports with no line in the manifest.
7. **Closed by Q13.** An npm module in the server graph is judged too (ruling 3). `react-dom/server` and `react-dom/static` (and their own forms) stay allowed, from a package file and from an npm module; the rest of `react-dom` is refused (rulings 1, 2, 3a).

## Global Constraints

- TDD: red on an assertion first (each step shows the assertion that fails), then green. Each task names one mutation that a test must catch; the implementer makes it, sees the red, and reverts it with Edit.
- No sleeps or time bounds except `HANG_GUARD`. No fixed ports (`--port 0`). No real network. Tempdirs 0700 (`ferrobase_testlog::private_tempdir()` in tests).
- No `unwrap`/`expect`/`unreachable` on production paths. Never build SQL text from a variable. No new process-wide state (the new list is a field of `Seen`). Spawn tasks only through `ferrobase_spawn` helpers. `unsafe` stays forbidden.
- Tests that list keys, codes or files compare sets.
- Edit only with Edit/Write. Stage named paths only. Each commit compiles. Never `git stash`. No mention of Claude or AI in commits or the PR.
- Every command in the foreground. Local runs: the task's own new or changed tests, `cargo fmt --all --check`, one `cargo clippy -p <changed crates> --all-targets -- -D warnings`. CI runs the rest.
- `$ENV` below means, typed out in the same command: `CARGO_HOME=$HOME/code/vendor/cargo CARGO_INCREMENTAL=0 CARGO_PROFILE_DEV_DEBUG=line-tables-only CARGO_PROFILE_TEST_DEBUG=line-tables-only RUSTC_WRAPPER=sccache SCCACHE_DIR=/Volumes/builds/cargo/sccache SCCACHE_CACHE_SIZE=300G CARGO_TARGET_DIR=/Volumes/builds/cargo/ferrobase-package-imports/target CARGO_BUILD_JOBS=6`.
- One test binary per crate (`tests/main.rs`). Run: `cargo test -p <crate> --test integration -- <module>::<test>`. A new test module is a new `mod` line in `tests/main.rs`.
- Client: `source ~/.nvm/nvm.sh && nvm use 26 && cd /Users/nas/code/ferrobase-package-imports-3/client && pnpm exec tsc --noEmit -p .`.
- No file under `example/app` or `example/lib` changes, so no React Compiler records change. No task touches a file of `STEP_FILES` (crates/ferrobase-build/tests/react_compiler_cache.rs:406: `src/react_compiler.rs`, `src/react_compiler/cache.rs`, `src/native/worklet_sites.rs`) or of `crates/ferrobase-react-compiler` (`WRAPPER_VERSION`, tests/wrapper_version.rs), so `STEP_VERSION` stays 28 and `WRAPPER_VERSION` 16. If an implementer must touch one of these files (for example a `ClientPackage` literal in react_compiler.rs tests), raise `STEP_VERSION` to 29 in `src/react_compiler/cache.rs:81` and record the new hash in `STEP_RECORDED` in the same commit.
- `cargo doc -D warnings` runs in rust-lint (PR #146): a doc comment of a public item names a private item (`Seen`, `Owners`, `import_chain`, `client_module`, `npm_package_of_file`, `ServerJudge`, `is_type_only`) in plain backticks, never as an intra-doc link `[`…`]`.

## Security checklist (every implementer brief carries it; every review checks it)

- **Scope and authority.** The rule judges the canonical target and the owner of the folder, never the specifier text (ruling 4). A package names folders only inside its own directory (`check_path` refuses a path that leaves it). A peer's `exports` cannot publish a file of its client-only folder to server code: `entry_of` judges the resolved file (ruling 5a). No package can name a folder of another package or of the app. The app key (Q11) cannot name `packages/` or a part of it. A link inside a package cannot make a client-only folder hold a server start: the checks of ruling 11 run on the real directories too. The `react-dom` exemption of ruling 3a is by the canonical path of the importer, so only a file of the real `react-dom` package gets it; an allowed `react-dom/server…` form is judged by the subpath of the specifier and, for ruling 2, by the specifier that led to the file, never by a file name alone.
- **Fail-closed defaults.** A fixed client module that is not installed is still refused (ruling 1). A folder that cannot be read is `io_error` (ruling 17). A type-only import that the step cannot prove type-only (an alias) stays and is refused (ruling 8). A manifest entry that would hold a server start is refused at load (ruling 11). A resolved target that cannot be made canonical (`target == None`, server_module.rs:947) is never treated as "not client code" (ruling 5b). A `react-dom` subpath that is not in the allowed forms is refused (the allowed list is closed, the refused list is open).
- **Threads and races.** Resolve hooks run in parallel: `Seen` is one `Mutex` (`ServerModulePlugin::seen`, server_module.rs:610-612, poison: `into_inner`). The chain is made after the bundle run, from the whole graph (ruling 6), and the list is sorted, so two runs give one error. The folders are canonical once per build: in `Owners::new` for the server build, and in `ServerCode::load` for the guard of a web or native build. Each build judges with its own set only; a link that changes during a build can make the two builds of one dev pass disagree, but each build stays fail-closed (ruling 4 judges the canonical target, and the read rule canonicalizes again). Dev replaces the map only between builds.
- **Scope of the map.** `ImportingPackage::client_only` holds relative texts from the compiled manifest; `Owners::new` joins each to the canonical package dir and canonicalizes it, then checks that it is still inside that dir (`starts_with`); a folder that leaves it fails the build (`server_bundle_failed`, as the other refusals of `Owners::new`), never a silent drop, so a link changed after the manifest load cannot point a folder of one package at another package or at the app.
- **Limits.** At most 16 folders per manifest (and per app), each at most 255 bytes (`MAX_PATH_BYTES`, manifest.rs:383). One check is a prefix test over at most (owners × 16) folders. `Seen::client_imports` has at most one row per resolved import of the graph (the importer's own refusal stops its load, so a refused target adds no more rows). The chain walk is the existing BFS over `Seen::edges`; the message is one chain, as `server_node_builtin`. No new time bound.
- **Durability across restarts.** The compiled manifest gains `only` (stored in `_packages.manifest`, backend.rs:1449, operation/steps.rs:292). An old row reads with `only: []` (`#[serde(default)]`); a test reads one. `ClientParts` has `deny_unknown_fields` (manifest.rs:143): a row written by this binary does not read in an older binary (a rollback). This is the same as `publicRoutes` (#148) and `csp` (#141); say it in the PR text. Nothing else is stored. Dev keeps no client-only state across a restart: the map is built again at each start.
- **Descriptors and temp files.** No new file, descriptor or temp directory in production code. `canonicalize` opens no descriptor that stays open. Tests use `ferrobase_testlog::private_tempdir()`.

## Review Focus

1. The order (G4): an app whose server file imports `react-native` (a fixture with a Flow file) and `node:async_hooks` gives `client_code_imported`, not the Flow error and not `server_node_builtin` (Task 2).
2. The chain through `shared/` and through a peer entry, and its determinism with two paths of one length (Tasks 2, 3).
3. Type-only forms: `import type`, `import { type X }`, `export type { X } from`, `export { type X } from` — no refusal; `import { X }` with `X` used as a type — refusal (Tasks 2, 3).
4. A link from `shared/x.ts` to `client/x.ts` — refusal; a link from `client/` out — judged where it leads (Task 3).
5. The web guard: a server file's `import type` from `../client/p` does not make `client/p` server code (Task 3).

## File Map

- `crates/ferrobase-packages/src/manifest.rs`: `ClientParts` :141-167 (`deny_unknown_fields`; new last field `only: Vec<String>`, `#[serde(default)]`, after `public_routes` :163-166); `compile_js` :324, the client paths :341-344 (the `client.only` paths beside `client.publicRoutes` :343 and `check_routes_apart_on_disk` :344); `Ctx::check_path` :496-511; `MAX_PATH_BYTES` :383; `has_hidden_part` :813; `check_routes_apart_on_disk` :936-945 (the model of the real-directory test); `check_client` :947-995 (count, twice, nesting, server starts; the hidden-part loop :952-957 gets the entries).
- `crates/ferrobase-packages/src/rust.rs`: `client_of` :282-326, its `ClientParts` literal :305 (gives `only: Vec::new()`); `compile_rust` :233; `ClientDecl` :191-209 unchanged (ruling 15).
- `crates/ferrobase-packages/tests/manifest.rs`: `the_compiled_form` :86-107 (text :91), `the_client_directories_have_defaults` :110-120 (text :117), the `publicRoutes` test :133-152 (text :140).
- `client/src/manifest.ts`: the `client` type :38-53 (`only?: string[]`, last, after `slots`).
- `crates/ferrobase-build/src/package_imports/mod.rs`: `ImportingPackage` :24-43 (new `client_only: Vec<String>`), `PackageImports` :49-53 and `PackageImports::new` :103 (Task 4: `shell_client_only`), `wants_optional_step` :186-195; each `ImportingPackage` literal (`grep -rn 'ImportingPackage {' crates`: app.rs:646, server_module.rs:2352, mod.rs:493, tests/server_packages.rs:485, tests/client_imports.rs:315 and :2414, tests/resolve.rs:566, tests/dev_engine.rs:1044).
- `crates/ferrobase-build/src/package_imports/optional.rs`: `OptionalJudge` :60-68, `rewrite` :76-135 (the `ExportFromDeclaration` arm :109-111), `Step::import` :196-245, `is_type_only` :320-331 (private; becomes `pub(crate)` for `ImportScan`), the test judge :440-455.
- `crates/ferrobase-build/src/packages_module.rs`: `PACKAGES_MODULE` :31 (reuse; do not declare a second constant).
- `crates/ferrobase-build/src/server_module.rs`: `ServerCode` :160-245, `ServerCode::load` :196-236, `server_entries` :255-283, `import_graph` :313-339, `Owner` :364-369, `Owners::new` :388-414, `Seen` :538-560, `names_fields_module` :590-607, `seen()` :610-612, `entry_of` :756-796 (`check_package_file` :784), `ServerJudge` :819-834, `resolve_id` :858-981, `transform` :1002-1029, `import_chain` :1399-1434, `build_directory_packages` :1684, `build_in_span` :1811 (`roots` :1855), the refusal order :1917-1920, `ImportScan` :2044-2114, the unit tests of `ServerCode::load` :2336-2400.
- `crates/ferrobase-build/src/error.rs`: `ServerCodeImported` :490-501 (model), `code()` :1011 (the `ServerCodeImported` arm :1054), `diagnostics()` :1114 (the `ServerCodeImported` arm :1196), `chain_text` :1253, the list of all variants (`one_of_each`) :1324-1453, the kinds :1454-1554.
- `crates/ferrobase-build/src/client_packages.rs`: the one client `OptionalJudge` impl, `LentOwners` :610, returns `false` for `is_client_code` (web.rs and native/mod.rs have no impl).
- `crates/ferrobase/src/app.rs`: `package_imports_of` :611-665, the literal :646-655 (`client_only: manifest.client.only.clone()`; for the Rust arm :617-620 the compiled manifest already gives `[]`); `shell_optional_of` :505 (Task 4 model).
- `crates/ferrobase-config/src/app_keys.rs`: module doc :1-7 (the key list), `AppKey` :13-37, `ALL` :45-57 (`[AppKey; 11]` → 12), `name` :61-75 (Task 4).
- Tests: new `crates/ferrobase-build/tests/server_client_code.rs` (helpers modeled on tests/server_packages.rs:21-80 and `map_package` :482); `crates/ferrobase-build/tests/build.rs` (the guard, next to :187); `crates/ferrobase/tests/build_command.rs` (codes test :413-440, JSON test :377); `crates/ferrobase/tests/dev_backend.rs` (next to `a_server_file_that_throws_then_its_fix` :201). Task 4 also: `crates/ferrobase/tests/serve_settings.rs:110` and `crates/ferrobase-auth/tests/settings.rs:647` read `AppKey::ALL` (the auth test loads each key with the value `{}`: check that `clientOnly: {}` still loads there).
- Docs: `README.md` :2812-2816 (manifest `client` keys), :817-830 (the server error table, which the codes test reads), :832 (the `build-native` codes list; the server codes have no build list), :1002 (the top keys of `"ferrobase"`, Task 4); spec `docs/specs/2026-12-14-packages-4-design.md` 5.2 (:110) and 14.4 (:550).

## Names

```rust
// ferrobase-packages
pub struct ClientParts { /* … */ #[serde(default)] pub only: Vec<String> }  // last key (ruling 14)

// ferrobase-build
pub struct ImportingPackage { /* … */ pub client_only: Vec<String> }       // relative to dir, no trailing /
BuildError::ClientCodeImported { importer: String, import: String, why: String, chain: Vec<String> } // "client_code_imported"
const CLIENT_MODULES: [&str; 3] = ["one", "react-native", "react-dom"];
const REACT_DOM_SERVER_PARTS: [&str; 2] = ["server", "static"]; // Q13: allowed first subpath parts of react-dom (also `server.*`, `static.*`)
// `ferrobase:packages`: reuse crate::packages_module::PACKAGES_MODULE (packages_module.rs:31)
fn client_module(specifier: &str) -> Option<&str>          // the fixed module, or None (None for an allowed react-dom form)
fn npm_package_of_file(path: &Path) -> Option<&str>         // after the last node_modules part
struct Owner { /* … */ client_only: Vec<PathBuf> }          // canonical
impl Owners { fn client_folder_of(&self, canonical: &Path) -> Option<(usize, &Path)> }
struct Seen { /* … */ client_imports: Vec<ClientImport> }   // (importer id, import, target, why)
trait OptionalJudge { /* … */ fn is_client_code(&self, specifier: &str) -> bool; }
```

## Tasks

### Task 1: The manifest key `client.only` and the map field

**Files:** `manifest.rs`, `rust.rs` (`client_of` :305), `tests/manifest.rs`, `tests/rust_decl.rs`, `client/src/manifest.ts`, `package_imports/mod.rs` (`ImportingPackage::client_only`) and each literal of the File Map, `app.rs` (:646-655).

- [ ] **Step 1: Failing tests.**
  - tests/manifest.rs `client_only_names_folders`: `client.only: ["client/", "ui"]` with both folders → `client.only == ["client", "ui"]`; no key → `[]`; the compiled text of `the_compiled_form` (:91) has `…"slots":{},"publicRoutes":null,"only":[]},"nativeModules":[]}` (ruling 14), and the texts of :117 and :140 get `"only":[]` after `publicRoutes`; an old stored text with no `only` reads with `[]` (the old text at :94 already has no `only`).
  - `client_only_refusals` (a table, each `manifest_client` or `manifest_path` with its field): `"../x"`, `"x"` (no folder), `"schema.ts"` (a file), `".hidden"`, `"node_modules/x"`, `"client"` twice, `"client"` and `"client/a"` (nesting), `"server"`, `"server/ui"`, `"."`, a folder that holds `seed.ts`, a folder that holds the `schema` file, `"migrations"`, 17 entries, `"client//"`, a link `ui` → `server` (the real-directory test of ruling 11), and a link `a` → `client` with `["client", "a"]` (one directory twice).
  - rust_decl.rs: `compile_rust` of `CLIENT` gives `client.only == []`.
  - app.rs unit (beside the map tests): a package with `client.only: ["client"]` → its `ImportingPackage::client_only == ["client"]`; a Rust package → `[]`.
- [ ] **Step 2: Add the names with wrong bodies** (`only` parsed but not checked; `client_only` always empty). Run `$ENV cargo test -p ferrobase-packages --test integration -- manifest:: rust_decl::` and `$ENV cargo test -p ferrobase --lib app::`. Expected: FAIL (`left: ["client/", "ui"] right: ["client", "ui"]`; the refusal table: `expected Err(manifest_client), got Ok`; `left: [] right: ["client"]`).
- [ ] **Step 3: Implement** ruling 11 in `compile_js` and `check_client`; `only: Vec::new()` in `compile_rust`; the map field; `only?: string[]` (last) in `manifest.ts` with a one-line comment.
- [ ] **Step 4: Run** the tests of Step 2, `pnpm exec tsc --noEmit -p .` in `client`, fmt and clippy (`-p ferrobase-packages -p ferrobase-build -p ferrobase`). Expected: PASS.
- [ ] **Mutation check:** remove the "holds the `seed`" test in `check_client`. Expected: the row "a folder that holds `seed.ts`" goes red. Revert.
- [ ] **Step 5: Commit** (named paths) `feat(packages): the manifest key client.only`.

### Task 2: The fixed client modules in the server build, with the chain

**Files:** `error.rs` (the variant and its four places: `code()`, `diagnostics()`, `one_of_each`, the kinds), `server_module.rs` (`Seen::client_imports`, `client_module`, `npm_package_of_file`, the `react-dom` importer exemption of ruling 3a, `resolve_id`, `build_in_span`, `ServerJudge::is_client_code`), `optional.rs` (`is_client_code`, the type-only blank of ruling 8 for fixed modules, `export { type X } from`), `mod.rs` (`wants_optional_step`), the client `OptionalJudge` impl (`LentOwners`, client_packages.rs:610), new `tests/server_client_code.rs`, `tests/main.rs`, `crates/ferrobase/tests/build_command.rs`.

- [ ] **Step 1: Failing tests** (tests/server_client_code.rs, each with `build_server_bundle_with_files`):
  - `each_client_module_is_refused_with_its_chain`: a table of specifiers `react-native`, `react-native/Libraries/Utilities/Platform`, `react-dom`, `react-dom/client`, `react-dom/profiling`, `one`, `one/router`, `ferrobase:packages`, `ferrobase:packages/file/x`, each in `packages/notes/server/lib/view.ts`, which `server/index.ts` imports. Each: `BuildError::ClientCodeImported { importer: "packages/notes/server/lib/view.ts", import: <s>, chain: ["packages/notes/server/index.ts", "packages/notes/server/lib/view.ts", <s>], .. }`, code `client_code_imported`.
  - `the_refusal_comes_before_the_accidental_errors`: `node_modules/react-native/index.js` with Flow syntax (`// @flow` and `type T = {| a: number |}`), and a second import of `node:async_hooks`, in one file. Expected: `client_code_imported`, not `server_bundle`/Flow and not `server_node_builtin`. A name that is not installed (`one` with no `node_modules/one`) gives `client_code_imported`, not `unresolved_import`.
  - `an_alias_to_a_client_module_is_refused`: tsconfig `paths` `{"rn": ["./node_modules/react-native/index.js"]}`; `import 'rn'` → `client_code_imported` (ruling 2).
  - `an_npm_module_that_imports_react_dom_is_refused`: `node_modules/mailer/index.js` imports `react-dom/client`; the chain ends `node_modules/mailer/index.js > react-dom/client` (ruling 3). The same with `react-dom`.
  - `react_dom_server_and_static_build` (Q13): a fixture `node_modules/react-dom` with the shape of react-dom 19 (`package.json` `exports` for `.`, `./server`, `./static`, `./client` with a `browser` condition; `server.browser.js` and `static.browser.js` that `require('./cjs/…')`, and a `cjs/` file that does `require("react-dom")` as the real one does). Rows: a package file imports `react-dom/server`; a package file imports `react-dom/static`; a package file imports `react-dom/server.browser`; `node_modules/mailer/index.js` imports `react-dom/server` → each builds (ruling 3a). A package file that imports `react-dom` or `react-dom/client` → `client_code_imported`. A tsconfig alias `{"rd": ["./node_modules/react-dom/index.js"]}` and `import 'rd'` → refused (ruling 2).
  - `type_only_imports_are_no_imports`: `import type { V } from 'react-native'`, `import { type V } from 'react-native'`, `export type { V } from 'react-native'`, `export { type V } from 'react-native'` → the build passes, and no output module names `react-native`. `import { View } from 'react-native'` with `View` used only in a type → `client_code_imported` (ruling 9).
  - `plain_react_stays_allowed`: `import { useState } from 'react'` and `react/jsx-runtime` from a `.tsx` server file → builds (G5).
  - `two_paths_give_one_chain`: two files of one depth reach the importer; the chain is the one of the first name in byte order, the same in 5 builds.
  - build_command.rs: the code `client_code_imported` in the README test (the `codes` list, :418-430); a JSON row (beside :377): `result["error"]["code"] == "client_code_imported"` and the message has the chain.
- [ ] **Step 2: Add the names with wrong bodies** (the variant exists; `client_module` returns `None`). Run `$ENV cargo test -p ferrobase-build --test integration -- server_client_code::`. Expected: FAIL (`expected ClientCodeImported, got Ok(..)` for `react-dom`; `got ServerBundle([.. Flow ..])` for `react-native`; `got ServerExternalImport` for `ferrobase:packages`).
- [ ] **Step 3: Implement** rulings 1-3, 3a, 6-9, 19. `resolve_id`: the specifier test right after `let Some(importer)` (:869) — before the `ferrobase:` branch (:871), the built-in branch (:889) and `entry_step` (:904); the file test of ruling 2 after `ctx.resolve` (:908). `build_in_span`: `client_imports` before `seen.refused` (:1917).
- [ ] **Step 4: Run** the tests of Step 2, `$ENV cargo test -p ferrobase-build --test integration -- server_packages:: server_module:: seed_entry:: step_modules::`, `$ENV cargo test -p ferrobase-build --lib package_imports::`, `$ENV cargo test -p ferrobase --test integration -- build_command::`, fmt, clippy. Expected: PASS.
- [ ] **Mutation check:** move the `client_imports` read after `seen.refused` and after the bundle error. Expected: `the_refusal_comes_before_the_accidental_errors` goes red. Revert. Second: remove the `export { type X } from` blank. Expected: its row goes red. Revert. Third: remove the `react-dom` importer exemption of ruling 3a. Expected: the `react-dom/server` rows of `react_dom_server_and_static_build` go red. Revert.
- [ ] **Step 5: Commit** `feat(build): the server build refuses the client modules (client_code_imported)`.

### Task 3: The client-only folders, the peer entries and the web guard

**Files:** `server_module.rs` (`Owner::client_only`, `Owners::new`, `client_folder_of`, `entry_of`, `resolve_id`, `ServerCode::load`, `import_graph`, `ImportScan`, `ServerJudge::is_client_code` for relative paths), `optional.rs` (the relative blank), `tests/server_client_code.rs`, `tests/build.rs`, `crates/ferrobase/tests/dev_backend.rs`.

- [ ] **Step 1: Failing tests** (with `build_server_bundle_with_imports` and a map whose `notes` has `client_only: ["client"]`):
  - `a_client_only_file_is_refused_by_each_path`: a table of importers and imports, each → `ClientCodeImported` with the `why` of the package and the full chain: `server/index.ts` → `../client/a` (relative); → `@t/notes/client/a` (own npm name, ruling 7 of PR #125); `server/index.ts` → `../shared/b` → `../client/a` (chain `packages/notes/server/index.ts > packages/notes/shared/b.ts > packages/notes/client/a.tsx`, G2); `seed.ts` → `./client/a`; `migrations/0002_x.data.ts` → `../client/a`; `await import('../client/a')`; `export * from '../client/a'` in `shared/b.ts`; a stored step module (`StepBuild::Step`) of that data step.
  - `a_peer_entry_in_a_client_only_folder_is_refused`: `crm` publishes `"./client/*": "./client/*"` and has `client_only: ["client"]`; `notes/server/index.ts` imports `@t/crm/client/picker` → `why` names `packages/crm/client` and the package `crm`; the same with `?optional` (installed). A file of `crm/shared` by entry → builds.
  - `a_link_is_judged_where_it_leads`: `shared/x.ts` a link to `client/x.ts` → refused; a link `client/y.ts` to `shared/y.ts` → builds (ruling 4).
  - `a_type_only_import_of_a_client_file_is_no_import`: `import { type P } from '../client/p'` → builds; the output names no `client/p`.
  - tests/build.rs `a_type_only_import_from_server_code_is_no_server_code`: `packages/notes/server/index.ts` has `import type { P } from '../client/p'`; the web build of a route that imports `../packages/notes/client/p` passes (ruling 10). A value import there still makes it server code when no `client.only` names the folder (the old test :187 stays green).
  - dev_backend.rs `a_client_only_import_fails_the_backend_then_its_fix`: replace `server/index.ts` to import `../client/x`, with `client.only: ['client']` in the manifest → the backend state is failed with `client_code_imported` and the chain; remove the import → the backend runs (ruling 18).
- [ ] **Step 2: Add the names with wrong bodies** (`client_folder_of` returns `None`). Run `$ENV cargo test -p ferrobase-build --test integration -- server_client_code:: build::a_type_only`. Expected: FAIL (`expected ClientCodeImported, got Ok(..)`; the web build: `Err(ServerCodeImported { importer: "app/index.tsx", .. })`).
- [ ] **Step 3: Implement** rulings 4, 5, 8 (relative), 10, 13, 16, 17.
- [ ] **Step 4: Run** the tests of Step 2, `$ENV cargo test -p ferrobase-build --test integration -- server_packages:: build:: client_imports::`, `$ENV cargo test -p ferrobase --test integration -- dev_backend::a_client_only`, fmt, clippy. Expected: PASS.
- [ ] **Mutation check:** in `entry_of`, skip the folder check when the target package is not the importer's package. Expected: `a_peer_entry_in_a_client_only_folder_is_refused` goes red. Revert. Second: judge the specifier text in place of the canonical target. Expected: the link row goes red. Revert.
- [ ] **Step 5: Commit** `feat(build): client.only folders in the server build and the guard`.

### Task 4 (Q11: in this PR, not gated): The app key `ferrobase.clientOnly`

**Files:** `app_keys.rs` (`AppKey::ClientOnly` after `PackageRoutes`; `ALL` `[AppKey; 11]` → `[AppKey; 12]`, `ClientOnly` last; `name` → `"clientOnly"`; the module doc :1-7 names the new key), `app.rs` (read it beside `shell_optional_of` :505, which reads `AppKey::OptionalPackages` at :514; error `app_client_only`, see the fact-check), `PackageImports` (a new `shell_client_only` field, set by `PackageImports::new`), `Owners` (the app folders, canonical), `server_module.rs` (the file test also for a shell file), docs of the app keys.

- [ ] **Step 1: Failing tests:** app_keys.rs `ALL` holds `clientOnly`; app.rs: `["app", "components/"]` → `["app", "components"]`; refusals `"packages"`, `"packages/x"`, `"node_modules"`, `"."`, `"public"`, `"../x"`, 17 entries → `app_client_only`; server_client_code.rs `a_shell_client_folder_is_refused`: tsconfig `paths` `{"~/*": ["./*"]}`, `packages/notes/server/index.ts` imports `~/components/x` with `clientOnly: ["components"]` → `why` `components is a client-only folder of the app (ferrobase.clientOnly)`; `~/lib/y` → builds.
- [ ] **Step 2: Wrong bodies** (the key read, the list empty). Expected: FAIL on the rows.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** `$ENV cargo test -p ferrobase-config --lib`, `$ENV cargo test -p ferrobase --lib app::`, `$ENV cargo test -p ferrobase-build --test integration -- server_client_code::`, `$ENV cargo test -p ferrobase --test integration -- serve_settings::`, `$ENV cargo test -p ferrobase-auth --test integration -- settings::` (both read `AppKey::ALL`), fmt, clippy. Expected: PASS.
- [ ] **Mutation check:** accept `"packages"`. Expected: its row goes red. Revert.
- [ ] **Step 5: Commit** `feat(config): the app key clientOnly`.

### Task 5: Docs and final review

**Files:** `README.md` (:2812-2816 `client.only`; the server table :817-830 a row for `client_code_imported` with cause and remedy: "Move the code to `shared/`, or import it as a type (`import type`)"; say there that `react-dom/server` and `react-dom/static` stay allowed; the top keys of `"ferrobase"` :1002 and a row for `app_client_only` with Task 4), spec 5.2 and 14.4 (the border in both directions, rulings 1, 4, 8, 10), `docs/v1` text that G77 changes, if any.

- [ ] **Step 1:** `the_codes_of_the_server_module_are_in_the_readme` (build_command.rs:416) is green with the new row.
- [ ] **Step 2:** Final review of the whole branch against the Security checklist and the Review Focus. Run the tests of Tasks 1-4 again, fmt, clippy.
- [ ] **Step 3: Commit** `docs: client_code_imported and client.only`.

## Import forms that change (to relay to TinyCld)

Server code here is each module of the server graph: `server/…`, `seed.ts`, `migrations/*.data.ts`, each `shared/` file that they reach, and each npm module that they bundle.

Become `client_code_imported` (with the chain):

1. A value import, a re-export, a dynamic `import()` or a `require()` of `react-native`, `react-native/…`, `react-dom`, `react-dom/client` (and each other `react-dom/…` that is not a `server` or `static` form), `one`, `one/…`, `ferrobase:packages` or `ferrobase:packages/…`. Before: "Flow is not supported", `server_node_builtin` (`node:async_hooks` of One), `server_external_import` (`ferrobase:packages`), `unresolved_import`, or a build with exit 0 (`react-dom`).
2. `import { ViewProps } from 'react-native'` where `ViewProps` is only a type. Write `import type { ViewProps }` or `import { type ViewProps }`.
3. Any import of a file in a `client.only` folder: relative, by a tsconfig alias, by the own npm name (`@tinycld/core/client/…`), through a `shared/` file, or by `export * from`.
4. An import of a peer entry by npm name whose file is in the peer's `client.only` folder, also when its `exports` publish it, and also with `?optional`.
5. (Q11) An import of a shell file in a `ferrobase.clientOnly` folder (for example `~/app/…`).

Do not change:

- Plain `react`, `react/jsx-runtime` and the other `react/…` modules.
- `react-dom/server` and `react-dom/static` (and `react-dom/server.browser`, `react-dom/static.edge` and the other forms of the two), for example to render the HTML of a mail (Q13).
- `import type`, `export type`, and the forms whose names are all `type`.
- `shared/`, from both sides.
- Other view libraries (`react-native-web`, `lucide-react-native`, `expo-*`): not in the list. They fail as before or build. Keep these rules in `scripts/core-layout.mjs`.

TinyCld work after the pin raise: `client: { slotTypes: sidebarSlots, only: ['client/'] }` in `packages/core/manifest.ts`; import a client file in `server/index.ts` for a moment and see `client_code_imported` with the chain.

## Facts that contradict or narrow the given rulings

- F1. **Resolved by Q13.** `react-dom/server` is a real server use (it renders HTML, for example of a mail). Q13 allows `react-dom/server` and `react-dom/static`. Their files `require("react-dom")` (react-dom 19.3), so ruling 3a is needed for Q13 to hold.
- F2. Part (1) of G77 is merged already: `server_code_imported` has the whole chain (error.rs:490-501, web.rs:356-376, native/mod.rs:459). GAPS line 171 (the open part of G77) still says it names only the last importer.
- F3. Today the client guard marks each file that server code reaches by a relative import as server code (`import_graph`, server_module.rs:313-340; test build.rs:187), also by `import type` (`ImportScan` :2094). So a `shared/` file that server code imports by a relative path is refused to the client today (`server_code_imported`). TinyCld reaches `shared/` by the npm name (`@tinycld/core/shared/…`), which the walk does not follow, so it does not see this. Ruling 10 removes the `import type` and `client.only` parts. The relative value import of `shared/` from server code stays server code for the guard: "`shared/` stays importable from both sides" holds only when server code imports `shared/` by the npm name. Owner: keep as is, or a later key for shared folders. **Ruled by Q14:** kept as is in this PR; recorded as a gap ("shared folders key").

## Fact-check 2026-12-23 (against 8e7d1781c)

Corrections made in place (one line each):

- Base `09f3e8a6d` → `8e7d1781c`; PR 2 (#148) is merged, so ruling 14, Task 1, Task 4 and the self-review no longer branch on the merge order.
- GAPS G77 lines 108/131 → 118/171.
- error.rs: `ServerCodeImported` :470-481 → :490-501; `code()` :1033 → fn :1011, arm :1054; `files()` does not exist → the arm in `diagnostics()` (:1114) at :1196; `chain_text` :1228 → :1253; all variants :1312-1380 → `one_of_each` :1324-1453; kinds :1438-1470 → :1454-1554.
- web.rs: `import_chain` :247 → :251; the argument :243-246 → :243-249.
- server_module.rs: `let Some(importer)` :868 → :869; `only_remove_type_imports` :1903 → :1907; the keep-unused comment :1900-1902 → :1904-1905; `ServerCode` :160-247 → :160-245; `load` :196-240 → :196-236; `import_graph` :313-340 → :313-339; `server_entries` :255-288 → :255-283; `Owner` :364-370 → :364-369; `entry_of` :756-797 → :756-796; `ImportScan` :2044-2116 → :2044-2114; cross-package refusal :957-964 → :949-964. Others (871, 889, 904, 908, 965, 974, 1002-1029, 1399-1434, 1811, 1917) are correct.
- `import_chain` call: `&roots` → `roots` from `owners.roots()` (:1855); the `server_node_builtin` chain call is at :2126.
- `build_directory_packages` is in server_module.rs:1684, not backend.rs, and it gets the web build's map (web.rs:1499, :2078), not "no manifests".
- backend.rs: `_packages.manifest` :1427 → :1449; `build_server_bundle` :1523-1543 → :1545-1565; callers lib.rs:740 → :743, backend.rs:1491 → :1513, operation/steps.rs:1043 → :1070 (build_command.rs:660 and steps.rs:292 correct).
- dev/classify.rs: :360 → :362; test row :531 → :534 (and :560).
- The client `OptionalJudge` impl is `LentOwners` in client_packages.rs:610; web.rs and native/mod.rs have none.
- `ferrobase:packages` already has `PACKAGES_MODULE` (packages_module.rs:31): reuse it, no new constant.
- `is_type_only` (optional.rs:320) is private: it becomes `pub(crate)` for `ImportScan`; it tests import declarations only, so the export form needs its own test.
- `rewrite` handles `ExportFromDeclaration` only for `?optional` (:109-111): the `export { type X } from` blank is new code. The server `transform` gives npm files no step (:1008-1011).
- `ImportScan` also scans the output modules (:2116 onward); `ServerCode::load` is also called by native/mod.rs:1340.
- manifest.rs: `ClientParts` :101-122 → :141-167 (has `deny_unknown_fields`); `compile_js` :268 → :324; client paths :284-286 → :341-344; `check_path` :420-433 → :496-511; `has_hidden_part` :731 → :813; `check_client` :842-881 → :947-995; new model `check_routes_apart_on_disk` :936-945.
- tests/manifest.rs: `the_compiled_form` :86-92 → :86-107 (text :91, now with `csp`); defaults test :103-112 → :110-120; the `publicRoutes` test :133-152 (text :140) also needs `"only":[]`.
- rust.rs: `ClientDecl` :192-207 → :191-209; the `ClientParts` literal is in `client_of` (:305), not in `compile_rust` (:233).
- app.rs: `package_imports_of` :572-624 → :611-665; literal :608-617 → :646-655; Rust arm :573-576 → :617-620.
- ImportingPackage literals: app.rs:608 → :646; client_imports.rs :314/:2413 → :315/:2414; dev_engine.rs:1043 → :1044; `ImportingPackage` :25-44 → :24-43.
- client/src/manifest.ts: the `client` type :32-46 → :38-53.
- app_keys.rs: `AppKey` :12-33 → :13-37; `ALL` :41-52 → :45-57 (`[AppKey; 11]`); `name` :56-68 → :61-75; the module doc :1-7 lists the keys too. `AppKey::ALL` is also read by serve_settings.rs:110 and ferrobase-auth tests/settings.rs:647.
- build_command.rs: codes test :414-428 → :413-440 (list :418-430); JSON test :376 → :377.
- README: client keys :2601-2602 → :2812-2816; the server error table :767 → :817-830; there is no server "build codes list" (the list at :832 is `build-native`); the top keys of `"ferrobase"` are at :1002.
- Client command path `ferrobase-package-imports-2/client` → `ferrobase-package-imports-3/client`.
- No task touches a `STEP_FILES` file or `crates/ferrobase-react-compiler`: `STEP_VERSION` stays 28 (next 29 only if one is touched). Added the `cargo doc -D warnings` rule (#146).
- Q13 made consistent: Goal, G1, rulings 1-3, 19, owner item 7 (closed), Task 2 tests, "Import forms that change", F1.
- Q11 made consistent: owner item 3 closed, Task 4 not gated. Q14 noted in F3.

Conflicts between a ruling and the code (rulings not changed):

- C1 (Q13 vs react-dom 19.3): each `react-dom/server*` and `react-dom/static*` file does `require("react-dom")` (e.g. `cjs/react-dom-server.browser.production.js:37`), and its files are files of the npm package `react-dom`. Rulings 1-3 as written refuse them, so Q13's test "`react-dom/server` builds" fails. Recommendation: ruling 3a (added): an importer that is a file of the real `react-dom` package is not judged; ruling 2 lets a `react-dom` file through only by an allowed specifier form.
- C2 (Q13 scope): "their own submodules" is not exact. react-dom's `exports` has `./server.browser`, `./server.node`, `./server.edge`, `./server.bun`, `./static.browser`, `./static.edge`, `./static.node` (siblings, not submodules). Recommendation: allow a first subpath part `server`, `static`, `server.*`, `static.*`; refuse each other subpath (`client`, `profiling`, `test-utils`). Written so in ruling 1.

Open decision (not in Q10-Q15):

- D1. The error code of a bad `ferrobase.clientOnly`: the plan uses `app_client_only` (Task 4). It is a public code. Recommendation: `app_client_only`, the form of `app_optional_packages` and `app_package_routes`.

## Self-review

- Each given ruling has a task: G1 (Tasks 2, 3), G2 (Task 3 table, ruling 6), G3 (rulings 8-10, Tasks 2, 3), G4 (Task 2 order test), G5 (Task 2, ruling 19).
- Each new code is in the README test (Task 5). Each new field has the key-order rule (ruling 14).
- PR 2 (#148) is merged; the expected compiled texts have `"only":[]` after `publicRoutes` (ruling 14).
- Task 4 is in this PR (Q11).

## SDD ledger

| Task | Commit | Review | Notes |
|---|---|---|---|
| 1 | | | |
| 2 | | | |
| 3 | | | |
| 4 | | | |
| 5 | | | |
