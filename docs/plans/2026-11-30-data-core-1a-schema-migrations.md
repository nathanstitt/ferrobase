# Data core 1a: schema file and migrations: implementation plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A package declares its collections in `schema.ts`; `ferrobase migrate generate` writes the next SQL migration from the difference between the migrations and the schema; the server runs migrations at start and refuses to serve when tables and schema disagree.

**Architecture:** The schema builder is TypeScript in `@ferrobase/client/schema`. The server bundles `schema.ts` with Rolldown, evaluates it in a pure QuickJS context, and gets a JSON "compiled schema". A new crate `ferrobase-migrate` reads the shape of a SQLite database, builds the wanted shape from the compiled schema, compares them, writes migration files and runs them. `ferrobase-data` uses the compiled schema for types, defaults and rules.

**Tech stack:** Rust 1.100.1 (edition 2024, MSRV 1.97), rusqlite 0.37 (bundled SQLite, `preupdate_hook`), rquickjs =0.15.0, rolldown =1.3.2, proptest, sha2; TypeScript 7, vitest 5, Playwright; pnpm 12.

**Spec:** `docs/specs/2026-11-30-data-core-1a-schema-migrations-design.md` (binding). Parent: `docs/specs/2026-11-30-ferrobase-design.md` section 4.

## Global constraints

- No Node, Bun or Deno at build or run time of the server. Node is a test tool only. pnpm only, never Bun. No Docker.
- Every task ends with all of these green: `cargo fmt --all --check`; `CARGO_BUILD_WARNINGS=deny cargo clippy --workspace --all-targets`; `cargo test --workspace`. A task that touches `client/`, `example/` or `e2e/` also runs: `pnpm exec vitest run` and `pnpm exec tsc --noEmit` in `client/`; `pnpm exec tsc --noEmit` in `example/`; `cargo build --release -p ferrobase` then `pnpm exec playwright test` in `e2e/`.
- Test-first: write the test, see it fail for the expected reason, then write the code. Record the failing output in the task report.
- A failing check is fixed at its cause. Never re-run to get a pass, raise a timeout, add a retry or a sleep, skip a test, or add `#[allow]`. An exception to a lint is `#[expect(lint, reason = "...")]` on one item.
- Library crates return `thiserror` enums that keep their source; `anyhow` only in the binary crate `crates/ferrobase`. Public error enums are `#[non_exhaustive]`.
- Every public item has a doc comment (`missing_docs` is on). No `unsafe` (`unsafe_code = "forbid"`).
- New operations get a `tracing` span or event (ids, names, counts, codes; never row values, defaults or backfill values). Output goes to stderr; stdout of `serve` holds only the ready line; stdout of a `migrate` or `schema` command holds only its result.
- SQL: a value is always a bound parameter at run time. An identifier in SQL text comes only from a validated schema name. The generator writes literals (defaults, enum values, backfill values) into migration file text through ONE quoting function, `ferrobase_migrate::sql::literal`, which has its own tests (quotes, NUL, non-finite numbers refused).
- Wire protocol: frames and existing error codes do not change, except what this plan names: collection addresses get a package part, and the code `unknown_user` is new.
- No backward compatibility: `schema.json` and its reader are removed, not kept beside the new format. The example's migration is replaced, not upgraded.
- TypeScript: no `any`, 4-space indent, single quotes, no semicolons. Rust: `rustfmt.toml` of the repository.
- Commits: one or more for each task, conventional prefix, no mention of AI or Claude. Add files by explicit path.
- Documentation and messages: short plain sentences, active voice, present tense.

## Review focus

1. A hand-written migration that is correct but written in another form (other constraint order, quoted identifiers, a `CHECK` with other spacing) must compare as equal, or the difference message must say exactly what differs. A false difference blocks `serve` for a correct database.
2. A table rebuild must keep every row and every value, including `NULL`, empty text, large integers, and text that contains quotes; and it must keep working when other tables reference the rebuilt table.
3. A failed migration (SQL error, foreign-key violation, unique conflict) must leave the database exactly as before: no table, no row, no `_migrations` entry.
4. A default, an enum value or a backfill literal with a quote, a semicolon or a comment marker must not change the meaning of the generated SQL.
5. A nullable field in a rule: `eq(note.due, null)`, comparison of `NULL` with a value, and `not` of such a comparison must give the same rows in SQL and in Rust.

---

### Task 1: Prove three SQLite facts

**Files:**
- Create: `crates/ferrobase-data/tests/sqlite_facts.rs`
- Modify: `docs/specs/2026-11-30-data-core-1a-schema-migrations-design.md` (section 12: record each result)

**Interfaces:**
- Produces: three recorded facts that Tasks 7, 9 and 10 read. No code API.

These are tests of SQLite through rusqlite, not of Ferrobase code. Each asserts the behaviour that it finds, so a later SQLite upgrade that changes it fails the test.

- [ ] **Step 1: Fact A, the preupdate hook and foreign-key actions.** Tables `parent(id TEXT PRIMARY KEY)` and `child(id TEXT PRIMARY KEY, parent TEXT REFERENCES parent(id) ON DELETE CASCADE, other TEXT REFERENCES parent(id) ON DELETE SET NULL)`, `PRAGMA foreign_keys = ON`, a preupdate hook that records `(table, action, old id)`. Delete one parent with two children. Record whether the hook reports the two child deletes, and (second case) the `SET NULL` update. Write the assertion for what happens.
- [ ] **Step 2: Fact B, a table rebuild inside a transaction.** With `foreign_keys = ON`: begin a transaction, `PRAGMA defer_foreign_keys = ON`, rebuild `parent` (create `parent_new`, copy rows, `DROP TABLE parent`, `ALTER TABLE parent_new RENAME TO parent`) while `child` rows reference it, run `PRAGMA foreign_key_check`, commit. Record: does the `DROP TABLE` run its implicit delete and fire `ON DELETE CASCADE` on `child` (which would delete child rows)? Do the child rows survive? Does `child`'s foreign key point to the new `parent` after the rename (`PRAGMA legacy_alter_table` is off)? If child rows are lost, find the sequence that keeps them inside one transaction (for example rename the old table away first, or rebuild the referencing tables too) and assert that sequence.
- [ ] **Step 3: Fact C, `STRICT` tables.** A `STRICT` table refuses text in an `INTEGER` column; stores an integer given to a `REAL` column as a real; allows `CHECK` constraints with names; `ALTER TABLE ... ADD COLUMN` with `NOT NULL DEFAULT` and a named `CHECK` works; `pragma_table_xinfo` reports the declared type; the stored SQL in `sqlite_schema` keeps the constraint names.
- [ ] **Step 4:** Run `cargo test -p ferrobase-data --test sqlite_facts`. Write the three results into section 12 of the spec as "Proved: ..." lines, with the consequence: for A, whether Task 10 uses SQLite's cascade or a writer-side cascade; for B, the rebuild sequence that Task 7 must generate.
- [ ] **Step 5:** Commit: `test(data): SQLite facts for cascades, rebuilds and strict tables`.

---

### Task 2: Schema builder in the client package

**Files:**
- Create: `client/src/schema.ts`, `client/tests/schema.test.ts`, `client/tests/schema-types.test.ts`
- Modify: `client/package.json` (add the export `"./schema": "./src/schema.ts"`)

**Interfaces:**
- Produces: the module `@ferrobase/client/schema` with `defineSchema`, `collection`, `text`, `int`, `real`, `bool`, `date`, `enumOf`, `json`, `relation`, the expression helpers `eq`, `ne`, `lt`, `lte`, `gt`, `gte`, `and`, `or`, `not`, and `user`; the types `SchemaDefinition`, `CollectionDefinition`, `InferRow<C>`, `CompiledSchema`.
- Produces: the compiled schema JSON (the value of `defineSchema(...).compiled`):

```json
{
    "formatVersion": 1,
    "collections": {
        "notes": {
            "fields": {
                "title": { "type": "text", "required": true },
                "private": { "type": "bool", "required": false, "default": false },
                "state": { "type": "enum", "values": ["draft", "done"], "required": false, "default": "draft" },
                "due": { "type": "date", "required": false },
                "owner": { "type": "relation", "target": "users", "onDelete": "cascade", "required": true }
            },
            "indexes": [{ "fields": ["owner"], "unique": false }],
            "rules": { "read": { "or": [] }, "create": null, "update": null, "delete": null }
        }
    }
}
```

Rules use the expression tree of the thin slice (`{"eq":[{"field":"owner"},{"user":"id"}]}`). `unique: true` on a field compiles to an entry in `indexes`. Object keys are emitted in a fixed order so that the same schema gives the same bytes.

- [ ] **Step 1: Tests of the compiled output.** In `schema.test.ts`: the example of spec section 4 gives the JSON above (full expected value); each field type with each option; `unique: true` gives an index; a rule function is called once with a proxy whose property read gives `{ field: name }`; a rule that reads a field that the collection does not have throws with the collection and field name; `defineSchema` output has `compiled` and one typed entry for each collection. The builder does NOT validate names, relation targets or default types: Rust does (Task 3), so that one validator exists. Test that an invalid name passes the builder unchanged.
- [ ] **Step 2: Type tests.** In `schema-types.test.ts` with vitest's `expectTypeOf`: `InferRow` of the example collection is `{ id: string; title: string; private: boolean; state: 'draft' | 'done'; due: number | null; owner: string }` (a field with `required: true` or with a `default` is not nullable; others include `null`); `json<{ a: number }>()` gives that type or `null`; a 50-collection schema type-checks (the file is generated by a loop in the test's own fixture file, checked in).
- [ ] **Step 3:** Run both; see them fail (module missing).
- [ ] **Step 4:** Implement `client/src/schema.ts`. It imports nothing from Node and nothing that reads the clock or random numbers. It must run in QuickJS (ES2023, no DOM).
- [ ] **Step 5:** Run `pnpm exec vitest run` and `pnpm exec tsc --noEmit`. Commit: `feat(client): schema builder with inferred row types`.

---

### Task 3: Compiled schema in `ferrobase-data`

**Files:**
- Modify: `crates/ferrobase-data/src/schema.rs`, `names.rs`, `scalar.rs`, `lib.rs`, `capture.rs`, `database.rs` (only what the new types force), and their tests
- Modify: `crates/ferrobase-sync/src/*` and tests, `crates/ferrobase/src/app.rs` and tests, `client/src/collection.ts` and tests, `example/lib/db.ts`, `example/packages/notes/schema.json` (interim, see Step 5), `example/packages/notes/migrations/0001_notes.sql`, `e2e/` where a collection name appears

**Interfaces:**
- Consumes: the compiled schema JSON of Task 2.
- Produces:

```rust
pub enum FieldType { Text, Int, Real, Bool, Date, Enum(Vec<String>), Json, Relation { target: CollectionName, on_delete: OnDelete } }
pub enum OnDelete { Restrict, Cascade, SetNull }
pub struct Field { pub field_type: FieldType, pub required: bool, pub default: Option<Value> }
pub struct Index { pub fields: Vec<String>, pub unique: bool }
pub struct Collection { pub fields: BTreeMap<String, Field>, pub indexes: Vec<Index>, pub rules: Rules }
impl Schema {
    pub fn from_compiled(package: &PackageName, json: &str) -> Result<Schema, SchemaError>;
    pub fn merge(&mut self, other: Schema) -> Result<(), SchemaError>;
    pub fn validate(&self) -> Result<(), SchemaError>;   // runs on the merged schema: relation targets exist
}
pub struct PackageName(..);                 // [a-z][a-z0-9]*, and the reserved value `core`
impl CollectionName {
    pub fn package(&self) -> Option<&PackageName>;  // None for a core collection
    pub fn short(&self) -> &str;
    pub fn table(&self) -> String;                  // "<package>_<short>", or "<short>" for core
}
pub enum Value { Null, Bool(bool), Int(i64), Real(f64), Text(String), Json(serde_json::Value) }
pub type Row = BTreeMap<String, Value>;
```

`CollectionName` parses and prints the address form `<package>/<collection>` (core: `<collection>`). `Scalar` stays the type of a rule operand; `Value` is the type of a row value. A `Value::Json` cannot convert to a `Scalar`.

- [ ] **Step 1: Tests in `crates/ferrobase-data/tests/schema.rs`.** `from_compiled` accepts the Task 2 example. It refuses, with an error that names the collection and field: an unknown `formatVersion` (the message names the supported version); an unknown type; a name that fails `[a-z][a-z0-9_]*`, starts with `_` or `sqlite_`, or is a SQLite keyword (use the list from `sqlite3_keyword_name`, read through rusqlite at test time and compared with a static list in the code); a declared `id`; a default of the wrong type; a default that is not a member of the enum; `setNull` on a required field; an empty enum or a duplicate enum value; an index on a field that does not exist; an index on a `json` field; a rule that fails `Expr::check`. `validate` on a merged schema refuses a relation to a collection that does not exist and a relation to a collection of another package. `table()` gives `notes_notes` and `users`.
- [ ] **Step 2:** See them fail. Implement.
- [ ] **Step 3: Naming through the stack.** Change `CollectionName` use in `ferrobase-sync` (the `collection` of `sub` and `write` frames is the address `notes/notes`), in the client (`ferrobaseCollection` sends the address it is given; Task 13 gives it the typed form), in `example/lib/db.ts` and in every test. An address that does not parse gets `unknown_collection`.
- [ ] **Step 4:** SQL in `database.rs` and `capture.rs` uses `collection.table()`. The preupdate hook maps a table name back to its collection through a map built from the schema, not by string splitting.
- [ ] **Step 5: Interim example files (removed in Tasks 5 and 9).** `crates/ferrobase/src/app.rs` reads `packages/<p>/schema.json` as the compiled format and calls `from_compiled`. Rewrite `example/packages/notes/schema.json` in the compiled format (all four fields `required: true`, as today). Rewrite `0001_notes.sql` to create `notes_notes`. `check_tables` uses `table()`. Remove `Schema::from_json` and the old format.
- [ ] **Step 6:** Run all checks of the global constraints, including e2e. Commit: `feat(data): compiled schema with field definitions, package-qualified collections`.

---

### Task 4: Writes, rows and rules with the new field types

**Files:**
- Modify: `crates/ferrobase-data/src/database.rs`, `expr.rs`, `scalar.rs`, `capture.rs`; `crates/ferrobase-data/tests/database.rs`, `expr_differential.rs`, `scalar_json.rs`
- Modify: `crates/ferrobase-sync/src/protocol.rs` (row values), `client/src/protocol.ts` (`json` values), tests

**Interfaces:**
- Consumes: `Field`, `FieldType`, `Value` (Task 3).
- Produces: the type check and normalization of a row against `Collection`; `Expr::check(&Collection, allow_user)` (it takes the collection, not a set of names, so that it can check operators against field types).

- [ ] **Step 1: Write tests (database.rs).** Insert: a missing field with a default gets the default; a missing field that is not required gets `NULL`; a missing required field with no default is `invalid_row`; `null` for a required field is `invalid_row`; an enum value outside the list is `invalid_row`; a `date` that is not an integer, or is outside ±8.64e15, is `invalid_row`; a `json` field accepts an object, an array, a string, a number and `null`, and reads back equal; a `bool` reads back as a boolean; a relation to a row that does not exist is `invalid_row` with the field name. Update: `set` of an unknown field, of `id` or of `_version` is `invalid_row` (as now); the same type rules. Delete of a row that a `restrict` relation references is `conflict`. Every case is checked after the hook runs, too (a hook that returns a bad enum value is `invalid_row`).
- [ ] **Step 2: Rule tests (expr.rs and the differential test).** `check` refuses: a `json` field as an operand (`ExprError::JsonOperand`); `lt`/`lte`/`gt`/`gte` on `bool`, `enum` or `relation` (`ExprError::OperatorNotAllowed`). A literal `null` operand is allowed with `eq` and `ne` only. Extend `eval_agrees_with_sqlite`: tables are `STRICT`; fields are nullable at random; values include `NULL`; operands include the `null` literal; types include `date` and enum. `eq(field, null)` is true exactly for `NULL`; `eq(field, value)` is false for `NULL`; `ne` is its negation; an ordering comparison with `NULL` on either side is false; `not` of a false comparison is true. The SQL form uses `IS` / `IS NOT` and explicit `typeof` guards as the slice does. Run with at least 2000 cases; commit any regression file.
- [ ] **Step 3:** See the tests fail; implement. `read_value` maps a column to `Value` by its `Field` (integer 0/1 to bool, text to JSON for `json`). Foreign-key and `CHECK` failures from SQLite map to `invalid_row` (insert, update) or `conflict` (delete), never to `storage`, and the message names the field when SQLite's message has it.
- [ ] **Step 4: Protocol.** `protocol.rs` rows carry `Value` (a `json` field's value is any JSON; any other field refuses an object or array with `invalid_row`, which needs the collection: the check moves from parse time to the write path, and the parse step keeps the frame-shape check of the slice). `client/src/protocol.ts`: `checkWriteOps` accepts objects and arrays only for fields that the caller marks as `json` (a set of field names given by the collection adapter; Task 13 fills it from the schema; until then it is empty).
- [ ] **Step 5:** All checks. Commit: `feat(data): nullable fields, defaults, date, enum, json and relation values; rules checked against field types`.

---

### Task 5: Evaluate `schema.ts`

**Files:**
- Create: `crates/ferrobase-build/src/schema_bundle.rs`, `crates/ferrobase/src/schema.rs`, `example/packages/notes/schema.ts`
- Modify: `crates/ferrobase-js/src/lib.rs` (a pure evaluation function), `crates/ferrobase-build/src/lib.rs`, `crates/ferrobase/src/app.rs`, `crates/ferrobase/src/lib.rs`, tests in each crate, `example/tsconfig.json` if needed
- Delete: `example/packages/notes/schema.json`

**Interfaces:**
- Produces:

```rust
// ferrobase-build
pub async fn build_schema_bundle(app: &Path, package: &str) -> Result<String, BuildError>;  // an IIFE; its value is the default export's `compiled`
// ferrobase-js
pub fn evaluate_pure(bundle: &str, limit: Duration) -> Result<String, LoadError>;           // the JSON text of the bundle's result
// ferrobase (binary crate library)
pub async fn load_schema(app: &Path) -> anyhow::Result<Schema>;  // core + every package, merged and validated
```

- [ ] **Step 1: `evaluate_pure` tests (ferrobase-js/tests).** It returns the JSON of the result. In its context `Date.now()`, `new Date()` with no argument, `Math.random()`, `performance`, `fetch`, `setTimeout`, `console`, `require` and dynamic `import()` either do not exist or throw an error whose message names the thing and says "a schema must be pure". The time limit and the 64 MB memory limit apply (an endless loop is `LoadError::Timeout`). A result that is not JSON-serializable (a function, a cycle, `undefined`) is an error. Two calls on the same bundle give the same bytes.
- [ ] **Step 2: `build_schema_bundle` tests (ferrobase-build/tests, with fixtures under `tests/fixture`).** A package with a `schema.ts` that imports `@ferrobase/client/schema` (linked in the fixture's `node_modules`) bundles and evaluates to the expected compiled JSON. Errors name the file: no `schema.ts`; a syntax error; an unresolved import; no default export; a default export that was not made by `defineSchema`. Imports of Node built-ins are unresolved-import errors.
- [ ] **Step 3: `load_schema` and `serve`/`build` tests (crates/ferrobase/tests/serve.rs).** On copies of the example: a schema that reads `Date.now()` stops `serve` and `build` with the file name and "pure"; a schema with a relation to a missing collection stops both and names the collection and field; `schema.json` beside `schema.ts` is ignored (no reader exists).
- [ ] **Step 4:** See them fail; implement. `example/packages/notes/schema.ts` is the slice's schema in the builder (four `required` fields, the four rules; `owner` stays `text` until Task 9 adds `users`). Delete `schema.json`. `app.rs` no longer reads JSON.
- [ ] **Step 5:** All checks, including e2e. Commit: `feat: evaluate schema.ts in a pure QuickJS context`.

---

### Task 6: `ferrobase-migrate`: shapes and comparison

**Files:**
- Create: `crates/ferrobase-migrate/Cargo.toml`, `src/lib.rs`, `src/shape.rs`, `src/read.rs`, `src/ddl.rs`, `src/sql.rs`, `src/compare.rs`, `tests/shape.rs`, `tests/compare.rs`
- Modify: root `Cargo.toml` (workspace dependency `sha2`, used in Task 9)

**Interfaces:**
- Consumes: `Schema` (Task 3).
- Produces:

```rust
pub struct Shape { pub tables: BTreeMap<String, Table> }
pub struct Table { pub columns: Vec<Column>, pub indexes: BTreeSet<IndexShape>, pub strict: bool }
pub struct Column { pub name: String, pub sql_type: String, pub not_null: bool, pub default: Option<String>, pub primary_key: bool,
                    pub references: Option<Reference>, pub check: Option<String> }   // `check` is normalized text
pub fn read_shape(conn: &rusqlite::Connection) -> Result<Shape, ShapeError>;          // ignores `_meta`, `_migrations`, `sqlite_*`
pub fn create_statements(schema: &Schema, table: &str) -> Vec<String>;                // canonical DDL: CREATE TABLE ... STRICT, then indexes
pub fn wanted_shape(schema: &Schema, package: Option<&PackageName>) -> Result<Shape, ShapeError>;  // runs the canonical DDL in memory, then read_shape
pub fn compare(current: &Shape, wanted: &Shape) -> Vec<Difference>;
pub enum Difference { TableMissing{..}, TableExtra{..}, ColumnMissing{..}, ColumnExtra{..}, ColumnChanged{ table, column, what: Vec<ColumnChange> },
                      IndexMissing{..}, IndexExtra{..}, NotStrict{..} }
pub mod sql { pub fn literal(value: &Value) -> Result<String, LiteralError>; pub fn ident(name: &str) -> String; }
```

Column type mapping and constraint names are those of spec section 4. `Difference` implements `Display` with one plain sentence each ("the table notes_notes has no column pinned").

- [ ] **Step 1: `sql::literal` tests.** Text with `'`, `"`, `;`, `--`, `/*`, a newline and non-ASCII text round-trips through SQLite (`SELECT <literal>` gives the value back). NUL in text is refused. Integers at `i64::MIN` and `MAX`; reals round-trip exactly; NaN and infinity are refused; bool gives `0`/`1`; `Value::Json` gives the quoted JSON text.
- [ ] **Step 2: Shape tests.** `wanted_shape` of a schema with every field type and option gives the expected `Shape` (written out in the test). `read_shape` of that database equals it. Review focus 1: for one schema, a hand-written `CREATE TABLE` with other spacing, other letter case of keywords, quoted identifiers, constraints in another order, and `CHECK` text with other spacing and redundant parentheses reads to an equal `Shape`. Define the normalization in `read.rs` (tokenize the stored SQL with a small tokenizer for SQLite's lexical rules; lower-case keywords; drop redundant outer parentheses; join tokens with one space) and test the tokenizer on strings, quoted identifiers and comments.
- [ ] **Step 3: Compare tests.** One test for each `Difference` variant and each `ColumnChange` (type, not-null, default, reference target, delete action, check). Equal shapes give an empty list. The order of the result is fixed (by table, then kind, then name).
- [ ] **Step 4:** See them fail; implement. Commit: `feat(migrate): read, build and compare database shapes`.

---

### Task 7: Generator

**Files:**
- Create: `crates/ferrobase-migrate/src/generate.rs`, `src/decisions.rs`, `src/file.rs`, `tests/generate.rs`, `tests/expected/*.sql`

**Interfaces:**
- Consumes: `Shape`, `Difference`, `create_statements`, `sql::literal` (Task 6); the rebuild sequence proved in Task 1.
- Produces:

```rust
pub struct Decisions { pub renames: Vec<(Path, Path)>, pub allow_drop: BTreeSet<Path>, pub backfill: BTreeMap<Path, Value>,
                       pub allow_cast: BTreeSet<Path>, pub allow_lossy: BTreeSet<Path> }   // Path = collection or collection.field, short names
pub fn generate(current: &Shape, schema: &Schema, package: &PackageName, decisions: &Decisions) -> Result<Option<Migration>, GenerateError>;
pub struct Migration { pub up: Vec<String>, pub down: Vec<String>, pub loses_on_down: Vec<String> }
pub fn render(migration: &Migration) -> String;                     // the file text of spec section 7
pub fn parse(text: &str) -> Result<ParsedMigration, FileError>;     // header, up statements, optional down statements
pub enum GenerateError { NeedsDecision(Vec<Needed>), .. }           // each `Needed` has `flag()` -> the exact flag text to pass
```

`generate` returns `Ok(None)` when the shapes agree.

- [ ] **Step 1: Fixed cases.** One test for each row of "What it writes" in spec section 6, each comparing `render` output with a file under `tests/expected/`: a new table with every field type; add a nullable column; add a column with a default; add and drop an index; a unique index; each change that needs a rebuild (type, required, default, relation target, delete action, enum values, drop of an indexed column). For each, also: apply `up` to a database at the old shape and check that the shape equals `wanted_shape`; apply `down` and check that the shape equals the old one.
- [ ] **Step 2: Decision cases.** One test for each row of "Changes that need a decision": without the flag the result is `NeedsDecision` and `flag()` gives the exact text of the spec's table; with the flag the file is written. A rename keeps the column's data (assert a row's value after `up`). A decision that matches nothing (a rename of a field that does not exist, a backfill for a field that needs none) is an error that names it. A backfill value of the wrong type for the field is an error. `--allow-cast` on text to int without `--allow-lossy` is refused.
- [ ] **Step 3: Data through a rebuild (review focus 2).** A table with rows that hold `NULL`, empty text, `i64::MAX`, text with quotes and a JSON value; a second table references it with `cascade`. A rebuild-requiring change, `up`, then every row of both tables is unchanged; `down`, unchanged again where the old shape can hold the value.
- [ ] **Step 4: Determinism and the file format.** `generate` twice gives equal bytes. `parse(render(m))` gives `m`'s statements. `parse` refuses a file with no header, an unknown format number, no `-- up`, or text before `-- up`. `parse` splits statements with the tokenizer of Task 6 (a `;` inside a string or a `CHECK` does not split).
- [ ] **Step 5:** See them fail; implement. Commit: `feat(migrate): generate up and down migrations from a shape difference`.

---

### Task 8: Generator property test

**Files:**
- Create: `crates/ferrobase-migrate/tests/generate_property.rs`, `tests/support/mod.rs` (schema and row strategies)

**Interfaces:**
- Consumes: `generate`, `wanted_shape`, `read_shape`, `compare` (Tasks 6, 7).

- [ ] **Step 1:** Write proptest strategies: a valid `Schema` of 1 to 4 collections with 0 to 6 fields each of random types and options, relations inside the package, and indexes; a second schema made from the first by 1 to 5 random edits (add, drop, rename, retype a field; toggle required; change a default; add or drop a collection or an index; change enum values; change a delete action); rows that are valid for the first schema.
- [ ] **Step 2:** The property, for each pair A, B: compute the decisions that the generator asks for by a loop (call `generate`; on `NeedsDecision`, add each needed decision, choosing drop over rename for a missing-and-new pair half of the time, with a type-correct backfill; call again; at most 20 rounds). Then assert the four properties of spec section 10: (1) `up` on a database at A gives `compare(read_shape, wanted_shape(B)) == []`; (2) `down` gives the shape of A; (3) each row keeps the value of every field that exists in both schemas with the same type, after `up`; (4) `generate` on the result is `Ok(None)`.
- [ ] **Step 3:** Run with 500 cases. Each failure is a generator defect: fix the generator, and add the shrunk case as a fixed test in `tests/generate.rs`. Do not narrow the strategy to avoid a failure; if a combination is truly not supported, the generator must refuse it with a clear `GenerateError`, and the property accepts that error only for a named list of cases in the test.
- [ ] **Step 4:** Commit: `test(migrate): property test of generated migrations`.

---

### Task 9: Runner, `_migrations`, core package and `users`

**Files:**
- Create: `crates/ferrobase-migrate/src/run.rs`, `tests/run.rs`; `crates/ferrobase/core/schema.ts`, `crates/ferrobase/core/schema.compiled.json`, `crates/ferrobase/core/migrations/0001_users.sql` (no `build.rs`: see Step 5)
- Modify: `crates/ferrobase-data/src/database.rs` (remove `migrate`, `check_tables`, `MigrateError`, `TableCheckError`; add the hook below), `crates/ferrobase/src/lib.rs`, `app.rs`, `schema.rs`; `example/packages/notes/schema.ts`, `example/packages/notes/migrations/` (regenerated); tests

**Interfaces:**
- Consumes: `parse` (Task 7), `compare`, `read_shape`, `wanted_shape` (Task 6).
- Produces:

```rust
// ferrobase-migrate
pub struct PackageMigrations { pub package: PackageName, pub files: Vec<MigrationFile> }   // name + bytes; from a directory or embedded
pub fn up(conn: &mut rusqlite::Connection, packages: &[PackageMigrations]) -> Result<Vec<Applied>, RunError>;   // core first; one transaction
pub fn down(conn: &mut rusqlite::Connection, package: &PackageMigrations, to: Option<&str>) -> Result<Vec<Applied>, RunError>;
pub fn status(conn: &rusqlite::Connection, packages: &[PackageMigrations]) -> Result<Vec<PackageStatus>, RunError>;
pub fn check_shape(conn: &rusqlite::Connection, schema: &Schema) -> Result<(), ShapeMismatch>;   // ShapeMismatch lists Differences
// ferrobase-data
impl Database { pub fn with_writer<T: Send + 'static>(&self, f: impl FnOnce(&mut rusqlite::Connection) -> T + Send + 'static) -> Result<T, OpenError>; }
```

`with_writer` runs a closure on the writer thread with capture turned off for its duration; `serve` uses it for `up` and `check_shape` before any client connects.

- [ ] **Step 1: Runner tests (`tests/run.rs`).** `up` applies pending files in order, core first, and records package, name, SHA-256 and time in `_migrations`. Each refusal of spec section 7, with the file named: a changed checksum; a missing applied file; a file that sorts before an applied one and is not applied; a gap or a duplicate in the sequence numbers; a name that is not `NNNN_<name>.sql`. Review focus 3: with two pending files where the second fails (a SQL error; a foreign-key violation found by `foreign_key_check`; a unique conflict), the database is byte-for-byte as before (compare `read_shape`, row counts and `_migrations`). `down` reverses in order and removes the rows; `down` stops with an error at a file with no `-- down` and changes nothing; `to: None` removes every table of the package. `check_shape` is `Ok` after `up` of generated migrations and reports the differences after a hand `ALTER`.
- [ ] **Step 2:** See them fail; implement `run.rs`. Connections set `PRAGMA foreign_keys = ON` at open (`ferrobase-data`'s writer and readers too; add a test that a reader and the writer report it on).
- [ ] **Step 3: Core.** `crates/ferrobase/core/schema.ts` declares `users` with no fields and the rules of spec section 5 (read: `eq(row.id, user.id)`; no create, update or delete). The rule language already allows `id` as a field operand. `0001_users.sql` is generated by the generator once and checked in.
- [ ] **Step 4: `serve`.** Order at start: lock; evaluate schemas; open the database; `up` (core, then packages); `check_shape` (on a mismatch the error prints each difference and the line `run: ferrobase migrate generate --package <p> --name <name>`); web build; listen. `--dev-user <id>` (repeatable, only valid with `--insecure-dev-auth`) inserts missing users after `up`. Tests in `crates/ferrobase/tests/serve.rs`: the mismatch message; `--dev-user` without `--insecure-dev-auth` is an argument error; the three existing start-up refusals still pass with their new messages.
- [ ] **Step 5: Core schema at build time of Ferrobase.** The binary needs core's compiled schema with no Node and no `build.rs` that runs JavaScript. Check in `crates/ferrobase/core/schema.compiled.json` beside `schema.ts`, embed both it and the migration with `include_str!`, and add a test that evaluates `core/schema.ts` through `build_schema_bundle` + `evaluate_pure` and asserts that the result equals the checked-in file (the failure message says how to refresh it: `ferrobase schema print --core > ...`, added in Task 12).
- [ ] **Step 6: Example.** `owner` becomes `relation('users', { required: true, onDelete: 'cascade' })`. Delete `0001_notes.sql` and write the generated one (use a small test-only call of `generate` until Task 12 adds the command; the file must equal what `migrate generate` gives, and Task 12 asserts that). Test helpers and `e2e/start-server.sh` pass `--dev-user alice --dev-user bob`; client tests that use other user ids add them.
- [ ] **Step 7:** All checks, including e2e. Commit: `feat(migrate): migration runner with checksums, one transaction and a shape check; core users table`.

---

### Task 10: Cascades in the change feed

**Files:**
- Modify: `crates/ferrobase-data/src/database.rs`, `capture.rs`; `crates/ferrobase-data/tests/database.rs`; `crates/ferrobase-sync/tests/protocol.rs`; `crates/ferrobase-migrate/src/ddl.rs` only if Task 1 fact A is negative

**Interfaces:**
- Consumes: fact A of Task 1; relations (Tasks 3, 4, 9).

- [ ] **Step 1: Tests.** Data: delete a parent with two `cascade` children and one `setNull` child: the commit has the parent delete, two child deletes and one child update, each with the full old row, and the update with the new row; `_version` of the `setNull` row goes up by one; a `restrict` child gives `conflict` and no change. The delete rule is evaluated for the parent only (a child that the user could not delete directly is still deleted). A cascade of two levels works. Protocol: a subscriber to the child collection gets a `change` delete for each cascaded row in the same commit as the parent's delete, and only for rows that the subscriber could read.
- [ ] **Step 2:** See them fail. Implement by fact A: if the hook reports foreign-key actions, the capture already has the rows: make `_version` increase on `setNull` (a trigger is not allowed: the writer runs an explicit `UPDATE` for `setNull` children before the delete, or the DDL uses `RESTRICT` for `setNull` and the writer does it; choose the one that the tests pass with and state it in the report). If the hook does not report them, the writer performs the cascade itself, depth-first, in the same transaction before the parent delete, and the canonical DDL uses `ON DELETE RESTRICT` for every relation (update `ddl.rs`, the expected files of Task 7, and the generated migrations).
- [ ] **Step 3:** All checks. Commit: `feat(data): cascaded deletes and set-null updates reach the change feed`.

---

### Task 11: `unknown_user` and the `users` collection on the wire

**Files:**
- Modify: `crates/ferrobase-sync/src/server.rs`, `protocol.rs`, `tests/protocol.rs`; `client/src/protocol.ts`, `connection.ts`, tests; `docs/specs/2026-11-30-thin-slice-design.md` (section 6: the new code)

**Interfaces:**
- Consumes: `users` (Task 9).
- Produces: the error code `unknown_user`.

- [ ] **Step 1: Tests.** Protocol: `hello` with a user id that is not in `users` gets `error` with code `unknown_user`, and a later `sub` gets `not_ready`; a second `hello` with a valid id on the same connection then succeeds. A `sub` to `users` returns only the caller's own row. A write to `users` is `rule_denied`. Client: `connect` with an unknown user rejects pending work with a `FerrobaseError` of code `unknown_user`, reports it through `onProtocolError`, and does NOT reconnect in a loop (the status becomes `closed`; assert the factory call count with fake timers).
- [ ] **Step 2:** See them fail; implement. The lookup runs in `spawn_blocking` with the connection span.
- [ ] **Step 3:** All checks. Commit: `feat(sync): refuse a hello from a user that does not exist`.

---

### Task 12: Commands

**Files:**
- Create: `crates/ferrobase/src/migrate.rs`, `crates/ferrobase/tests/migrate.rs`
- Modify: `crates/ferrobase/src/main.rs`, `lib.rs`; `.github/workflows/ci.yml`; `README.md`

**Interfaces:**
- Consumes: Tasks 5 to 9.
- Produces: the commands of spec section 8, and `ferrobase schema print --core`.

- [ ] **Step 1: Tests (run the binary, as `tests/serve.rs` does).** `migrate generate`: on the example with no change prints "no changes" and exits 0, writes nothing; after adding a field to a copy's `schema.ts` writes `0002_<name>.sql` with the next number and prints its path; with `--json` prints `{"status":"written","path":...,"statements":n}` or `{"status":"no_changes"}`; a change that needs a decision exits 2, writes nothing, and prints each needed flag (with `--json`: `{"status":"needs_decision","flags":[...]}`); each decision flag parses (`--rename a.b:a.c`, `--allow-drop`, `--backfill a.b=<json literal>`, `--allow-cast`, `--allow-lossy`); a `--name` that is not `[a-z0-9_]+` is refused. `migrate check`: exit 0 on the example; exit 1 with the differences after a schema edit; it creates no file and needs no `--data`. `migrate status`: lists applied and pending for each package. `migrate down`: reverses to `--to`; refuses while a server holds the data-directory lock, and names the directory. `schema print`: prints the compiled JSON of a package, and of core with `--core`. The example's checked-in `0001` files equal what `migrate generate` writes from an empty migrations directory (this closes Task 9 Step 6).
- [ ] **Step 2:** See them fail; implement with clap subcommands. Exit codes: 0 success, 1 failure, 2 needs a decision. Stdout holds only the result.
- [ ] **Step 3: CI and README.** Add a step to the `rust` job after the release build: `./target/release/ferrobase migrate check --app example`. README: a section "Change the schema" with the three steps (edit `schema.ts`, `migrate generate`, commit the file) and the decision flags.
- [ ] **Step 4:** All checks. Push the branch and read the CI result on the three systems. Commit: `feat: migrate generate, check, status and down; schema print`.

---

### Task 13: Typed client collection, example and documents

**Files:**
- Modify: `client/src/collection.ts`, `index.ts`, tests; `example/lib/db.ts`, `example/app/index.tsx`, `example/packages/notes/server.ts`, `example/ferrobase-server.d.ts`; `e2e/notes.spec.ts`; `docs/specs/2026-11-30-ferrobase-design.md` (section 4 and section 12: the five parts, and what 1a decided)

**Interfaces:**
- Consumes: the builder types (Task 2), `json` field marking (Task 4).
- Produces: `ferrobaseCollection({ connection, package: 'notes', collection: schema.notes })`, whose row type is `InferRow` of the collection, with the address `notes/notes` and the set of `json` fields taken from the schema.

- [ ] **Step 1: Tests.** Client (vitest, against the real server): a collection made from the example schema has the inferred row type (a type test: inserting a row with a wrong enum literal is a type error, asserted with `// @ts-expect-error`); a `json` field round-trips an object through insert and a second connection's snapshot; a nullable `date` round-trips `null` and a number. Example: add to the notes screen nothing new; the e2e suite's six tests pass unchanged except for names.
- [ ] **Step 2:** See them fail; implement. Remove the hand-written row type in `example/lib/db.ts`. `example/ferrobase-server.d.ts` types a hook's row from the schema (`InferRow`), and `server.ts` loses its `typeof row.title === 'string'` guard only if the type now proves it.
- [ ] **Step 3: Documents.** Update the overall design: section 12 lists parts 1a to 1e; section 4 states the decisions of spec section 11 in one line each. Mark the 1a spec `Status: built`.
- [ ] **Step 4:** All checks, including e2e three times in a row. Push; read CI on the three systems. Commit: `feat(client): collections typed from the schema; example on schema.ts`.
