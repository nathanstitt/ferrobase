# Ferrobase

Ferrobase is a server framework for apps that run on web and native from one codebase. It is one Rust binary that stores data, syncs it to clients, runs server hooks, and builds and hosts the app.

## State: a thin slice

This repository holds a thin slice of the design. It has one example app that runs from end to end on macOS, Linux x64 and Linux arm64.

The slice has NO authentication. The client sends a user id and the server trusts it. The server starts only with the flag `--insecure-dev-auth`. Use it on a development machine only. Do not use it in production.

## Quick start

```bash
(cd example && pnpm install)
cargo run --release -p ferrobase -- serve --app example --data /tmp/ferrobase-data --port 4200 --insecure-dev-auth
```

Open two browser windows:

- http://127.0.0.1:4200/?user=alice
- http://127.0.0.1:4200/?user=bob

A note that Alice adds appears on Bob's page. A private note stays hidden from Bob. A hook in `example/packages/notes/server.ts` trims each title.

The server writes its log to stderr; stdout has only the JSON ready line. Set `RUST_LOG` to change the log filter, for example `RUST_LOG=debug` or `RUST_LOG=ferrobase_sync=debug`. The default is `info`.

The server binds to 127.0.0.1. The build of the web app runs inside the binary, so the running server needs no Node. One data directory serves one server at a time: a second `serve` with the same `--data` stops with an error.

## Change the schema

Each package keeps its tables in `packages/<package>/schema.ts` and its migrations in `packages/<package>/migrations/`. To change the tables:

1. Edit `schema.ts`.
2. Run `ferrobase migrate generate --app . --package <package> --name <what>`. It writes `packages/<package>/migrations/NNNN_<what>.sql` with the next number and prints its path. When the migrations and the schema already agree, it prints `no changes` and writes nothing.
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
- `3`: the change needs a decision (`migrate generate` only). The plan named code 2 for this. Code 2 is the usage error code of the argument parser, so a decision has its own code.

Each `migrate` command has `--json`. Then stdout holds one JSON document with a `status` field, also for an error: `{"status":"error","message":"..."}`. Without `--json`, stdout holds only the result. Logs go to stderr at level `warn`; `RUST_LOG` changes the level.

### Other commands

- `ferrobase migrate check --app .` compares the migration files of each package with its `schema.ts`. It prints each difference and the `generate` command to run, and exits with code 1. It reads no data directory. CI runs it on the example.
- `ferrobase migrate status --app . --data <dir>` lists the applied and the pending migrations of each package. It reads the database and does not lock it, so it runs beside a server.
- `ferrobase migrate down --app . --data <dir> --package <package> --to <name>` reverses the migrations after `<name>`. `--to none` reverses all migrations of the package. It locks the data directory, so it cannot run beside a server. The next start applies the reversed migrations again. To keep them out, delete their files and undo the change of `schema.ts`.
- `ferrobase schema print --app . --package <package>` prints the compiled schema of a package as JSON. `--pretty` indents it. `ferrobase schema print --core` prints the core schema that the binary contains.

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
- An insert takes `InferInsert`: a field with a default, or a field that can hold `null`, can be left out. The new row shows the defaults at once.
- `_version` comes from the server. A write never sends it, so a row read from the collection can be spread into an update.
- A value that the schema refuses (an unknown field, `null` for a required field, an enum value outside the list, a bad `date`) rejects the write with `invalid_row` before it leaves the client.

A hook in `server.ts` gets its row type the same way, with a type-only import that the server bundle leaves out:

```ts
import type schema from './schema'
import { defineHooks } from 'ferrobase:server'

export default defineHooks<typeof schema>({
    notes: { beforeCreate: (row) => ({ ...row, title: row.title.trim() }) },
})
```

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
    ferrobase-data/           # expression tree, schema, database, migrations, change feed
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
