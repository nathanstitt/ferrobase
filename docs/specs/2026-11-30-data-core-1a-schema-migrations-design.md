# Data core, part 1a: schema file and migrations: design

Date: 2026-11-30
Status: built
Parent: `docs/specs/2026-11-30-ferrobase-design.md`, section 4. Builds on `docs/specs/2026-11-30-thin-slice-design.md`.

## 1. Goal

A package declares its collections in one TypeScript file, `schema.ts`. A command compares that file with the package's migrations and writes the next SQL migration. The server runs migrations at start and refuses to serve when the tables and the schema disagree.

After this part, a developer changes `schema.ts`, runs one command, and commits one generated file. No one writes `CREATE TABLE` or `ALTER TABLE` by hand, but a hand-written migration stays possible.

## 2. The parts of sub-project 1

Sub-project 1 (data core) is built in five parts. Each part has its own spec, plan and build.

| Part | Contents | Depends on |
|---|---|---|
| 1a | Schema file, field types, relations, indexes, migration generator, migration runner, core `users` table | thin slice |
| 1b | Full rules and validation: `@row`, `@request`, `exists` on other tables, field read and write rules | 1a |
| 1c | Auth: password, tokens, refresh, flows, MFA, OAuth, API tokens, first-run setup | 1a, 1b |
| 1d | FTS5 behind the engine interface | 1a |
| 1e | Other services: files, email, push, jobs, backups, ACME, configuration, secrets | 1a, 1c |

This document is the spec for part 1a only.

## 3. Not in part 1a

- New rule operators, field rules, `exists`. The rule language stays as in the thin slice (part 1b).
- Auth. `--insecure-dev-auth` stays (part 1c).
- FTS fields (part 1d). The `file` field type (part 1e).
- The TypeScript data step of a migration. It needs a database primitive in the JS runtime (sub-project 3). It is built in part 3b (`docs/specs/2026-12-06-js-runtime-3-design.md`, section 22, ruling 2, Task 10b): a data step is a file `NNNN_<name>.data.ts` beside the SQL file of the same name. The SQL file format does not change.
- The guard "DDL outside a migration is rejected". Nothing in 1a can run raw SQL except a migration. Sub-project 3 adds the guard with the database primitive.
- A relation to a table of another package. It needs `peerVersions` (sub-project 4). In 1a a relation points to a core table or to a collection of the same package.
- Package install, upgrade, downgrade and uninstall (sub-project 4). 1a gives them the `up` and `down` operations.
- The backup before a migration (part 1e).

## 4. Schema file

### Location and evaluation

- Each package has `packages/<package>/schema.ts`. `schema.json` is removed. No reader for the old format stays.
- The file has one default export, made by `defineSchema`.
- The builder is ordinary TypeScript in the client package, at the import path `@ferrobase/client/schema`. It is not a virtual module. `tsc`, the web build and the server all read the same file.
- The server bundles `schema.ts` with Rolldown in-process and evaluates it in QuickJS, with the same load limits as `server.ts`. The result is a JSON document, the **compiled schema**. Rust validates the compiled schema and uses only that.
- The compiled schema has a `formatVersion`. The binary refuses a version that it does not know. The error names the package whose schema has that version and the format version that the binary reads.
- `schema.ts` must be pure: the same file gives the same compiled schema. It cannot read the clock, random numbers, the environment or the network. The QuickJS context for the schema has none of them.

### Example

```ts
import { defineSchema, collection, text, bool, date, enumOf, relation, eq, or, user } from '@ferrobase/client/schema'

export default defineSchema({
    notes: collection({
        fields: {
            title: text({ required: true }),
            private: bool({ default: false }),
            state: enumOf(['draft', 'done'], { default: 'draft' }),
            due: date(),
            owner: relation('users', { required: true, onDelete: 'cascade' }),
        },
        indexes: [{ fields: ['owner'] }, { fields: ['owner', 'title'], unique: true }],
        rules: {
            read: (note) => or(eq(note.private, false), eq(note.owner, user.id)),
            create: (note) => eq(note.owner, user.id),
            update: (note) => eq(note.owner, user.id),
            delete: (note) => eq(note.owner, user.id),
        },
    }),
})
```

A rule is a function from a row proxy to an expression. The builder calls it one time, at evaluation, and records the expression tree. The tree is the same form that the thin slice uses on the wire and in `schema.json`. A missing rule denies, as now.

### Field types

| Builder | Stored as | Value on the wire | TypeScript type | Rule operators |
|---|---|---|---|---|
| `text` | `TEXT` | string | `string` | all |
| `int` | `INTEGER` with `CHECK (x BETWEEN -9007199254740991 AND 9007199254740991)`: a JavaScript safe integer | number | `number` | all |
| `real` | `REAL` | number | `number` | all |
| `bool` | `INTEGER` with `CHECK (x IN (0, 1))` | boolean | `boolean` | `eq`, `ne` |
| `date` | `INTEGER`, milliseconds since 1970 UTC, with `CHECK (x BETWEEN -8640000000000000 AND 8640000000000000)`: the range of a JavaScript `Date` | number | `number` | all |
| `enumOf([...])` | `TEXT` with `CHECK (x IN (...))` | string | a union of the literals | `eq`, `ne` |
| `json` | `TEXT` with `CHECK (json_valid(x))` | any JSON value whose numbers a JavaScript number holds exactly: finite, and an integer that JavaScript writes as an integer is a safe integer (the server and the client refuse others). Without a hook the stored text keeps the sent number text and key order. A row passes through a hook as JavaScript values: number text is normalized (`1.50` becomes `1.5`), and object keys that look like integers move first, in number order. JSON `null` is SQL `NULL`, so a required `json<T>()` field cannot hold `null` (the server and the client refuse it), although its TypeScript type allows `null` when `T` includes it | `unknown`, or the type argument of `json<T>()` | none |
| `relation(target)` | `TEXT` with `REFERENCES target(id)` | string | `string` | `eq`, `ne` |

Field options:

- `required: true` gives `NOT NULL`. A field that is not required and has no default can hold `null`, and its TypeScript type includes `null`.
- `default` is a literal of the field's type. It becomes the column `DEFAULT`, and the server uses it when an insert leaves the field out. The schema check applies to it the rules of a row value: the int and date ranges, the enum values, the json depth, and text without a NUL character. A field with a default is `NOT NULL` and can never hold `null`, also when it is not required.
- `unique: true` gives a unique index on that one field.
- An index in `indexes` can name `id` only as its last field, in a plain (not unique) index of two or more fields, such as `['mailbox', 'id']`: a read with equalities on the other fields then reads in `id` order from the index (a keyset read by `id`). The schema check refuses `id` as the first field, in the middle, alone, or in a unique index: the primary key indexes `id` already.
- `relation` has `onDelete`: `restrict` (the default), `cascade` or `setNull`. `setNull` is refused on a required field.

Every collection gets two columns that `schema.ts` does not declare: `id TEXT PRIMARY KEY`, which the client generates, and `_version INTEGER NOT NULL DEFAULT 1`. There are no automatic `created` or `updated` columns. (The write path sets `_version` on each insert: 1 for a new id, and 1 above the version of the deleted row for an id that the server remembers as deleted; spec 2b, section 11.4.)

### Names

- A collection name and a field name match `[a-z][a-z0-9_]*`, are not a SQLite keyword, and do not start with `_` or `sqlite_`. `id` cannot be declared.
- The table of a collection is `<package>_<collection>`: the package `notes` with the collection `notes` gives the table `notes_notes`. A core table has no prefix: `users`.
- A package name matches `[a-z][a-z0-9]*` (no underscore), so a table name maps back to one package and one collection.
- A client addresses a collection as `<package>/<collection>`, for example `notes/notes`. A core collection has no package part: `users`. This is the `collection` value in `sub` and `write` frames and in `ferrobaseCollection`.
- In a `relation`, the target is a collection of the same package by its short name, or a core collection.

### Client types

The app imports the schema for its types. There are no generated type files.

```ts
import schema from '../packages/notes/schema'
import { ferrobaseCollection } from '@ferrobase/client'

const notes = createCollection(ferrobaseCollection({ connection, package: 'notes', collection: schema.notes }))
// the row type is inferred: { id: string; title: string; private: boolean; state: 'draft' | 'done'; due: number | null; owner: string; readonly _version: number }
```

- The row type is `FerrobaseRow<C>`: `InferRow<C>` and the server's `_version` as a read-only field. A write never sends `_version`, so a row read from the collection can be spread into an insert or an update.
- An insert takes `InferInsert<C>`: a field with a default, or a field that can hold `null`, can be left out. A field whose value is `undefined` counts as left out, on an insert and on an update (an update with no other key sends nothing). The optimistic row gets the defaults (each row its own copy) and the nulls at once, so it is the row that the server confirms. Its `_version` is 0 until the server's row arrives.
- `package` is left out for a core collection: the address is then the collection's name, for example `users`.
- Before a write leaves the client, the adapter refuses with `invalid_row` an unknown field, `null` for a field that cannot hold it, an enum value outside the list, and an `int` or a `date` that is not an integer in its range. Only a `json` field takes an object or an array. The server checks the same and more.

The hand-written row type in `example/lib/db.ts` and the placeholder `example/ferrobase-server.d.ts` row type are removed. A hook in `server.ts` gets its row type from the schema with a type-only import, which the server bundle leaves out: `import type schema from './schema'` and `defineHooks<typeof schema>({...})`.

## 5. Core tables

- Core owns tables that every app has. In 1a there is one: `users`, with `id` and `_version` only. Part 1c adds the auth columns with its own core migration.
- Core migrations are embedded in the binary. They run first, under the package name `core`.
- The core schema is written with the same builder and compiled into the binary at build time of Ferrobase, so the generator and the checks treat core as one more package.
- `users` rules in 1a: a user can read the row of that user. No client can create, update or delete a user.
- With `--insecure-dev-auth`, the server takes `--dev-user <id>` any number of times and inserts each user at start if it is missing. A `hello` with a user id that is not in `users` gets `error` with the new code `unknown_user`, and the connection stays not ready.

## 6. Generator

### How it finds the difference

1. Run all migrations of core and of the package into an empty in-memory SQLite database. This is the **current shape**.
2. Build a second empty in-memory database from the compiled schema, with the generator's own canonical DDL. This is the **wanted shape**.
3. Read both shapes back from SQLite (`pragma_table_xinfo`, `pragma_index_list`, `pragma_index_xinfo`, `pragma_foreign_key_list`, and the named `CHECK` constraints from the table's stored SQL) and compare them.

Migrations stay the one source of truth. There is no snapshot file. A hand-written migration is compared in the same way as a generated one.

The comparison covers: tables, columns, column types, `NOT NULL`, defaults, the primary key, foreign keys with their delete action, indexes with their column order and uniqueness, and `CHECK` constraints. The generator names each `CHECK` constraint (`ck_<table>_<field>`). The comparison does not use the name: it compares constraints by their normalized text only, so a hand-written `CHECK` with no name and the same expression is equal to the generated one. The name appears only in messages. Column order and index names are not compared either.

### What it writes

- A new table: `CREATE TABLE ... STRICT` and its indexes.
- A new column that SQLite can add in place: `ALTER TABLE ... ADD COLUMN`.
- A new or removed index: `CREATE INDEX` or `DROP INDEX`.
- Any other change (a type, `NOT NULL`, a default, a foreign key, a `CHECK`, a dropped column that an index or constraint uses): the SQLite table-rebuild sequence. It creates the new table, copies the rows, drops the old table, renames the new one and creates the indexes again.
- A `-- down` section that reverses the `-- up` section.

Every table is a `STRICT` table. The generator writes deterministic output: the same two shapes always give the same bytes.

### Changes that need a decision

The generator never guesses and never asks a question at a prompt. When a change is ambiguous or loses data, it writes no file, exits with code 3, and prints the exact flags that make the change explicit, quoted for a shell.

| Change | The generator refuses until |
|---|---|
| A field or collection is gone and another is new | `--rename notes.title:notes.name`, or `--allow-drop notes.title` |
| A field or collection is gone | `--allow-drop notes.title` |
| A new required field with no default, on any table | `--backfill notes.priority=0` (a literal that the up step writes into existing rows) |
| A field becomes required and has no default | `--backfill` as above, for rows that hold `null` |
| A type change, also between `int` and `date` (their `CHECK`s differ) | `--allow-cast notes.count` (the up step uses `CAST`), and the generator refuses a cast that SQLite cannot do without loss for every value (for example text to int) unless `--allow-lossy notes.count` is given. A value that does not fit the range of a new `int` or `date` column fails its `CHECK` at run time, and the whole migration rolls back |
| An enum loses a value | `--backfill notes.state=draft` for the rows that hold the removed value |
| A new unique index | nothing; the migration fails at run time if rows conflict, and the whole migration rolls back |

A down step can lose data: the down of an added column drops the column. The generated file states this in a comment at the top of the `-- down` section.

## 7. Migration files and the runner

### File format

One file for each migration: `packages/<package>/migrations/NNNN_<name>.sql`. `NNNN` is a four-digit sequence number with no gaps.

```sql
-- ferrobase migration, format 1
-- up
ALTER TABLE "notes_notes" ADD COLUMN "pinned" INTEGER NOT NULL DEFAULT 0 CONSTRAINT "ck_notes_notes_pinned" CHECK ("pinned" IN (0, 1));
-- down
-- This step loses the data of: notes_notes.pinned
ALTER TABLE "notes_notes" DROP COLUMN "pinned";
```

The header line reserves the format number. The TypeScript data step (part 3b) does not change the format: it is a separate file, `NNNN_<name>.data.ts`, beside the SQL file. The checksum of a migration that has a data step covers both files.

A hand-written migration uses the same format. A migration with no `-- down` section is valid; `migrate down` stops at it with an error that names the file.

### Runner

- A `_migrations` table stores, for each applied migration: package, name, a SHA-256 of the file's bytes, and the time.
- At start, `serve` runs core's pending migrations, then each package's pending migrations in name order. Before it opens the database, it does everything that can fail without it: the schemas, the server bundle and the web build. So such a failure applies no migration.
- All pending migrations of one start run in one transaction. If one fails, none is applied, and the error names the package, the file and the SQL error.
- Foreign keys are enforced (`PRAGMA foreign_keys = ON`) on every connection that serves clients. The migration runner is the one exception: it sets `PRAGMA foreign_keys = OFF` before it begins the migration transaction, runs `PRAGMA foreign_key_check` before the commit (a violation fails the migration and rolls it back), and sets `PRAGMA foreign_keys = ON` after the transaction ends, on success and on failure. This is the procedure of the SQLite documentation for a table rebuild. With foreign keys on, `DROP TABLE` runs the delete actions and removes or nulls the rows of referencing tables (proved in section 12). The runner checks that the pragma reads back as off before it begins, and as on afterwards; if not, it stops.
- Change capture is off while migrations run, so a rebuild's copy and drop produce no change events.
- A package cannot change a core table. After each package file, the runner compares the core tables (the tables that core's files make) with their shape before the first package file of the start. A change, a drop, or a new index or trigger on a core table fails the whole transaction and names the file and the table. `migrate check` and `migrate generate` report the same error.
- The server refuses to start, and names the file, when:
  - an applied migration's file has changed (checksum),
  - an applied migration's file is gone,
  - a file sorts before an applied migration and is not applied (a migration added in the middle),
  - the sequence numbers have a gap or a duplicate.
- After the migrations, the server compares the tables with the compiled schema by the same comparison as the generator (section 6). If they disagree, it refuses to start, prints the differences, and prints the `migrate generate` command to run. This replaces `check_tables` of the thin slice.
- `down` runs the `-- down` sections in reverse order, in one transaction, and removes the rows from `_migrations`.

### Change feed

- A migration's writes do not go to subscribers: no client is connected while migrations run.
- A cascaded delete (`onDelete: 'cascade'`) and a `setNull` update must reach subscribers as normal `change` frames in the same commit as the delete that caused them. The delete rule is checked only for the row that the user names.
- The SQLite preupdate hook reports the rows that a foreign-key action changes (proved in section 12), so SQLite does the cascade and the writer reads the changes from the hook. The writer increases `_version` once for each row that a `setNull` action changes.

## 8. Commands

Each command is non-interactive, reads `--app <dir>`, and has `--json` for output that an agent can parse. Without `--json` the output is plain text. Errors go to stderr. The exit code is 0 for success, 1 for an error, 2 for a usage error, and 3 when `generate` needs a decision. `generate` writes the file to a temporary name first and then links it to its name, so it never leaves a partial file.

| Command | What it does |
|---|---|
| `ferrobase migrate generate --package <p> --name <n> [decision flags]` | Writes the next migration file and prints its path. Writes nothing and exits 0 with "no changes" when the shapes agree. |
| `ferrobase migrate check` | For every package: exits non-zero when the migrations and `schema.ts` disagree, and prints the differences. Touches no database. For CI. |
| `ferrobase migrate status --data <dir>` | Lists the applied and the pending migrations of each package. |
| `ferrobase migrate down --data <dir> --package <p> --to <name>` | Runs down steps until `<name>` (with or without `.sql`) is the last applied migration. `--to none` removes all of the package's tables. Takes the data-directory lock, so it cannot run beside a server. |
| `ferrobase schema print --package <p>` | Prints the compiled schema as JSON. |

`serve` and `build` evaluate every `schema.ts`. A schema error fails both, with the file and the reason.

## 9. Changes to the thin slice

- `ferrobase-data`: `Schema` is built from the compiled schema. `FieldType` gains `Date`, `Enum`, `Json` and `Relation`. `Scalar`, or the row value type, gains a JSON value for `json` fields; a `json` value is refused as a rule operand at `check` time. A field can be nullable. Inserts apply defaults. The type check enforces `required`, enum values and the `date` range.
- `ferrobase-build`: a schema bundle step beside the server bundle step.
- `ferrobase-js`: a context with no clock, random source or I/O, for schema evaluation.
- `ferrobase-sync`: collection addresses with a package part; the error code `unknown_user`.
- `client/`: the `schema` entry point with the builder and the inferred types; `ferrobaseCollection` takes a schema collection; `json` fields can hold objects and arrays.
- `example/`: `schema.ts` replaces `schema.json`; the migration is generated; the row types are inferred; `e2e/start-server.sh` passes `--dev-user alice --dev-user bob`.
- A new crate `ferrobase-migrate` holds the shape reader, the comparison, the generator and the runner. `ferrobase-data` depends on nothing new.

## 10. Testing

- **Builder (vitest):** each field type and option gives the expected compiled schema; rule functions give the expected trees; the inferred row types are checked with type tests (`expectTypeOf`).
- **Schema evaluation (Rust):** a bad schema names its file and reason: an unknown type, a bad name, a relation to a missing collection, `setNull` on a required field, a default of the wrong type, a schema that reads the clock.
- **Generator, fixed cases:** one test for each row of "What it writes" and of "Changes that need a decision", with the generated file compared to an expected file.
- **Generator, property test:** for random pairs of valid schemas A and B:
  1. the migration from A to B, applied to a database at A, gives a shape equal to a new database at B;
  2. its down step gives the shape of A again;
  3. rows that both shapes can hold keep their values through up, and through a table rebuild;
  4. the generator run again on the result reports no changes.
- **Runner:** each refusal of section 7; a failed migration leaves the database unchanged; `down` and `--to none`.
- **Cascade:** the proof test of section 7, then a protocol test: a subscriber of child rows gets a delete for each row when the parent is deleted.
- **Parity:** the SQL-against-Rust rule test of the thin slice runs on the new types (`date`, enum, nullable fields, relation).
- **End to end:** the six browser tests pass on the generated schema. CI runs `ferrobase migrate check` on the example, on the three targets.

## 11. Decisions made in this spec

| Decision | Reason |
|---|---|
| The builder is real code in `@ferrobase/client/schema`, not a virtual module | `tsc`, the web build and the server read one file; the client gets types with no generation step. The cost is a version check between the binary and the client package. |
| The comparison reads both shapes from SQLite | A hand-written migration and a generated one are compared in the same way; there is no second description of the database to drift. |
| Every table is `STRICT` | SQLite refuses a value of the wrong type, which protects the parity of rules in SQL and in Rust. |
| `date` is integer milliseconds | It compares the same in SQLite, Rust and JavaScript, with no time-zone or text-format question. |
| `json` has no rule operators | A rule on JSON contents cannot be proved equal in SQL and Rust in this part. |
| The generator refuses and prints flags; it never prompts | Agents and CI can run it. |
| All pending migrations of a start are one transaction | A failed upgrade leaves the database as it was. |
| `--dev-user` creates users | Seed data is sub-project 4, and auth is part 1c; tests need users before both. |

## 12. Open risks

1. **Preupdate hook and foreign-key actions.** Proved or replaced in the first task (section 7).
   Proved (SQLite 3.50.2, `crates/ferrobase-data/tests/sqlite_facts.rs`): with `foreign_keys = ON`, the preupdate hook reports each child row that a `CASCADE` deletes and each `SET NULL` as an update with the old and the new value. A `DROP TABLE` of a table that other tables reference also reports all of its row deletes and the cascaded changes; a `DROP TABLE` of an unreferenced table reports nothing. Task 10 uses SQLite's cascade and reads the cascaded deletes from the hook. Task 10 must not rely on a hook event for the rows of a dropped table that nothing references.
2. **`CHECK` constraints are not in a pragma.** The comparison reads them from the stored table SQL. A hand-written constraint in another form reads as a difference. The plan must define the normalization and test it.
3. **Table rebuild inside one transaction with other migrations.** The 12-step SQLite procedure assumes `foreign_keys = OFF`; this design uses `defer_foreign_keys`. The plan must prove that a rebuild of a table that other tables reference works this way.
   Proved (SQLite 3.50.2): a rebuild with `foreign_keys = ON` and `defer_foreign_keys = ON` does not work. `DROP TABLE parent` runs the foreign-key actions: `CASCADE` deletes the child rows and `SET NULL` nulls them, and a `RESTRICT` child does not block the drop. This holds for both sequences: (1) create `parent_new`, copy, drop `parent`, rename `parent_new`; and (2) rename `parent` to `parent_old`, create `parent`, copy, drop `parent_old`. In sequence 1 the commit fails with `FOREIGN KEY constraint failed` when a `RESTRICT` child exists, although `foreign_key_check` returns no rows. With only a `CASCADE` child, or only a `SET NULL` child, the commit succeeds and the rows are deleted or nulled for good: this is silent data loss, not a loud failure. In sequence 2 the rename moves the children's foreign keys to `parent_old`, so they dangle, and the commit fails. `legacy_alter_table = ON` changes neither result. `PRAGMA foreign_keys = OFF` inside a transaction does not fail and does nothing.
   What works: set `foreign_keys = OFF` before `BEGIN`, run the plain rebuild (sequence 1), run `foreign_key_check`, commit, set `foreign_keys = ON`. All child rows survive, the children's foreign keys name `parent` after the commit, `foreign_key_check` returns no rows, and the keys are enforced again on the rebuilt table (a missing parent, a `RESTRICT` delete, a `CASCADE` and a `SET NULL`). Section 7 uses this route with the plain rebuild. A second route also works and is not used: stash and drop the referencing tables, rebuild the parent, recreate them and copy the rows back.
   Proved (SQLite 3.50.2): with `foreign_keys = OFF` and a preupdate hook, the copy into `parent_new` reports one insert per row, and `DROP TABLE parent` reports nothing. Task 10 must treat the copy's inserts as migration noise, not as changes of the `parent` collection.
4. **Type inference cost.** Deep generic types can slow `tsc` on a large schema. The type tests include a schema with 50 collections and a time limit.
5. **`STRICT` tables.** Proved (SQLite 3.50.2): a `STRICT` table refuses text that is not an integer in an `INTEGER` column ("cannot store TEXT value in INTEGER column") and converts `'12'` to an integer. It stores an integer given to a `REAL` column as a real. A named `CHECK` works and its error names the constraint. `ALTER TABLE ... ADD COLUMN` with `NOT NULL DEFAULT` and a named `CHECK` works on a table with rows. `pragma_table_xinfo` reports the declared type, and the stored SQL in `sqlite_schema` keeps the constraint names.

## 13. Changes made during the build

Each line states what differs from the text above, or a detail that the text left open.

- `migrate generate` exits with code 3, not 2, when it needs a decision: clap uses 2 for a usage error.
- A field with a `default` is `NOT NULL` and is not nullable in `InferRow`, also when it is not required.
- The runner turns foreign keys off before its transaction and runs `foreign_key_check` before the commit; it does not use `defer_foreign_keys` (section 12, risk 3).
- The table rebuild creates the temporary table `_new_<t>`, copies the rows, drops the old table and renames `_new_<t>`. A collection rename is always a rebuild.
- An index name is `ix_<table>:<fields>`. Index names, `CHECK` names and column order are not compared.
- A plain index can end with `id` (plan mail-2, Task 15): a keyset read in `id` order within an equality prefix. `id` first, in the middle, alone, or in a unique index is refused (section 4, "Field types").
- The compiled JSON keeps the declaration order of collections and fields, always has `required`, and compiles a field's `unique: true` to an index. `InferInsert` is added beside `InferRow`. The collection names `compiled` and `collections` are refused.
- The server bundle keys hooks by address `<package>/<collection>`, so the hooks of one package never run for a collection of another package with the same short name.
- A change whose old row cannot be read is `OldRow::Unreadable { id }`: the change feed keeps the `id` and sends a delete.
- A `json` value is nested at most 64 deep, on the client and on the server. A JavaScript number must hold each of its numbers exactly, so that a hook and another client see the value that was sent; a hook still normalizes the number text and moves integer-like keys first.
- A `hello` from a user that is not in `users` gets `unknown_user`. The client then stops for good: a write that the server committed resolves, a sent write with no answer rejects with `unknown_outcome`, and a write never sent rejects with `unknown_user`.
- The builder refuses, in its types and at run time, an ordering operator (`lt`, `lte`, `gt`, `gte`) on a `bool`, enum or relation field or with a `null` literal, and a `json` field in any comparison. A declared field named `then` or `toJSON` wins over the special case of the rule proxy.
- `ferrobaseCollection` gives the row type `FerrobaseRow<C>` with a read-only `_version`, takes `InferInsert<C>` for inserts through a Standard Schema, and fills the defaults into the optimistic row (section 4, "Client types").
- A package cannot change a core table: the runner refuses it (section 7).
- `generate` writes through a synced temporary file; `migrate down --to` takes the name with or without `.sql`.
- An `int` is limited to JavaScript's safe integers and a `date` to the range of a JavaScript `Date`, each with a `CHECK` on its column; the server, the client and the check of a default use the same ranges, and text with a NUL character is refused. `int` and `date` are now two shapes, so a change between them is a cast (a copy that fails the `CHECK` for a value outside the new range).
