# Package system and seed data (sub-project 4): design

Date: 2026-12-14
Status: Approved by the owner 2026-12-14 (all section 'For the owner' recommendations accepted). Package crates: ferrobase-pkg-mailproto and ferrobase-pkg-dav (package names mailproto, dav; owner decision 2026-12-21, section 23, item 3); the outbound mailer keeps the crate ferrobase-mail.
Parent: `docs/specs/2026-11-30-ferrobase-design.md`, section 7 ("Package system"), section 6 ("Runtime pool", "Extension points"), section 8 ("OTA"), section 10 ("Binary upgrade") and the row 4 of section 12. Builds on part 1a (`docs/specs/2026-11-30-data-core-1a-schema-migrations-design.md`: the schema file, the migration runner, the ledger `_migrations`), part 1b (rules and `exists`), part 1c (the master key, the control socket, API tokens), part 1e (`docs/specs/2026-12-12-services-1e-design.md`: the configuration registry, `_secrets`, backups), part 3a and 3b (`docs/specs/2026-12-06-js-runtime-3-design.md`: the server bundle, the pool, the swap, KV, cron, routes, the data step of a migration), part 3c (`docs/specs/2026-12-14-js-3c-registries-listeners-design.md`: the catalogue, registries, listeners) and parts 5a to 5e (the web build, native bundles, OTA, dev mode).

The owner asked for the design to be decided with no questions. Each decision is a ruling in section 22, with its reason and its cost if it is wrong. Section 23 lists the decisions that the owner should confirm, with a recommendation for each. The mark **[hard]** shows a decision that is hard to reverse: a stored format, a file layout that apps write, a public name, or a semantics of versions and dependencies.

## 1. Goal

An app is a set of packages. A package brings collections, migrations, server code, client routes, settings, help and seed data. Some packages are TypeScript in the app repository or on npm (JS packages). Some packages are Rust code in the binary, such as the mail protocols and the DAV protocols (Rust packages). Both kinds have one identity, one namespace, one dependency model and one life cycle.

An operator installs, upgrades, downgrades and uninstalls packages on a running server. The server builds the new bundles, tries the new server code, backs up the database, runs the migrations and swaps the code with no restart. A failure leaves the last good state. A developer and a test get the same seeded database each time, from a snapshot.

After sub-project 4, no code of the server names the package `app`, and the core names no package.

## 2. Not in sub-project 4

| Item | Where it goes |
|---|---|
| The admin REST API, its OpenAPI document and MCP for packages | Sub-project 7. Sub-project 4 gives control-socket operations and CLI commands with `--json` (section 17) |
| `ferrobase new package` (the scaffold) | Sub-project 7 |
| The test server, `ferrobase test-server`, the Playwright fixture | Sub-project 8. Sub-project 4 gives the seed snapshot that it restores (section 15) |
| The mail package (SMTP receive, IMAP) and the DAV package (WebDAV, CalDAV, CardDAV) | Their own projects. Sub-project 4 gives the model that they fit (section 12) and proves it with a test Rust package |
| Listeners on public ports with TLS | Part 3c-3 and part 1e-8. Sub-project 4 gives listener names for each package |
| RPC functions and channels | Part 2d. Sub-project 4 gives their names for each package (section 7) |
| Registries that a JS package declares for other packages | Later (section 23, item 7). In sub-project 4 only Rust code declares a registry |
| A virtual capability that more than one package can supply (`provides: "mail"`) | Later (section 23, item 6) |
| The git source | Sub-part 4h, planned only when an app needs it (ruling 33) |
| A package registry of Ferrobase (a server that lists packages) | Not in the design. npm is the registry |
| Client extension points other than routes, nav, settings screens and help (slots, sidebar parts, setup steps) | Later, each as an addition to the manifest |
| Package terms that an owner accepts | Later. tinycld has them; Ferrobase has no need now |
| A seat rule of a Rust package | Later (section 10.6). Only JS server code registers a seat rule |
| Signed packages | Not in the design. Trust is the integrity value of the lockfile and the operator's grant (section 16) |

## 3. Terms

| Term | Meaning |
|---|---|
| Package | A unit of an app with one name: collections, migrations, server code, client code, seed data. A JS package or a Rust package |
| JS package | A package whose code is TypeScript: a directory with `manifest.ts` |
| Rust package | A package whose code is a Rust crate that the binary links, behind a cargo feature |
| Manifest | The declaration of a package. For a JS package, the default export of `manifest.ts`. For a Rust package, a `PackageDecl` constant |
| Compiled manifest | The JSON that the server makes from a manifest and stores. Both kinds give the same JSON form |
| Base set | The packages that the app repository names: each `packages/<name>/` with a `manifest.ts`, and the names in `package.json` at `ferrobase.packages` |
| Installed set | The packages of the instance: the base set and the packages that an operator installed. The table `_packages` holds it |
| Available | A Rust package that the binary contains. It is not installed until the app or the operator names it |
| Active, inactive | An installed Rust package whose required settings are present (active) or not (inactive). An inactive package has its tables and its registries, and starts no service |
| Origin | `app` (the package is in the base set) or `operator` (an operator installed it) |
| Source | Where the files of a JS package come from: `local` (a directory of the app), `npm` or `git` |
| Store | The content-addressed directory of package files and their npm dependencies, `<data>/packages/store/` |
| Lockfile | The rows of `_package_lock`: the exact version and the integrity value of each package and each npm dependency of the installed set |
| Operation | One change of the installed set: an install, an upgrade, a downgrade, an uninstall, or a mix of them. It has one plan, one migration transaction and one swap |
| Plan | What an operation does: the solver result, the migrations to run, the data that it removes, the grants that it needs |
| Generation | One set of server code, schema, web site and OTA release that serve together (part 3a: a pool generation) |
| Grant | The operator's permission for a capability that a package asks for (section 16) |
| Seed snapshot | A copy of the data directory after the seeds ran, keyed by a hash of its inputs |

## 4. The sub-parts

Each sub-part has its own plan, ships alone, and leaves a server that builds and passes its tests. The order follows the dependencies.

| # | Sub-part | Contents | Depends on |
|---|---|---|---|
| 4a | Many local packages | `manifest.ts`; the package directory (schema, migrations, server code, seed, client code); the name rules; the table `_packages`; one server entry for each package and `ferrobase:server` for each package; routes, jobs, cron, KV, codes, tokens and logs for each package; the owner of each registration; relations, `exists` and hooks on the collections of a dependency; migrations in dependency order; the range check of the base set; `_jobs.package`. The package `app` and `<app>/server/` are removed | 3a, 3b, 3c-1 |
| 4b | Rust packages | The trait `RustPackage` and `PackageDecl`; cargo features; the catalogue from core and the installed Rust packages; private tables; top-level paths; listener names; the keys `pkg.<package>.*` for both kinds, `config.get` and `secrets.get` in server code; active and inactive; the test package `fbtest` | 4a, 1e-1 |
| 4c | Operations | Install, upgrade, downgrade and uninstall of local and Rust packages: at start and on a running server; the plan and `--dry-run`; `_package_ops`; the backup; migrations and the swap under one hold of the writer; the down text in `_migrations`; the clean-up of an uninstall; protocol 7 with the refusal of a stale client; the OTA release of an operation | 4a, 4b, 1e-6, 5c |
| 4d | Seed data | The seed entry; the fixed clock and random source; the order; the snapshot and its key; `ferrobase seed`, `ferrobase dev --seed`, the restore | 4a; 4b for a Rust seed |
| 4e | Client code for each package | The route tree with a mount for each package; the module `ferrobase:packages` (nav, settings screens, help); native modules in the manifest and their check; the dev watch of package directories | 4a, 5a to 5e |
| 4f | Capabilities and grants | The capabilities `fetch`, `sql` and `listen`; their checks in the primitives; grants in `_packages`; `--grant` | 4c |
| 4g | npm source, store and solver | npm metadata and tarballs in Rust, integrity, the store, the npm dependencies of a package, the lockfile, the solver (`pubgrub`) for versions | 4c, 4f |
| 4h | git source | A tag with `gix`, a token or an SSH key | 4g. Planned only when an app needs it |

4a is first because every other part needs more than one package. 4f comes before 4g because a package from npm is code from a stranger: the operator must see what it asks for before the server builds it.

## 5. The manifest

### 5.1 Format

- A JS package has `manifest.ts` in its root. Its default export is a plain object. `defineManifest` from `@ferrobase/client/manifest` gives the types and returns its argument.
- The server bundles `manifest.ts` and evaluates it in the pure QuickJS context of part 1a, with no clock, no random source and no I/O, as it does `schema.ts`. The file can import only `@ferrobase/client/manifest` and files of its package. Rust validates the result and uses only the compiled manifest.
- A Rust package gives a `PackageDecl` constant (section 12.2). The binary turns it into the same compiled manifest JSON. One validator checks both.
- The compiled manifest has `formatVersion: 1`. The server stores it in `_packages.manifest`.

```ts
import { defineManifest } from '@ferrobase/client/manifest'

export default defineManifest({
    name: 'crm',
    version: '1.4.0',
    description: 'Contacts and deals for the org',
    peerVersions: { ferrobase: '>=0.9 <0.11', mail: '^1.2', calendar: '^2' },
    optionalPeers: ['calendar'],
    schema: 'schema.ts',
    server: 'server/index.ts',
    seed: 'seed.ts',
    config: { syncDays: { type: 'int', default: 30, description: 'Days of mail to link to deals' } },
    secrets: { apiKey: { description: 'Key of the enrichment service' } },
    capabilities: { fetch: ['api.example.com'], sql: true },
    client: {
        routes: 'routes',
        nav: { label: 'CRM', icon: 'users', order: 20 },
        settings: [{ id: 'general', label: 'General', component: 'settings/general' }],
        help: 'help',
    },
    nativeModules: [],
})
```

### 5.2 Fields

| Field | Required | Meaning |
|---|---|---|
| `name` | yes | The package name (section 6.1). It is the identity, not the npm name |
| `version` | yes | A SemVer 2.0 version (section 9.1) |
| `description` | yes | One line of text, 1 to 200 characters |
| `peerVersions` | yes for a JS package | Ranges by package name. The key `ferrobase` is the range of the binary and is required. Each other key is a dependency (section 9) |
| `optionalPeers` | no | Names of `peerVersions` that can be absent. When present, the range applies |
| `schema` | no | The path of the schema file. Default `schema.ts` when the file exists |
| `migrations` | no | The directory of migrations. Default `migrations` |
| `server` | no | The server entry. Default `server/index.ts` when the file exists |
| `seed` | no | The seed entry. Default `seed.ts` when the file exists |
| `config` | no | Settings of the package: a key name, `type` (`string`, `int`, `bool`, `duration`), `default`, `description`. Each one becomes the key `pkg.<name>.<key>` (section 7.3) |
| `secrets` | no | Secret settings: a key name and `description`. Each one becomes the secret key `pkg.<name>.<key>` |
| `capabilities` | no | `fetch` (host patterns), `sql` (true), `listen` (listener names). Section 16 |
| `csp` | no | `connectSrc`: at most 16 origins that join `connect-src` of the app HTML (plan G73). Each origin is `https`, `wss`, `http` or `ws`, a host and an optional port, with no path, no `*` and no user. A bad entry, a duplicate or a 17th entry is the error `manifest_csp` |
| `client.routes` | no | The directory of client routes, mounted at `/<name>/`, or below the app's `ferrobase.packageRoutes.dir` (section 14.1) |
| `client.publicRoutes` | no | The directory of the public routes, mounted below the app's `ferrobase.packageRoutes.publicDir` (section 14.1). No default |
| `client.nav` | no | `label`, `icon`, `order`: one entry in the app's navigation |
| `client.settings` | no | Settings screens: `id`, `label`, `component` (a module path in the package) |
| `client.help` | no | The directory of help topics (`<id>.md` with front matter) |
| `client.only` | no | At most 16 folders of the package that hold client code only (one trailing `/` is allowed). Server code that imports a file in one, by any path, fails the server build with `client_code_imported` (section 14.4.10). A folder must not be, hold or be inside `server/` or the migrations folder, and must not hold the server entry, the seed or the schema file (`manifest_client`). No default |
| `nativeModules` | no | The npm names of the native modules that the client code needs (section 14.3) |

- An unknown field is an error (`manifest_field`). A typo must not turn a feature off with no message.
- The manifest has no list of hooks, routes, jobs, registries or listeners. Server code registers them at load, as in part 3a. The introspection of sub-project 7 reads the registration table, not the manifest.
- A Rust package has the same fields, less `server`, `seed` and the paths, and has more fields that only Rust can give (section 12.2).

### 5.3 Validation

`ferrobase check` and each load of a package run these checks. Each error names the package, the file and the field.

1. The name passes the rules of section 6.1, and the directory name of a local package equals it (`manifest_name`).
2. The version parses. Each range parses (`manifest_version`, `manifest_range`).
3. Each path is relative, stays inside the package directory, and names a file or a directory that exists (`manifest_path`).
4. Each `optionalPeers` name is a key of `peerVersions`. `ferrobase` is not optional.
5. The `config` and `secrets` key names are 1 to 3 parts of `[a-z][a-zA-Z0-9]*` joined by `.`, at most 48 bytes (plan mail-2, ruling 2; before it, `^[a-z][a-zA-Z0-9]{0,47}$`), and a key is not in both.
6. Each `client.settings` id is unique in the package. Each `component` is a module path with no `..` segment.
7. Each capability value has its form (section 16).
8. `manifest.ts` bundles and evaluates (`manifest_bundle_failed` when it does not build, `manifest_import` for an import that is not allowed, `manifest_eval` when the evaluation throws or is not pure). A file that it reads and that is a link to a file outside the package directory is `manifest_path`. `@ferrobase/client/manifest` is supplied by the server, not read from `node_modules`.
9. A list or a map of a manifest has at most 256 entries. A label and a description have no control character and no line separator.

## 6. Identity

### 6.1 The name

- A package name matches `^[a-z][a-z0-9]{0,31}$`. This is the rule of `PackageName` in `ferrobase-data` today, with a length limit of 32. A name has no `_`, so the table `<package>_<collection>` gives its package back with no doubt.
- **Reserved names.** A package cannot have the name of a part of the core:
  - `app`, `ferrobase`, `pkg`, `api`, `admin`, `dev`, `test`, `ota`, `sync`, `ws`, `health`, `metrics`, `assets`, `static`;
  - the first segment of each path below `/api/` that the core serves (`auth`, `files`, `push`, and each that a later part adds);
  - the first word of the name of each core table that starts with `_` (`_files` gives `files`, `_route_codes` gives `route`, `_auth_events` gives `auth`, `_kv` gives `kv`, and so on).
- The built-in schema has the name `ferrobase`; its collections have no package part in their address and table. `core` is not reserved: it is a package name like any other. The client gives the built-in collections as `ferrobaseTables` and the built-in schema as `ferrobaseSchema` (`@ferrobase/client/schema`).
- A test lists the core tables and the core routes of the binary and fails when a name of them is not reserved. So a later core table cannot take a name from a package by accident.
- The name is the identity in each place: the table prefix, the route prefix, the key prefix, the log field, the ledger. The npm name of a package (`@acme/ferrobase-crm`) is only its source. Two sources that give the same name are a conflict (`package_name_taken`).
- A JS package and a Rust package share one namespace. A JS package cannot take the name of a Rust package that the binary contains, also when that Rust package is not installed (`package_name_reserved_by_binary`). So a later install of the Rust package never meets a JS package of its name.

### 6.2 The table `_packages`

| Column | Value |
|---|---|
| `name` | The package name. Primary key |
| `kind` | `js` or `rust` |
| `origin` | `app` or `operator` |
| `version` | The installed version |
| `source` | JSON: `{"local": "<path in the app>"}`, `{"npm": "<npm name>", "integrity": "sha512-…"}`, `{"git": …}` or `{"builtin": "<crate>"}` |
| `manifest` | The compiled manifest JSON |
| `schema` | The compiled schema JSON of the package (or null) |
| `grants` | JSON: the capabilities that the operator granted (section 16) |
| `installed_at`, `updated_at` | Milliseconds since the epoch |

- `_packages` is a core table, made by the DDL of the data core at open (as §20 and §26 say), not by a core migration. Server code and rules cannot read or write it (the authorizer of part 1c, as for the private auth tables). The introspection of sub-project 7 and the CLI read it.
- "Active" is not stored. The server computes it at each start from the settings (section 12.4).

## 7. Namespaces

### 7.1 One table of names

| Thing | Name or key | State |
|---|---|---|
| Collection address | `<package>/<collection>` | Built (1a) |
| Table | `<package>_<collection>` | Built (1a) |
| FTS table | `_<package>_<collection>:fts` | Built (1d) |
| Private table (Rust packages only) | `_<package>_<name>` | New (section 12.5) |
| Ledger row | `_migrations (package, name)`; the built-in rows have the package `ferrobase` | Built (1a) |
| HTTP route | `/api/<package>/<path>` | New. Replaces `/api/app/<path>` (3b, ruling 4) |
| Top-level path (Rust packages only) | Declared paths, such as `/.well-known/caldav` | New (section 12.6) |
| Job | `(package, name)` | New: `_jobs.package` |
| Cron schedule | `(package, name)` | Built (3b, ruling 22) |
| KV row | `(package, key)` | Built (3b, ruling 21) |
| Route code, signed token | bound to the package | Built (3b) |
| RPC function, channel | `<package>.<name>` | Part 2d uses it |
| Registry name declared by a Rust package | `<package>.<name>` | New (section 10.4) |
| Registry entry | Owned by the package whose module gave it | New |
| Listener | `<package>.<name>` | New. The bind key `listeners.bind` takes `<package>.<name>` |
| Setting | `pkg.<package>.<key>` | New (section 7.3) |
| Secret | `pkg.<package>.<key>` | New |
| Log field | `package` in each span of server code | Built with the value `app`; now the real name |
| Client route | `/<package>/…` | New (section 14) |
| Help topic | `<package>:<id>` | New |

### 7.2 What a package can address

- A package addresses its own collections, the built-in collections (`users`), and the collections of each package in its `peerVersions` (not `ferrobase`). It addresses no other collection. The form `ferrobase/<name>` (`ferrobase/users`) is used only in compiled schema text; on the wire and in server code a built-in collection is addressed by its bare name (`users`). This holds for relations, `exists`, hooks, the record API of server code and raw SQL (section 16.2).
- A collection of an optional peer is addressable only in server code, and only while that peer is installed. A relation or an `exists` to it is refused (`optional_peer_reference`): the table must exist for each instance of the package.
- No package has a "private" collection that its dependants cannot see. Each collection of a package is part of its public interface for the packages that name it. This is a choice for sub-project 4 (ruling 11).

### 7.3 Settings and secrets of a package

- A package's `config` and `secrets` enter the configuration registry of part 1e-1 at each start, before the registry checks the sources. A JS package adds them from its compiled manifest; a Rust package from its `PackageDecl`.
- The key is `pkg.<package>.<key>`. The env name is `FERROBASE_PKG_<PACKAGE>_<KEY>`, with the 1e-1 rule for camel case (`pkg.crm.syncDays` is `FERROBASE_PKG_CRM_SYNC_DAYS`). A package name has no `_`, so the env name gives the package back.
- The configuration file has a `[pkg.crm]` section.
- A key under `pkg.<name>.` where `<name>` is not an installed or an available package is a warning (`unknown_package_setting`), not a stop. An operator can then set a key before the install. A key that is not declared by an installed package stops the start, as each unknown key does in 1e-1.
- Server code reads a setting with `config.get(key)` and a secret with `await secrets.get(key)`. The key is the short key (`syncDays`), and the package is the package of the calling module. A package cannot read the key of another package. A secret changes at once (1e-1, ruling 11); a setting changes at a restart.
- 1e-1 kept the names `app.*` free for secrets of app code. This design uses `pkg.*` in their place, and releases `app.*` (ruling 15).

## 8. Schema and migrations

### 8.1 What a package owns

- A package owns each SQLite object whose name starts with `<package>_` or `_<package>_`, and each index and trigger on such a table. The name gives the owner. No list of objects is stored.
- A JS package makes only the tables of its schema, as in 1a: after the migrations, the server compares the tables with the schema and refuses a table that the schema does not have.
- A Rust package can also make private tables (section 12.5).
- A migration of a package cannot change a core table (1a, built) and cannot change a table of another package. The runner extends the check of 1a: after each package file, the tables of each other package keep their shape. A change fails the whole transaction and names the file and the table (`migration_foreign_table`).

### 8.2 References between packages

- A relation field can point to a collection of a required peer. The foreign key then points to a table of that package (1a waited for this).
- A rule `exists` can read a collection of a required peer (1b waited for this). The other limits of 1b stay.
- `Schema::from_compiled` gets the set of required peers of the package. A relation or an `exists` to another package that is not in the set is refused (`schema_foreign_collection`), as today for each other package.
- A subscription to a collection whose read rule reads a table of another package is recomputed after each commit that changes that table, as 1b does for a table of the same package. The list of tables that a rule reads already crosses packages.

### 8.3 The order of migrations

- An `up` runs core first. Then it runs the packages in **dependency order**: a package after each of its installed peers (required and optional). Packages with no order between them run in name order. Before sub-project 4 the order was core, then name order.
- A cycle in the peers of the installed set is an error before anything runs (`dependency_cycle`), with the names of the cycle.
- Inside one package the files run in number order, as in 1a.
- A `down` (a downgrade or `migrate down`) runs in the reverse order: the dependants of a package first.
- All pending files of all packages of one operation run in one transaction, as in 1a.

### 8.4 The down text in the ledger

- `_migrations` gets two columns: `down` (the SQL text of the down section of the file) and `down_step` (the bundled JavaScript of the `down` of its data step, or null).
- The runner writes them when it applies a file, in the same transaction.
- A down can then run when the file is gone: after a deploy of an older app, or a start of an older binary that lacks a Rust package's newer files. Such a down runs only with an explicit permission (section 13.5). Without it, a gone file still stops the start, as in 1a.
- A data step that has an `up` and no `down` makes its migration irreversible. A down of it is refused (`irreversible_migration`).
- The checksum of a file does not change: it covers the file, and the down text is a copy of a part of it.

## 9. Dependencies and versions

### 9.1 Versions and ranges

- A version is SemVer 2.0 (`1.4.0`, `2.0.0-beta.1`). Build metadata (`+…`) is refused, because two versions that differ only in it compare equal.
- A range has the syntax of npm's `node-semver`: `^1.2`, `~1.2.3`, `>=1.2 <2`, `1.x`, `||`. A pre-release version satisfies a range only when the range names a pre-release of the same `major.minor.patch`, as in npm.
- The crate `nodejs-semver` parses versions and ranges. One parser serves the manifest, the solver and the start check.

### 9.2 What a dependency means

- Each key of `peerVersions`, other than `ferrobase`, is a **dependency**: the package needs that package installed at a version in the range. A required peer that is absent stops the operation (`peer_missing`), or the start.
- An `optionalPeers` name can be absent. When it is installed, its range applies.
- A dependency gives the order of migrations, of seeds and of hooks (sections 8.3, 15.2, 10.3), the right to address the collections of the peer (section 7.2), and the right to give an entry to a registry of the peer (section 10.4).
- There is no second list of dependencies with no version. tinycld has `dependencies` (no version) beside `peerVersions`; Ferrobase has one list, because each dependency that changes the order or the access must also have a version.
- A JS package can depend on a Rust package (`mail: '^1.2'`). A Rust package can depend on another Rust package. A Rust package cannot depend on a JS package: the binary cannot know a JS package when it is built.
- `ferrobase: '<range>'` is the range of the binary's version. A JS package must have it. For a Rust package it is the binary itself, so it has none.

### 9.3 The check and the solver

- **4a to 4f (no npm source).** Each package has one version: the one in its directory or in the binary. The server **checks** the set: each range is satisfied, each required peer is present, no cycle exists. The first failure stops the start or the operation with a list of each failure, not only the first.
- **4g (npm source).** An operation can ask for a range of a package from npm (`ferrobase package install crm@^1.4`). The server **solves**: it finds versions of the asked packages and of their missing peers from npm that satisfy every range of the installed set. The solver is the crate `pubgrub`. The installed packages that the operation does not name keep their version. A solve that fails gives pubgrub's explanation as the error text (`no_solution`).
- The solver never changes the version of a package of the base set (origin `app`). The app repository decides them.
- The solver never picks a Rust package version: a Rust package has the one version that the binary has. When a missing peer is an available Rust package, the plan installs it.
- **A peer that moves with the operation.** The check uses the new manifest of each package that the operation changes, never its old manifest, and the old manifest of each other package. So two packages whose ranges hold each other can move together.

### 9.4 A binary upgrade

- At start, before it opens the database, the new binary checks the installed set against its own version and its Rust packages: each `ferrobase` range and each range on a Rust package. A failure stops the start (`peer_conflict`) and names the package, the range and the version. The old process continues (zero-downtime restart, master section 10).
- A Rust package of the new binary with a newer version runs its new migrations at start, as core does.
- A Rust package that the installed set has and the new binary lacks (a feature turned off) stops the start (`package_unavailable`). The operator uninstalls it first with the old binary, or turns the feature on.

## 10. Server code for each package

### 10.1 The bundle

- Each JS package with a server entry gives one entry to **one** Rolldown build of server code for the installed set. The output has one ES module for each package and shared chunks for npm modules that more than one package imports. The build is in the build output, under the build id, as in 3a.
- A file of package A cannot import a file of package B, also through a relative path or a link (`server_cross_package_import`). Packages meet only through collections, registries and (in 2d) RPC.
- The build gives each package its own instance of the module `ferrobase:server`. A resolve hook turns `ferrobase:server` in a file of package `crm` into the external `ferrobase:server/crm`. The Rust module loader makes one instance of the declarations for each package name, and each function of that instance carries the package. So the package of a registration, a primitive call or a log line comes from the module, never from text that JS gives.
- The pool loads every package module into each runtime, in dependency order. A load of one package that fails refuses the whole generation, with the package in the error. A refused generation never serves (3a, section 7.2).
- The call runtimes of part 3a load all package modules at each call. Section 24, risk 2 has the cost.

### 10.2 The registration table

- Each registration of the table of 3a (hooks, routes, jobs, cron, registries, listeners) has a `package` field. The table hash covers it.
- Two registrations of one name in one package are refused as today. The same name in two packages is two registrations.
- A job is enqueued by its short name and runs in its package. `_jobs` gets the column `package`, and the unique key of a waiting job is `(package, name, key)`. An enqueue from package A cannot name a job of package B.
- A route of package `crm` answers at `/api/crm/<path>`. The router of `routes_http.rs` dispatches on the first segment and then matches the path in the routes of that package, with the matcher of 3b.

### 10.3 Hooks on collections of other packages

- A package can give hooks for its own collections, for core collections, and for the collections of its required and optional peers.
- On one collection, the hooks of one kind run in **package order**: the owner of the collection first, then the other packages in dependency order, then name order. Inside one package they run in registration order, as today.
- A `guard` or a `before` hook of a dependant can reject a write to the collection of its peer. This is the point of the hook. The rejection names the package in the log.

### 10.4 Registries

- The catalogue is the union of the core registries and the registries of the installed Rust packages. The binary makes it at each start and at each operation (3c, build note 1: the catalogue is a value that the binary gives).
- A registry that a Rust package declares has a name that starts with `<package>.` (`mail.inbound`, `dav.calendars`). A core registry has no package part, as in 3c.
- A JS package can give an entry to a core registry, and to a registry of a required or an optional peer. An entry to a registry of a package that it does not name is refused (`registry_not_a_peer`), also when that package is installed.
- An entry to a registry of an optional peer that is not installed is dropped at load with the `info` line `registry_peer_absent`. Without this rule, a package with an optional integration could not load where the peer is absent.
- **Cardinality.** `One` means at most one entry **for each package** (3c). With many packages, a `One` registry can have one entry from each package. A consumer that needs one entry in all needs a new cardinality, `OneInAll`, added when a consumer needs it.
- A registry result carries the package of its entry, so a consumer can name the package in its log and its answer.

### 10.5 Types for each package

- `ferrobase types` writes `ferrobase-env.d.ts` and `ferrobase-fields.ts` in the `server/` directory of each package (they were in `<app>/server/`). The file of package A lists the schemas of A, of the core and of A's peers, and no others. So `tsc` refuses a reference to a collection that A cannot address.
- A Rust package publishes its `schema.ts` in an npm package (`@ferrobase/<name>-schema`), so client code and dependants get its types. Section 12.3.

### 10.6 The seat rule (plan 2026-12-22 seat-refusal, G62)

- `hooks.beforeSeat(run)` registers a seat rule (registration kind `seat`, `RegistrationKind::Seat`). It names no collection. It runs before each insert or update of `users` that gives a row a seat, in the transaction of the write (auth spec 1c, section 6b).
- Any package can register one. The seat rules of all packages run in registration order, in one list of the generation (`HookTable::seat`); the first refusal wins and the rest do not run.
- The rule is pure: each request to the transaction is refused (`unavailable_here`), and so are `db`, `kv`, `jobs.enqueue`, `secrets`, `tokens`, `codes`, `fetch`, `mail`, `push`, `files` and the timers. `config` (`pkg.<package>.<key>`) and `log` work, so a cap comes from a setting of the package.
- `throw reject(code, message)` gives `seat_refused` with the message; each other end gives `seat_check_failed` (fail closed).
- A bundle with a seat rule gives its own session to each write with an insert or update of `users`, and a real lease to each `db.transaction`, so the rule runs on the session of the write. A write with no session takes a seat session from the code source of the database; the binary attaches the pool at each backend start and the live code of `serve`, both held weakly.
- **Later (plan seat-refusal, L1 / R10).** A Rust package cannot register a seat rule. The data layer takes any `ServerCode`, so a later Rust registration (a `ServerCode`, or a hook of `RustPackage`) needs no change of the auth paths.

## 11. Directory layouts

### 11.1 The app repository **[hard]**

```
<app>/
    package.json            # "ferrobase": { "packages": ["mail", "@acme/ferrobase-crm"] }
    app/                    # the shell's own client routes (One file routes)
    users.ts                # optional: the extra fields of the built-in collection users
    migrations/             # the app's own migrations: only the extra fields of users
    packages/
        notes/
            manifest.ts
            schema.ts
            migrations/0001_init.sql, 0002_tags.sql, 0002_tags.data.ts
            server/index.ts, server/ferrobase-env.d.ts, server/ferrobase-fields.ts
            seed.ts
            routes/         # client routes, mounted at /notes/
            settings/       # settings screens
            help/<id>.md
```

- Each directory of `packages/` with a `manifest.ts` is a package of the base set, of source `local`. A directory with no `manifest.ts` is an error (`manifest_missing`): a package that has no manifest is a mistake, not a choice.
- `ferrobase.packages` in `package.json` lists the other packages of the base set. An entry with `@` or `/` is an npm package that the developer installed into `node_modules` with the package manager of the app. A bare name is a Rust package of the binary.
- `<app>/server/` is removed. Its code moves into the server entry of a package. The example app's `server/` moves to `example/packages/notes/server/`.
- `users.ts` declares the extra fields of `users`; `ferrobase migrate generate --package app` writes their migrations into `migrations/`; the ledger owner is `app`; built-in files run first, then the app files, then the packages. An app file may only add or drop its own columns of `users` (`app_file_refused`). The name `app` is reserved, so no package has it. The main README has the section "Extra fields of users".

### 11.2 The data directory

```
<data>/packages/
    store/sha512/<aa>/<bb>/<hex>/    # one unpacked npm tarball, read-only (4g)
    sources/<name>/<version>/        # a link to the store entry of an operator package
    ops/<operation id>/              # the build output of an operation in progress
```

- The store is content-addressed by the SHA-512 of the tarball, in two levels of directories, as the blob store of 1e-2 is. **[hard]**
- An entry is written to a temporary directory, checked, and renamed into place. A reader never sees a part.
- A store entry that no lockfile row names is deleted by the trim of the store, at the end of each operation.

## 12. Rust packages

### 12.1 The model

- A Rust package is a crate that the binary links. The crate depends on the library crates of the core (`ferrobase-data`, `ferrobase-js`, `ferrobase-config`) and on nothing of the binary crate.
- Each Rust package is behind a cargo feature of the binary, `pkg-<name>`, on by default. A build with `--no-default-features` has no Rust package. So an operator who does not want a protocol in the binary turns it off.
- The binary has one list of its Rust packages, in one file (`crates/ferrobase/src/rust_packages.rs`), each line under its feature. This is the one place that names a package, as the composition root. The core crates name no package (ruling 21).
- A compiled-in Rust package is **available**. It is installed only when the base set names it, when a peer of an installed package needs it, or when an operator installs it. An instance that does not use mail has no mail tables.

### 12.2 The trait

```rust
pub struct PackageDecl {
    pub name: &'static str,
    pub version: &'static str,                          // the crate version
    pub description: &'static str,
    pub peer_versions: &'static [(&'static str, &'static str)],  // only Rust packages
    pub schema: Option<&'static str>,                   // compiled schema JSON, embedded
    pub migrations: &'static [EmbeddedMigration],       // name and SQL text, embedded
    pub private_tables: &'static [&'static str],        // each `_<name>_…`
    pub registries: &'static [RegistryDecl],            // 3c; each `<name>.…`
    pub config: &'static [KeyDecl],                     // `pkg.<name>.…`
    pub secrets: &'static [KeyDecl],
    pub required: &'static [&'static str],              // keys that make it active
    pub listeners: &'static [ListenerDecl],             // names; the core binds them
    pub top_level_paths: &'static [&'static str],       // such as `/.well-known/caldav`
    pub exact_paths: &'static [&'static str],           // of `top_level_paths`; each takes only itself (plan mail-2, ruling 62)
    pub capabilities: Capabilities,                     // for the operator's view (section 16.4)
}

pub trait RustPackage: Send + Sync + 'static {
    fn decl(&self) -> &'static PackageDecl;
    /// The routes below `/api/<name>/` and the declared top-level paths.
    fn router(&self, cx: &PackageContext) -> axum::Router;
    /// Starts the services of an active package. Gets the bound listener sockets.
    fn start(&self, cx: PackageContext) -> BoxFuture<'static, Result<PackageHandle, PackageError>>;
    /// A seed, deterministic (section 15). Optional.
    fn seed(&self, cx: SeedContext) -> Option<BoxFuture<'static, Result<(), PackageError>>> { None }
}
```

- `PackageContext` gives the database with the authority of the package (section 16.2), the pool (to call registries), the settings and secrets of the package, the TLS certificates (1e-8), a change stream of the package's own collections (the capture of 1a), the log span with `package`, and the file store.
- `PackageHandle` stops the services. The binary stops them before a swap that changes the package and at the end of the process.
- The trait is an interface of the Rust library, not a public format. It can change with a release of the binary.

### 12.3 The schema of a Rust package

- A Rust package keeps its `schema.ts` in its crate. A build step of the crate is not used: the compiled JSON is a checked-in file, and a test of the crate evaluates `schema.ts` with the schema bundle of part 1a and requires the same JSON. The binary embeds the JSON and the migration files with `include_str!`.
- So the binary never runs QuickJS to know a Rust package's schema, and the client and the dependants get its types from the same `schema.ts`, published as `@ferrobase/<name>-schema`.
- The collections of a Rust package are normal collections: they sync, they have rules, hooks of dependants can be on them, and dependants can reference them.

### 12.4 Active and inactive

- An installed Rust package is **active** when each key of its `required` has a value from some source. Else it is **inactive**.
- An inactive package has its tables and its registries. So a JS package that depends on it loads and can read its collections. Its routes answer 503 with the code `package_inactive` and the list of missing keys. It binds no listener and starts no service.
- The server decides at each start, and each `info` line `package_state` names the package, the state and the missing keys. A setting changes at a restart (1e-1), so the state changes at a restart. A secret set through the control socket does not start a package; the answer of `config secret set` says that a restart is necessary when the key is in a `required` list.
- This is "off until configured": a cargo feature that is on by default, a package that is installed only when it is named, and services that start only when configured.

### 12.5 Private tables

- A Rust package can make tables that are not in its schema. Each name is `_<name>_<table>` and is in `private_tables`. The schema check of 1a ignores them; the runner refuses a private table that the list does not have.
- Server code (JS) cannot read or write a private table, by records or by raw SQL. The authorizer of part 1c gets each private table of each installed Rust package, as it has the private auth tables. Rules cannot name them.
- The Rust package reads and writes them through its `PackageContext`, which marks its statements with the scope of the package, as the auth scope of 1c does.

### 12.6 Routes, top-level paths and listeners

- The routes of a Rust package are under `/api/<name>/`, as for a JS package.
- A Rust package can also declare top-level paths, such as `/.well-known/caldav`, `/.well-known/carddav` and `/dav/`. The binary refuses a start where two packages declare overlapping paths or a path overlaps a core path (`path_conflict`). A JS package cannot declare a top-level path.
- A Rust package declares listener names (`mailproto.imaps`, `mailproto.smtp`). The operator binds them with the key `listeners.bind` of part 3c (`mailproto.imaps`, or `mailproto.imaps=127.0.0.1:1143/plain`). The core binds the socket and gives it to the package at `start`, so the socket passing of the zero-downtime restart covers it. A JS listener of part 3c has the name `<package>.<name>` and the same bind key.

### 12.7 Replacing a Rust package

- An operator can turn a Rust package off: with its cargo feature, or by not installing it. Then an app can install a JS package that does the same work under another name.
- A JS package cannot take the name of a Rust package of the binary (section 6.1). So a dependant that names `mailproto` gets the Rust package, never a stranger.
- A virtual name that more than one package can supply is not in sub-project 4 (section 23, item 6).

### 12.8 The first Rust packages

These are the owner's decisions of 2026-12-14, recorded as given:

- **`mailproto`** (SMTP receive and IMAP) and **`dav`** (WebDAV, CalDAV, CardDAV) are Rust packages with a generic interface. Each can be turned off or replaced.
- Each declares registries (the app code that it calls, such as the handling of an inbound mail and the access to an address book), routes or listeners, its own tables and migrations, and hooks for app code. It has a cargo feature, on by default, and is off until configured. It owns its store schema.
- The crate `ferrobase-mail` today holds the **outbound** mailer of part 1e-3, a core service. The owner named the inbound package `ferrobase-mail`. Section 23, item 3 has the name question: the crate is `ferrobase-pkg-mailproto`, package `mailproto` (owner decision 2026-12-21).

### 12.9 The test package

- The feature `test-support` adds the Rust package `fbtest`: one collection, two migrations, one private table, one function registry `fbtest.echo`, one data registry, one setting, one required secret, one listener name, one top-level path and a seed. Tests of sub-parts 4b to 4d use it. It is never in a product build.

## 13. Operations

### 13.1 The kinds

| Operation | Origin | What starts it |
|---|---|---|
| Base set change | `app` | A start of `serve` whose app directory gives another base set than `_packages` (a deploy). Also `SIGHUP` (3a) |
| Install, upgrade, downgrade, uninstall | `operator` | `ferrobase package install|upgrade|downgrade|uninstall` through the control socket (section 17) |
| Binary change | `rust` | A start of a binary whose Rust packages have other versions (section 9.4) |

An operation can change many packages. A deploy that adds one package and upgrades another is one operation.

### 13.2 The steps of an install or an upgrade

1. **Plan.** Read the sources. Check or solve the versions (section 9.3). Check the manifests. List the migrations to run, the grants that are missing, the native modules that change, and the data that a downgrade or an uninstall removes. `--dry-run` stops here and prints the plan.
2. **Fetch.** Put the files of each new version into the store (4g) or read them from the app (local).
3. **Build.** Build the web bundle, the native bundles of the platforms that `serve --native` serves, and the server bundle, into `<data>/packages/ops/<id>/`. A build failure stops the operation.
4. **Load.** Load the new server bundle into a **full new pool** against the new schema in memory: every write runtime and every shared thread loads it (3a). A refused bundle stops the operation.
5. **Back up.** Make the database backup before a migration (1e-6).
6. **Migrate and swap.** Take the writer. Writes of clients wait. In one transaction: run the migrations of each package in order (section 8.3), the data steps, the clean-up of uninstalled packages (section 13.4), and the writes of `_packages` and `_package_lock`. Check the shape of the tables against the new schema. Commit. Then, still with the writer, swap the generation: the schema, the pool, the static site and the catalogue, together. Release the writer.
7. **Publish.** Release the native bundles to the OTA store (5c, `Store::release`). Close each client socket of the old generation with 4005 (section 13.6). Drain the old pool with the deadline of 30 s (master section 6), then drop it.

### 13.3 Atomicity and rollback

- A failure in steps 1 to 5 changes nothing that a client sees. The new pool and the build output are dropped.
- A failure in step 6 before the commit rolls the transaction back. The old generation keeps serving, and the writer is released.
- The swap in step 6 only replaces values that step 4 made ready. It does no I/O and runs no code of packages, so it cannot fail in a way that leaves half a swap. This replaces step 7 of the master spec, where a failed swap restores the backup (ruling 25).
- A failure in step 7 (an OTA release) is logged as an error and the operation ends as `done_with_errors`. The server serves the new generation. The release can be done again with `ferrobase ota publish`.
- The backup of step 5 is for the operator: a data loss that the plan showed, or a fault that a test did not catch. Its path is in the operation's record.
- A crash during step 6 is a crash in a migration transaction: SQLite rolls it back at the next start. The next start sees the operation `running` in `_package_ops` and marks it `interrupted`. A base set change runs again at that start; an operator operation does not.
- **The time of the hold.** Writes wait while the migrations run. The data step limit of 3b (`--migration-step-limit-ms`) bounds each step. The plan shows the count of rows of each table that a migration changes, so an operator sees a long hold before it happens.

### 13.3a The build hook

A package can register one function with `hooks.build` (G67). It is a registration of the server code, not a manifest key.

- It runs when `_package_builds.build_id` of the package is not the `buildId` of the build: at a start before the socket binds and before jobs and cron, and after the swap of a `SIGHUP` reload or a live operation.
- It runs in one transaction with full authority. The done-mark commits in that transaction.
- A failure stops nothing: no mark, the event `build_hook_failed`, and the next start runs it again. No gate holds requests after a swap.
- An uninstall deletes the row of the package.

### 13.4 Uninstall

1. The plan refuses when an installed package has the package as a required peer (`package_required_by`, with the names). An optional peer does not stop it.
2. The plan lists each object that the package owns (section 8.1), with the count of rows of each table, and each row of the core that points to it.
3. Steps 3 to 7 of section 13.2 run, with these writes in the transaction of step 6:
   - drop each FTS table of the package (with `SearchEngine::names(table).drop`, 1d), then each trigger, each index and each table that the package owns;
   - delete its rows of `_kv`, `_cron`, `_route_codes`, `_jobs` (each state), `_file_refs` (by collection; the files become unattached, and the file trim of 1e-2 frees them), `_tombstones` (by collection), `_migrations`, `_package_lock` and `_packages`;
   - delete its secrets from `_secrets` (`pkg.<name>.*`).
4. The data is gone after the commit. The backup of step 5 holds it.

Uninstall does not run down steps (master section 7): a drop of the owned objects is more reliable. Because the owner of an object comes from its name, an uninstall works also when the files of the package are gone, for example a Rust package whose feature is off (with `ferrobase package uninstall <name> --files-gone`).

A setting of the package in the configuration file stays. It becomes a warning (section 7.3).

### 13.5 Downgrade

- A downgrade installs an older version. The migration files of the older version must be a prefix of the applied files of the package: the same names and the same checksums (`downgrade_diverged` else).
- The applied files after that prefix run down, newest first, from the down text in the ledger (section 8.4). Packages run in reverse dependency order.
- A downgrade needs `--allow-data-loss` when a down drops a column or a table that holds rows. The plan lists them.
- **A deploy of an older app, or an older binary.** At start, a package whose installed version is above the version of the base set (or of the binary) stops the start with `package_ahead`. `serve --allow-downgrade <name>` runs the downgrade as a base set change. This needs the down text of section 8.4, because the older files do not have the newer migrations.

### 13.6 Clients of an old generation

The master spec says that after an upgrade the server refuses an old client. Part 5c gave this to sub-project 4.

- **Protocol version 7.** `hello` gets `schemaVersion` (the schema version that the client's bundle was built with) and `build` (the build id of a web bundle, or the update id of a native bundle). **[hard]**
- At a swap, the server closes each socket with the new close code **4005** (`generation_changed`). The client does not reconnect with the old bundle: a web tab reloads, a native app runs the OTA `check()` of 5c and then reloads.
- A `hello` whose `schemaVersion` differs from the current one is refused with 4005. A `hello` whose `build` names no current build of its platform is refused with 4005 only when the server has a release for that platform and fingerprint; else it gets the 426 path of 5c at its next OTA check.
- `ferrobase dev` does not refuse: it has its own reload (5d, 5e).
- A server-only change (no schema change, no client change) still gives a new build id. The clients reload one time. This is simple and safe: a client never runs against server code that it was not built with.

### 13.7 The record of operations

`_package_ops` holds one row for each operation: `id` (ULID), `kind`, `plan` (JSON), `state` (`planned`, `running`, `done`, `done_with_errors`, `failed`, `interrupted`), `error` (JSON: code, step, message), `backup` (the path), `started_at`, `ended_at`, `actor` (`cli`, a user id, or `start`). The log lines of an operation have its `operation` id, and the log database of 1e-4 keeps them. Sub-project 7 serves both. One operation runs at a time; another gets `operation_running`.

## 14. Client code for each package

### 14.1 Routes

- The build makes the route tree from the shell's `app/` directory and from the `client.routes` directory of each package, mounted at `/<package>/`. The rules of One's file routes (5a) apply in each directory.
- The app can set the mount directories with `ferrobase.packageRoutes` `{ "dir", "publicDir" }` of its `package.json` (plan 2026-12-22 package-mounts). With `dir` `a/(app)`, the route key of `packages/<p>/routes/x.tsx` is `app/a/(app)/<p>/x.tsx`: the page is `/a/<p>/x`, and the layouts of `app/` down to `app/a/(app)/` wrap it, as they wrap a shell file with that key. With `publicDir` `p`, the route key of `packages/<p>/<publicRoutes>/y.tsx` is `app/p/<p>/y.tsx`: the page is `/p/<p>/y`, with the layouts of `app/` down to `app/p/` and no layout of `dir`. A package with public routes in an app with no `publicDir` is a build error (`route_public_dir_missing`).
- A route of the shell whose URL path (groups left out) is the mount path of a package (`/<dir path>/<package>`, `/<publicDir path>/<package>`, or `/<package>` with no `dir`) or is below it is a build error (`route_conflict_package`). So a package mount never hides a route of the shell.
- A route file of a package can import files of its package, `@ferrobase/client`, npm modules, the published schema of its peers, and the entries of its peers by npm name (section 14.4). It cannot import a file of another package by a relative path, by a link, or by a bare name that resolves through `node_modules` (`client_cross_package_import`).

### 14.2 The package registry of the client

- The build gives the virtual module `ferrobase:packages`. It exports the list of installed packages that have client parts: name, version, `mount` (the URL path of the routes, or `null`), `publicMount` (the URL path of the public routes, or `null`), `nav`, `settings` (each component as a lazy import), and help topics (the front matter, and the text as a lazy import).
- The client shell reads it to make the navigation, the settings screens and the help hub. The shell of Ferrobase does not name a package.

### 14.3 Native modules

- `nativeModules` lists the npm names of the native modules that the package's client code needs. Each must be a dependency of the app's `package.json` (the store binary links them), else the build fails (`native_module_missing`).
- The native build writes the list of the binary's native modules into `native.json` (it is an input of the fingerprint already).
- The plan of an operator operation compares the native modules of the new set with the list of the current release. A new module is refused (`native_modules_changed`) unless the operator gives `--new-store-binary`. Then each phone with the old binary gets "update the app" (426, 5c).
- An operation changes the bundle id and the update id of each platform. The OTA release of step 7 makes the new bundle the one that the server names.

### 14.4 Imports between packages (plan 2026-12-22 package-imports)

Ruling 17 is reversed (owner, 2026-12-21). A package can import the published modules of a peer, on the client and on the server. Research: `prep/package-imports.md` of the control folder. Spike: section 14.4.9.

**14.4.1 Publish.** The `exports` field of the package's `package.json` is the one map of public entries (TinyCld review 2026-12-22: one source of truth for Ferrobase, TypeScript and the other tools). The manifest has no `exports` key.

```json
{ "name": "@acme/notes", "exports": { "./lib/*": "./lib/*.ts", "./ui/*": "./ui/*.tsx", "./forms": "./forms/index.ts" } }
```

- One map serves the client build and the server build, so a module that both need has one home.
- A key is `.` or starts with `./`; a target starts with `./`. A key and its target can each have one `*`, which matches any text, `/` included (the rule of Node). An exact key wins over a pattern; of two patterns, the longer text before `*` wins.
- A target is a string, an array of strings (Ferrobase tries each in turn, as `tsc` does), or a conditions object. Of a conditions object Ferrobase reads `import`, then `default`, and ignores `types`, `require` and `node`. Any other condition is `package_exports`.
- A `null` target keeps a path private (the rule of Node): `"./client/internal/*": null` beside `"./client/*"`. The key is matched as any other key (an exact key first, then the longer text before `*`), and an import that it matches is `package_export_missing`, with the text of a path that the map does not export. A key whose conditions give no target acts the same. In an array, a `null` is skipped; in a conditions object, a `null` gives no target for that condition, and Ferrobase reads the next condition. A self-import (14.4.2) reads no `exports`, so it still reads such a file. `ferrobase types` (14.4.6) gives a key with a `types` target and no other target that `types` target in `paths`: a type-only import is erased before the build (14.4.4), so it still type-checks. It gives a key with no target of any kind (a `null`) a `paths` entry to `__ferrobase_not_exported__.ts` in the package directory, a file that no package has: TypeScript takes the `paths` pattern with the longest prefix, so `tsc` reports "Cannot find module" for the private path, as the build refuses it.
- A target with a source extension (`.ts`, `.tsx`, `.js`, `.jsx`, `.mjs`) names that file. On the client a platform file of the same stem wins (`card.web.tsx` over `card.tsx` on web), as for any app file. A target with no extension resolves to the file with the platform and source extensions, then to `index` in a directory of that name. The file wins over the directory.
- Only entries are public. An entry can import private files of its own package. A package with no `exports` field publishes nothing to its peers.
- The `schema` of a package stays an implicit client entry, as today.
- A target outside the package, a key or target with more than one `*`, or a bad shape is `package_exports`, at the load of the package set. A pattern that matches no file is no error; a missing target is an error at the import (`package_export_missing`).
- Ferrobase reads `package.json` at each load of the package set (start, operation, and a change in `dev`). For an npm package it is the file of the tarball in the store.

**14.4.2 The name.** An import names the peer by its npm name: `<npm name>/<entry>`.

- The npm name of an installed package: the npm source of an npm package, or the `name` of the `package.json` of a local package. A local package that is imported by name needs a `package.json` with a `name`.
- The npm name of an absent optional peer: `peerSources` of the importer. A `?optional` import of a peer with no `peerSources` entry is `package_import_unknown`, also when the peer is installed.
- Two installed packages with one npm name are `package_npm_name_taken`.
- The build resolves the name by this map, never by `node_modules`. So an operator package, which has no link in `node_modules`, resolves too.
- A package that imports itself by its own npm name reads any of its own files (no `exports` needed).

**14.4.3 Who can import what.** In a client file and in a server file (seed and data steps too) of package B:

| Import | Legal when | Else |
|---|---|---|
| `<A>/<entry>` | A is a required peer of B (a key of `peerVersions`, not in `optionalPeers`) | `package_not_a_peer`, or `package_import_optional` when A is optional |
| `<C>/<entry>?optional` | C is in `optionalPeers` of B | `package_import_unknown` |
| a relative path or a link into another package | never | `client_cross_package_import`, `server_cross_package_import` (as today) |

- An entry that the map of the peer does not give is `package_export_missing`.
- **Server: pure modules only.** The check is made for each import in a server file, not for the map: a wildcard can cover client-only files, and only a server import of one of them is an error. The import closure of the entry that a server file imports must not reach `ferrobase:server`. Else the build fails with `package_import_not_pure`, which names the path from the entry to the module that imports `ferrobase:server`. So code of A never runs with the instance of A for a call of B, and a server export gives no rights of A to B.
- A pure module of A that more than one package reaches is in a chunk `chunk-<hash>.js`, which has no package instance. A chunk `<package>_<hash>.js` still holds only modules that one package reaches.
- The shell (app files outside `packages/`) imports installed packages as today: no map judges its plain imports. For `?optional` it uses section 14.4.5. A plain import in the shell of a package that `ferrobase.optionalPackages` names is `package_import_optional`, also when the package is installed: the shell imports such a package only with `?optional`.

**14.4.4 The optional import.**

```ts
import calendar from '@acme/calendar/api?optional'
const useEvents = calendar ? calendar.useEvents : () => []
```

- Types only: `import type { X } from '@acme/calendar/api'`, or an import whose names are all `type`, needs no `?optional`. The build drops it before the import rule, so it needs no installed peer at run time.
- Only a default import. The value is the namespace of the entry, or `undefined` when C is not installed. A named import, `import * as`, a re-export, or `import()` with `?optional` is `package_import_optional_form`.
- Presence comes only from the set of installed packages. A C that is only in `node_modules` (a dev dependency) is absent.
- C installed: the build makes the import `import * as calendar from '<file of C>'`, and replaces each presence test of the binding with `true`, so tree shaking keeps only the members in use (spike: a presence test on a namespace keeps all its exports).
- C absent: the binding is `undefined`. Nothing of C is in the output.
- Permitted uses of the binding: a member with a fixed name (`calendar.x`, `calendar?.x`, and in JSX `<calendar.Picker />`), and a presence test (`calendar ? … : …`, `if (calendar)`, `!calendar`, `calendar && …`, a comparison with `undefined` or `null`). `calendar || …` and `calendar ?? …` are not permitted: their value can be the namespace itself, so the build cannot replace them with `true` and cannot see the members (write `calendar ? calendar.x : fallback`). Any other use (`const { x } = calendar`, `calendar[name]`, an argument, a re-export, an assignment) is `package_import_optional_use`. The member names are then always known to the build.
- **The member check.** For each member of an optional import, and of an `import * as` of a peer entry, a name that the entry does not export is `package_export_missing`, on web, native, dev and server. The build checks it itself, from the export list of the entry, because Rolldown gives only a warning and the second run with shims loses it (spike). An entry with CommonJS exports, or `export *` from CommonJS, is not checked.
- Install or uninstall of C builds the client and server again (section 13.2). The value is constant for one bundle.

**14.4.5 The shell.** The key below is optional. Only a `?optional` import in the shell needs it; no other part of the build reads it, and the shell never has to name a package. The app declares the packages that the shell imports with `?optional` in its `package.json`:

```json
{ "ferrobase": { "optionalPackages": { "calendar": "@acme/calendar" } } }
```

- The key is the package name; the value is its npm name. A `?optional` import in the shell of an npm name that the list does not name is `package_import_unknown`, also when the package is installed. An installed package with another npm name than the list gives is `package_npm_name_taken`.
- The rules of 14.4.4 apply.

**14.4.6 Types and tools.** `ferrobase types` writes, for each package with an `exports` peer or a `?optional` import, and for the shell:

- `tsconfig.ferrobase.json` with `paths` for each peer entry, with explicit extensions (`"@acme/notes/ui/*": ["<dir>/ui/*.tsx", "<dir>/ui/*/index.tsx", …]`). The package's `tsconfig.json` loads it with `extends`. tsc, the editor, eslint `import-x` and vitest (`resolve.tsconfigPaths`) then find a peer with no link in `node_modules`.
- For each `?optional` import of an installed C: `declare module '<import>' { const m: typeof import('<npm name>/<entry>') | undefined; export default m }`. For an absent C it writes no `typeof import` (with `skipLibCheck` a failed one becomes `any` in silence); B gives its own declaration, else a catch-all `declare module '*?optional'` with the type `unknown` makes each use an error.
- `@ferrobase/client/vite` exports a vite plugin for unit tests that gives the same value as the build for `?optional` imports, from the installed set that `ferrobase types` writes.
- Tools that need set-up: eslint-plugin-import needs `ignore: ['\\?optional$']`; biome `noUnresolvedImports` (off by default) reads `paths` only from `tsconfig.json` itself.

**14.4.7 Dev.** A change of a package's `package.json` (`name` or `exports`), or of the package set, is a full build. A change of a file of A updates the screens of B by Fast Refresh, as for any app file.

**14.4.8 Versions.** A peer upgrade that removes an entry, a named export, or a member that a peer uses fails at the build of the operation, before the migration. Only the outputs that the operation builds are checked. An operation with no running server builds only the server bundle at step 3, so a removed client-only export shows at the next client build (the next start). Without `--native`, an export that only native files use is not checked until the next native build.

**14.4.9 Spike (2026-12-22).** Tools: TypeScript 5.9 and 7.1, vite 8.4, vitest 5.1, biome 2.6, eslint 10 with import-x 4.20. Rolldown 1.3.2.

- tsc follows each entry of an array target in `package.json` `exports`; vite, Node and import-x take only the first. So a map that other tools read too gives one target with an extension for each key (`"./ui/*": "./ui/*.tsx"`), and the generated `paths` carry explicit extensions.
- vite drops an unknown `?optional` query and gives the default export (`undefined`) of the file: silently wrong without the plugin.
- `typeof import` of an absent module is `any` with no error under `skipLibCheck`.
- Rolldown reports `IMPORT_IS_UNDEFINED` (a warning) for `ns.gone`, `ns?.gone`, `ns.gone()` and `ns?.gone?.()`; with shims it reports `SHIMMED_EXPORT`, which the build drops.
- A presence test on a namespace keeps all exports of the module; a constant test keeps only the used ones.
- Rolldown puts modules with the same set of reaching entries in one chunk, and does not merge a common chunk of two package entries into one of them. A pure module of A that only B reaches is inlined into `B.js`.

**14.4.10 The border between server code and client code (plan 2026-12-23 wrong-side-imports, G77).** The border holds in both directions. Each refusal names the importer and the whole import chain from the start.

- **Client to server: `server_code_imported`** (web and native builds). Server code is each file under the `server/` of a package, and each file of the package that its server entry, its seed or a data step imports by a relative path, at any depth. `import type` and `export type … from` are no import for this walk. The walk does not go into a `client.only` folder. An inline type import (`import { type X } from`, `export { type X } from`) is followed: the server build keeps it as a bare import, so the file runs on the server. When a file is server code only through such an import, the error has a hint: write `import type` (or `export type`). A relative value import of a `shared/` file from server code makes that file server code (Q14; a later key for shared folders can change this). An import of `shared/` by the npm name of the package is not followed.
- **Server to client: `client_code_imported`** (server build: entry, seed, data steps and stored step modules). Client code is:
  - the modules `react-native`, `one`, `ferrobase:packages` and `react-dom`, each with its submodules (ruling 1). `react-dom/server`, `react-dom/static` and their `server.*` and `static.*` forms stay allowed (Q13), and so do `react` and its submodules. A file of the npm package `react-dom` is not judged (ruling 3a): its `server` files `require("react-dom")`.
  - each file in a `client.only` folder of a package (section 5.2), of the own package or of a peer, by each path: relative, a tsconfig alias, the own npm name, through `shared/`, `export * from`, and a peer entry by npm name (also when its `exports` give it, and with `?optional`). The rule judges the canonical file, so a link cannot hide a client file (ruling 4).
  - each file in a folder of the app's `ferrobase.clientOnly` (Q11).
- The build judges each import at resolve time, before the target loads (G4). So `client_code_imported` comes before a parse error of the target ("Flow is not supported"), before `server_node_builtin`, and before `unresolved_import` for a module that is not installed.
- Each importer of the server graph is judged, an npm module too (ruling 3). A `require()` in a `try` block counts: an npm module that does `try { require('react-dom') } catch {}` is refused.
- `import type` and `export type … from` are always no import for this rule (ruling 8). `import { type X }` is also no import for a fixed client module, a relative path, or the npm name of a package of the app: the build blanks it. `export { type X } from` is no import only for a fixed client module or a relative path. In all other cases, the build can refuse the form (fail closed), so write `import type` or `export type`. A value import whose names are used only as types is a value import (ruling 9).
- Other view libraries (`react-native-web`, `expo-*`, `lucide-react-native`) are not in the list: they fail as before or build (ruling 19).

### 14.5 Client slots (plan 2026-12-22 client-slots, G32)

- **Declare.** `client.slotTypes: { '<name>': '<path>#<Type>' }` declares the slot `<package>.<name>`. `<name>` matches `^[a-z][a-zA-Z0-9]{0,63}$` (the name rule of RPC names and registries). `<path>` is a file of the package (the rule of a settings `component`, no hidden part and no empty part: `a//b` and `a/` are refused). `<Type>` is an exported type of that file, `^[A-Za-z_$][A-Za-z0-9_$]{0,127}$`. At most 64 slots. Only packages declare slots: the app has no slot.
- **Give.** `client.slots: { '<definer>.<name>': <entry> | <entry>[] }`, with `<entry>` = `'<path>'` or `{ module: '<path>', order?: <int> }`. At most 64 keys, and 1 to 16 entries for a key (an empty list is refused). A path given two times in one key is refused. `order` is −1 000 000 to 1 000 000, default 0. A key `app.<name>` is refused. A bad key or value is `manifest_client`. The compiled manifest always writes `slotTypes` and `slots`, each entry as `{ module, order }`.
- **Who may give.** `<definer>` is the package itself, a required peer or an optional peer. Else `slot_not_a_peer`. An installed definer that does not declare `<name>` is `slot_unknown`, also one with no client part (a Rust package with no companion: `ClientPackage.absent_optional_peers` holds only the optional peers that are not installed); a required definer that is not installed is `slot_unknown` too. An optional definer that is not installed: the entries of that key are left out, and none of their files is in the build. The definer has no allow list: a package is trusted code (owner, S1). Each client build runs these checks over the set, in `PackagesModules::of`, and stops at the first entry in package name order.
- **Read.** `ferrobase:packages` exports `slots` (one key for each slot of an installed definer, an empty list when no entry) and `slot(name)` (the list, or an empty list for a name that no installed package declares, `__proto__` included). `slots` is a frozen null-prototype object; each list and each entry is frozen too. An entry is `{ slot, package, order, load }`; `load()` gives the module (`{ default }`), as a settings screen does. Order: `order`, then package name, then the place in the manifest. A package with only slot types or slot entries is not in `packages`.
- **Lazy.** Each entry is a lazy import of `ferrobase:packages/file/<package>/<path>`, with the purpose `Slot`: on web its own chunk, out of the first chunk; native and dev as a settings screen. An entry whose path does not resolve is `slot_entry_missing`, which names the file that declares the entry. A target in another package is `client_cross_package_import`; a target that is no script, outside its package or hidden is `file_refused`, as for a settings screen. A path that is both a settings component and a slot entry of one package gives `settings_component_missing`. In `dev`, a Create or a Delete of an entry file is a full build of the routes; an edit is a Fast Refresh.
- **Types.** `ferrobase types` writes `ferrobase-slots.ts` at the root of each package that declares a slot or gives an entry to an installed definer, and at the app root when an installed package declares a slot. A package file augments `interface SlotTypes` of `ferrobase:packages` with each slot of the package, of its required peers and of its installed optional peers, and checks each own entry of those slots with `<default export> satisfies <Type>`. The app file augments each slot and checks nothing. Each file loads the declarations of `ferrobase:packages` itself (`/// <reference types="@ferrobase/client/packages" />`), so a package that is a tsconfig project of its own (14.4.6) checks it too. A type file resolves as `<path>`, `.ts`, `.tsx`, `.d.ts`, `/index.ts`, `/index.tsx`; the import carries the resolved extension. An entry file resolves as `<path>`, `.ts`, `.tsx`, `.js`, `.jsx`, then `/index` with each of these; with none, the generated file imports and checks the first of `.web.tsx` and `.web.ts` and the first of `.native.tsx` and `.native.ts`, each that exists. A type file that does not exist is `slot_type_missing`, and the command then writes no file. An npm package gets no file. A file that is no longer due and has the generated first line is removed. `slot('x.y')` is typed by `SlotTypes` (`unknown` for a slot that no file declares). The file is a source file: commit it. `serve` without `--prebuilt` writes the files at start and only warns when it cannot. `build` does not check them (no build reads them).
- **Collections by name.** The virtual module `ferrobase:packages/schemas` exports `schemas` (also the default), a frozen null-prototype object. It holds, by package name, the default export of the `schema` module of each JS package with a schema and a client part. A client part is routes, nav, settings, help, slot types or slots. A server-only package has no `collectionByName` address (owner, S2). A `schema` file that does not resolve is `file_refused`. `createFerrobaseContext(connection, userId, { schemas, builtins })` gives `collectionByName(address)`. The address is `<package>/<collection>`, or `<collection>` for a built-in. `builtins` is a record of handles, default `ferrobaseSchema.collections`. An app with `users.ts` gives `{ ...ferrobaseSchema.collections, users: appUsers.users }`. A collection is read from `schemas[<package>].collections` with `Object.hasOwn`, never from the schema object itself: a `Schema` also has the keys `compiled` and `collections`. The result is the same collection object that `collection({ package, collection: handle })` gives, or `undefined` for an unknown address (also `ferrobase/<x>`, an address with more than one `/`, `__proto__` and `constructor`). `useCollectionByName(address)` is the hook. Access does not change: the rules of the collection decide.
- **Server.** Slots and `ferrobase:packages/schemas` are client only; server code that imports them fails the server bundle, as for `ferrobase:packages`. The server counterpart is G5 (registries); a slot name and a registry name have the same grammar and separate name spaces.

**Open items.**

- R1. Slots for a Rust package: `ClientDecl` has no slot fields, so the companion of a Rust package can neither declare a slot nor give an entry. A later, separate item.
- R2. A Rust package has no `collectionByName` address: its `ClientPackage.schema` is `None`, and the `@ferrobase/<name>-schema` npm package of 12.3 does not exist yet. The address comes with that package.

## 15. Seed data

Changed by plan 4d, see section 26.

### 15.1 The seed entry

```ts
import { defineSeed } from '@ferrobase/client/seed'

export default defineSeed(async (ctx) => {
    const ann = await ctx.users.create({ email: 'ann@example.test', role: 'admin', password: 'seed-password' })
    await ctx.db.insert('notes/notes', { id: ctx.newId(), owner: ann.id, title: 'First' })
})
```

- `ctx.db` is the record API with full authority. Hooks and validation apply (master section 7).
- `ctx.users.create` makes a user through the auth crate (a system write of 1c). `ctx.users.get(email)` reads a user that another seed made.
- `ctx.newId()`, `Date`, `Math.random` and `crypto.getRandomValues` are fixed (section 15.3). `fetch` and the timers throw (`unavailable_here`). `ctx.files.put(name, bytes)` stores a file.
- `ctx.mode` is `dev` or `test`. A seed can make more data for `dev`.

### 15.2 The order

- Core first (no seed today). Then each package in dependency order, then name order, as the migrations. A Rust package's `seed` runs at its place in the order.
- Each seed runs in its own transaction. A seed that throws stops the seeding, and the database is deleted. A half-seeded database is never kept.

### 15.3 Determinism

- **The clock.** The seed clock starts at `2026-01-01T00:00:00.000Z` (`seed.clock = fixed`, the default; `today` and a day `YYYY-MM-DD` start at 12:00 UTC of their day, see ruling 4 of plan 4d below) and moves 1 ms at each read. A test that needs another time sets the server clock with the control endpoint of the test server (sub-project 8).
- **The random source.** A ChaCha20 generator for each package, seeded with the SHA-256 of `ferrobase-seed/1/<package>`. `newId()` uses the seed clock and this source, so the ids of one seed are the same at each run.
- **The writer.** The seeds run on one write runtime, one at a time, so the commit order and the sequence numbers are the same at each run.
- `after` hooks and jobs that seeds enqueue run to the end before the snapshot is taken, in the order of the job table. A job that fails stops the seeding.
- A test of each sub-part checks that two runs give byte-equal row dumps.

### 15.4 The snapshot

- The key is the SHA-256 of: the binary version; the ledger (package, name, checksum of each migration, in order); the hash of the whole server bundle (seeds set off hooks and jobs, so their code is an input too); the version of each Rust package; and `ctx.mode`.
- After the seeds, the server makes a copy with the SQLite backup API (1e-6) and copies the file blobs. The snapshot is `<cache>/seed/<key>/` with `db` and `files/`. `<cache>` is `<app>/.ferrobase/cache` for `dev` and the test server, and it is in the app's `.gitignore` (the scaffold of sub-project 7 writes it).
- `ferrobase dev --seed` and each start of the test server copy the snapshot to the data directory. A missing snapshot is made first. Snapshots of other keys are kept up to 5, then the oldest is deleted.
- A copy has a new database id, as each restore of 1e-6 does.

### 15.5 The commands

- `ferrobase seed --data <dir> --app <dir>` seeds a data directory. It refuses a database that has a row in any package table or more than zero users (`database_not_empty`).
- On a data directory that is not a dev directory (no `dev` mark in `_meta`), `seed` also needs `--production-seed`. A seed then runs with `ctx.mode` `dev` and a warning line.
- `ferrobase dev --seed` restores the snapshot at the start of the dev session, also when the dev database has data: dev data is not precious, and the flag says so.

### 15.6 Seed dates (plan 2026-12-22 seed-dates)

A seed writes most dates relative to one anchor day, so the data stays fresh. A fixed date stays allowed.

- **The anchor** is the UTC day of the start of the seed clock (`seed.clock`): `2026-01-01` for `fixed`, the day for `today` and for `YYYY-MM-DD`. It is the same for each package of a run; it does not move with the ticks of the clock.
- **Midnight** is UTC midnight of the anchor day minus `seed.utcOffsetMinutes` (an optional sign and digits, from -840 to 840, default 0; the same input paths as `seed.clock`: `--set` of `dev` and of `test-server`, the env `FERROBASE_SEED_UTC_OFFSET_MINUTES`, `.env`, `[seed] utcOffsetMinutes` for `ferrobase seed`, and `ferrobase.seed.utcOffsetMinutes` in `package.json` as a number or a string). Another value stops the start with `invalid_config`, which names the key and its source. The offset is an input of the snapshot key.
- **A moment** is an interval from midnight: a sign, then `<n>d`, `<n>h`, `<n>m` in this order, each at most once, at least one, at most 6 digits each, at most 32 characters (`-1d`, `+10m`, `+1d10m`, `+2h30m`). Hours above 23 and minutes above 59 are permitted. A day is 24 hours. The value is the ms of a `date` field, always a whole minute. Any other text is an error.
- **A day** (`YYYY-MM-DD`, for a `text` field) is `{ days }` (|days| ≤ 3,660,000), `{ months, day? }` (|months| ≤ 120,000) or `{ years, month?, day? }` (|years| ≤ 10,000) from the anchor. `day` is 1 to 31 or `'end'`, by default the anchor's day; `month` is 1 to 12, by default the anchor's month. A day after the end of its month becomes the last day (29 February becomes 28 February in a common year). A field of another form, a value that is not an integer or is out of range, and a result year outside 1 to 9999 are errors.
- **The anchor argument** is `{ day, utcOffsetMinutes }` (`SeedAnchor`). Each call checks it: `day` a real `YYYY-MM-DD` from 1970-01-01 to 9999-12-31, the offset an integer from -840 to 840.
- **In a seed:** `ctx.clock` is a frozen object, built for each seed call from the `clock` of `SeedRunInfo`: `day`, `utcOffsetMinutes`, `at(interval, day?)` (`day` replaces the anchor day; the offset stays) and `dayAt(spec)`. A `RangeError` or `TypeError` of the shared module becomes the error `invalid_seed_date`. A Rust package reads `SeedContext::clock_day()` and `SeedContext::utc_offset_minutes()`; it has no `at` or `dayAt`.
- **In a test:** `at(interval, anchor)` and `dayAt(spec, anchor)` of `@ferrobase/client/seed` (with the types `SeedAnchor`, `SeedInterval`, `DaySpec`), for example with the `seed` of the ready line of the test server (`{"day","startMs","utcOffsetMinutes","env","key"}`; `server.seed` of `startServer`). They throw `RangeError` for a bad value and `TypeError` for a wrong type. The file is `client/src/seed-clock.js`. The engine embeds the same file as the module `ferrobase:seed-clock`, which only the runtime module can import, so the two cannot disagree when the app's `@ferrobase/client` has the version of the binary. No code of it reads a local time, a global or a prototype method when a function runs.
- **A later run** with a later clock gives new values, and `ctx.put` rewrites the dated rows that the seed owns. A run with the same clock and offset changes nothing.
- **Through a running server:** `ferrobase seed` on a directory that a server holds sends the op `seed.run`, which uses the `seed.clock` and `seed.utcOffsetMinutes` of the server's start, not the env of the command.

## 16. Security

### 16.1 The trust model

Part 3a says that package code is trusted with the data and bounded in resources. Sub-project 4 does not change this: an operator who installs a package trusts it. What sub-project 4 adds is a set of **boundaries that stop mistakes** and a **consent step** for what a package from outside asks for. They are not a sandbox against hostile code. The docs say so in one sentence on the install page.

### 16.2 Boundaries between packages

| Boundary | Where it is checked |
|---|---|
| A package addresses only its own collections, the core collections and those of its peers | `Schema::from_compiled` (relations, `exists`), the registration of hooks, the record API of server code (`collection_not_a_peer`), and the SQLite authorizer for raw SQL (each table that a statement reads or writes) |
| A package cannot change a table of another package or of the core | The migration runner (section 8.1) and the authorizer (no DDL outside a migration, 3a) |
| A package reads only its own KV, codes, cron, jobs, settings and secrets | The primitives take the package from the module instance (section 10.1) |
| Server code cannot read a private table of a Rust package or the tables `_packages`, `_package_ops`, `_package_lock` | The authorizer |
| A route of package A cannot answer at a path of package B | The router dispatches by the first segment |
| A JS package cannot declare a top-level path, a registry or a private table | The validator of the manifest and the catalogue |
| A package imports another package only through an entry of its `exports`, by npm name, and only from a peer (14.4.3); on the server only a pure entry, so code of A never runs with the instance of A for a call of B | The resolve step of each build (`package_not_a_peer`, `package_import_optional`, `package_import_unknown`, `package_export_missing`), the old rules for a relative path or a link (`client_cross_package_import`, `server_cross_package_import`), and the purity check of the server bundle (`package_import_not_pure`) |

- The authorizer of raw SQL knows the package of each statement, because the side request carries the package of its module. A raw statement of package A that names a table of a package that is not its peer fails with `sql_not_a_peer`.
- Client access is unchanged: the rules of each collection decide, as in 1b.

### 16.3 Capabilities and grants (4f)

A package asks for a capability in its manifest. The operator grants it. A capability that is not granted does not work.

| Capability | Form | What it permits | Without it |
|---|---|---|---|
| `fetch` | A list of host patterns: `api.example.com`, `*.example.com`, or `*` | `fetch` to those hosts, inside the egress rules of 3b | `fetch` throws `capability_missing` |
| `sql` | `true` | `sql` (raw SQL with full authority) | `sql` throws `capability_missing`. The record API still works |
| `listen` | A list of listener names | `listeners.define` of those names | The bundle is refused at load |

- **The base set is granted by the app.** A package of origin `app` gets each capability that its manifest asks for: the app's developer wrote or chose it. A Rust package of the binary is the same.
- **An operator package needs a grant.** The plan lists each capability that is not granted. The operation refuses (`grant_missing`) unless the command gives `--grant <package>:<capability>` for each, or `--grant-all`. The grants are stored in `_packages.grants`.
- An upgrade that asks for a new capability, or a wider host list, needs a new grant. A narrower list needs none.
- `ferrobase package grants <name>` lists them; `revoke` removes one, and the next swap applies it.

### 16.4 Secrets and settings

- A secret of a package is a secret key of 1e-1: sealed in `_secrets`, never in the configuration file, never in a log. Server code reads only the secrets of its own package (section 7.3).
- The capabilities of a Rust package are shown in the plan and in `package list`, for the operator's knowledge. They need no grant: the binary is trusted.

### 16.5 The npm source (4g)

- A tarball is checked against the `integrity` value of the registry metadata (`sha512` only; a package that has only `sha1` is refused) and, after the first install, against the lockfile.
- The server runs no install script and no code of a package on the host (part 5a, 3a section 5.3). A native addon in a server dependency is refused (3a).
- A tarball entry with an absolute path, a `..` segment, a link that points out of the entry, or a device file is refused (`tarball_entry`). The unpacked size has a limit (`packages.maxUnpackedMb`, 256 by default).
- A private registry uses a token, which is the secret key `packages.npmToken`.

## 17. Commands and the admin surface

### 17.1 Now (sub-project 4)

Each command is never interactive and has `--json`. Each command that changes state has `--dry-run`. With a server running, a command goes through the control socket of 1c; else it works directly on the data directory.

| Command | Sub-part |
|---|---|
| `ferrobase package list` | 4a: name, kind, origin, version, source, state (active or inactive), grants |
| `ferrobase package check` (also part of `ferrobase check`) | 4a: the manifests and the range check of the base set |
| `ferrobase package install <spec>…` | 4c (local path, Rust name), 4g (npm `name@range`) |
| `ferrobase package upgrade <name>[@range]…` | 4c, 4g |
| `ferrobase package downgrade <name>@<version>` | 4c |
| `ferrobase package uninstall <name>… [--files-gone]` | 4c |
| `ferrobase package ops [<id>]` | 4c: the record of operations |
| `ferrobase package grants <name>`, `ferrobase package revoke <name>:<capability>`, `ferrobase package grant <name>:<capability>` | 4f |
| `ferrobase seed` | 4d |
| `ferrobase migrate status` | 4a: also shows the package order |

The control-socket operations have the same names (`package.list`, `package.install`, …). A long operation returns its id at once; `package.ops` gives its state.

### 17.2 Later (sub-project 7)

The REST routes, the OpenAPI document and MCP for the same operations; the introspection endpoint (packages, their registrations, registries, routes); `ferrobase new package`. Sub-project 7 maps each control-socket operation to a route, so sub-project 4 keeps the request and answer shapes JSON and stable.

## 18. Dev mode and the test server

- `ferrobase dev` loads the base set from the app directory. Each package of `packages/` is watched with the classes of 5d: a change of `manifest.ts` or of `package.json` at `ferrobase.packages` is a change of the base set (a full build and a backend restart); `packages/<p>/server/` is the class Server; `packages/<p>/routes/` is the class Routes; `packages/<p>/migrations/` is a backend restart that runs the pending migrations.
- `dev` runs no operation through the control socket. A base set change in dev applies at the backend restart, with no backup and no 4005 close (dev has its own reload).
- `dev` refuses `package install` from npm: in dev, the developer adds a package with the app's package manager and `ferrobase.packages`.
- A Rust package in dev is active only when its required keys are set by flags or env, as in production.
- `ferrobase test-server` (sub-project 8) restores the seed snapshot of `ctx.mode` `test` (section 15.4).
- `serve --prebuilt` serves a build of the base set. An operator operation needs the app source and the store, so `serve --prebuilt` refuses it (`needs_app_source`).

## 19. Testing strategy

Each test is deterministic: no real network, no clock reads for decisions, waits on events and not on times (as the tests of 3a and 3c).

- **Names and manifests.** Unit tests of the name rules, the reserved list (the test that lists the core tables and routes), and each validation error of section 5.3 with a fixture manifest.
- **Order.** Property tests (with `proptest`, in the workspace) of the dependency order: for random graphs with no cycle, each package comes after its peers, and equal inputs give equal orders; a cycle gives `dependency_cycle` with its members.
- **Schema across packages.** A relation and an `exists` to a peer pass; to a non-peer and to an optional peer fail. A subscription whose rule reads a peer's table gets a recompute when that table changes.
- **Boundaries.** For each row of section 16.2, a test that the allowed path works and the refused path fails with its code. The raw SQL tests use the authorizer, as 1c's guard tests do.
- **Server code.** Two packages that register the same job name, the same route path and the same KV key do not meet. A `One` registry with an entry from each of two packages loads. A hook of a dependant on a peer's collection runs after the owner's hook.
- **Operations with faults.** The `test-support` feature has a fault seam (`OpFault`) at each step of section 13.2. For each step, a test makes that step fail and checks that the database bytes of the package tables, `_packages`, the served web files and the pool generation are those of before. A test holds a client write during step 6 and checks that it commits after the swap, against the new schema.
- **Swap and clients.** A connected client gets 4005 at a swap; a `hello` with the old schema version gets 4005; a client with the new one gets `ready`.
- **Downgrade and uninstall.** A downgrade from the down text with the files gone; `downgrade_diverged`; `irreversible_migration`; an uninstall removes each owned object and each core row of section 13.4, and `PRAGMA foreign_key_check` passes after it.
- **Rust packages.** With `fbtest`: inactive without its secret (routes 503, no listener), active with it; its private table is refused to JS; its registry `fbtest.echo` gets an entry from a JS package that names it, and refuses one from a package that does not; a binary without the feature and with `fbtest` installed stops with `package_unavailable`.
- **Seeds.** Two seed runs give byte-equal row dumps; the snapshot key changes when a migration, a seed module or the mode changes, and does not change for another file; a seed that throws leaves no database.
- **npm.** An in-process registry (axum in `test-support`) serves fixture metadata and tarballs that the test makes with fixed times and modes. Tests of the integrity check, a wrong integrity, the tarball entry checks, the lockfile, the store trim, and the solver with a fixture index (`no_solution` text included).
- **The example app.** The master spec's end-to-end test (section 11): the example app with two packages (`notes` and a second one that depends on it) is installed, upgraded, downgraded and uninstalled on a running server, with a web client connected, and the OTA release is checked by the Rust tests of 5c.

## 20. What changes in the built code

These places assume the one package `app` or one server directory today. Each changes in sub-part 4a unless this list says another sub-part.

| Place | Today | After |
|---|---|---|
| `crates/ferrobase-js/src/primitives.rs` (`APP_PACKAGE`), `cron.rs`, `trace.rs` (`PACKAGE`) | The constant `"app"` for KV, codes, tokens, cron and the log field | The package of the module instance (section 10.1) |
| `crates/ferrobase-js/src/table.rs` | Registrations with no package | Each registration has `package`; the table hash covers it |
| `crates/ferrobase-js/src/routes.rs`, `crates/ferrobase/src/routes_http.rs` (`PREFIX = "/api/app"`) | One prefix | `/api/<package>/`: one route `/api/{*rest}` of `routes_http` reads the first segment and dispatches by package; the static core routes (`/api/auth/…`, `/api/files/…`, `/api/push/…`) stay before it |
| `crates/ferrobase-build/src/server_module.rs` (`app.join("server")`, `server/index.ts`, `FIELDS_MODULE`) | One entry, `<app>/server/index.ts` | One entry for each package, a resolve hook for `ferrobase:server/<package>`, the cross-package import error. `package_of_source` names an npm package in an error; its default text `app` becomes the package name |
| `crates/ferrobase/src/types_command.rs` (`ENV_FILE`, `FIELDS_FILE`) | `<app>/server/…` | `packages/<p>/server/…`, schemas of the package and its peers only |
| `crates/ferrobase/src/app.rs` (`packages`) | Each directory of `packages/` is a package, by its name | Packages with a `manifest.ts`, plus `ferrobase.packages`, plus Rust packages |
| `crates/ferrobase-migrate/src/run.rs` | Core, then packages in name order; a package cannot change a core table | Dependency order; a package cannot change another package's table; the down text in the ledger (4c) |
| `crates/ferrobase-data/src/schema.rs` (relation and `exists` of another package refused) | Refused for each other package | Allowed for required peers |
| `crates/ferrobase-data/src/names.rs` (`PackageName::parse`) | `^[a-z][a-z0-9]*$` | Up to 32 characters, and the reserved list |
| `crates/ferrobase-data/src/jobs.rs` (`_jobs`) | No package | The column `package`, the key `(package, name, key)` |
| `_packages` (spec 6.2) | — | A table of the data core made at open (plan 4a-1, ruling 18) |
| `crates/ferrobase/src/reload.rs` | `SIGHUP` refuses a schema change (`schema_changed`) | 4a-2: `SIGHUP` also refuses a change of the names or the versions of the base set (`base_set_changed`) and of the peers (`peers_changed`). 4c: `SIGHUP` runs a base set change as an operation |
| The catalogue (`PoolSettings::registries`, 3c-1) | `Catalogue::empty()` | Core registries and the registries of the installed Rust packages (4b) |
| `crates/ferrobase/src/dev/classify.rs` | The class Server is `server/` | 4a-2: `packages/<p>/server/**` and `packages/<p>/manifest.ts` are the class Server. A top-level `server/` stays the class Server, so that its change shows the error `server_dir_removed`. The web part of the manifest class is 4e |
| `crates/ferrobase-sync` (`hello`) | Protocol 6 | Protocol 7, `schemaVersion`, `build`, close 4005 (4c) |
| `crates/ferrobase-build` (route tree, 5a) | `app/` only | Package mounts and `ferrobase:packages` (4e) |
| `example/server/` | The server code of package `app` | `example/packages/notes/server/` |
| Tests that use `PackageName::parse("app")` (about 20 places in `ferrobase-data` and `ferrobase-sync`) | A schema of the package `app` | The name `notes`, because `app` is reserved |

Built in 4a (plans 4a-1 and 4a-2): every row of 4a above.

Built in 4b: the catalogue row.

Built in 4d: no row.

Built in 4c: the rows `crates/ferrobase-migrate/src/run.rs` (the down text in the ledger, `LedgerDown`), `crates/ferrobase/src/reload.rs` (`SIGHUP` runs a base set change as an operation) and `crates/ferrobase-sync` (`hello`, protocol 7, close 4005).

Built in 4f: the row `ferrobase-js` (capability checks).

Built in 4e: the rows `dev/classify.rs` (the web part of the manifest) and `ferrobase-build` (package mounts, `ferrobase:packages`, the native module list).

Built in 4g: no row (4g adds code; it changes no row of the table).

## 21. Sequence of a typical install

A typical install of a package `crm` from npm on a running server, with `mailproto` (Rust) as its peer:

1. `ferrobase package install @acme/ferrobase-crm@^1.4 --grant crm:fetch --json`
2. The plan: crm 1.4.2 from npm, `mailproto` 1.2.0 (available) to install, migrations `mailproto/0001` to `0003` and `crm/0001` to `0004`, grants `crm:fetch` given, no native module change, no data loss.
3. Fetch, build, load, back up (each logged with the operation id).
4. One transaction: mailproto's migrations, then crm's; the `_packages` and `_package_lock` rows. Swap.
5. 4005 to each client. OTA release. `mailproto` is inactive until `pkg.mailproto.*` required keys are set and the server restarts.

## 22. Rulings

Format: `Ruling: <what> — <why> — <cost if wrong>`. **[hard]** marks a ruling that is hard to reverse.

1. Ruling: sub-project 4 is eight sub-parts (4a to 4h) in the order of section 4, each with its own plan — each ships alone; 4a unblocks the rest; 4f comes before code from strangers (4g) — a different order costs only the order of the plans.
2. Ruling: the manifest is a TypeScript default export evaluated in the pure context, with a stored compiled JSON form (`formatVersion: 1`) **[hard]** — the master spec says TypeScript; the pure context of 1a is already built; the server uses only checked JSON — a manifest that needs a computed value cannot have one.
3. Ruling: a Rust package gives a `PackageDecl` constant that becomes the same compiled manifest — one validator and one stored form for both kinds — a field that only one kind has needs care in the validator.
4. Ruling: an unknown manifest field is an error — a typo must not turn a feature off in silence — an older binary refuses a manifest with a newer field; the `ferrobase` range covers this.
5. Ruling: the package name is `^[a-z][a-z0-9]{0,31}$` with a reserved list made from the core's tables and routes, checked by a test **[hard]** — the name is in table names, routes, keys and env names; no `_` keeps the table prefix clear — a package with a `-` or a long name must take another name.
6. Ruling: the identity is the manifest `name`, not the npm name; JS and Rust packages share one namespace, and a JS package cannot take the name of any Rust package of the binary **[hard]** — one name in each place; a dependant that names `mailproto` always gets the Rust package — a JS package can lose a name to a later Rust package of a later binary.
7. Ruling: `_packages` is the record of the installed set, a core table that server code cannot read **[hard]** — the master spec needs a record of each package for uninstall and for the start check — a stored format.
8. Ruling: the owner of a SQLite object comes from its name (`<package>_`, `_<package>_`); no list of objects is stored — the name rule already holds since 1a; an uninstall works with the files gone — a package cannot own an object of another name.
9. Ruling: relations and `exists` may cross to required peers only; optional peers only in server code — the table must exist on each instance of the dependant — an optional integration that needs a foreign key must make the peer required.
10. Ruling: migrations run in dependency order, then name order; downs in reverse — a foreign key to a peer's table needs that table first — none known.
11. Ruling: each collection of a package is visible to the packages that name it as a peer; no private collections in sub-project 4 — simple, and dependants already accept the coupling of a version range — a package cannot hide an internal collection from its dependants until an `internal` flag exists.
12. Ruling: `_migrations` stores the down text and the down data step of each applied file **[hard]** — a deploy of an older app or an older binary can then go down; the master spec's downgrade needs the files of the newer version — a larger ledger; a stored format.
13. Ruling: one list, `peerVersions`, with `optionalPeers`; no second list of dependencies with no version **[hard]** — each dependency changes order and access, so it must have a version — a soft hint with no version is not possible.
14. Ruling: versions are SemVer 2.0 with no build metadata; ranges have npm's syntax and npm's pre-release rule, through `nodejs-semver` **[hard]** — packages come from npm, and developers know that syntax — the rules of a range are a public semantics.
15. Ruling: settings and secrets of a package are `pkg.<package>.<key>` (env `FERROBASE_PKG_<PACKAGE>_<KEY>`); `app.*` of 1e-1 is released **[hard]** — one form for both kinds; core sections such as `mail` stay apart from the keys of a package (`pkg.mailproto.*`) — operators write these names in files and env.
16. Ruling: one Rolldown build of server code for the set, one module for each package, shared chunks for npm modules, and `ferrobase:server/<package>` by a resolve hook — the package of each call comes from the module, never from JS text; shared npm code is loaded once — a bug in the resolve hook would give a call the wrong package; tests cover each primitive.
17. Ruling (reversed by the owner 2026-12-21; see section 14.4): a package file can import a published entry of a peer by the peer's npm name, on the client and on the server (pure modules only on the server); any other file of another package stays refused — a shared module needs one home, and an npm module is no editable clone — a peer is a build dependency, so an upgrade of A can be refused until B changes.
18. Ruling: hooks of one kind on one collection run in package order: owner first, then dependency order, then name order — deterministic and predictable — a dependant cannot run before the owner.
19. Ruling: only Rust declares registries in sub-project 4; a Rust package's registry names start with `<package>.` — 3c ruling 3; a typo is a load error — JS packages cannot make extension points for each other yet.
20. Ruling: `One` stays "one entry for each package" — 3c defined it so — a consumer that needs one in all needs a new cardinality.
21. Ruling: the binary has one file that lists the Rust packages, each behind the cargo feature `pkg-<name>`, on by default; the core crates name no package — the master rule "the core never names a package"; the binary is the composition root — a new Rust package needs one line there.
22. Ruling: a Rust package is installed only when it is named (base set, a peer, or an operator), and is active only when its required keys are set **[hard]** — an instance that does not use mail has no mail tables and no open port — an app must name `mailproto` to get it.
23. Ruling: a Rust package keeps a checked-in compiled schema JSON and embedded SQL migrations; a test proves that the JSON equals its `schema.ts`; the `schema.ts` is published for types — the binary does not run QuickJS for its own packages; clients get the same types — a developer must update the JSON with the schema (the test fails when not).
24. Ruling: private tables `_<package>_*` only for Rust packages, closed to JS — a protocol needs state that no client and no app code must see (sync tokens, raw blobs) — a JS package with the same need uses a collection with a deny-all read rule.
25. Ruling: the new pool is fully loaded before the migration; the migrations and the swap run under one hold of the writer; the swap does no I/O — the swap then cannot fail halfway, so no restore of a backup on a live server is needed (1e-6 has no live restore) — memory for two pools during an operation; writes wait while the migrations run.
26. Ruling: an operation is one plan, one transaction and one swap, also for many packages — a deploy that changes two packages is one change for clients — a large operation holds the writer longer.
27. Ruling: uninstall drops the data (master spec), with a backup and a plan that lists rows — the master spec; a kept table would block a reinstall of another version — an operator who wanted the data back restores the backup.
28. Ruling: protocol 7: `hello.schemaVersion`, `hello.build`, the close code 4005; each swap closes each socket **[hard]** — the master spec refuses old clients; 5c gave this to sub-project 4 — each operation reloads each client one time, also for a server-only change.
29. Ruling: an operator operation that adds a native module is refused unless `--new-store-binary` — a phone cannot load a bundle that needs a module that it lacks — an operator who wants the module must ask for it.
30. Ruling: the seed clock starts at `2026-01-01T00:00:00Z` and moves 1 ms at each read; the random source is ChaCha20 for each package from a fixed label **[hard]** — the same ids and data at each run, so tests can name them — seeded dates are old in a demo; tests that compare times must set the server clock. Note (plan 2026-12-22 seed-clock-day): `seed.clock` also takes `today` and a day `YYYY-MM-DD`, which start at 12:00 UTC of that day; the ids stay on the fixed epoch.
31. Ruling: the seed snapshot key covers the binary version, the ledger, the whole server bundle, the Rust package versions and the mode; snapshots live in `<app>/.ferrobase/cache/seed/` — seeds set off hooks and jobs, so all server code is an input; client code is not — each change of server code makes a new seed (a few seconds in dev).
32. Ruling: capabilities are `fetch`, `sql` and `listen`; the base set and Rust packages are granted by the app; an operator package needs `--grant` **[hard]** — consent for code from strangers, with no friction for the app's own code — these are guards against surprise, not a sandbox, and the docs must say so.
33. Ruling: sources in sub-project 4 are local directories, the binary (Rust) and npm; git is a sub-part planned only on need; no Ferrobase registry — the master spec names three sources; npm covers the publish path — an app that needs git waits for 4h.
34. Ruling: the store is content-addressed by SHA-512 of the tarball, in `<data>/packages/store/`, and the lockfile is the table `_package_lock` **[hard]** — the integrity value of npm is SHA-512; the database is in each backup — a stored layout and format.
35. Ruling: a binary downgrade or a deploy of an older app that meets a newer applied migration stops the start (`package_ahead`) unless `--allow-downgrade <name>` — a silent down can lose data — one more flag in a rollback.
36. Ruling: `serve --prebuilt` refuses operator operations — an operation needs the source and the store to build — an instance that serves a prebuilt build cannot install at run time.
37. Ruling: `_jobs` gets the column `package`, with no migration of old rows — the server is not live; no data exists to move — none.

## 23. For the owner

Each item is decided as the ruling says. The owner can veto. **[hard]** marks the items that are hard to reverse.

1. **[hard]** The manifest format and its field names (rulings 2, 4, 13): `peerVersions` with `optionalPeers` as the one dependency list, and the key `ferrobase` required for each JS package. Recommendation: accept. It keeps the master spec's name and npm's meaning.
2. **[hard]** The name rule and the namespaces (rulings 5, 6, 15): 32 characters, no `_`, the reserved list; `pkg.<package>.<key>` for settings and secrets, and the release of `app.*`. Recommendation: accept.
3. The crate name of the inbound mail package. The crate `ferrobase-mail` already holds the outbound mailer of 1e-3, a core service (the config section `mail`, the `mail` primitive of server code). Decided by the owner 2026-12-14: the new crate is `ferrobase-pkg-mail` (package name `mail`) and the DAV crate is `ferrobase-pkg-dav` (package name `dav`). The outbound mailer keeps the crate `ferrobase-mail`; it is not renamed. Decided by the owner 2026-12-21, and this replaces the name of 2026-12-14: the package is `mailproto` and its crate is `ferrobase-pkg-mailproto` (feature `pkg-mailproto`), because an app (TinyCld) has its own JS package `mail` and a name of the binary is reserved for a package directory (plan mail-2, ruling 60).
4. **[hard]** Rust packages are installed only when named, and active only when configured (ruling 22). The other reading of "off until configured" installs each compiled-in Rust package on each instance, with its tables, and only starts its services when configured. Recommendation: install only when named. An instance with no use for mail then has no mail tables.
5. **[hard]** Uninstall drops the data (ruling 27). An option `--keep-data`, which keeps the tables under the record of a detached package, is an addition. Recommendation: accept the master spec now, and add `--keep-data` only when an operator asks.
6. A virtual capability (`provides: ['mail']`) so that a JS package can replace a Rust package for its dependants. Recommendation: not now. Replacement in sub-project 4 is "turn off the Rust package and install a package of another name" (section 12.7).
7. Registries that a JS package declares for other JS packages (3c ruling 3 left this to sub-project 4). Recommendation: not now. Add them with a declaration in the manifest when two JS packages need one.
8. **[hard]** Protocol 7 and 4005 at each swap (ruling 28): each operation reloads each client one time. Recommendation: accept. A finer rule (reload only on a schema or client change) can come later with no new protocol version, because the server alone decides when it sends 4005.
9. **[hard]** The down text in `_migrations` (ruling 12). Recommendation: accept. Without it, a rollback of a deploy needs the newer files.
10. **[hard]** The capability list and the grant model (ruling 32). Recommendation: accept, with the plain statement in the docs that a grant is consent, not a sandbox.
11. **[hard]** The seed clock epoch and the random labels (ruling 30). Recommendation: accept. Dates near today for a demo can come later as a `dev`-mode option; the test seed stays fixed.
12. **[hard]** The store layout and the lockfile table (ruling 34). Recommendation: accept.
13. The cost of loading every package module in each call runtime (section 24, risk 2). Recommendation: accept for now and measure in 4a with the example app and a fixture of 8 packages. If a call costs more than 20 ms, the plan of 4a loads only the packages that the call can reach.

## 24. Open risks

1. **The hold of the writer during migrations.** A large data step holds every write of every client. The limit of 3b bounds it, and the plan shows row counts. A migration that must run longer has no path yet (no online migration).
2. **The load cost of call runtimes.** Part 3c measured 2 ms to 18 ms for one runtime and one load on the Linux machine. Each package module adds to this. Eight packages can make each `after` hook, job and listener frame slower. Section 23, item 13 has the test and the fallback. **Measured in 4a-2 (facts B10):** on the Linux machine the fixture of 8 packages × 20 registrations takes a median of 19.94 ms and 20.65 ms (at the 20 ms stop), and the real output of the one-package example takes 15.5 ms; the Mac takes about 6 ms. The owner accepted this for the merge of 4a-2 (2026-12-15). A future unit investigates it: why the Linux machine is 3 times slower, and the cost of a load (for example, a snapshot or bytecode of the bundle, or runtimes kept warm).
3. **Two pools in memory during an operation.** With the defaults of 3a this doubles the runtime memory for the time of an operation. A small server can run out of memory. The plan of 4c checks the free memory against the pool limits before step 4 and refuses with `not_enough_memory`.
4. **A build on the server.** An operator operation builds web and native bundles on the server (the master spec's step 3). The Hermes step takes seconds and memory. One build at a time, at low priority (master section 8), but a small server can be slow.
5. **The npm resolver in Rust (4g).** The resolve of a package's own npm dependencies in Rust, with peers and the framework pins, is a large piece of work. pnpm's rules have many edge cases. The plan of 4g must name the subset (no workspaces, no aliases, no `overrides` from packages) and test it on real packages.
6. **Rust packages and the binary's release cycle.** A fix of the mail package needs a new binary. A JS package that pins `mail` too tightly blocks a binary upgrade (`peer_conflict`).
7. **Hooks across packages.** A dependant's `before` hook on a peer's collection can make the peer's own writes fail. The log names the package, but a peer author cannot test against all dependants.
8. **The native module check needs `native.json` of the release.** An instance that serves no native platform has no list, so the check is skipped and a later `--native` start can find a missing module.
9. **The 3c-1 registries are not on `main` yet.** Sub-part 4a and 4b wait for its merge.

## 25. Crates

| Crate | Version | Sub-part | Note |
|---|---|---|---|
| `nodejs-semver` | 8.0.1 | 4a | Versions and ranges with npm's rules. `semver` 1.0.28 (in the lock) has Cargo's range rules, which differ from npm's |
| `pubgrub` | 0.4.0 | 4g | The solver; its error explanation is the text of `no_solution` |
| `flate2` | 1.1.11 | 4g | In the lock already. Tarballs are gzip |
| `tar` | 0.4.47 | 4g | Read only, with the entry checks of section 16.5 |
| `reqwest` | 0.13.5 | 4g | In the workspace. npm metadata and tarballs |
| `sha2` | 0.11.3 | 4g | In the workspace. SHA-512 of the integrity value |
| `rand_chacha` | the workspace's | 4d | The seed random source |
| `gix` | 0.91.0 | 4h | Only when 4h is planned |

Versions were read from crates.io on 2026-12-14 (`pubgrub`, `nodejs-semver`, `tar`, `gix`) and from `Cargo.lock` (the others). Each plan checks them again.

### Crates that change

| Crate | Sub-parts |
|---|---|
| `ferrobase-data` | 4a (names, schema across packages, `_jobs.package`, the authorizer by package), 4b (private tables of Rust packages), 4c (uninstall clean-up) |
| `ferrobase-migrate` | 4a (order, foreign tables), 4c (down text, downgrade) |
| `ferrobase-js` | 4a (module instance for each package, registrations, primitives), 4b (catalogue, `config.get`, `secrets.get`), 4d (seed context), 4f (capability checks) |
| `ferrobase-build` | 4a (server entries, resolve hook), 4e (route mounts, `ferrobase:packages`, native module list) |
| `ferrobase-config` | 4b (keys of packages) |
| `ferrobase-auth` | 4b (secrets of packages; the authorizer's private tables) |
| `ferrobase-sync` | 4c (protocol 7, 4005) |
| `ferrobase` | each sub-part: the app loader, the operation runner, the commands, `rust_packages.rs` |
| A new crate `ferrobase-packages` | 4a to 4g: the manifest validator, `PackageDecl`, `RustPackage`, the order, the check and the solver, the plan, the store, the npm client. It depends on `ferrobase-data` and `ferrobase-migrate`, and the binary and each Rust package depend on it |
| `client` (`@ferrobase/client`) | 4a (`/manifest`), 4d (`/seed`), 4c (protocol 7, 4005), 4e (`ferrobase:packages` types) |

## 26. Changes made during the build

Sub-part 4a-1 (the model and the data layer) made these decisions. Where one differs from the text above, this section decides.

**Names and versions**

- The reserved list also holds `new` (the name of the temporary tables of a migration), `secrets`, `package` and `packages`, the first segments of the core paths below `/api/`, and the first word of each core table whose name starts with `_`. `app` stays a reserved package name (the origin label of the built-in server code), but it is no core segment of `/api/` any more (plan 4a-2: see the end of this section).
- A range that accepts each version is accepted only as `*`. `>=0` and `>=0.0.0` are refused (write `*`). A range with a space or a control character around it, a dangling `||`, a non-ASCII character, `x-x`, `*-*`, `x.1` or `<x` is refused (`manifest_range`).
- A range of npm does not match a pre-release version, so `*` does not match a pre-release binary. The binary is `0.0.1`; a pre-release binary needs a decision of the owner.

**Manifest**

- One resolver reads the files of `manifest.ts` and of `schema.ts`. It makes each path canonical and refuses a file outside the package directory. `packages/<name>` can itself be a link to a directory anywhere (for example a sibling repository); each file must stay inside that directory.
- `@ferrobase/client/manifest` is part of the binary. The server never reads it from `node_modules`, and a bare import of another name is refused (`manifest_import`).
- The schema builder is resolved from `node_modules` of the app root, which is code that the operator trusts, never from a package.
- A type error of the manifest names its field. A map is read in name order. A message is cut at 120 characters.
- The codes `manifest_peers`, `manifest_key`, `manifest_capability`, `manifest_csp`, `manifest_client`, `manifest_description`, `manifest_native_module` and `manifest_bundle_failed` are public codes.
- A package directory whose name starts with `.` is skipped. A dangling link is reported with a fixed code. Failures are listed in name order. A name in `ferrobase.packages` stops the load (`package_source_later`; in 4g an npm name is an npm package and loads: see the block of 4g below).

**Migrations**

- The runner works in dependency order, with core first. `migrate generate` and `migrate check` validate a package against all packages of the app.
- A migration of a package changes only objects with its own `<package>_` prefix. The check of the owner ignores the case of the name and removes a schema prefix. A migration touches no table whose name starts with `_`. It cannot write rows of a table that it does not own (the authorizer). A write by a trigger at run time is a check of 4a-2 (`sql_not_a_peer`).
- `migrate down <package>` is refused while an applied package that needs it is present: the dependants go first. It works when another, unrelated package fails its manifest or set check, so a recovery is never blocked. A package with data steps needs the full load of the app, because the steps run in the pool; an unrelated broken package blocks it until it is fixed.
- A data step cannot replace the write guard of the migration.

**Records and commands**

- `_packages` is made by the data core at open, as `_jobs`, `_kv` and `_cron` are, and not by a core migration (plan 4a-1, ruling 18). At each start the binary writes one row for each package. A package that the record holds and the app lacks stops the start (`package_removed`) until 4c brings uninstall.
- `ferrobase package list` reads the database with no lock. `ferrobase package check` loads the app with no database and prints the order. `ferrobase migrate status` prints the failures of the set and exits with code 1.
- The test package is `demo`, not `notes`, in the tests of the data core and of the binary.

**Jobs**

- `_jobs.package` is `TEXT NOT NULL`. The key of a waiting job is `(package, name, key)`. The twin of a job that ends `replaced` is a job of the same package, name and key. There is no migration of old rows: a data directory made before 4a-1 must be deleted.
- A job of a schedule has the package of its `_cron` row. In 4a-1 the JS side gives `app` as the package of each job it enqueues, and the runner looks up a registration by name only; 4a-2 gives the package of the module.

Sub-part 4a-2 (server code for each package) made these decisions. Where one differs from the text above, this section decides.

**Routes**

- The routes of a package answer at `/api/<package>/`. The router has one route `/api/{*rest}`, owned by `routes_http`. Its handler reads the first segment: a package of the running generation gets its routes, and any other first segment (a name that is not a package, or not a valid name) gets the 404 JSON answer of the auth router. The static core routes (`/api/auth/…`, `/api/files/…`, `/api/push/…`) are registered before it and keep their own answers. A router cannot hold `/api/{package}` and `/api/{*rest}` together, so no per-package route exists.
- `app` is removed from `CORE_API_SEGMENTS`: no core path starts with `/api/app`. It stays in the reserved list of package names (it is the origin label of the built-in server code), so no package can answer at `/api/app`. The path `/api/app/…` gets the 404 JSON answer.

**Server code and types**

- The server bundle is format 3: one module `server/<package>.js` for each package, shared chunks, and a chunk of one package named `server/<package>_<hash>.js`. A build of format 1 or 2 is refused. `<app>/server/` is the error `server_dir_removed`.
- `ferrobase types` writes, for each package that has a `server/` directory, `ferrobase-env.d.ts`, `ferrobase-fields.ts` and `tsconfig.json`. The first two hold the schemas of core, of the package and of its required peers and installed optional peers. The `tsconfig.json` extends the root `tsconfig.json` of the app and includes the directory. The build checks each package against its own text (`server_fields_stale`).
- A write is checked against the package whose code makes it. A foreign-key action (for example `onDelete: 'cascade'`) is allowed across packages: it is part of the schema and not a call of server code.
- A reload on `SIGHUP` refuses a base set whose names or versions differ from the running one (`base_set_changed`) and a change of the peers (`peers_changed`). The web guard follows the server entries of the manifests, so a package cannot share a helper file between its server and web code.
- Packages in one app trust each other (section 16.1): the boundaries stop mistakes and are not a sandbox, and the globals are shared.

Sub-part 4b (Rust packages) made these decisions. Where one differs from the text above, this section decides. The plan is `docs/plans/2026-12-15-packages-4b.md`.

**Install and build**

- The Cargo feature of a Rust package is off by default (`default = []`). Spec 12.1 says "on by default": a product build adds `pkg-mailproto` and `pkg-dav` to `default` when those packages exist. The feature `test-support` turns on `pkg-fbtest`. The list of Rust packages is a function of the binary (`compiled_in()`), not a global value.
- A required peer that is an available Rust package and is not installed is installed at start with origin `app`, with no line in `package.json`. The server writes one `info` line, `rust_package_added_as_peer`. An optional peer installs nothing. This is a decision of the owner.
- The peer of a Rust package must be a Rust package (`manifest_peers`).
- A decl has two fields that spec 12.2 does not name: `crate_name` (the value of `source` in `_packages`) and `listeners`. The method `seed` is not in the trait of 4b: 4d adds it with `SeedContext`.
- A manifest of kind `rust` has no `schema`, `migrations`, `server` or `seed` path. The fields that only a Rust package has (`private_tables`, `registries`, `required`, `listeners`, `top_level_paths`) are not in the stored manifest: the binary reads them from the compiled-in decl.
- A row of `_packages` of kind `rust` whose package is not in the binary stops the start with `package_unavailable`, before any migration runs.
- `ferrobase types` writes no types for a Rust peer. It writes one `info` line, `types_rust_peer_later`. The published `@ferrobase/<name>-schema` comes with the first product Rust package.
- One rule for a listener name, `^[a-z][a-z0-9-]{0,31}$`, applies to both kinds. This widens `capabilities.listen` of a JS package to allow `-`.
- `PackageContext` has the package name, the database handle, a narrow pool handle, `setting`, `secret`, `take_listener` and a span. The change stream, the TLS certificates and the file store are added by the first package that needs them.

**Data and settings**

- A private table of a Rust package is `_<package>_<name>`. Its migrations can create, change and drop it (`migration_private_table` for an undeclared name). JS server code cannot read or write it.
- A Rust package can read the columns of `users`, because no read guard exists and the package is compiled, trusted code. A write of a guarded column is refused. This lets a Rust package read password hashes: decide again when a third-party Rust package exists.
- A Rust package gets a narrow pool handle (`PackagePool`): it has no `Pool` and no `attach_*`, so it cannot replace the stores of the pool.
- Known gap: the migration check does not judge the body of a trigger on a private table, so such a trigger can write any table. A JS package has the same gap (4a-2).
- The keys of a package are `pkg.<package>.<key>`. A setting has no flag. A key of an installed package that the package does not declare is an error. A key of a package that is not installed gives the warning `unknown_package_setting`, also for an available Rust package that is not installed: an operator can set a key before the install, and a typo then is only a warning. The names `app.*` are released.
- A `duration` setting is a text with one unit (`250ms`, `30s`, `5m`, `2h`, `7d`) and `config.get` gives milliseconds. A default of type `duration` follows the same rule. This is a decision of the owner.
- `config.get` is synchronous and reads the settings that the start resolved. `secrets.get` reads the stored value at each call, so a stored secret changes at once. `secrets.get` is refused in a guard, a hook and a data step, because those run inside a write; a hook that needs a secret must use a job or a route. A secret is never in a log line, a trace field or an error message.
- A `SIGHUP` reload refuses a change of the declared config keys or secret keys of a package (`base_set_changed`). `ferrobase dev` resolves the settings of packages again at each restart and warns when the secret keys change.

**Run time**

- A Rust package is active when each key of `required` has a value, else inactive. The server writes one `info` line, `package_state`, for each package. An inactive package keeps its tables, registries and collections; its routes and top-level paths answer 503 `package_inactive`; it binds no listener and does not start. The state changes only at a restart. `secret.set` gives `restartNeeded: true` for a required key.
- An active package whose `start` fails stops the server start with `package_start_failed`, and the packages that started are stopped. This is a decision of the owner.
- A top-level path has 1 to 8 segments and cannot use the core prefixes: `/api`, `/ws`, `/ota`, `/.well-known/acme-challenge`, `/assets`, `/index.html`, `/manifest.json`, `/status`, `/message`, `/hot`, `/symbolicate`, `/_one`, `/__ferrobase`, and the paths that `ferrobase dev` refuses for the native client. A conflict is `path_conflict`. The fallback of the router dispatches the paths, after `/ota/v1` and before the static site. A page of the web shell at a declared path is hidden.
- `listeners.bind` is a new deployment key with one form, `<package>.<name>=<loopback address>:<port>/plain`. A TLS bind or an address that is not loopback is `listener_needs_tls`. The errors are `listener_unknown`, `listener_port_conflict` and `listener_bind`. The ready line has a `listeners` map. `dev` and `test-server` bind as `serve` does. The checks of the binds run before the database opens. The socket hand-off of section 12.6 is not built.
- The catalogue is `Catalogue::new` over the registries of each installed Rust package, in dependency order, also for an inactive package. Each place that makes the settings of a pool passes through `App::pool_settings`.
- `package list` has the field `state` and, for an inactive package, `missing`. With no server it computes the state from env, `.env`, the file and the stored secrets, and marks it `"stateSource": "offline"`. Capabilities of a Rust package in the list are a gap for 4f.
- Package boundaries are hygiene, not a security boundary (owner decision).

Sub-part 4c (installs and uninstall) takes this note from sub-part 4d (ruling 52 of the plan of 4d): an uninstall deletes the `_seeded` rows of the package and the rows whose collection belongs to the package.

Sub-part 4d (seed data) made these decisions. Where one differs from the text above, this section decides. The plan is `docs/plans/2026-12-16-packages-4d.md`; "ruling n" is a ruling of that plan.

**Clock, ids and random source**

- The seed clock (ruling 4): one counter `ticks`. A read of `Date.now()`, `new Date()` or `newId()` by a seed call adds 1 ms. `seed.clock` is `fixed` (the default: the start is `2026-01-01T00:00:00.000Z`), `today` (the start is 12:00:00.000 UTC of the UTC day of the run) or a day `YYYY-MM-DD` from 1970-01-01 to 9999-12-31 (the start is 12:00:00.000 UTC of that day; plan 2026-12-22 seed-clock-day). Noon and not midnight: the local date is the same day from UTC−11 to UTC+11. Another value is `invalid_config` at the start, with the key and its source. The ready line of `test-server` of an app with a seed has `"seed": {"day", "startMs", "utcOffsetMinutes", "env", "key"}` (`TestServer.seed` of `@ferrobase/client/testing`). The time part of an id does not follow the clock, so ids are the same on each day. A read by the writer or the job runner adds nothing.
- Ids (ruling 5): `newId()` has the time `2026-01-01T00:00:00.000Z` plus the tick and 10 bytes of the random stream. The id of a user from `ctx.users.create` without `id` comes from the email address only.
- The random stream (rulings 3 and 34): one ChaCha20 generator for each environment and package, from the SHA-256 of `ferrobase-seed/1/<env>/<package>`. A value at the load of a module is not from the seed source. Codes, tokens and the keys that the server makes stay random from the OS.
- `ctx.id(key)` (ruling 31) is a stable id from the package, the environment and a key of the seed. The order of the code does not change it.
- A timer of a fresh run (ruling 33): the seed clock jumps to the earliest timer, so a debounce in an app hook ends at once.

**Runs**

- Two kinds of run (rulings 6 and 30). A fresh run (a new database) is all or nothing: a failure removes it. A run in place is reentrant, and it is not atomic: its writes commit as the seeds make them. A failure keeps the rows that the run put and the rows of the earlier run, records `failed`, and a second run converges. The statement of section 15.2 "a half-seeded database is never kept" holds for a fresh run only.
- The seed pool (rulings 7, 32 and 46): serial, one top-level call at a time in a fresh run. `seed.limitMs` is the call limit and the turn limit of a seed (default 600,000 ms).
- The drain (rulings 9 and 45): a fresh run waits for the hooks and the jobs of each seed, and a failed job stops the run (`seed_job_failed`). A run in place waits only for the calls of the seed pool; the jobs of the rows run as normal server work.
- The order (ruling 8): the packages of the app in dependency order that have a seed, with the drain after each.
- A seed is a top-level call with its own context (ruling 10) and does not run in the pool of `serve` or `dev` (ruling 24). Its file is the class Server only (rulings 22 and 56). The module of a seed stays in each bundle (ruling 54), so `seed.ts` does no work at its top level.
- The shape of the file (ruling 23): the default export is a function. `seed_shape` and `seed_twice` are the errors.

**Environments and settings**

- `ctx.env` replaces `ctx.mode` (ruling 13). The environment is a name that the operator gives (`--env`, else `seed.env`), else `dev` (`dev`, `seed`) or `test` (`test-server`). It matches `^[a-z][a-z0-9-]{0,31}$`.
- `seed.clock`, `seed.env` and `seed.limitMs` are start settings (rulings 13, 18 and 46).

**The context**

- `ctx.assets.read(path)` (ruling 11) reads a file of `packages/<p>/seed-assets/`; the files are part of the snapshot key.
- `ctx.put(collection, row)` (ruling 26) is the reentrant write. A row that a person made is `seed_row_not_seeded`. A write through `ctx.db` is not recorded.
- `ctx.users.create` (rulings 12 and 35) sets a seeded user back (one auth op, `seed_user_reset`). A user that no seed made is `seed_user_not_seeded`. A deleted user that holds the id (core spec 1c, section 6a) is purged first when this package and environment is one of its seed owners; else `seed_user_seeded_by_other`, or `seed_user_deleted` when no seed made it.
- `ctx.users.list` and `ctx.users.delete` (ruling 36) are for seeds only. A delete of a user that another package or environment seeded is `seed_user_seeded_by_other`. A delete of a user that no seed made and that has power is `seed_user_protected`: a superuser (also when other superusers exist), a user with the role `owner` or `admin`, and a user with a role of `auth.managerRoles`.
- A Rust seed (ruling 37) holds the one place of the serial pool in a fresh run (ruling 32), so the `after` runs and the jobs that it sets off wait until it ends. When it ends, also at `seed.limitMs`, each later `SeedContext::put` fails with `seed_ended`, and the run waits for the blocking work of the seed before it records the run. A put must write the row of its id (`seed_put_no_row`); a put with the same values changes only the mark.
- A demo seed deletes the rows and the accounts of its visitors first, then puts (ruling 53). There is no option to take over a row.

**The record and the clean-up**

- The tables `_seeded` and `_seed_runs` (ruling 25) are made at open and are closed to server code. The transaction requests of a seed (ruling 57) are the only writers.
- The clean-up (ruling 27) deletes the rows that a run no longer puts, with no hook, in chunks of 500 rows (ruling 44). A row that the schema refuses to delete stays, with one `seed_clean_kept` warning, and the run ends `done`.
- Rows that hooks and jobs make are not seeded rows (ruling 28).
- Removing `seed.ts` from a package deletes its seeded rows at the next run of the environment (ruling 52).

**Snapshot and commands**

- The snapshot key (rulings 14 and 41) also covers the schemas, the packages, the start of the clock, the environment, the seed assets and the hash of the executable. Settings and secrets are not in it.
- The cache (rulings 15 and 41): a make takes an exclusive lock and a restore a shared lock of `<cache>/seed/lock`.
- A snapshot is restored only into an empty database (rulings 16, 17 and 40). A database is empty when it has no file or no table `_meta`, or when `_meta.seq` is 0 and it has no user and no row in `_secrets`, `_kv`, `_oauth_providers`, `_tls_certs`, `_acme_accounts` and `_totp`. A restore replaces `files/` and `secret.key` of the data directory with those of the snapshot. A start that would restore into an empty database refuses a master key from the environment or the `.env` file (`seed_key_from_env`): the snapshot holds secrets that its own key wraps. A database that has data gets a run in place. `ferrobase seed` no longer refuses a database that is not empty (`database_not_empty` is gone). A dev mark `_meta('dev', 1)` decides `production_seed_needed`.
- `ferrobase seed` (rulings 19, 29, 42, 43 and 47) runs in place on a database, through the control op `seed.run` when a server holds the directory (the nightly demo reset, the reset of a running `dev`), else it holds the lock itself. It uses no snapshot. `seed_migrations_pending`, `seed_reload_pending` and `seed_running` are its refusals. The text of `seed_migrations_pending` names the exact command, with the given paths: `ferrobase dev --app <app> --data <data>` for a dev-marked database, else `ferrobase serve --app <app> --data <data>`.
- `ferrobase dev --seed` (ruling 21) restores the snapshot into an empty dev database, and runs in place on a database that has data. A later restart of the backend does not seed again.
- `test-server` (ruling 20) restores the snapshot of its environment when the app has a seed. `/_test/session` and `signInAs` give a session of a seeded user. A native e2e test signs in with the seed password through the sign-in screen (ruling 51).
- `.ferrobase/` is in the `.gitignore` of the repository (ruling 58).

**Rust seeds and the shape of the code**

- A Rust package gives a seed with `RustPackage::seed` and `PackageDecl::has_seed`; it writes collection rows with `SeedContext::put`, which checks ownership and marks in one transaction. Its seed runs whether the package is active or not, and the run starts no service of the package. `SeedContext` holds no pool, so a Rust seed cannot call a registry inside the serial seed pool.
- A Rust seed writes a row with `SeedContext::put(collection, id, work)` (ruling 37): the owned check, the work of the package scope and the mark are one writer transaction, so it has the guarantee of `ctx.put`. Private tables are not in `_seeded`.
- `Settings::seed` and `Settings::seed_on_start` are public fields (ruling 38). A run in place takes a `LiveHandles` value of owned `Arc`s from `serve` and from `dev` (ruling 39).

**Exceptions to section 17.1**

- `ferrobase seed` has no `--dry-run` (ruling 48): a re-run of an environment is the check, because it changes only what the seed owns.
- The control op `seed.run` holds its connection until the run ends (ruling 49): a nightly job waits for the answer, and one run goes at a time.

Sub-part 4c (operations) made these decisions. Where one differs from the text above, this section decides.

**Sources and kinds**

- A local operator source is the absolute canonical path of its directory (`{"local": "<path>"}`), not a path in the app. A directory that is gone stops the start with `package_source_gone` (ruling 4). Origin `operator` rows are never changed by a start or a `SIGHUP` (rulings 42, 50).
- The kinds are `install`, `upgrade`, `downgrade`, `uninstall` and `base_set`. The actor is `cli:<uid>` through a server, `cli` with no server, `start` or `sighup` (ruling 3, changed in task 12).
- An operator command on a package of the app is `package_origin_app`. The codes `package_installed`, `package_not_installed`, `not_an_upgrade`, `not_a_downgrade`, `package_twice`, `invalid_version` and `plan_internal_error` are planner codes (rulings 5 to 7).
- A live install of a Rust package is inactive with `restart_needed` until a restart. A live uninstall stops the package before step 5, and a failed later step leaves it stopped (ruling 7).

**Start**

- A package of the app that the base set lost stops the start with `package_removed`, unless `serve --allow-uninstall <name>`. A package that is ahead stops it with `package_ahead`, unless `serve --allow-downgrade <name>`, which also accepts the data loss and logs it (rulings 8, 9). A Rust package whose feature is off stays `package_unavailable`. An operator package of that kind goes with `package uninstall --files-gone` with no server. A package of origin `app` cannot (`package_origin_app`): the binary that has it starts once with the package removed from the app and `--allow-uninstall <name>` (final review of 4c, M4).
- The start-time `base_set` operation also runs with `serve --prebuilt`: it uses the loaded pool of the prebuilt build (a ruling of the controller on Task 13). The native release of the start comes after that operation, so a failed change releases no bundle of the new schema (final review of 4c, M6).
- A start marks an operation that a crash left (`planned` or `running`) after the refusal checks: `done_with_errors` when the step was `committed`, else `interrupted` (ruling 28). A start removes the leftover directories of `packages/ops/` (ruling 20).

**The ledger and the downs**

- `_migrations` has the columns `down`, `down_step` and `data_step`. An old ledger gives `ledger_old_format` (ruling 10). A data step with a `down` is a standalone module in the server build (ruling 11).
- A downgrade needs the older files to be a prefix of the applied rows (`downgrade_diverged`), a `down` in each file (`no_down`, `irreversible_migration`) and `--allow-data-loss` for a listed loss (ruling 12). The hold counts the losses again before the backup and the first write; a row that a client wrote after the plan is refused with `data_loss_needs_permission`, and the operation ends `failed` (final review of 4c, I2).
- **An uninstall runs the stored down SQL of each applied file, newest first, with no data step.** `uninstall_needs_down` refuses a package that has a file with no `down`. `uninstall_left_objects` rolls back an uninstall that leaves an object of the package. This changes section 13.4 and section 7 of the master spec, which said "no down steps" (rulings 13, 47).
- The loss check and the row counts use bound SQL. A row count is `dbstat` with a bound name (ruling 14). A column loss reports the row count of its table.
- The uninstall forgets the files of the package (`_files` rows and refs go, the hash goes to `_file_trash`) and deletes its rows of `_kv`, `_cron`, `_route_codes`, `_jobs`, `_tombstones`, `_seeded`, `_secrets` and `_packages`. `_package_lock` does not exist in 4c (rulings 13, 20).

**The backup and the hold**

- Each operation that changes data writes one `pre-migration` set inside the hold, before the migrations. The keep of that root is 10. An uninstall adds the blobs of the files that it forgets; a blob that the store lacks is listed in `missing.txt` (ruling 15).
- A restore of an operation's set needs a stopped server. The restored `_package_ops` row is `running`, and the next start marks it. An operator package of the restored database needs its source directory. The set holds no `secret.key` (ruling 49).
- The memory check compares the need of one loaded idle pool with the free memory (ruling 23). The plan JSON is a public shape (ruling 24).
- One operation goes at a time, with the one-run mutex of 4d. A `SIGHUP` waits for it (rulings 2, 50). A stop cancels steps 1 to 4, waits for step 5 and cuts the drain (ruling 51).
- A write that the hub decided under one generation and that the writer takes under another gets `server_busy` and is not committed.

**Clients and protocol 7**

- `hello` has `schemaVersion`, `build` and `platform`. `bundleId` is gone. The close code is 4005 (`generation_changed`). A field that is `null` is not checked (rulings 18, 19). The refusal of a bad frame uses the existing code `invalid_message`.
- The **client build id** covers the client files and the public env. A server-only change keeps it. An operation that changes the schema version or the client build closes each socket. An operation of server code only (both stay) closes only the stale sockets and those that sent neither field, so a current client keeps its socket (final review of 4c, I1; this narrows ruling 28). A `SIGHUP` closes only the stale sockets, and a `SIGHUP` that changes no data takes no backup. A change of the rules changes the schema version, so it closes the sockets that sent the old one (rulings 19, 21).
- A web client reloads one time for each build. A `ready` that proves the page current removes the reload marker, so a later change reloads the page again; a page from a cache is refused before `ready` and keeps the marker. A native client passes `onStale` and calls `checkUpdates()` (ruling 21).
- A swap that fails before the live generation takes the new pool ends `done_with_errors` with `swap_failed`: the change is in the database, the old generation serves and its pool is not retired, and a restart serves the new set. A panic of the task of an operation after the commit ends `done_with_errors` (final review of 4c, M1, M2).
- A native operation builds the native bundles (step 3), imports them (step 4) and releases them inside the writer hold, after the commit and before the swap, so the new update exists before the 4005 close. A failed release ends `done_with_errors` with the step `publish`, and the sockets of that platform are spared. The release waits for the lock of the update store, so a CLI `ota` command can delay the hold.
- An operation that changes the schema version on a server with `--prebuilt-native` platforms is refused with `prebuilt_native_stale` (also in `--dry-run`), unless `--keep-prebuilt-native`: then it ends `done_with_errors`, and those clients get 4005 and have no sync until a new bundle is published. A `SIGHUP` `base_set` is refused the same way (no flag). A CLI `ota publish` on a running server is seen after the next `/ota/v1` request or the next operation. A native build is stale when a line of its platform holds it as an older release and no line has it as current (task 14).

**Not in 4c**

- The native modules check (`native_modules_changed`) and the grants (`grant_missing`) are for 4e and 4f (ruling 26).
- `serve --prebuilt` refuses an operator operation (`needs_app_source`), and `dev` runs none (`operations_need_serve`) (ruling 27). The start-time `base_set` operation is not refused (see "Start").

Sub-part 4f (capabilities and grants) made these decisions. Where one differs from the text above, this section decides. The plan is `docs/plans/2026-12-17-packages-4f.md`; "ruling n" is a ruling of that plan.

**Stored form and coverage**

- The stored form (rulings 2 and 17): `_packages.grants` is the JSON `{"fetch":[…],"sql":bool,"listen":[…]}`. A capability is all or nothing: the whole asked value, or nothing. One form holds the asked and the granted value.
- Coverage and the effective grant (rulings 3 and 4): a granted pattern covers an asked pattern when they are equal, or the grant is `*`, or the grant is `*.s` and the asked host is a name below `s`. The grant in force is the part of the ask that the stored grant covers, so a grant never exceeds the ask.
- The host rules (ruling 5): one trailing `.` is removed. An IP literal matches only an equal pattern or `*`. The port, the scheme and the path take no part.

**Checks**

- `fetch` (ruling 6) is checked for the package of the call, before the permit of the call and again at each redirect hop. The refusal is `capability_missing`; its message names the package and the host, never the path, the query or a header.
- `db.sql` (ruling 7) is checked for the package of the request. A data step is exempt (ruling 24). The record API needs no grant.
- `listen` (rulings 8 and 23) is checked by `PackageGrants::check_listeners`. No load path calls it in 4f.
- 3c-2 (`listeners.define`) must call `PackageGrants::check_listeners` with the defined listener names at each load and refuse the bundle with `capability_missing`, so `listen` is enforced when 3c-2 lands. The 3c-2 row of `docs/specs/2026-12-14-js-3c-registries-listeners-design.md` says it too.
- The grants travel in the bundle (ruling 9): a pool swap can change them and nothing else.
- An app package lists its capabilities (rulings 10 and 21): it gets what its manifest asks and nothing more.

**Operations and commands**

- The plan has the key `grants`, a list of `{"package","capability","asked","state"}` with `state` one of `app`, `binary`, `kept`, `given`, `missing` (rulings 11, 12 and 18). `grant_missing` comes after the plan and before any write. It never comes in a dry run.
- New command `ferrobase package grant <name>:<capability>` and the control op `package.grant` (ruling 19). `package.revoke` and `package.grant` apply with their own pool swap, with no build, no migration and no backup (ruling 20). A call in flight keeps the old grant until it ends (ruling 43).
- `package list` shows `capabilities` beside `grants` (ruling 14). This closes the 4b gap.
- Public codes (ruling 15): `capability_missing`, `grant_missing`, `grant_not_asked`, `invalid_grant`, `capability_of_binary`, `capability_not_asked`, `already_granted`, `not_granted`, `grant_swap_failed`.
- The README states the trust limits (rulings 41-43): a shared global or prototype runs in every package's calls with their grants; a migration of an operator package runs raw SQL with no grant; a call in flight keeps the old grant.

Sub-part 4g (npm source, store and solver) made these decisions. Where one differs from the text above, this section decides. The plan is `docs/plans/2026-12-17-packages-4g.md`; "ruling n" is a ruling of that plan. A name in `ferrobase.packages` no longer stops the load with `package_source_later` (section 26, 4a-1): an npm name is an npm package of the app (ruling 20).

**Crates and the two levels of versions**

- Ruling 2: the crates are `pubgrub` 0.4.0 (with `version-ranges` 0.1.3 and `priority-queue` 2.7.0), `tar` 0.4.46 (pinned: the vendored registry has no 0.4.47; the unpack reads entries and never calls `unpack`), `flate2` 1.1.11 with the feature `zlib-rs` only, and `subtle` 2.6 for the compare of integrity values. Section 25 names 0.4.47 for `tar`.
- Ruling 3: two levels. The versions of Ferrobase packages (the names of `peerVersions`) are solved by `pubgrub`, one version for each name. The npm dependencies of a package from npm are resolved by the rules of npm (ruling 4): many versions of one npm name can live together, which the model of `pubgrub` cannot hold, so `pubgrub` is not used there. The npm level has no explanation tree: each refusal lists its failed edge.

**The npm subset (section 24, risk 5)**

- Ruling 4: a dependency is a range of npm's loose syntax, a dist-tag, or an alias `npm:<name>[@<range or tag>]` (real trees need aliases; section 24 said "no aliases"). An alias of an alias, `workspace:`, `file:`, `link:`, `git`, `github:`, `user/repo`, `http(s)://`, `catalog:` and `jsr:` are `npm_spec_unsupported`. `devDependencies` and `engines` are not read. An optional dependency that fails, or does not fit the platform, is dropped with `npm_optional_skipped`; a required one that does not fit is `npm_platform`. `bundleDependencies` give no edge. `overrides`, `resolutions`, `pnpm` and `npm-shrinkwrap.json` of a package are ignored with `npm_overrides_ignored`. No lifecycle script runs (`npm_install_script_skipped`), and no `bin` link is made. A malformed entry of an old version in a packument is skipped with a log line, not a refusal of the packument.
- Ruling 5: the peers of npm packages have one version for each name, as a hoisted `node_modules` has. An edge resolves to a framework pin of the app (a name in `dependencies` of the app's `package.json` that `node_modules` holds; a pin out of range is `npm_peer_range_unmet`), else to the one version that satisfies each range on the name (`npm_peer_unmet` for a set row outside a range, `npm_peer_conflict` when none fits). A name in both `dependencies` and `peerDependencies` gives one regular edge. A dependency on a name that is a pin uses the pin when it fits (`npm_duplicate_of_app` for its own copy). A dependency on the npm name of a Ferrobase package is `npm_dependency_is_package`. A locked or kept peer version stays fixed; a peer gets one re-pick over the intersection of all collected ranges before `npm_peer_conflict`.
- Ruling 10 (the pick): for a dist-tag, the version of the tag; for a range, the `latest` version when it fits, else the highest that is not deprecated, else the highest that fits; none is `npm_no_version`, never `no_solution`. A pre-release is picked only when the range names a pre-release of the same `major.minor.patch`; the range `*` takes `latest` also when it is a pre-release. The solver sorts its candidates in this order itself (the index gives the `latest` and the deprecated marks), so the order of the index changes nothing. A dist-tag pick that the index does not list is a candidate.
- Ruling 29: the budgets, as counts and not as clocks. One resolve reads at most 2 000 npm names and makes at most 10 000 rows; one packument gives at most 10 000 versions (`npm_too_large`); one solve loads at most 64 manifests and runs at most 100 000 steps, then ends with `no_solution` ("the solve stopped after n steps").

**Manifest and names**

- Ruling 6: the manifest has the optional field `peerSources` (`Record<string, string>`, a key of `peerVersions` other than `ferrobase`, a value that is an npm name, at most 256 entries; the error is `manifest_peer_sources`). The solver looks for a missing peer in this order: an installed package (fixed), an available Rust package (ruling 27), a package of the same command (an npm package, or a local package or Rust package of the command, which the solve takes as fixed at its new manifest), then `peerSources` of the dependant. With none, the error is `peer_missing` and its text names the dependant and the fix. An optional peer is never installed. Two sources that give two npm names for one package name are `package_name_taken`; its text names the two sources in a fixed order, so it does not depend on the order of work.
- Ruling 9: identity. The package name comes from the manifest. An install whose npm name is the npm source of an installed row is `package_installed`. A package name that an installed package from another source has is `package_name_taken`; the name of an available Rust package is `package_name_reserved_by_binary`. A version whose manifest has another name than the first read is unavailable, and the plan warns `npm_name_changed` for each such version above the chosen one. A chosen version whose name is not the one that `peerSources` expected is `npm_name_mismatch`. A refusal that belongs to one version (`peer_missing`, a bad range, a bad peer name or a bad `peerSources` value in its manifest) makes only that version unavailable, so the solve can take an older one.
- Ruling 28: the solver runs only when the request has an asked npm package. An uninstall runs the resolve with no root and the check of 4c (`package_required_by`).
- Ruling 27: an available Rust package that is a required peer of a chosen version is a candidate at the version of the binary, and the plan installs it (grant line `binary`).
- Ruling 20 (section 11.1): an entry of `ferrobase.packages` with `@` or `/` is an npm package that the app's package manager installed. Its directory is `<app>/node_modules/<name>`; a directory that does not exist, or that has no `package.json` with that `name`, is `npm_package_missing`, and a directory with no `manifest.ts` is `npm_not_a_package`. Its origin is `app`, its source is `{"npm": "<name>", "integrity": null}`, it has no lock row, no store entry and no fetch, and `ferrobase types` writes no file in `node_modules` and logs `types_npm_package`. The generated types of a package that has such a peer import the schema of the peer by the lexical path of the app. A `ferrobase.packages` that is not a list is `package_list`.

**Spec, version and source**

- Ruling 7: the spec of a command, in this order: the prefix `npm:` is npm for `install` (`npm_spec` for another kind); for `install`, a text that starts with `@` and parses as a scoped name with an optional `@<request>` is npm; a text that starts with `.` or `/`, or has a `/`, is a local path; a text with `@` after its first character is npm for `install` and a name with a version for `upgrade` and `downgrade`; else a name. A local directory whose path starts with `@` is written `./@…`. A request is a range of npm's loose syntax (`crm@x`, `crm@>=0`, `crm@*` are accepted), an exact version or a dist-tag; none is `latest`. `npm:` names the real package, and an alias form is `npm_spec`.
- Ruling 8: an install stores the asked range in `source.range`; a tag or no request stores `^<picked version>` (`=<version>` for a pre-release). `upgrade crm` picks the highest version in the stored range (`not_an_upgrade` when none); `upgrade crm@<range>` replaces the range; `downgrade crm@<version>` stores `=<version>` and needs an exact version (`npm_version_needed`).
- Ruling 21: the `source` JSON of an operator package from npm is `{"npm", "integrity", "range"}`; of a base-set npm package `{"npm", "integrity": null}`. This adds `range` to section 6.2.
- Ruling 22: the plan JSON has the key `npm`, after `grants`: `null` with no npm work, else `{packages, added, removed, warnings}`, each list sorted, with no `resolved` URL.
- Ruling 23: a package from npm of origin `operator` is an operator JS package for grants: it needs `--grant` or `--grant-all`, and a missing peer that the solver adds is in the grant lines with the reason `peer of <name>`. Each npm `PackageRow` takes its grants from the grant computation of 4f.

**Registry, integrity and the store**

- Ruling 13: one registry client for each operation or start, never a global: TLS with the system roots, HTTP/1 only, no proxy, no automatic redirect (each hop is checked by hand, at most 5, and the token is chosen again from the URL of the hop), and the resolver of the egress guard of 3b. A registry URL is `https`, or `http` on a loopback host (else `npm_registry_not_tls`); a tarball URL follows the same rule, and `http` only when the registry of the name is loopback (`npm_tarball_url`). **The SSRF guard:** a host that resolves to an address that is not public is refused (`npm_fetch_failed`), except the origin (scheme, host, port) of a configured registry; `fetch.allowCidr` widens the rule. A packument has at most 64 MiB (`MAX_PACKUMENT_BYTES`), a tarball at most `packages.maxUnpackedMb`. At most 8 packument fetches and 2 tarball fetches run at one time. The token of a request is chosen by the URL of that request (the `.npmrc` model); a token has no `Debug` text and is never in a log line, a plan, an error or a span.
- Ruling 14: the settings. `packages.npmRegistry`, `packages.npmScopes` (a list of `@<scope>=<URL>`), `packages.npmToken` (secret), `packages.npmTokens` (a secret list of `<host>[:<port>]=<token>`; one item for each host after one shared normalization of the host, so `h` and `h:443` are one item) and `packages.maxUnpackedMb`. A list secret has one stored row of items; `config secret remove <key> [<host>]` removes one item or the list. The `.npmrc` of the app is not read.
- Ruling 11: integrity (sections 16.5 and 11.2). Only a `sha512` value counts; `sha1`, `sha256` or none is `npm_integrity_missing`. The compare is constant time; a mismatch is `npm_integrity_mismatch` and writes nothing. A store entry is `store/sha512/<aa>/<bb>/<hex>/`, written in `store/tmp/`, checked, renamed, then made read-only (0444 and 0555). An entry that exists is never written again. The trim makes an entry writable before it deletes it.
- Ruling 12: the tarball rules (section 16.5). Only regular files, directories and symbolic links are accepted (PAX and GNU metadata are read by the reader). A hard link, a device, a FIFO, a sparse or an unknown entry, an absolute path, a `..`, a control character, a path of more than 1024 bytes or 64 parts, two paths equal after lower case, a path below a link of the same tarball, a link that leaves the entry or passes another link, and a link with a non-ASCII path or target are `tarball_entry`. The directory entry of the first part (`package/`) is skipped. More than 100 000 entries, or too many bytes, is `tarball_too_large`; a stream that is not a gzip tar is `tarball_format`. NFC and NFD twins of a regular file name are not compared (a macOS data directory can treat them as one name).

**Lockfile, module tree and the end of an operation**

- Ruling 15: the table `_package_lock` (name, version, integrity, resolved, package, dependencies, peers, optional, and the `os`, `cpu` and `libc` lists of the version so a reused row is checked for the platform with no fetch; primary key `(name, version)`). An edge is `{range, to}` with `to` a version or `"app"`; an alias edge also has `name`. An operation writes the whole new set in its migration transaction. A locked row is reused when a range of the new set accepts its version. A duplicate row is `npm_lock_duplicate` and an edge to a missing row is `npm_lock_edge`. `resolved` is never printed; **a registry with signed tarball URLs keeps that URL in the database and its backups.**
- Ruling 16: the module tree `<data>/packages/modules/<dir>@<version>/node_modules/<name>/` holds a hard link of each regular file of the store entry (a copy when the link fails), a link to each dependency and peer, and a link to the pin of the app for an `"app"` edge. A bare import stays inside the tree. The tree is built in `modules/tmp/` and renamed; an entry that differs from its row is replaced by rename. `sources/<package>/<version>` links to the package directory. Names that are equal after lower case are `npm_case_conflict`, by one function that the resolver and the tree share. A package with `binding.gyp` or a `prebuilds` directory is refused by the native-addon check.
- Ruling 17 and 18: the steps of an npm operation. Plan (read the packuments, fetch the tarball of each manifest that the solver reads into the store, solve, resolve the npm dependencies, plan), Fetch, Build, Migrate (the lock rows in the transaction), End (make the tree from the rows that the database holds, then delete each store entry, module entry and link that no row names). A refusal, a dry run, a failure, a panic of a step (live: the `RunGuard`; with no server: the `RunTrim` of `run_direct`), a stop and a plan future that is dropped all end with the trim (a drop guard each). A process that dies cannot trim: the start of `serve` makes the tree of the lock in its fill of the store (ruling 19) before the load, and after the load trims again (`trim_npm`) before it marks an operation that a process left `running` or `planned` (also with no lock row and no npm row). Each operation with no server (a dry run too; one trim when it marks such an operation), `ferrobase seed`, `ferrobase migrate down` with a data step, and the start of `ferrobase dev` (it holds the lock of the directory until it ends, so its reloads need no repair) make it before they plan or load the app. A store entry that a lock row needs and that is gone stops them with `package_store_missing` and the hint `ferrobase package fetch` (or a start of `serve`, which fetches it), and they write nothing; each other failure of the repair keeps its own code and text. A dry run with npm work takes the one-run mutex with no wait.
- Ruling 19: a start. The order is the read-only read of the operator rows, the fill of the store, `App::load_in`, then the refusal checks and `interrupt_ops` of 4c (the first write). The fill fetches each lock row whose entry is not in the store from its `resolved` URL (integrity of the row, token of the URL); a failure is `package_store_missing` and the start writes nothing. Then the tree and the `sources/` links are made again, and each `"app"` edge is checked against the pins (`npm_pin_missing` stops the start; a pin out of range is a warning). `ferrobase package fetch --data <dir> --app <dir>` does the same with no server (`server_running` when a server holds the directory). `migrate` and `seed` with no server need it after a restore: before it, they give `package_source_gone` when the data directory has no store, module tree or `sources/` directory, and `package_store_missing` (with the hint `ferrobase package fetch`, writing nothing) when some of these exist and a store entry that the lock needs is gone. A start that a check then refuses can have rewritten files of the store, never a row.

**Build of npm code**

- The server build resolves the main fields `module`, `browser`, `main` and the conditions `browser`, `import`, `default`: the server runtime has no Node built-ins, so the Node entry of real packages (`debug`, `nanoid`) cannot run. The object form of `browser` remaps a file or a bare module, or stubs it with `false`. A remap that leaves the package, or goes to a file of another package, is refused.

**Codes (ruling 24)**

- The public codes of 4g: `npm_name`, `npm_version`, `npm_range`, `npm_spec`, `npm_spec_unsupported`, `npm_registry_not_tls`, `npm_tarball_url`, `npm_not_found`, `npm_no_version`, `npm_auth`, `npm_fetch_failed`, `npm_too_large`, `npm_metadata`, `npm_integrity_missing`, `npm_integrity_mismatch`, `tarball_entry`, `tarball_too_large`, `tarball_format`, `npm_peer_conflict`, `npm_platform`, `npm_case_conflict`, `npm_dependency_is_package`, `npm_not_a_package`, `npm_name_mismatch`, `npm_package_missing`, `npm_version_needed`, `npm_pin_missing`, `package_store_missing`, `manifest_peer_sources`, `package_list`, `npm_lock_edge`, `npm_lock_duplicate`, the check name `prebuilds` of `server_native_addon`, and the codes of this section that already existed (`package_name_taken`, `peer_missing`, `no_solution`, `package_installed`). The warnings are `npm_overrides_ignored`, `npm_install_script_skipped`, `npm_peer_range_unmet`, `npm_peer_unmet`, `npm_duplicate_of_app`, `npm_optional_skipped`, `npm_deprecated`, `npm_name_changed` and `npm_pin_out_of_range`. `package_source_later` stays for a bare name that is not a Rust package of the binary.

Sub-part 4e (client code) made these decisions. Where one differs from the text above, this section decides. The plan is `docs/plans/2026-12-17-packages-4e.md`; "ruling n" is a ruling of that plan. The README section "Packages: client code" has the user rules.

**The build inputs and the manifest**

- Ruling 2: the client parts of the packages reach each build on `CompileWatch` (`with_client_packages`, `set_client_packages`), beside the server entries. `backend::set_watch_packages` fills both. A build with no client packages mounts no package.
- Ruling 3 (accepted as the owner decision of 2026-12-17, ruling 59): a Rust package can carry client parts. This changes 5.2 and 12.2. `PackageDecl` gets `client: Option<ClientDecl>`: the npm name of a companion package that holds the client files, and `routes`, `help` (paths in the companion), `nav`, `settings`, `native_modules` and `help_tokens`. An installed Rust package whose companion is not installed stops each client build with `rust_client_missing`.
- Ruling 4: `client.routes` has the default `routes`, and `client.help` the default `help`, each only when the directory exists.
- Ruling 21: `ferrobase package check` does not run the client checks. Each client build runs them.
- Ruling 31: a `client.routes`, `client.help` or settings `component` with a part that starts with `.` or is `node_modules` is `manifest_client`.

**Routes (14.1)**

- Ruling 5: the routes of a package `p` mount at `/<p>/` with the One key `/app/p/<path>`. The package's `_layout` wraps its routes, and the shell's root layout wraps the package. No file is written into `app/`.
- Ruling 6: `route_conflict_package` covers a shell route whose first segment after the groups is the name of a package that mounts routes. A package with no routes reserves nothing. This narrows 14.1 ("a package name").
- Ruling 58: a package that mounts routes cannot be named `index`, `status`, `message`, `hot` or `symbolicate` (`route_conflict_package` with a reason).
- Ruling 31: the walk of a routes directory skips hidden files and `node_modules` (warning `route_file_ignored`). Rulings 31 and 32: the entry of a package route goes through the read rule of the package and the server-code guard.
- Ruling 38, changed by the review of Task 11: `ClientPackage.dir` is a link path, never the canonical one. A companion is found where Node's lookup finds it (the app's `node_modules` or one above the app); its labels go through that link, never through a store path. A companion must be a directory of its own (`rust_client_dir`); a companion path in the decl must be a directory inside it (`rust_client_path`); a companion that moved since the load is `rust_client_moved`.
- Ruling 39: one pre-check at the start of each client build (web, native, dev web, dev native): `rust_client_missing`, then `native_module_missing`, then the companion checks.
- Review of Task 14: a dynamic segment cannot use a param name that React Navigation reserves (`screen`, `params`, `initial`, `state`, `path`, `pop`); such a route file is `invalid_route_file`.
- Ruling 60: an inactive Rust package (12.4) mounts its client parts; its API answers 503.

**The read rule of client code (14.1)**

- Rulings 7 and 33: a file of a package is app code. It may read its own files, npm files by a bare name, and the schema graph of a required peer. Each other target in a package directory, and each file of the app outside `packages/`, is `client_cross_package_import`, by any path (relative, bare name, link). The owner of the target decides first. The shell keeps its rule. A package reaches the connection through the provider (ruling 26).
- Ruling 8: a bare import from a linked package with no `node_modules` above it resolves from the app root.
- Review of Task 14 (the one-copy rule): a build has one copy of `react`, `react-dom`, `react-native`, `@ferrobase/client`, `@tanstack/db` and `@tanstack/react-db`. A bare import of one of them from a file outside the app, or from a file of a client package (a package directory or a companion, in the app or outside it), resolves from the app's `package.json`. A package that needs its own copy cannot have one. The final review of 4e adds a backstop: a build that resolves two copies of one of them (two package roots) stops with `client_package_two_copies`, which names the package and the two copies by their paths relative to the app. G47: the backstop also compares the files of each entry specifier (the package name and subpath of a bare import). Two or more files of one entry (a tsconfig alias to a file of the package, or a `require()` and an `import` of a dual package) stop the build with the same error, which names each file with its importers.

**The module `ferrobase:packages` (14.2)**

- Ruling 9: the module exports `packages` (also the default): each package with routes, `nav`, a settings screen or a help topic, in name order, as `{ name, version, mount, nav, settings, help }`. Settings screens and help topics are lazy imports. The type of a settings component is the app's, through `ClientTypes`.
- Ruling 10: `ferrobase:packages/file/<name>/<path>` names a file of a package with the resolver's platform rules. A settings component that does not resolve is `settings_component_missing`.
- Review of Task 15: the route files of an operator package (outside the app) are imported through `ferrobase:packages/file/…` in web, native and dev builds. A virtual name that the route table does not mount is refused. A dev page never sees such a name or a path outside the app. The final review of 4e makes this true for each module: the dev engines (web and native, the first build and each patch) write each module id that leaves the app as the name of the production source map (`node_modules/<package>/<path>`), or as a made-up name `@m/<n>`. A web build with no minify has no `// <path>` line at the start of a module.
- Ruling 12: help topics are in `order`, then in topic id order; the settings screens are in manifest order. `navigation(packages)` sorts by `nav.order`, `label`, `name`.
- Ruling 20: server code that imports `ferrobase:packages` fails the server bundle.

**Help**

- Ruling 11: the help topic format (`<id>.md`, front matter `title`, `summary`, `tags`, `order`, `hiddenWhen`, `help_topic_invalid`, `help_file_ignored`, `help_empty`). tinycld's `keyPrefix` becomes `hiddenWhen`.
- Rulings 22 to 25: cross-links `help://<package>:<topic>` (`help_link_unknown`), images and their dark twins (`help_image_invalid`), tokens (`{{server-host}}` and `client.helpTokens`; `help_token_taken`, `help_token_unknown`; a token with no value gives `your-<token>`), and the shortcut glyphs. The final pass: the glyphs give `Ctrl+Shift+S` (with `+`), and every form of Markdown code keeps its glyphs.
- Rulings 29 and 34: `hiddenWhen` names a `bool` setting of the topic's own package (`help_condition_unknown`). Ruling 35: `hiddenWhen` is no access control; the body of a hidden topic is in the public bundle.
- Rulings 28, 36 and 37: `GET /api/packages/help-values` (a core route; `packages` is a reserved API segment) answers a signed-in user with the declared tokens and the named conditions, from the settings of the start. It never reads a secret. Each start (`serve`, `serve --prebuilt`, `dev`) reads the condition keys from the help files, not from a build. A setting that a token or a condition names is readable by each signed-in user.
- Review of Task 12 and the final pass: the help values follow the live generation. An operation computes them for its set, a `SIGHUP` reload for the help files of its build, and `dev` at each backend load. A help directory that cannot be read fails open: its conditions are absent, and the topics show.
- Ruling 27: the help search uses tinycld's weights.

**The client package**

- Rulings 26 and 57: `@ferrobase/client/react` gives `createFerrobaseContext`, `FerrobaseProvider`, `useFerrobase` (`ferrobase_provider_missing`) and `useFerrobaseCollection({ package?, collection })`. The cache is a field of the value. React is an optional peer of `@ferrobase/client`. The final pass: the cache key holds the collection handle, `package: 'ferrobase'` is refused (the name of the built-in schema; `core` is a package name), `usePackage(name)` binds one package, and a new connection needs a new value.

**Native modules (14.3)**

- Ruling 13: `native_module_missing` (reason `not_listed` or `not_installed`) at each client build, web included, so a web-only app must list its packages' native modules too. A hoisted or linked module is installed. The final pass: an app `package.json` that is not JSON is `package_json_invalid`.
- Ruling 14: `native.json` gets `nativeModules` (absent when empty, so the bundle ids stay).
- Ruling 15: `added_native_modules(current, new)` is the one comparison.
- Ruling 19: the native check of an operation. Step 1 reads each active line and the `nativeModules` of its current release. A line with an added module refuses the plan with `native_modules_changed` unless `--new-store-binary` (`newStoreBinary`); then step 7 retires each such line after the release. With no `--native`, and on the direct path, the check is skipped with `native_check_skipped`. The plan JSON gets `nativeModules`. The final review of 4e: the check reads the store leniently and judges only the lines of its channel and platforms. A checked active line whose current update does not verify refuses the plan with `native_line_unreadable` (naming the line), unless `--new-store-binary`, which retires it.
- Ruling 62 (ruling 19a): step 1 decides which lines changed, and step 7 does not decide again. A line whose fingerprint is the one that the app gives a bundle of the line is not changed: it needs no flag, and step 7 never retires it, also when its release fails. A fingerprint that cannot be computed matches no line.

**Dev (spec 18)**

- Ruling 16: the classes of client files. A Create or a Delete of a route file, any change under a help directory, and a Create or a Delete of a settings component are Routes. A change of the client packages after a backend load makes the batch Routes.
- Rulings 17 and 42: the watched roots follow the package set with no restart (`WatchControl`, `linked_packages_changed`). Nothing under `node_modules` is watched: a link made by hand there needs a restart of `dev`.
- Ruling 41: the owners of client files are part of the route state, made again at each full build.

**Sync**

- Review of Task 14: the row limits of a sync read (10 000 rows of a snapshot, 10 000 entries of a delta) are limits of each server, not constants. The hidden test flag `serve --row-limit` (1 to 10 000) sets a smaller limit.

**The example (spec 19)**

- Ruling 18: `example/packages/notes` has routes, a settings screen and help topics, and the shell has the navigation, the settings pages and the help hub, and mounts `FerrobaseProvider`. No shell file names a package.

The plan of client slots (G32) made these decisions. Where one differs from the text above, this section decides. The plan is `docs/plans/2026-12-22-client-slots.md`; "ruling n" is a ruling of that plan or of its ledger. Section 14.5 has the rules; the README sections "Client slots" and "Collections by name" have the guide.

**Client slots (14.5)**

- Ruling 1: the definer declares each slot in `client.slotTypes`; the slot name is `<definer>.<name>`, so a typo fails the build.
- Ruling 2: only the package itself or a peer (required or optional) gives an entry, as for imports (14.4.3, from the plan of package imports).
- Ruling 3: a value is one path, an object with `order`, or a list of at most 16.
- Ruling 4: the order is `order` (default 0), then package name, then the place in the manifest.
- Ruling 5: each entry is lazy; there is no eager entry.
- Ruling 6: an entry uses `ferrobase:packages/file/<p>/<path>` and `PackageIds::check`, with the `FileRequest` purpose `Slot`.
- Ruling 7: `tsc` checks the type of an entry through the generated `ferrobase-slots.ts` (a `.ts`, because `skipLibCheck` skips `.d.ts` errors).
- Ruling 8: `ferrobase:packages/schemas` is a separate eager module, and `collectionByName` is sync.
- Ruling 9 (owner, S2): `schemas` holds only the packages with a client part and a `schema`; a Rust package is not in it (open item R2).
- Ruling 10: the checks `slot_not_a_peer` and `slot_unknown` run over the set in `PackagesModules::of`.
- Ruling 11: `ClientPackage` gets `optional_peers`, `slot_types` and `slots`; `PackageImports` does not change.
- Ruling 12: `slots` is a null-prototype object read with `Object.hasOwn`, so `slot('__proto__')` gives `[]`.
- Ruling 13: the compiled manifest always writes the keys `slotTypes` and `slots`. At the first start after the upgrade, `record_base_set` writes each app row of `_packages` again one time. This is accepted: there is no live install to keep.
- Ruling 14: `builtins` is a record of handles, default `ferrobaseSchema.collections`. The shell gives its `users.ts` handle, because the client caches a collection by its handle.
- Owner, S1: a definer has no allow list; any package that names it as a peer can give an entry, and the entry runs in the screens of the definer.
- Ruling 15: an empty entry list (`'core.x': []`) is `manifest_client`.
- Ruling 16: a key `app.<name>` is refused; only packages define slots.
- Ruling 17: a package with only slot types or slot entries is not in `packages`; code reads its slots through `slots` and `slot()`.
- Ruling 18: a required definer that is not installed is `slot_unknown` (the set solver usually refuses the missing peer first).
- Ruling 19: a path that is both a settings component and a slot entry gives `settings_component_missing` when it is missing.
- Ruling 20: `slots`, each list and each entry are frozen, so one reader cannot change the list of another.
- Ruling 21: a `schema` file that does not resolve for `ferrobase:packages/schemas` is `file_refused` (the manifest load already checks that it exists).
- Ruling 23: the imports of `ferrobase-slots.ts` carry the resolved extension, as in `ferrobase-rpc.ts`.
- Ruling 24: the slot files take no part in the stale warnings of `build`; `serve` writes them at start and only warns when it cannot.
- Dev (Task 6): a Create or a Delete of an entry file is a full build of the routes; an edit is a Fast Refresh.
- Ruling 25: the unit test of `client_dirs_of` (session.rs) guards the dev rule above; the dev test of a Create checks the result that the user sees.
- The example (Task 7): the slot `notes.cards` with an entry of `drive`, so `drive` requires `notes`.
- Ruling 26: a test runs the generated `ferrobase:packages` module in QuickJS to check `slot()`, because a built chunk cannot run alone. One e2e test in `e2e/packages.spec.ts` opens the cards page.

The plan of imports between packages (G25, G50) made these decisions. Where one differs from the text above, this section decides. The plan is `docs/plans/2026-12-22-package-imports.md`; "ruling n" is a ruling of that plan or of its ledger. Section 14.4 has the rules; the README section "Imports between packages" has the guide.

**The map (14.4.1, 14.4.2)**

- Ruling 1: the map is `exports` of the package's `package.json`. The manifest, the compiled manifest and the stored row do not change. The binary reads the file at each load of a package set: `<dir>/package.json` of a local package, and the file of the canonical directory of an npm package (`node_modules/<npm>` of the base set, or the module tree of an operator package). A bad map stops the load with the `ManifestError` `package_exports`, with the file and the field `exports` or `exports["<key>"]`.
- Ruling 2: the shape. A string, an array or a conditions object at the top stands for `{".": value}`; a mix of `./` keys and other keys is refused. An array has at most 16 items; a target has at most 4 levels of objects and arrays; a map has at most 256 keys. Of a conditions object, `import` then `default` give targets in that order; `types`, `require` and `node` are ignored; each other condition is refused. At most one `*` in a key and in each target. A `*` target under a key with no `*` is refused, and a key that ends in `/` is refused. A key and the static text of a target have 1 to 255 bytes, no `\`, `?` or `#`, and no empty, `.`, `..`, dot-first or `node_modules` part. A key whose value gives no target (a `null`, or only ignored conditions) publishes nothing, and hides the paths that it matches from a shorter pattern (TinyCld request B, Task 8b).
- Ruling 3: the match and the file. An exact key first; else the pattern with the longest prefix, then the longest key, then byte order (Node). The substituted path is checked part by part again (at most 1024 bytes), and the canonical file must be inside the canonical package directory; else `package_export_missing`. The first target that resolves wins.
- Ruling 16: one npm name for two installed packages is the code `package_npm_name_taken` (a `BuildError`, from `PackageImports::new`), not the solver's `package_name_taken`, so no code has two meanings. A shell entry whose package is installed with another npm name, or whose npm name another installed package has, is the same code. `app_optional_packages` and `package_exports` are `ManifestError`s of the binary.

**The shell (14.4.3, 14.4.5)**

- Ruling 9: the shell keeps its plain imports as before (no map). Only its `?optional` imports use the map, through `ferrobase.optionalPackages` (`AppKey::OptionalPackages`). A bad value stops the load with `app_optional_packages`.
- Ruling 20: `ferrobase.optionalPackages` is optional. No key is an empty map. No build step reads it except the judge of the shell's imports.
- Review of Task 4 (I2): a plain import of an optional peer, installed or not, is `package_import_optional`, so an absent peer never resolves to a dev dependency of its npm name. In the shell this is true for each package of `optionalPackages` (14.4.3, last bullet).
- Review of Task 4 (I3): `calendar || …` and `calendar ?? …` are not permitted uses of an optional binding (14.4.4).

**The optional import and the member check (14.4.4)**

- Ruling 11: the member check reads the export list of the entry with the build's own Oxc parse: declarations, `export { … }`, `export { … } from`, `export default`, `export * as n from`, and `export * from '<relative>'` followed inside the package (at most 64 files, cycle-safe). An `export *` from an npm module or another package, CommonJS exports, or a file that does not parse makes the list unknown: not checked.
- Ruling 18: type-only imports. The client builds drop `import type …` and an import whose names are all `type` in Oxc, before `resolve_id`. The server build keeps `import { type X } from '<s>'` as `import '<s>'`, so the `?optional` step of each build blanks each type-only import of an npm name of the map before the rule. The line count stays. An import with one value name is not type-only.

**The server (14.4.3)**

- Ruling 13: the server `Owners` also holds each map package that is not an input (`input: false`). Only input owners make roots and entries; ownership covers all. A server chunk is `<p>_[hash].js` when it holds a file of `p` and only `p` reaches it; else `chunk-[hash].js`, which has no package instance.
- Ruling 19: purity is judged for each import in a server file, not for the map. A wildcard can cover a file that imports `ferrobase:server`; only a server file's import of an entry whose closure reaches it is `package_import_not_pure`. A client file's import of such an entry is the client guard's `server_code_imported`.
- Task 8b (coordinator): each `server_code_imported` refusal names the importing file and the import chain from the start of the graph (`a > b > c`).

**Types and tools (14.4.6)**

- Ruling 14: `ferrobase types` writes `tsconfig.ferrobase.json` and `ferrobase-optional.d.ts` in each local package directory that needs them and at the app root for the shell, and `<app>/ferrobase-installed.json`. Paths are relative to the file. TypeScript replaces `paths` on `extends`, so the file holds the app's own `paths` (rebased), then the peer entries (a peer key replaces an app alias of the same key), then the package's own npm name. A key with only a `types` target gets that target; a key with no target gets a path to `./__ferrobase_not_exported__.ts` (Task 8b). The command reads only the packages of the app; `serve` does not write these files. The app's own `paths` come from the `extends` chain of the app's `tsconfig.json` with each generated `tsconfig.ferrobase.json` left out (the name and the note "Generated by ferrobase types."; a file of the user with that name stays), so a root that loads the generated file for the shell never gets the peer entries back as app paths (review of Task 9).
- Review of Task 6 (I1): `ferrobase-installed.json` is scoped by importer: one scope for each package directory and `.` for the shell, each with the npm names that its files may import with `?optional` and their presence. The vite plugin judges an importer by the deepest scope that holds it, as the build judges it by its own manifest.
- Ruling 15: `@ferrobase/client/vite` exports `ferrobaseOptional(options?: { app?: string })`. `app` defaults to the vite `root`. The plugin reads `ferrobase-installed.json` and fails with "run ferrobase types" without it.
- Task 8: a package with its own `tsconfig.json` gets a generated `server/tsconfig.json` that extends it, so `tsc -p` of the server code reads the peer entries. An app with one root project must add a package `tsconfig.json` to use peer imports in that package; the example's root project leaves out `packages/drive`. Task 8c: the generated server `tsconfig.json` leaves out `**/*.test.*` and `**/*.spec.*`.
- Known limits of `tsc` (review of Task 6): `tsc` accepts a plain import of an installed optional peer and a server import of `<npm>/schema`, which the build refuses; the build decides. Under TypeScript 6 and older, a `baseUrl` in the `extends` chain rebases the generated paths.

**Codes**

- Ruling 17: `npm_dependency_is_package` stays; its text names the fix: `<name> is a Ferrobase package; name it in peerDependencies and in peerVersions, and import its exports by its npm name`.

The plan of package mounts (G33) made these decisions. Where one differs from the text above, this section decides. The plan is `docs/plans/2026-12-22-package-mounts.md`; "ruling n" is a ruling of that plan. Section 14.1 has the rules; the README section "The mount" has the guide.

**The keys**

- Ruling 1: the app key is `ferrobase.packageRoutes`, an object `{ "dir", "publicDir" }`, both optional (`AppKey::PackageRoutes`). `null` is the same as no key. Another value, and an unknown key inside it, is `app_package_routes`.
- Ruling 2: the manifest key is `client.publicRoutes`, a directory of the package with no default. It is the last key of the compiled `client` object. The Rust `ClientDecl` has `public_routes`. `client.routes` and `client.publicRoutes` that are the same directory, or one inside the other, are `manifest_client`.
- Ruling 4: `dir` and `publicDir` have 1 to 8 parts: a name of `[a-z0-9-]` (1 to 32 characters) or a group `(<name>)`. The URL path of `publicDir` is not empty. Its first segment is not a name of `RESERVED_MOUNTS` and not the first segment of a core path. The two URL paths differ, and neither is below the other. At load, a URL path that is, holds or is below a declared top-level path of an installed Rust package is also `app_package_routes`. The code is a `ManifestError` at load and a `BuildError` in the build, from one check function.

**The mounts**

- Ruling 3: no `dir` keeps the mount `/<package>`. Public routes in an app with no `publicDir` are `route_public_dir_missing`: a public page never gets the session layouts by accident.
- Ruling 5: the route key of a package file is `app/<dir>/<package>/<rel>`, or `app/<publicDir>/<package>/<rel>`. The layout chain of a package page is the chain of a shell file with that key. The conflict check compares URL paths with the groups left out. A mount of routes that is, holds or is below a mount of public routes is `route_conflict_package` (review of Task 1, M1).
- Ruling 8: each route directory of a package is its own mount. A file is checked against the directory of its own mount. A file in two mounts as one real file (the same device and inode on unix) is `invalid_route_file` (reviews of Tasks 1 and 2).
- Ruling 6: `ferrobase:packages` gives `mount` (the URL path, groups left out, or `null`) and `publicMount` (or `null`). A package with only public routes is in the list. The nav entry links to `mount`.
- Ruling 7: a DAV alias keeps its requests for DAV clients. Only a `GET` or `HEAD` with no `Authorization: Basic` (a browser) goes to the web shell. With a `dir`, the web routes of the package are not at the alias.
- Conflict C1: one build reads `package.json` for the mounts once. `RouteScan` carries the mounts to the module `ferrobase:packages` and to the entry check.
- A prebuilt directory records no input of the app's `package.json`: build again after a change of `packageRoutes`. `dev` makes a new engine when the root `package.json` changes.
