# Client Slots Implementation Plan (TinyCld G32)

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A package gives client modules to a named slot that another package (the definer) declares. The app or any package reads the list of a slot from `ferrobase:packages` and loads each module lazily, with no package name in its code. A client module also gets a collection whose address is data (`collectionByName('forms/form_submission_files')`).

**Architecture:** Two new manifest keys of `client`: `slotTypes` (the definer declares its slots and the type of an entry) and `slots` (a package gives entries). The binary passes them in `ClientPackage`. `PackagesModules::of` checks them over the set and writes `slots` and `slot()` into `ferrobase:packages`; each entry is `() => import('ferrobase:packages/file/<p>/<path>')`, the same lazy path as a settings screen, so code splitting, the file checks, native and dev Fast Refresh are the ones of today. A new virtual module `ferrobase:packages/schemas` imports the `schema` module of each JS package; `createFerrobaseContext(..., { schemas })` gives `collectionByName(address)`. `ferrobase types` writes `ferrobase-slots.ts` (types of each slot, and a `satisfies` check of each entry) for tsc.

**Tech Stack:** Rust (edition 2024), Rolldown, TypeScript (`client/`, vitest).

## Spec text (becomes spec section 14.5 in Task 8)

**14.5 Client slots (plan 2026-12-22 client-slots, G32).**

- **Declare.** `client.slotTypes: { '<name>': '<path>#<Type>' }` declares the slot `<package>.<name>`. `<name>` matches `^[a-z][a-zA-Z0-9]{0,63}$` (the name rule of RPC names and registries). `<path>` is a file of the package (the rule of a settings `component`); `<Type>` is an exported type of that file, `^[A-Za-z_$][A-Za-z0-9_$]{0,127}$`. At most 64 slots.
- **Give.** `client.slots: { '<definer>.<name>': <entry> | <entry>[] }`, with `<entry>` = `'<path>'` or `{ module: '<path>', order?: <int> }`. At most 64 keys, at most 16 entries for a key; a path given two times in one key is refused; `order` is −1 000 000 to 1 000 000, default 0. A bad key or value is `manifest_client`.
- **Who may give.** `<definer>` is the package itself, a required peer or an optional peer. Else `slot_not_a_peer`. An installed definer that does not declare `<name>` is `slot_unknown`. An optional definer that is not installed: the entries of that key are left out, and none of their files is in the build.
- **Read.** `ferrobase:packages` exports `slots` (one key for each slot of an installed definer, an empty list when no entry) and `slot(name)` (the list, or an empty list for a name that no installed package declares). An entry is `{ slot, package, order, load }`; `load()` gives the module (`{ default }`), as a settings screen does. Order: `order`, then package name, then the place in the manifest.
- **Lazy.** Each entry is a lazy import: on web its own chunk, out of the first chunk; native and dev as a settings screen. An entry whose path does not resolve is `slot_entry_missing`; a target that is no script, outside its package or hidden is `file_refused` or `client_cross_package_import`, as for a settings screen.
- **Types.** `ferrobase types` writes `ferrobase-slots.ts` at the root of each package that declares a slot or gives an entry to an installed definer, and at the app root when any slot is declared. It augments `interface SlotTypes` of `ferrobase:packages` with each slot that the file's owner can read, and checks each own entry with `<default export> satisfies <Type>`. `slot('x.y')` is typed by `SlotTypes`. The file is a source file: commit it.
- **Collections by name.** The virtual module `ferrobase:packages/schemas` exports `schemas`: the default export of the `schema` module of each JS package that has one and has a client part (`has_client_parts`: routes, nav, settings, help, slot types or slots), by package name. A server-only package has no `collectionByName` address (owner, S2). `createFerrobaseContext(connection, userId, { schemas, builtins })` gives `collectionByName(address)`: `<package>/<collection>` or `<collection>` (a built-in, from `builtins`: a record of handles, default `ferrobaseSchema.collections`; an app with `users.ts` gives `{ ...ferrobaseSchema.collections, users: appUsers.users }`). A collection is read from `schemas[<package>].collections` with `Object.hasOwn`, never from the schema object itself: a `Schema` also has the keys `compiled` and `collections`. The result is the same collection object that `collection({ package, collection: handle })` gives, or `undefined` for an unknown address. `useCollectionByName(address)` is the hook. Access does not change: the rules of the collection decide.
- **Server.** Slots and `ferrobase:packages/schemas` are client only; server code that imports them fails the server bundle, as for `ferrobase:packages`. The server counterpart is G5 (registries); a slot name and a registry name have the same grammar and separate name spaces.

## Rulings of this plan

Format: `Ruling: <what> — <why> — <cost if wrong>`.

1. Ruling: the definer declares each slot (`client.slotTypes`), the name is `<definer>.<name>` — a typo in a slot name fails the build, and each slot has one owner of its type — a later "undeclared slot" mode is additive.
2. Ruling: only the package itself or a peer (required or optional) may give an entry — a slot is the contract of its definer, and the peer range is the version contract; same rule as imports (14.4.3) — loosen later is additive.
3. Ruling: a value is one path, an object with `order`, or a list (≤ 16) — TinyCld has packages with several setup steps — none.
4. Ruling: order by `order` (default 0), then package name, then manifest place — the nav precedent with a stable tie — a reader can sort again.
5. Ruling: lazy only; no eager entry — the gap asks lazy; providers load all entries with `Promise.all` before they render — an eager form later is additive.
6. Ruling: reuse `ferrobase:packages/file/<p>/<path>` and `PackageIds::check` for entries, with a new `FileRequest` purpose `Slot { slot }` — the file rules, the native path and Fast Refresh are already tested there — none.
7. Ruling: the entry type is checked by tsc through generated `ferrobase-slots.ts` (a `.ts`, not a `.d.ts`: `skipLibCheck` skips `.d.ts` errors) — the build has no type checker — file name is an owner item.
8. Ruling: collections by name use an eager virtual module `ferrobase:packages/schemas` (a separate module, so only its importers carry the schemas), and a sync `collectionByName` — `FileField` reads a collection in render; a schema module is small and each package's client code imports it already — an async form later is additive.
9. Ruling: `schemas` holds each JS package with a `schema` only for a package with a client part (owner answer S2, 2026-12-22); a Rust package is not in it: its `ClientPackage.schema` is `None`, its `ClientDecl` has no schema, and the `@ferrobase/<name>-schema` npm package of spec 12.3 does not exist yet (types_command.rs:310, ruling 22 of that lane). So the collections of a Rust package (`dav`, `mail`) have no `collectionByName` address — accepted as out of scope (controller, R2); spec open item.
10. Ruling: the cross-set checks (`slot_not_a_peer`, `slot_unknown`) run in `PackagesModules::of`, beside the help-token checks over the set — that is where the build sees the whole set — none.
11. Ruling: `ClientPackage` gets `optional_peers`, `slot_types` and `slots`; no change to `PackageImports` of the package-imports lane — no conflict with that lane's Task 1 — none.
12. Ruling: `slot` keys of `ferrobase:packages` use a null-prototype object and `Object.hasOwn` — a slot name of data (`__proto__`) gives `[]` — none.

## Owner items (hard to reverse) — sent to the caller before Task 1

O1. Public names: manifest `client.slotTypes`, `client.slots`, entry `{ module, order }`; exports `slots`, `slot`, `SlotTypes`, `SlotEntry` of `ferrobase:packages`; module `ferrobase:packages/schemas`; `createFerrobaseContext` options `schemas`, `builtins`; `collectionByName`, `useCollectionByName`; generated file `ferrobase-slots.ts` (package root and app root, committed); codes `slot_unknown`, `slot_not_a_peer`, `slot_entry_missing`.
S1 [Security]. Any package that names the definer as a peer can give an entry; the definer has no allow list. Entry code runs in the screens of the definer. (Same trust model as 16.1: packages are trusted.)
S2 [Security]. `ferrobase:packages/schemas` puts the compiled schema (field names and rule text) of every JS package with a schema in the chunk of its importer, also a package with no client part, whose schema no client file imported before. No new data access (rules decide). Alternative: only packages with a client part. **Answer (owner): only packages with a client part.** O1 accepted (controller). S1 accepted (owner). R1 (slots for Rust companions): later, separate item, spec open item. R2: out of scope, spec open item.

## Global Constraints

- TDD: red on an assertion first, then green. Each task names one mutation that a test must catch; the implementer makes it, sees red, and reverts it with Edit.
- No sleeps or time bounds except `HANG_GUARD`. No fixed ports. No real network. Tempdirs 0700 (`ferrobase_testlog::private_tempdir()`).
- No `unwrap`/`expect`/`unreachable` on production paths. No SQL text from a variable. No new process-wide state. Spawn only through `ferrobase_spawn`. No `unsafe`.
- Tests that list keys, codes or files compare sets.
- Edit only with Edit/Write. Stage named paths only. Each commit compiles. Never `git stash`. No mention of Claude or AI in commits or the PR.
- Every command in the foreground (timeout 600000). Local runs: the task's own new or changed tests, `cargo fmt --all --check`, one `cargo clippy -p <changed crates> --all-targets -- -D warnings`. CI runs the rest.
- `$ENV` means, in the same command: `CARGO_HOME=$HOME/code/vendor/cargo CARGO_INCREMENTAL=0 CARGO_PROFILE_DEV_DEBUG=line-tables-only CARGO_PROFILE_TEST_DEBUG=line-tables-only RUSTC_WRAPPER=sccache SCCACHE_DIR=/Volumes/builds/cargo/sccache SCCACHE_CACHE_SIZE=300G CARGO_TARGET_DIR=/Volumes/builds/cargo/ferrobase-client-slots/target CARGO_BUILD_JOBS=6`.
- Client: `source ~/.nvm/nvm.sh && nvm use 26 && cd /Users/nas/code/ferrobase-client-slots/client && pnpm vitest run …`; `pnpm exec tsc --noEmit -p .`.
- A change under `example/app` or `example/lib` needs the React Compiler records again (`node tools/regenerate-react-compiler-expected.mjs`, then `cargo test -p ferrobase-react-compiler --test integration -- babel_reference::`).
- Package-imports lane (branch `package-imports`, Task 1 committed at beda4d3f) edits `error.rs`, `app.rs` (`App.package_imports`, so `App` literals in tests change and `client_package_of` moves to about :937), `types_command.rs` (`write_types` calls `write_import_types`), `dev/classify.rs` (`ClientDirs::exports`), `dev/session.rs` (:2622-2630 and `client_dirs_of`), the `resolve_id` steps of `web.rs` and `native/mod.rs`, `example/packages/{notes,drive}` (its Task 8 makes `notes` a required peer of `drive`), `README.md` and the spec (14.4, section 26). Do not edit its branch. Merge origin/main after it merges.

## Security checklist (every implementer brief carries it; every review checks it)

- **Scope and authority.** An entry file is a file of its own package only (`PackageIds::check`: owner of the canonical file, no hidden file, nothing under `node_modules`, a script). A `ferrobase:packages/file/` id is honoured only from `\0ferrobase:packages` (slots, settings), a help module (images below its own help directory, as today) and `\0ferrobase:packages/schemas` (schema paths), and only for a path that the manifest gives for that purpose. A definer must be self or a peer. `collectionByName` gives no rights: the server rules decide.
- **Fail closed.** Unknown slot of an installed definer: build error. Not a peer: build error. Unknown address: `undefined`, never a guessed collection. `__proto__`/`constructor` as slot name or address: `[]`/`undefined`.
- **Path escape.** Paths are checked at the manifest (component rule) and again at resolve (`file_step` refuses empty, `.`, `..` parts).
- **Limits.** ≤ 64 slot types, ≤ 64 slot keys, ≤ 16 entries per key, names ≤ 64 bytes, type names ≤ 128 bytes, paths ≤ 255 bytes.
- **Threads and races.** No new shared state; the modules are built once per build in `PackagesModules`; dev replaces them only on a full build.
- **Durability.** Nothing stored beyond the compiled manifest (new keys with `serde(default)`, so old stored rows still read). The compiled manifest writes each key always (doc of `CompiledManifest`, **[hard]**), so `slotTypes: {}` and `slots: {}` appear in every `_packages.manifest`; at the first start after the upgrade `record_base_set` (backend.rs:1435, `packages.rs:211` compares the text) updates each app row once (`updated_at`, log `packages_recorded`). No checksum or hash reads the manifest text. Generated files through `write_if_changed`; no temp file stays.
- **Injection.** Every text of a manifest enters generated JS through `json()`, and generated TS through `quote()`; a type name enters TS only after its identifier check.

## File Map

- `crates/ferrobase-packages/src/manifest.rs` (`ClientParts` :103, parsed directly as `RawManifest.client` :283; `check_client` :657, `is_component` :625, `has_hidden_part` :633, `MAX_ENTRIES` :424 = 256, not the slot limits; `Ctx::serde_error` :329 gives `manifest_field` for a serde failure); `crates/ferrobase-packages/src/rust.rs:276` (`ClientParts` literal of a Rust decl: new fields default; `ClientDecl` :170 has no slot fields); `client/src/manifest.ts` (`ManifestDefinition.client` :33-37).
- `crates/ferrobase-build/src/client_packages.rs` (`ClientPackage` :41, `has_client_parts` :80, no production caller); `crates/ferrobase/src/app.rs` (`client_package_of` :756). `ClientPackage` has no `Default`: each struct literal gets the new fields (`client_packages.rs` :452 :502, `routes.rs:1006`, `web.rs:2061`, `react_compiler.rs:1274`, `packages_module/tests.rs:127`, `help/tests.rs:25`, `ferrobase/src/dev/watcher.rs:741`; tests `ferrobase-build/tests/{client_routes.rs:39, client_imports.rs:111, native_modules.rs:58, packages_module.rs:65, client_packages.rs:7}`, `ferrobase/tests/{help_values.rs:251, npm_build.rs:393}`).
- `crates/ferrobase-build/src/packages_module.rs` (`packages_module` :45, `ModulePackage` :130, `FileRequest` :180 with `setting` :193, `PackagesModules::of` :211, `load_module` :255, `step` :265, `file_step` :320, `check` :359, `missing` :406, `lazy_virtual_id` :427) and its unit tests `src/packages_module/tests.rs` (`FileRequest` literals :26, :145; `ModulePackage` literal :6); `lib.rs:59` `packages_module_for_tests`; `crates/ferrobase-build/src/error.rs` (beside `SettingsComponentMissing` :624, `code()` :796 with the arm :860, places :939, the variant list of its tests :1133, the match :1216).
- `crates/ferrobase-build/src/web.rs` (:465-504, :827, :1363), `src/native/mod.rs` (:487-525, :893), `src/native/entry.rs:48`, `src/dev.rs:1492` (caller of `lazy_virtual_id`): hold and load the schemas module.
- `client/src/packages.d.ts`, `client/src/react.ts` (`createFerrobaseContext` :29), `client/src/schema.ts` (`Schema` :1177 has `compiled` and `collections` beside the handles; `UsersExtension.users` :1400), `client/tests/react.test.ts`.
- `crates/ferrobase/src/types_command.rs` (`quote` :69, `write_if_changed` :419, `write_types` :476, rpc stub pattern :494-601 (`RPC_HEADER` :498, `rpc_stub` :539, `write_rpc_stubs` :573), `stale_declaration_warnings` :613 (only `server/ferrobase-env.d.ts`), `write_types_for_serve` :648 (writes nothing when no package has `server/`)).
- `crates/ferrobase/src/dev/classify.rs` (`ClientDirs` :15, `client_effect` :200), `crates/ferrobase/src/dev/session.rs` (`client_dirs_of` :1381, client set change :2622-2630).
- Tests: `crates/ferrobase-build/tests/packages_module.rs` (`the_module_text` :213 pins the whole text), `crates/ferrobase-packages/tests/manifest.rs` (`the_compiled_form` :86 and `the_client_directories_have_defaults` :106 pin the compiled JSON), `crates/ferrobase/tests/client_packages.rs` (`client_packages_reads_the_manifests` :66), `crates/ferrobase/tests/types_packages.rs`, `client` vitest. Each crate has `autotests = false`: integration tests are modules of `tests/main.rs` (`[[test]] integration`), so a new test file needs a `mod` line there.
- `example/packages/notes` (a slot), `example/packages/drive` (an entry), an example route that reads the slot; `README.md` ("The module `ferrobase:packages`", error table), spec 14.5 and section 26.

## Tasks

### Task 1: Manifest keys `client.slotTypes` and `client.slots` **[Security]**

**Files:** `manifest.rs`, `rust.rs` (literal :276), `client/src/manifest.ts`, `crates/ferrobase-packages/tests/manifest.rs` (integration module; also update the pinned JSON of `the_compiled_form` and `the_client_directories_have_defaults`).

- [ ] Red tests (`crates/ferrobase-packages/tests/manifest.rs`): a manifest with `slotTypes: { searchAdapters: 'lib/search#SearchAdapter' }` and `slots: { 'core.searchAdapters': 'lib/a', 'core.setupSteps': ['setup/a', { module: 'setup/b', order: -5 }] }` compiles and round-trips; each refusal of a value gives `manifest_client` with its field: bad slot name (`Search`, `a-b`, 65 bytes), bad type ref (no `#`, `#1x`, hidden path part, `..`), key with no `.` or a bad part (`Core.x`, `core.`, `core.x.y`), more than 64 types or keys, more than 16 entries, the same path twice in one key, `order` out of range. A refusal of the form (an unknown field in the object entry, `order: 'x'`) is a serde error: `manifest_field` (`Ctx::serde_error`), as for each other client field; with an untagged helper its message is serde's "did not match any variant", so the test checks the code and the field only.
- [ ] Implement: `ClientParts.slot_types: BTreeMap<String, String>` and `ClientParts.slots: BTreeMap<String, Vec<SlotEntry>>` (`#[serde(default)]`); `SlotEntry { module: String, order: i64 }` deserialized from a string, an object or a list (untagged helper; the compiled form is always a list of objects). Checks in `check_client`. TS types in `manifest.ts`.
- [ ] Mutation: drop the duplicate-path check; the test must fail.

### Task 2: `ClientPackage` carries slots and optional peers

**Files:** `client_packages.rs`, `app.rs`, each `ClientPackage` literal of the File Map, `crates/ferrobase/tests/client_packages.rs` (loads a fixture app and reads `client_packages`).

- [ ] Red: a two-package app gives `ClientPackage.slot_types`, `.slots` (list of `ClientSlotEntry { slot, module, order }` in manifest order) and `.optional_peers` (sorted); `has_client_parts()` is true for a package with only slot types or only slots (it has no production caller; only its doc and tests read it).
- [ ] Mutation: `client_package_of` leaves `slots` empty; the red test must fail.

### Task 3: Slots in `ferrobase:packages` **[Security]**

**Files:** `packages_module.rs` (+ `tests.rs`), `error.rs`, `web.rs`, `native/mod.rs`.

- [ ] Update `the_module_text` (tests/packages_module.rs:213): the new exports change the whole text that it pins.
- [ ] Red unit tests on `packages_module`: exact text of `slots` (null-prototype object, keys in name order, entries in ruling 4 order, each `load: () => import("ferrobase:packages/file/<p>/<path>")`), `slot()` with `Object.hasOwn`; a declared slot with no entry is `[]`; an optional definer that is absent drops its entries; `slot_not_a_peer`, `slot_unknown` from `PackagesModules::of`; `file_step` accepts a slot path only from the list module and only when the manifest gives it (`Step::File` with purpose `Slot`).
- [ ] Red build tests (`tests/packages_module.rs`): web build with an entry gives a separate chunk for it, not in the first chunk; a missing entry file is `slot_entry_missing` naming the slot and `packages/<p>/manifest.ts`; an entry that is a file of another package (link) is `client_cross_package_import`; a hidden file is `file_refused`; a native build resolves it; server code that imports `ferrobase:packages` still fails.
- [ ] Implement: `ModulePackage.slots`; `FileRequest.setting` becomes `purpose: FilePurpose { Settings(id), Slot(slot), HelpImage, Schema }` (Schema used by Task 4); `BuildError::SlotEntryMissing { package, slot, module, file }`, `SlotNotAPeer { package, slot, definer }`, `SlotUnknown { package, slot }` with codes and places.
- [ ] Mutation: let `file_step` accept any path of the package for a slot; the "not given by the manifest" test must fail.

### Task 4: `ferrobase:packages/schemas` and `collectionByName` **[Security]**

**Files:** `packages_module.rs`, `web.rs`, `native/mod.rs`, `native/entry.rs`, `dev` lazy id (`lazy_virtual_id`), `client/src/packages.d.ts`, `client/src/react.ts`, client tests.

- [ ] Red Rust: the module text (`import s0 from "ferrobase:packages/file/notes/schema.ts"` …: the path is `ClientPackage.schema` as compiled, with its extension, `schema.ts` by default; `export const schemas = Object.freeze(Object.assign(Object.create(null), { notes: s0 }))`, `export default schemas`); a `file/` id of a schema path is accepted only from `\0ferrobase:packages/schemas`; a web build of a route that imports it and calls `schemas.notes.notes.name`; a server-only package (a schema, no client part) is absent from the module text and its schema file text is absent from every chunk of a web build that imports the module (owner S2); a dev lazy import of the module works (as `a_dev_page_imports_the_module_lazily`, tests/packages_module.rs:494).
- [ ] Red client (vitest, `client/tests/react.test.ts`): `collectionByName('notes/notes')` returns the same object as `collection({ package: 'notes', collection: schema.notes })`; `collectionByName('users')` uses `builtins` (default `ferrobaseSchema.collections`), and with `builtins: { ...ferrobaseSchema.collections, users: ext.users }` gives the same object as `collection({ collection: ext.users })`; unknown package, unknown collection, `__proto__/x`, `notes/__proto__`, `notes/compiled`, `notes/collections`, `compiled`, `collections`, `a/b/c`, `''`, `ferrobase/users` give `undefined`; `useCollectionByName` gives the same.
- [ ] Mutation: look up with `schemas[name]` (no `hasOwn`); the `__proto__` test must fail. Second mutation: read the handle from the schema object, not from `.collections`; the `notes/compiled` test must fail.

### Task 5: Types in `ferrobase:packages` and `ferrobase-slots.ts`

**Files:** `client/src/packages.d.ts`, `types_command.rs`, types tests, a tsc fixture.

- [ ] Red: `ferrobase types` writes `packages/core/ferrobase-slots.ts`, `packages/mail/ferrobase-slots.ts` and `<app>/ferrobase-slots.ts` with the exact text (first line the generated marker, `import type { SearchAdapter as T0 } from '<relative>/lib/search'`, `declare module 'ferrobase:packages' { interface SlotTypes { 'core.searchAdapters': T0 } }`, `import e0 from './lib/a'`, `e0 satisfies T0`); removes a stale file with the marker; writes none for a package with no slot; a type ref whose file does not exist is an error of `ferrobase types` (`slot_type_missing`).
- [ ] Red tsc fixture: an entry whose default export lacks a member fails `tsc --noEmit`; a good one passes; `slot('core.searchAdapters')[0].load()` is typed `Promise<{ default: SearchAdapter }>`.
- [ ] Declarations: `interface SlotTypes {}`, `interface SlotEntry<T>`, `slots`, `slot<K extends string>(name: K): readonly SlotEntry<K extends keyof SlotTypes ? SlotTypes[K] : unknown>[]`, and the module `ferrobase:packages/schemas`.
- [ ] Mutation: write the check without `satisfies`; the tsc red test must fail.

### Task 6: Dev

**Files:** `crates/ferrobase/src/dev/classify.rs` (unit tests), `dev/session.rs` (`client_dirs_of` :1381), `crates/ferrobase/tests/dev_session.rs`.

Today's behavior: `packages/<p>/manifest.ts` is Server (classify.rs:292); the backend procedure loads the app again, and a changed `ClientPackages` (derived `PartialEq`, so the new fields count once Task 2 adds them) sets `client_moved`, a full build (session.rs:2622-2630). An Update of a file in the graph is Web (Fast Refresh). A settings component that comes or goes is Routes only because `ClientDirs.components` lists it (`client_effect`). So the manifest and edit cases need tests only; a slot entry file that comes or goes needs code: `client_dirs_of` adds each slot entry `module` to `components` (or a new `ClientDirs` field).

- [ ] Red: in `ferrobase dev`, an edit of an entry file updates by Fast Refresh (no full build); a manifest change of `client.slots` is a full build and the new list shows; a new entry file named by the manifest before it exists resolves after it is made (classify row: Create of the entry is `routes web style`).
- [ ] Mutation: `client_dirs_of` leaves the slot entries out; the Create row must fail.

### Task 7: Example app

**Files:** `example/packages/notes/manifest.ts` (`slotTypes: { cards: 'lib/slots#NoteCard' }`, `lib/slots.ts`), `example/packages/drive/manifest.ts` (`slots: { 'notes.cards': 'slots/card' }`; today drive's peers are `ferrobase` and `dav` only, so add `notes` to `peerVersions`, as package-imports Task 8 also does: one change after the merge), a notes route that renders `slot('notes.cards')`, `ferrobase-slots.ts` files, React Compiler records only if a file under `example/app` or `example/lib` changes (the records' `ROOTS`, tools/regenerate-react-compiler-expected.mjs:86, do not hold `example/packages`). Test in `crates/ferrobase/tests` (example build gives the entry chunk; `dav_example.rs` stays green).

### Task 8: Docs and the spec

**Files:** `README.md` (manifest fields; "The module `ferrobase:packages`": slots, `slot()`, schemas, `collectionByName`; error table: `slot_unknown`, `slot_not_a_peer`, `slot_entry_missing`, `slot_type_missing`; `ferrobase types` files), `client/README.md` (react), spec 14.5 (text above), its open items R1 (slots for a Rust companion: `ClientDecl` has no slot fields) and R2 (no `collectionByName` address for a Rust package until the `-schema` npm package of 12.3), and section 26 (rulings 1-14).

### Task 9: Whole-branch review, PR, CI, merge

- [ ] Final review (opus) with the security checklist; fix rounds; PR (short); CI green; merge commit; ledger to `ferrobase-control/ledgers/client-slots.md`; remove worktree and `/Volumes/builds/cargo/ferrobase-client-slots`.

## SDD ledger

- 2026-12-22: plan written from origin/main 5b9570a5 and package-imports d50909cf.
- 2026-12-22: fact check against 5b9570a5 and package-imports beda4d3f: line numbers, schema file id with extension, `manifest_field` for form errors, `Schema.collections` lookup, Task 2 mutation, Task 6 needs `client_dirs_of`, drive has no `notes` peer today.
- 2026-12-22: opus fact pass done; plan corrected in place (lines, schema id with extension, manifest_field for serde errors, Schema.collections lookup, Task 6 needs client_dirs_of, drive gets notes as peer).
- Ruling 13: two always-written keys in the compiled manifest; the one-time rewrite of each app row at first start (record_base_set) is accepted — not live, no backward compat — none.
- Ruling 14: `builtins` is a record of handles (default `ferrobaseSchema.collections`); the shell passes its `users.ts` handle — the client caches by handle — rename before release is cheap.
- Owner batch sent: O1, S1, S2, R1 (Rust companions: slots), R2 (Rust collections by name).
- Owner answers 2026-12-22: O1 accepted (controller); S1 accepted (owner); S2 only packages with a client part (owner) — plan updated, Task 4 test added; R1 later, spec open item (controller); R2 out of scope, spec open item (controller).
