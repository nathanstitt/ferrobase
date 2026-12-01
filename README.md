# Ferrobase

Ferrobase is a server framework for apps that run on web and native from one codebase. It is one Rust binary that stores data, syncs it to clients, runs server hooks, and builds and hosts the app.

## State: a thin slice

This repository holds a thin slice of the design. It has one example app that runs from end to end on macOS, Linux x64 and Linux arm64.

The slice has NO authentication. The client sends a user id. The server accepts that id when the user is in the table `users`; it does not verify that the client is that user. The server starts only with the flag `--insecure-dev-auth`. Use it on a development machine only. Do not use it in production.

`--dev-user <id>` adds the user `<id>` to `users` at start when it is not there. Give it once for each user. Without it, a fresh data directory has no users, and the server refuses each client with `unknown_user`.

Each user has a role. A rule reads it as `user.role`. `--dev-user <id>:<role>` creates the user with that role, or sets the role of an existing user (for example `--dev-user carol:admin`). `--dev-user <id>` gives a new user the role `member` and does not change the role of an existing user. A role matches `[a-z][a-z0-9_]*` and has at most 32 characters. With `--dev-user`, a user id cannot contain `:`. The server reads the role when a client connects; a client that is connected keeps that role until it connects again.

## Quick start

<!-- test: quick-start-serve -->
```bash
(cd example && pnpm install)
cargo run --release -p ferrobase -- serve --app example --data /tmp/ferrobase-data --port 4200 --insecure-dev-auth --dev-user alice --dev-user bob --dev-user carol:admin
```

Run these commands in the root of the repository.

Open three browser windows:

- http://127.0.0.1:4200/?user=alice
- http://127.0.0.1:4200/?user=bob
- http://127.0.0.1:4200/?user=carol

A note that Alice adds appears on Bob's page. A private note stays hidden from Bob. A hook in `example/packages/notes/server.ts` trims each title. Carol is an admin: she can delete the notes of each user.

The server writes its log to stderr; stdout has only the JSON ready line. Set `RUST_LOG` to change the log filter, for example `RUST_LOG=debug` or `RUST_LOG=ferrobase_sync=debug`. The default is `info`.

The server binds to 127.0.0.1. The build of the web app runs inside the binary, so the running server needs no Node. One data directory serves one server at a time: a second `serve` with the same `--data` stops with an error.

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

## Rules

Each collection has four row rules: `read`, `create`, `update` and `delete`. A missing rule denies. A rule is a condition on the row and the user. Rules run on the server only; they are not in the database, so a change of a rule needs no migration.

A row rule can read the role of the user:

<!-- test: readme-rules -->
```ts
const notes = collection({
    fields: { owner: relation('users', { required: true }) },
    rules: { delete: (note) => or(eq(note.owner, user.id), eq(user.role, 'admin')) },
})
```

`inList` is true when a field equals one of the values:

<!-- test: readme-rules -->
```ts
const tickets = collection({
    fields: { owner: relation('users', { required: true }), state: enumOf(['draft', 'open', 'closed'], { default: 'draft' }) },
    rules: { read: (ticket) => or(eq(ticket.owner, user.id), inList(ticket.state, ['open', 'closed'])) },
})
```

`exists` is true when at least one row of another collection meets the condition. `exists` needs the definition of the other collection, so declare the collections as constants before `defineSchema`:

<!-- test: readme-rules -->
```ts
const projects = collection({ fields: { name: text({ required: true }) }, rules: { read: () => and() } })
const members = collection({
    fields: { project: relation('projects', { required: true }), user: relation('users', { required: true }) },
    rules: { read: (m) => eq(m.user, user.id) },
})
const tasks = collection({
    fields: { project: relation('projects', { required: true }), title: text({ required: true }) },
    rules: { read: (task) => exists(members, (m) => and(eq(m.project, task.project), eq(m.user, user.id))) },
})
export default defineSchema({ projects, members, tasks })
```

The other collection can be a collection of the same package, or `core.users` (from `@ferrobase/client/schema`). Its own read rule does not apply: the condition says which rows count. When a rule of a collection uses `exists` on that same collection, TypeScript cannot infer the type of the rule function. Write the return type: `read: (row): RuleExpr => exists(slots, ...)`.

`fieldRules` gives one field its own read rule and write rule:

<!-- test: readme-rules -->
```ts
const staff = collection({
    fields: { owner: relation('users', { required: true }), salary: int() },
    fieldRules: {
        owner: { write: () => eq(user.role, 'admin') },
        salary: { read: (row) => or(eq(row.owner, user.id), eq(user.role, 'admin')), write: () => eq(user.role, 'admin') },
    },
    rules: { read: () => and(), update: () => and() },
})
```

A field that a field read rule names decides who can read the protected field, so it needs its own write protection. Here every user may update the row: without the write rule on `owner`, any user could set `owner` to the own id and then read `salary`.

- A user who fails the read rule of a field gets the row without that key. The row type marks the field as optional (`salary?: number | null`). When a change of the row makes the field visible or hidden for a user, the user gets the new row.
- The write rule is checked only when a write changes the value of the field. A client can send back a row that it read. A denied write is `rule_denied`, and the message names the field. For a user who cannot read the field, each write that holds the field is checked, also when it holds the current value: the rule tells the user nothing about the value.
- Row rules and hooks see every field.

Limits:

- `exists` is one level deep: there is no `exists` inside an `exists`.
- The condition of an `exists` is equalities joined by `and`, at most 8 of them. A rule has at most 4 `exists`.
- `exists` is not allowed in a field rule or in a client filter.
- `inList` takes at most 100 values. `inArray` in a live query filter has the same limit.
- A subscription to a collection whose read rule has `exists` holds at most 10 000 rows. A larger result is refused with `too_many_rows`; narrow the filter. Any user who can add rows that another user can see can push that user's unfiltered subscription over 10 000 rows, so an app with a large collection must subscribe with a filter.
- A connection holds at most 100 subscriptions. A subscription beyond them is refused with `too_many_subscriptions`.
- A field rule cannot name a field that has a read rule, itself included.
- A unique index cannot hold a field that has a read rule.
- A client filter sees a hidden field as null.
- The server reads the role at `hello` and keeps it for the connection. A user gets a new role at the next connect.
- In the two checks of an update, an `exists` on the rule's own collection leaves out the row that is updated. The create check, the delete check and reads count every row. This applies to every `exists` on the rule's own collection, also a positive one: for "I have a post in this thread" on update, write `or(eq(post.user, user.id), exists(posts, (o) => and(eq(o.thread, post.thread), eq(o.user, user.id))))`, so that the row itself counts through the first part.

When the server ends a live subscription (`too_many_rows` when other users' writes take it past 10 000 rows; also `too_many_subscriptions` or `storage` at its `sub` after a reconnect), the TanStack DB collection enters the status `error`, and its live queries too. The rows that the app had stay, but nothing updates them, and a write through the collection throws; `collection.preload()` rejects with the `FerrobaseError`, and the connection's `onProtocolError` gets it. The collection is `ready` again when the live query that read that subscription ends. A refusal of the first `sub` rejects the load of the live query instead.

The adapter syncs on demand: a collection that no live query reads holds no rows, so an update or a delete through it finds no row. Write through a collection that a live query is reading, or call `preload()` on a live query of it first.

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
    lib/db.ts                 # the notes collection and the own users row, typed from the schemas
    packages/notes/           # schema.ts, migrations/, server.ts
e2e/                          # Playwright tests against the binary
spike/                        # the earlier spike and its answers
```

## Documents

- [Overall design](docs/specs/2026-11-30-ferrobase-design.md)
- [Thin slice design](docs/specs/2026-11-30-thin-slice-design.md)
- [Data core part 1a: schema file and migrations](docs/specs/2026-11-30-data-core-1a-schema-migrations-design.md)
- [Data core part 1b: rules](docs/specs/2026-12-01-data-core-1b-rules-design.md)
- [Spike summary](spike/answers/SUMMARY.md)
