# Ferrobase

Ferrobase is a server framework for apps that run on web and native from one codebase. It is one Rust binary that stores data, syncs it to clients, runs server hooks, and builds and hosts the app.

## State: a thin slice

This repository holds a thin slice of the design. It has one example app that runs from end to end on macOS, Linux x64 and Linux arm64.

The slice has NO authentication. The client sends a user id. The server accepts that id when the user is in the table `users`; it does not verify that the client is that user. The server starts only with the flag `--insecure-dev-auth`. Use it on a development machine only. Do not use it in production.

`--dev-user <id>` adds the user `<id>` to `users` at start when it is not there. Give it once for each user. Without it, a fresh data directory has no users, and the server refuses each client with `unknown_user`.

## Quick start

<!-- test: quick-start-serve -->
```bash
(cd example && pnpm install)
cargo run --release -p ferrobase -- serve --app example --data /tmp/ferrobase-data --port 4200 --insecure-dev-auth --dev-user alice --dev-user bob
```

Run these commands in the root of the repository.

Open two browser windows:

- http://127.0.0.1:4200/?user=alice
- http://127.0.0.1:4200/?user=bob

A note that Alice adds appears on Bob's page. A private note stays hidden from Bob. A hook in `example/packages/notes/server.ts` trims each title.

The server writes its log to stderr; stdout has only the JSON ready line. Set `RUST_LOG` to change the log filter, for example `RUST_LOG=debug` or `RUST_LOG=ferrobase_sync=debug`. The default is `info`.

The server binds to 127.0.0.1. The build of the web app runs inside the binary, so the running server needs no Node. One data directory serves one server at a time: a second `serve` with the same `--data` stops with an error.

## Build for production

```bash
./target/release/ferrobase build --app example --out dist-web
```

`build` writes a complete web build to `--out`: `index.html`, `assets/` (hashed names, one chunk for each route), the files of `public/`, and `build.json`, which lists every file with its size and SHA-256. It also builds and loads the schemas and the server code of the packages, to check them; it does not write those. No Node runs. Serve the result with `ferrobase serve --prebuilt dist-web ...`.

| Flag | Meaning |
|---|---|
| `--app <dir>` | The app directory. |
| `--out <dir>` | The output directory. It must be absent, empty, or an earlier Ferrobase build; it is replaced only when the build succeeds. |
| `--source-maps <dir>` | Write the source maps to this directory. The output has none, and no `sourceMappingURL`. Default: no maps. |
| `--no-minify` | Do not minify. |
| `--time-limit <s>` | Stop after this many seconds (a decimal is allowed; `0` is no limit; default 600). |
| `--max-memory <MB>` | A soft memory limit (see below). Default: none. |
| `--json` | Print the result as one JSON object. |

There is no module cache and no `--cache` flag. A build is fast without one: see "Numbers" below, and the design, section 6.

### What `build.json` holds

`build.json` is the manifest of the output. Its fields, in this order: `buildId`, `entry` (the entry chunk), `files` (every file except `build.json`, with `bytes` and `sha256`), `formatVersion`, `routes` (One's route key to the chunk of that route) and `styles` (the stylesheets, in link order). The `buildId` is a hash of the output, of the options that change the output and of the public env values. The same app, options and public values give the same bytes and the same `buildId`, on any machine.

### Env values

Only a name with the prefix `FERROBASE_PUBLIC_` reaches a client file. The build reads the process environment, then `<app>/.env.production`, then `<app>/.env`. The first source that has a name wins. `.env.local` and the other `.env.*` files are not read. Use a value as `process.env.FERROBASE_PUBLIC_NAME` or `import.meta.env.FERROBASE_PUBLIC_NAME`. Any other name reads as `undefined`, and the build warns (`env_not_public`) when app code uses one. Code that reads the whole `process.env` object is a build error.

### Source maps

By default the build writes no source map, and no file has a `sourceMappingURL` comment. `--source-maps <dir>` writes one map for each `.js` and `.css` file into `<dir>`, outside `--out`. `ferrobase serve` also publishes no map by default. `ferrobase serve --source-maps` (a build at start, not `--prebuilt`) serves the maps at `/assets/<file>.map`. A map holds the source text of every client module that the bundle contains. Whoever can reach the server can then read that source. Use the flag for debugging only.

### Not supported in this version

- CSS modules, Sass and Less. Plain CSS and Tailwind CSS v4 (with uniwind) work.
- Tailwind plugins and `@config`. Both are build errors.
- `vite.config.ts` (or `.js`, `.mjs`) is not read. The build warns once (`vite_config_ignored`).
- Server-side rendering, static generation, API routes, middleware and a custom `+html`. The output is a single-page app.
- Native bundles and OTA updates (parts 5b and 5c of sub-project 5), and a dev mode with file watch (part 5d).
- Tailwind scans `app/`, `lib/` and `packages/` of the app for class names, and no other directory. Put shared components in `lib/`. Use `@source` to add a directory inside the app.

### Numbers

A generated One app of 300 routes (`crates/ferrobase-build/tests/support/generate_app.rs`: nested layouts, route groups, dynamic segments, 20 shared components, Tailwind with uniwind, images, a font, one package). One local run on an Apple M4 Pro (macOS 27, arm64), release binary, each build a new process (`cargo test --release -p ferrobase --test build_numbers -- --ignored --nocapture`; CI runs the same test on the three targets and prints the numbers; it fails on an error, not on a number):

| Measure | Value |
|---|---|
| Cold build (the first run, `durationMs` of the command) | 360 ms (935 ms wall time, with a cold file cache) |
| Second build | 354 ms |
| Peak memory (resident size) | 157,136 KiB (about 153 MiB) |
| Chunks (`.js` files) | 370 |
| Total output | 812,053 bytes in 376 files |
| Entry chunk | 265,344 bytes |
| `read_manifest` (reads and hashes every file) | 8 ms |
| Size of the release binary | 50,339,200 bytes (48 MiB) |

A server that builds at start needs about 160 MB of memory for an app of this size. These numbers come from one machine. Other machines differ.

### Output contract

- Stdout has only the result. Progress, warnings and errors in text go to stderr. The command asks nothing.
- Exit `0`: built. Stdout is the output path, or with `--json` one object: the fields of `build.json` (`buildId`, `entry`, `styles`, `routes`, `files`, `formatVersion`) and `out`, `durationMs`, `peakMemoryBytes` (the peak resident size of the process; left out where the platform gives none) and `warnings`.
- Exit `1`: failed. Stderr has one `error:` line for each error, with `file:line:column:` first when it is known (the file is relative to the app). `line` and `column` both count from 1. `column` counts characters (Unicode scalar values), not bytes. With `--json`, stdout is `{"error": {...}}`, with `code`, `message` and, when known, `file`, `line`, `column`. When there is more than one error, `errors` has all of them and `error` is the first one. The build reports at most 20 errors; `omittedErrors` counts the others, and stderr says `and N more`.
- Exit `2`: a usage error (from the argument parser). Nothing is built.
- A warning is `{ "code", "message", "file"?, "line"?, "column"? }`, on stderr as `warning: ...` and in the JSON. A `vite.config.ts`, `.js` or `.mjs` in the app gives one warning, `vite_config_ignored`: Ferrobase does not read it. The warning codes are in the table below.
- No message holds an absolute path of the build machine, except the paths that you gave on the command line (the output directory).

### Limits

- `--time-limit` stops the whole command (schemas, server code and web build). The build future is dropped, which deletes the temporary directory: the output is as it was, and the error has the code `time_limit` and names the step. A limit is checked when the build waits; QuickJS build code has its own limits (30 s, 64 MiB).
- `--max-memory` is a soft limit. A watchdog reads the highest resident size of the process (`getrusage`, `ru_maxrss`) every 50 ms; above the limit, the build stops with the code `memory_limit`, as for a time limit. A build can pass the limit between two samples. The resident size includes the binary and its start-up memory (about 8 MB). On a platform with no such value the flag stops with `memory_limit_unsupported`.

### Error codes

| Code | What is wrong |
|---|---|
| `syntax_error`, `unresolved_import`, `missing_export` | Rolldown found a syntax error, an import that does not resolve, or an import of a name that app code does not export. They have file, line and column. Any other Rolldown kind has its own name in lower case. |
| `css_error` | A CSS syntax error, an `@import` or `url()` that cannot be read. |
| `route_conflict`, `invalid_route_file`, `missing_platform_fallback` | The route files of `app/` that One's router cannot hold. |
| `server_code_imported`, `unsupported_import`, `file_refused` | An import that the web build refuses. |
| `env_object`, `env_file_invalid` | `process.env` read as a whole; a bad line in `.env`. |
| `tsconfig_unreadable`, `tsconfig_outside_app` | The tsconfig. |
| `tailwind_error`, `uniwind_error`, `package_missing`, `unsupported_version`, `build_script_failed` | Tailwind and uniwind (also: `DEBUG` set in the environment of a Tailwind build). |
| `public_file_error`, `route_chunk_missing`, `no_entry_chunk`, `bundler_setup_failed`, `web_build_failed` | `public/` files; the output of Rolldown. |
| `output_not_a_build`, `output_dir_invalid`, `source_maps_dir_invalid` | The output or source map directory is refused; the message names the path that is not part of a build. |
| `io_error`, `app_dir_unreadable`, `random_source_failed` | A file operation or the operating system failed. |
| `schema_bundle_failed`, `server_bundle_failed`, `app_invalid`, `server_code_invalid` | A schema or the server code of a package fails to build, to evaluate or to load. |
| `time_limit`, `memory_limit`, `memory_limit_unsupported` | A limit. |

Warning codes:

| Code | What it says |
|---|---|
| `vite_config_ignored` | The app has a `vite.config.*` file. The build does not read it. |
| `route_warning` | A route file that One accepts but that you should look at (two groups with one URL, for example). |
| `route_without_component` | A route file has no component export. One renders nothing for it. |
| `env_not_public` | App code uses an env name that does not start with `FERROBASE_PUBLIC_`. It reads as `undefined`. |
| `style_warning` | A warning from the CSS step (Lightning CSS, Tailwind or uniwind). |

Any other warning code comes from the bundler (Rolldown's kind in lower case). Those codes are not stable.

## Serve a prebuilt build

```bash
./target/release/ferrobase serve --app example --data ./data --port 8080 --insecure-dev-auth --prebuilt dist-web
```

`--prebuilt <dir>` serves the web app from a directory that `ferrobase build` made. The server builds no web app at start, so a start is fast and cannot fail on a build. `--app` is still read, for the schemas and the server code.

- At start the server checks the directory against its `build.json`: every listed file must exist with its size and SHA-256, and no other file may be there. If one check fails, the server does not start, and the error names the file. The server writes nothing into the directory. `--source-maps` is a usage error with `--prebuilt`.
- The ready line on stdout holds the `buildId` of the build that is served.
- Files under `assets/` have `Cache-Control: public, max-age=31536000, immutable`. `index.html` and the files of `public/` have `no-cache`. Every file has a strong `ETag`, `If-None-Match` gives 304, and `HEAD` works. Every response has `X-Content-Type-Options: nosniff`.
- A path that is not a file of the build gets the app (`index.html`), so that client routes load by a direct URL. There are two exceptions. A path under `assets/`, and a path whose last part has an extension of a known static type (`/x.js`, `/x.JS`, `/logo.png`), get 404. A path with any other extension, or none (`/users/john.doe`, `/.env`), gets the app. A request that does not accept HTML (an `Accept` of `image/png`, for example) gets 404, not the app.
- One's client asks for small preload files under `/assets/` when a pointer moves towards a link. The server answers those requests itself, as One's own server does.

Without `--prebuilt`, `serve` builds the web app at start, with the same code as `ferrobase build`.

## Change the schema

Each package keeps its tables in `packages/<package>/schema.ts` and its migrations in `packages/<package>/migrations/`.

The `ferrobase` commands below are run in the root of the repository, on the example app (`--app example`). Each command takes `--app <dir>`, the directory of the app. Before you start:

1. Build the binary: `cargo build --release -p ferrobase`. The binary is `./target/release/ferrobase`. You can also put it on your `PATH`.
2. Install the packages of the app: `(cd example && pnpm install)`. The commands read `schema.ts` with the schema builder from `example/node_modules`.

To change the tables:

1. Edit `example/packages/<package>/schema.ts`.
2. Run `./target/release/ferrobase migrate generate --app example --package <package> --name <what>`. It writes `example/packages/<package>/migrations/NNNN_<what>.sql` with the next number and prints its path. When the migrations and the schema already agree, it prints `no changes` and writes nothing.
3. Read the file. Commit it with the change of `schema.ts`.

The server applies pending migrations at the next start. It refuses to start when the tables and the schema disagree.

`--name` is one or more of `a-z`, `0-9` and `_`. `--dry-run` prints the file and writes nothing.

### Decisions

The generator does not guess. When a change can lose data or has two meanings, it writes nothing, exits with code 3, and prints the flags of each alternative. Run the command again with the flags of one alternative for each path. Each flag can be given more than once.

- `--rename notes.title:notes.name`: the field `title` is now called `name`. Its values are kept. `--rename notes:memos` renames a collection.
- `--allow-drop notes.title`: remove the field and its values. `--allow-drop notes` removes a collection.
- `--backfill notes.priority=0`: the value that the migration writes into rows that need one. The value is a JSON literal; other text is a text value.
- `--allow-cast notes.count`: change the type of the field and convert each value.
- `--allow-lossy notes.count`: the conversion can lose values. Give it with `--allow-cast`.

### Exit codes and JSON

- `0`: success.
- `1`: failure. The error is on stderr.
- `2`: a usage error, such as a missing argument.
- `3`: the change needs a decision (`migrate generate` only).

Each `migrate` command has `--json`. Then stdout holds one JSON document with a `status` field, also for an error: `{"status":"error","message":"..."}`. Without `--json`, stdout holds only the result. Logs go to stderr at level `warn`; `RUST_LOG` changes the level.

### Other commands

In these commands, `ferrobase` is `./target/release/ferrobase` or the binary on your `PATH`.

- `ferrobase migrate check --app example` compares the migration files of each package with its `schema.ts`. It prints each difference and the `generate` command to run, and exits with code 1. It reads no data directory. CI runs it on the example.
- `ferrobase migrate status --app example --data <dir>` lists the applied and the pending migrations of each package. It reads the database and does not lock it, so it runs beside a server.
- `ferrobase migrate down --app example --data <dir> --package <package> --to <name>` reverses the migrations after `<name>`. `--to none` reverses all migrations of the package. It locks the data directory, so it cannot run beside a server. The next start applies the reversed migrations again. To keep them out, delete their files and undo the change of `schema.ts`.
- `ferrobase schema print --app example --package <package>` prints the compiled schema of a package as JSON. `--pretty` indents it. `ferrobase schema print --core` prints the core schema that the binary contains.

## Use a collection in the app

The app imports a package's `schema.ts` for its types. There are no generated type files.

```ts
import { connect, ferrobaseCollection, type FerrobaseRow } from '@ferrobase/client'
import { createCollection } from '@tanstack/react-db'
import schema from '../packages/notes/schema'

const connection = connect({ url: 'ws://127.0.0.1:4200/ws', userId: 'alice' })
export const notes = createCollection(ferrobaseCollection({ connection, package: 'notes', collection: schema.notes }))
export type Note = FerrobaseRow<typeof schema.notes> // { id; title; private; owner; readonly _version }

notes.insert({ id: crypto.randomUUID(), title: 'Milk', private: false, owner: 'alice' })
```

- The address on the wire is `<package>/<collection>`, here `notes/notes`. Leave out `package` for a core collection such as `users`.
- An insert takes `InferInsert`: a field with a default, or a field that can hold `null`, can be left out. A field whose value is `undefined` counts as left out, also in an update. The new row shows the defaults at once.
- `_version` comes from the server. A write never sends it, so a row read from the collection can be spread into an update.
- A value that the schema refuses (an unknown field, `null` for a required field, an enum value outside the list, an `int` or a `date` that is not an integer in its range) rejects the write with `invalid_row` before it leaves the client.

A hook in `server.ts` gets its row type the same way, with a type-only import that the server bundle leaves out:

```ts
import type schema from './schema'
import { defineHooks } from 'ferrobase:server'

export default defineHooks<typeof schema>({
    notes: { beforeCreate: (row) => ({ ...row, title: row.title.trim() }) },
})
```

A row passes through a hook as JavaScript values. An `int` and a `date` are safe integers, so they stay exact. In a `json` value, the hook gets back normalized number text (`1.50` becomes `1.5`), and object keys that look like integers move first (`{"b": 1, "2": 2}` becomes `{"2": 2, "b": 1}`). A collection with no hook keeps the text and the key order that the client sent. The server refuses a `json` number that a JavaScript number cannot hold exactly: a number that is not finite, or an integer outside ±9007199254740991.

## Checks

```bash
cargo test --workspace
cargo build --release -p ferrobase
./target/release/ferrobase migrate check --app example
(cd client && pnpm exec vitest run && pnpm exec tsc --noEmit)
(cd example && pnpm exec tsc --noEmit)
(cd e2e && pnpm exec playwright test)
```

Run `pnpm install` in `client`, `example` and `e2e` first. The client tests and the end-to-end tests need the release binary. The Rust tests of the binary need `example/node_modules`.

CI runs all checks on Linux x64, Linux arm64 and macOS. A separate CI job builds the Hermes compiler from source on Linux x64 and Linux arm64.

## Layout

```
Cargo.toml                    # workspace
rust-toolchain.toml
crates/
    ferrobase-data/           # expression tree, schema, database, change feed
    ferrobase-migrate/        # table shapes, canonical DDL, migration files, generator, runner, shape check
    ferrobase-js/             # QuickJS runtime: hooks and the pure schema evaluation
    ferrobase-sync/           # protocol types, subscription matching, WebSocket server
    ferrobase-build/          # web SPA build, server-code bundle and schema bundle
    ferrobase/                # the binary: CLI, HTTP server, start-up
client/                       # @ferrobase/client (TypeScript)
example/                      # the example One app
    lib/db.ts                 # the notes collection, typed from packages/notes/schema.ts
    packages/notes/           # schema.ts, migrations/, server.ts
e2e/                          # Playwright tests against the binary
spike/                        # the earlier spike and its answers
```

## Documents

- [Overall design](docs/specs/2026-11-30-ferrobase-design.md)
- [Thin slice design](docs/specs/2026-11-30-thin-slice-design.md)
- [Data core part 1a: schema file and migrations](docs/specs/2026-11-30-data-core-1a-schema-migrations-design.md)
- [Spike summary](spike/answers/SUMMARY.md)
