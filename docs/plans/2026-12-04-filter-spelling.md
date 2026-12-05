# Filter Spelling (Part A) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Filters and rules use Hasura's spelling (`{"owner": {"_eq": {"_user": "id"}}}`) on the wire and in compiled schemas, with no change of meaning.

**Architecture:** The trees do not change (`Expr`, `RuleTree` in Rust; `Expr`, `RuleExpr` in TypeScript). One new module on each side reads and writes the JSON form: `crates/ferrobase-data/src/wire.rs` and `client/src/wire.ts`. Tasks 1 and 2 build and test the two modules with nothing switched. Task 3 switches the server, Task 4 switches the client, Task 5 changes the documents.

**Tech Stack:** Rust (serde, serde_json, proptest), TypeScript (vitest, fast-check if the client tests have it; else a seeded loop), Playwright.

**Spec:** `docs/specs/2026-12-04-sync-2b-keys-and-filter-spelling-design.md`, sections 5, 6, 7, the Part A part of 16, and items 1 and 2 of 17. Owner's decision of 2026-12-04: operand objects (`{"_field": ...}`, `{"_user": ...}`), not the `_ceq` family.

## Global Constraints

- The meaning does not change. `Expr::check`, `Expr::eval`, `Expr::to_sql`, `RowRule::to_sql` and every SQL text keep their bodies: a reviewer must see an empty diff for them. No migration.
- There is no reader of the old spelling, on any side, after Task 4. A server serves exactly one protocol version: `PROTOCOL_VERSION` and `MIN_PROTOCOL_VERSION` are both `3`.
- The compiled schema's `formatVersion` goes from `2` to `3` (Rust `FORMAT_VERSION` and the TypeScript writer), so that an old compiled file is refused by its version, not misread.
- Limits stay: `MAX_NODES` 256 (nodes of the tree after reading), `MAX_LITERALS` 100, `MAX_PAIRS` 8, `MAX_EXISTS` 4, the byte limit of a frame.
- A refusal's message never holds a value of a literal. It can hold a key (a field name or an operator name).
- Every Cargo command runs with `CARGO_HOME=$HOME/code/vendor/cargo`. Playwright runs with `FERROBASE_E2E_PORT=4300`. Use pnpm, never Bun. Start no container.
- Row ids and user ids in tests are ULIDs: `test_id("name")` (Rust), `testId('name')` (TypeScript).
- No test asserts an upper bound on elapsed time or a count of events that depends on timing. Browser tests do not depend on an empty database or on the order of specs.
- Fix every failing check at its cause. Never re-run, skip or loosen a test to get green. Keep the full output of a test run in a file (the client writes `client/.vitest/results.xml`).
- Commit messages name no AI tool. Do not push.

## Review Focus

1. **Several entries and several operators.** `{"a": {"_gt": 1, "_lt": 5}, "b": {"_eq": 2}}` applies all three. A reader that keeps only one entry gives wrong rows with no error. Tests: Task 1 Step 1 (table R), Task 3 Step 4 (over the wire, rows asserted).
2. **A duplicate key.** `{"a": {"_eq": 1}, "a": {"_eq": 2}}` and `{"a": {"_eq": 1, "_eq": 2}}` are refused in a `sub`, in an `agg` and in a compiled schema. A reader that goes through a JSON map keeps the last one silently. Tests: Task 1 (table X), Task 3 Step 4.
3. **Text that looks like syntax.** The literal texts `"_field"`, `"_user"`, `"id"` and a field named `field`, `user`, `and`, `in`, `eq` or `value` are plain data. An object inside an `_in` list is refused. Tests: Task 1 (tables R and X), Task 4 Step 5 (a collection with fields `user` and `value`, real server).
4. **Null.** `_is_null: false` gives the rows with a value; `_neq` on a null field is true; `_in` and `_nin` with `null` in the list; `_eq: null` is refused and the message says `_is_null`. The client turns `isNull`, `isUndefined` and `not(eq(f, null))` into `_is_null`. Tests: Task 1, Task 2, Task 4 Step 5 (TanStack DB against the server, same rows).
5. **Depth and size.** 200 nested `_not`, an `_in` of 101 literals and a tree of 257 nodes are each refused with an error and no stack overflow or panic. Tests: Task 1 (table X), Task 3 Step 4.

---

### Task 1: `wire.rs`: read and write the new form in Rust (nothing switched)

**Files:**
- Create: `crates/ferrobase-data/src/wire.rs`
- Create: `crates/ferrobase-data/tests/fixtures/wire_vectors.json`
- Create: `crates/ferrobase-data/tests/wire.rs`
- Modify: `crates/ferrobase-data/src/lib.rs` (`mod wire;` and the exports below)
- Modify: `crates/ferrobase-data/src/rule.rs` (only what `wire.rs` needs: visibility of `Exists`, `Operand`, `UserValue`, `Resolve`)

**Interfaces:**
- Consumes: `Expr`, `MAX_LITERALS`, `USER_KEYS` (`expr.rs`); `RuleTree`, `Exists`, `Operand`, `UserValue`, `Resolve` (`rule.rs`); `Scalar` and its hand-written `Deserialize` (`scalar.rs`).
- Produces (Task 3 uses these exact names):

```rust
/// A JSON value that keeps the entries of an object in a list. Its `Deserialize` refuses an object
/// that has one key twice: `the key "<key>" appears twice`.
pub(crate) enum Json { Literal(Scalar), List(Vec<Json>), Object(Vec<(String, Json)>) }

/// Reads a filter or a field rule: a condition with no `_exists`.
pub fn read_condition(json: &Json) -> Result<Expr, String>;
/// Reads a row rule. `resolve` turns the name in `_collection` into a collection name.
pub(crate) fn read_rule(json: &Json, resolve: &dyn Fn(&str) -> Result<CollectionName, String>) -> Result<RuleTree, String>;
/// Writes the canonical form. An error for a tree that has no JSON form.
pub fn write_condition(expr: &Expr) -> Result<serde_json::Value, String>;
/// `serde_json::from_str::<Json>` then `read_condition`. For tests and for Task 3.
pub fn condition_from_str(text: &str) -> Result<Expr, String>;
```

The derived `Serialize`/`Deserialize` of `Expr` and `parse_tree` stay in use in this task. No test outside `wire.rs` and `tests/wire.rs` changes.

**Find out first, and write the answers in your report (spec section 17, items 1 and 2):**
1. Does any fixture, test or compiled schema compare two literals (`{"eq": [{"value": ..}, {"value": ..}]}`), or hold a comparison that `write_condition` cannot write (an ordering with a null literal, a user value that is not `id` or `role`)? Search `crates/`, `client/`, `e2e/`, `example/`. List each place. Task 3 and Task 4 need the list.
2. Confirm that a `Visitor::visit_map` sees both entries of a duplicate key with `serde_json` (it does not go through a map), for `from_str`, `from_slice` and `from_value`. If `from_value` loses the duplicate, say so: Task 3 then reads the compiled schema's rules from text, never from a `serde_json::Value`.

**Reading rules (spec sections 5 and 6).** A condition is an object.

| JSON | Tree |
|---|---|
| `{}` | `And([])` |
| one entry | that entry |
| n entries | `And` of the entries, in the order of the keys as sorted text |
| `"<field>": {one operator}` | the comparison |
| `"<field>": {n operators}` | `And` of the comparisons, in the order of the operator names as sorted text |
| `_eq _neq _gt _gte _lt _lte` with operand `x` | `Eq Ne Gt Gte Lt Lte (Field(f), x)` |
| `_in: [..]` | `In(Field(f), [..])` |
| `_nin: [..]` | `Not(In(Field(f), [..]))` |
| `_is_null: true` / `false` | `Eq(Field(f), Value(Null))` / `Ne(Field(f), Value(Null))` |
| `_and: [..]`, `_or: [..]`, `_not: {..}` | `And`, `Or`, `Not` |
| `_user: {"id": {operators}}` | as a field, with `User("id")` on the left; `_in` and `_nin` are refused here (the tree's `In` takes a field) |
| `_exists: {"_collection": c, "_on": {"<other field>": operand, ..}}` | `RuleTree::Exists`, pairs in the order of the keys as sorted text; `null` is a literal here |

An operand is a literal (text, number, boolean), `{"_field": "<name>"}` → `Field`, or `{"_user": "id" | "role"}` → `User`. A field name matches `^[a-z][a-z0-9_]*$`.

**Writing rules (the canonical form).**

- A comparison is one object with one key and one operator. `And` is `{"_and": [..]}`, also for one part; `And([])` is `{}`. `Or` is `{"_or": [..]}`. `Not(In(Field, list))` is `_nin`. Any other `Not` is `{"_not": ..}`.
- `Eq(x, Value(Null))` is `_is_null: true`; `Ne(x, Value(Null))` is `_is_null: false` (also with the null on the left).
- A field on one side only: the field goes left, and an ordering turns round (`Lt(Value(3), Field("a"))` is `{"a": {"_gt": 3}}`; `Eq(User("id"), Field("owner"))` is `{"owner": {"_eq": {"_user": "id"}}}`). Two fields: the left stays. No field and a user value: the user value goes left under `_user`, with the same turn. Two user values: the left stays.
- An error, with these texts: two literals: `a comparison of two literals has no JSON form`; an ordering with a null literal: `an ordering with null has no JSON form`; `Masked`: `a masked operand has no JSON form`; an operand that is a condition, or an `In` whose first part is not a field: `the tree is not valid`.

- [ ] **Step 1: Write the vectors file and the failing tests**

`crates/ferrobase-data/tests/fixtures/wire_vectors.json` is a list of `{"name", "tree", "wire"}`. `tree` is the tree in the OLD form (which is also the client's tree form in TypeScript); `wire` is the canonical form. Task 2 reads the same file. It holds at least these (table C):

| name | tree | wire |
|---|---|---|
| eq literal | `{"eq":[{"field":"private"},{"value":false}]}` | `{"private":{"_eq":false}}` |
| eq user | `{"eq":[{"field":"owner"},{"user":"id"}]}` | `{"owner":{"_eq":{"_user":"id"}}}` |
| user on the left | `{"eq":[{"user":"id"},{"field":"owner"}]}` | `{"owner":{"_eq":{"_user":"id"}}}` |
| user and literal | `{"eq":[{"user":"role"},{"value":"admin"}]}` | `{"_user":{"role":{"_eq":"admin"}}}` |
| literal and user | `{"ne":[{"value":"admin"},{"user":"role"}]}` | `{"_user":{"role":{"_neq":"admin"}}}` |
| two fields | `{"lt":[{"field":"starts"},{"field":"ends"}]}` | `{"starts":{"_lt":{"_field":"ends"}}}` |
| turned ordering | `{"lt":[{"value":3},{"field":"a"}]}` | `{"a":{"_gt":3}}` |
| turned lte | `{"lte":[{"value":3},{"field":"a"}]}` | `{"a":{"_gte":3}}` |
| is null | `{"eq":[{"field":"author"},{"value":null}]}` | `{"author":{"_is_null":true}}` |
| null on the left | `{"eq":[{"value":null},{"field":"author"}]}` | `{"author":{"_is_null":true}}` |
| is not null | `{"ne":[{"field":"author"},{"value":null}]}` | `{"author":{"_is_null":false}}` |
| in with null | `{"in":[{"field":"state"},[{"value":"draft"},{"value":null}]]}` | `{"state":{"_in":["draft",null]}}` |
| not in | `{"not":{"in":[{"field":"state"},[{"value":"done"}]]}}` | `{"state":{"_nin":["done"]}}` |
| not | `{"not":{"eq":[{"field":"a"},{"value":1}]}}` | `{"_not":{"a":{"_eq":1}}}` |
| and | `{"and":[{"eq":[{"field":"a"},{"value":1}]},{"gte":[{"field":"due"},{"value":20261201}]}]}` | `{"_and":[{"a":{"_eq":1}},{"due":{"_gte":20261201}}]}` |
| and of one | `{"and":[{"eq":[{"field":"a"},{"value":1}]}]}` | `{"_and":[{"a":{"_eq":1}}]}` |
| empty and | `{"and":[]}` | `{}` |
| empty or | `{"or":[]}` | `{"_or":[]}` |
| or | `{"or":[{"eq":[{"field":"private"},{"value":false}]},{"eq":[{"field":"owner"},{"user":"id"}]}]}` | `{"_or":[{"private":{"_eq":false}},{"owner":{"_eq":{"_user":"id"}}}]}` |
| a real number | `{"gt":[{"field":"price"},{"value":1.5}]}` | `{"price":{"_gt":1.5}}` |
| a large integer | `{"eq":[{"field":"n"},{"value":9007199254740993}]}` | `{"n":{"_eq":9007199254740993}}` |
| text that looks like syntax | `{"eq":[{"field":"field"},{"value":"_user"}]}` | `{"field":{"_eq":"_user"}}` |

`crates/ferrobase-data/tests/wire.rs`:

- `every_vector_is_a_fixed_point`: for each vector, `write_condition(&condition_from_str(wire)?)` equals `wire` (compare as `serde_json::Value`).
- `the_reader_builds_the_named_tree` (table R), each asserted as an exact `Expr`:

| JSON | Tree |
|---|---|
| `{"a":{"_gt":1,"_lt":5},"b":{"_eq":2}}` | `And([And([Gt(a,1), Lt(a,5)]), Eq(b,2)])` |
| `{"b":{"_eq":2},"a":{"_eq":1}}` | `And([Eq(a,1), Eq(b,2)])` (sorted) |
| `{"_user":{"role":{"_eq":"admin"},"id":{"_neq":"x"}}}` | `And([Ne(User(id),"x"), Eq(User(role),"admin")])` |
| `{"_and":[]}` | `And([])` |
| `{"a":{"_eq":{"_field":"b"}}}` | `Eq(Field(a), Field(b))` |
| `{"user":{"_eq":"_field"},"value":{"_in":["id"]}}` | `And([Eq(Field(user),"_field"), In(Field(value),["id"])])` |
| `{"a":{"_nin":[null,1]}}` | `Not(In(Field(a),[Null,1]))` |

- `each_refusal_has_its_message` (table X). The error text must CONTAIN the message; it must not contain a literal of the input.

| JSON | Message |
|---|---|
| `[1]`, `"a"`, `null` | `a condition is an object` |
| `{"a":{"_eq":1},"a":{"_eq":2}}` | `the key "a" appears twice` |
| `{"a":{"_eq":1,"_eq":2}}` | `the key "_eq" appears twice` |
| `{"a":1}` | `the field "a" takes an object of operators` |
| `{"a":{}}` | `the field "a" has no operator` |
| `{"A":{"_eq":1}}`, `{"a-b":{"_eq":1}}`, `{"":{"_eq":1}}` | `is not a field name` |
| `{"_foo":{}}` | `"_foo" is not a key of a condition` |
| `{"_ceq":{}}`, `{"a":{"_like":"x"}}`, and each other name of spec section 5.6 | `"<name>" is not supported` |
| `{"a":{"_foo":1}}`, `{"a":{"eq":1}}` | `is not an operator` |
| `{"a":{"_eq":null}}`, and the same for `_neq _gt _gte _lt _lte` | `cannot take null; use "_is_null"` |
| `{"a":{"_eq":[1]}}`, `{"a":{"_eq":{"_field":1}}}`, `{"a":{"_eq":{"_field":"b","_user":"id"}}}`, `{"a":{"_eq":{"x":1}}}` | `an operand is a literal, {"_field": name} or {"_user": "id" or "role"}` |
| `{"a":{"_eq":{"_user":"name"}}}` | `"_user" takes "id" or "role"` |
| `{"a":{"_eq":{"_field":"Bad"}}}` | `is not a field name` |
| `{"a":{"_in":1}}`, `{"a":{"_in":[{"_field":"b"}]}}`, `{"a":{"_nin":[[1]]}}` | `takes a list of literals` |
| `{"a":{"_is_null":1}}`, `{"a":{"_is_null":null}}` | `"_is_null" takes true or false` |
| `{"_and":{}}`, `{"_or":1}` | `takes a list of conditions` |
| `{"_not":[]}` | `"_not" takes a condition` |
| `{"_user":{"name":{"_eq":1}}}`, `{"_user":"id"}` | `"_user" takes "id" or "role"` |
| `{"_user":{"id":{"_in":["x"]}}}` | `"_in" needs a field` |
| `{"_exists":{..}}` in `read_condition` | `cannot use "_exists"` |
| 200 nested `{"_not": ..}` | an error (serde_json's recursion limit), no panic |

- `exists_is_read` (with `read_rule` and a `resolve` that accepts `members`): `{"_exists":{"_collection":"members","_on":{"user":{"_user":"id"},"project":{"_field":"project"}}}}` gives `Exists { collection: members, pairs: [("project", Field("project")), ("user", User(Id))] }`; `_on` with `{"kind": null}` gives `Value(Null)`; `{"_or":[{"owner":{"_eq":{"_user":"id"}}},{"_exists":{..}}]}` gives `RuleTree::Or([Condition(..), Exists(..)])`. Refusals: `_on` missing, `_on: {}`, an unknown key beside `_collection` and `_on`, `_collection` not text, a key of `_on` that is no field name, a duplicate key in `_on`.
- `a_canonical_tree_survives_write_then_read` (proptest, 512 cases): a generator of trees in the canonical shape (the field on the left; a user value on the left when there is no field; no two literals; no ordering with null; `In` on a field; depth to 4). `condition_from_str(&write_condition(&tree)?.to_string())? == tree`.
- `a_turned_comparison_keeps_its_meaning` (proptest): for a comparison with the field on the right and a random row, `eval` of the tree equals `eval` of `read(write(tree))`. Use the row and user helpers of `tests/expr_differential.rs`.
- `write_refuses_what_has_no_form`: the four error texts of the writing rules.

- [ ] **Step 2: Run the tests and see them fail**

Run: `CARGO_HOME=$HOME/code/vendor/cargo cargo test -p ferrobase-data --test wire`
Expected: it does not compile (`wire` is not found).

- [ ] **Step 3: Write `wire.rs`**

`Json`'s `Deserialize` is a `Visitor`: `visit_map` reads the entries one by one with `next_key::<String>()`, pushes them to a list and returns `Error::custom(format!("the key \"{key}\" appears twice"))` for a key that the list already has; numbers, text, booleans and null go through `Scalar`'s own number rules (an integer above 2^53 stays an integer). One function reads a condition into a `RuleTree` (with an `Option` of `resolve`); `read_condition` calls it with no `resolve` and takes `RuleTree::to_expr`. Keep each function short: one for a condition, one for the operators of a left side, one for an operand, one for `_exists`.

- [ ] **Step 4: Run the tests and see them pass**

Run: `CARGO_HOME=$HOME/code/vendor/cargo cargo test -p ferrobase-data --test wire`
Expected: all pass. Then `cargo fmt --all --check` and `CARGO_BUILD_WARNINGS=deny CARGO_HOME=$HOME/code/vendor/cargo cargo clippy --workspace --all-targets`: clean (functions that Task 3 will use can need `#[allow(dead_code)]` with a reason that names Task 3; Task 3 removes each one).

- [ ] **Step 5: Commit**

```bash
git add crates/ferrobase-data
git commit -m "feat(data): read and write the Hasura spelling of a filter and a rule"
```

---

### Task 2: `wire.ts`: write the new form in TypeScript (nothing switched)

**Files:**
- Create: `client/src/wire.ts`
- Create: `client/tests/wire.test.ts`
- Read: `crates/ferrobase-data/tests/fixtures/wire_vectors.json` (the test reads it by a relative path)

**Interfaces:**
- Consumes: `Expr` (`client/src/protocol.ts`), `RuleExpr` (`client/src/schema.ts`), the vectors file of Task 1.
- Produces (Task 4 uses these exact names):

```ts
/** A condition in its JSON form (spec section 5). */
export type Condition = { readonly [key: string]: unknown }
/** The canonical form of a filter. Throws an Error for a tree that has no JSON form. */
export function toWire(expr: Expr): Condition
/** The canonical form of a rule: `toWire`, and `exists` with its `{ other }` pairs as `_exists`. */
export function ruleToWire(rule: RuleExpr): Condition
```

`ruleToWire({ exists: { collection: 'members', where: [[{ other: 'project' }, { field: 'project' }], [{ other: 'user' }, { user: 'id' }]] } })` is `{ _exists: { _collection: 'members', _on: { project: { _field: 'project' }, user: { _user: 'id' } } } }`. A null literal in a pair is `null`. Two pairs for the same other field throw `an exists names the field "<name>" of the other collection twice`.

The writing rules and the error texts are those of Task 1 ("Writing rules"). Nothing calls the module yet.

- [ ] **Step 1: Write the failing tests** in `client/tests/wire.test.ts`:
  - `every vector`: for each entry of the vectors file, `toWire(tree)` equals `wire` (`toEqual`), and `JSON.stringify` of the result has the keys in the order of the file's `wire` text (one key each, so only `_and` lists matter).
  - `exists`: the example above; a null literal; `or` of a condition and an exists; the duplicate other field.
  - `no JSON form`: two literals, an ordering with null, an `in` whose first part is not a field: each throws with its text.
  - `a large integer`: a `bigint` or a number above 2^53, if `Scalar` in TypeScript can hold one: say in the report what the client does today and keep it.
- [ ] **Step 2: Run** `cd client && pnpm exec vitest run tests/wire.test.ts`. Expected: FAIL, the module does not exist.
- [ ] **Step 3: Write `client/src/wire.ts`.** Pure functions, no import of `connection.ts` or `collection.ts`. It must run in QuickJS (the schema is compiled there): no Node API, no `structuredClone`.
- [ ] **Step 4: Run** `cd client && pnpm exec vitest run tests/wire.test.ts && pnpm exec tsc --noEmit`. Expected: PASS, no type error.
- [ ] **Step 5: Commit**

```bash
git add client/src/wire.ts client/tests/wire.test.ts
git commit -m "feat(client): write the Hasura spelling of a filter and a rule"
```

---

### Task 3: Switch the server: protocol 3, schema format 3, every Rust fixture

**Files:**
- Modify: `crates/ferrobase-data/src/expr.rs` (remove the derived `Serialize`, `Deserialize`, `rename_all`, the `literals` module; `impl Serialize for Expr` calls `wire::write_condition`; `impl Deserialize for Expr` reads a `wire::Json` and calls `wire::read_condition`; the doc comments show the new form)
- Modify: `crates/ferrobase-data/src/rule.rs` (remove `parse_tree`, `CompiledExists`, `OtherField` and the derives of `Operand` and `UserValue`; `parse_row_rule` and `parse_field_rule` take a `&wire::Json`)
- Modify: `crates/ferrobase-data/src/schema.rs` (`FORMAT_VERSION` 3; the rule fields of `CompiledRules` and `CompiledField` are `Option<wire::Json>`, not `serde_json::Value`)
- Modify: `crates/ferrobase-sync/src/protocol.rs` (`PROTOCOL_VERSION` 3, `MIN_PROTOCOL_VERSION` 3; remove `AGGREGATE_PROTOCOL` and each branch for a version below 3)
- Modify: `crates/ferrobase/core/schema.compiled.json`, `crates/ferrobase-sync/src/test_support.rs` (`CORE_SCHEMA`)
- Modify: every Rust test and fixture that holds a filter or a rule as JSON (about 50 files; the largest: `ferrobase-data/tests/schema.rs`, `ferrobase-sync/tests/ordered.rs`, `protocol.rs`, `aggregates.rs`)
- Test: `crates/ferrobase-sync/tests/protocol.rs`, `crates/ferrobase-data/tests/schema.rs`

**Interfaces:**
- Consumes: Task 1's `wire::Json`, `read_condition`, `read_rule`, `write_condition`.
- Produces: a server that reads only the new form, with `ready.protocol` 3. Task 4 switches the client to it.

**State of the branch after this task:** every Cargo check passes. The client's vitest suite and the browser tests FAIL, because the client still sends the old form and protocol 2. Do not run them, and do not touch `client/`, `e2e/` or `example/`. Task 4 makes them pass.

- [ ] **Step 1: Write the failing tests** (they fail because the server still reads the old form):
  - `protocol.rs`, real server, frames asserted exactly: a `sub` with `{"a":{"_gt":1,"_lt":5},"b":{"_eq":2}}` gets exactly the rows that hold all three (rows that hold only two of them exist in the fixture); a `sub` and an `agg` with a duplicate key get the error that a filter that cannot be read gets today (same code as today for a bad `where`), and the message holds `appears twice`; a `sub` with `{"a":{"_eq":null}}` gets that code with `_is_null` in the message; a `sub` in the OLD form (`{"eq":[{"field":"a"},{"value":1}]}`) is refused; a `hello` with protocol 2 gets `unsupported_protocol`; `_in` of 101 literals and a tree of 257 nodes get today's codes; 200 nested `_not` get an error frame and the connection stays usable.
  - `schema.rs`: a compiled schema with `formatVersion` 2 is refused with the existing version message; a rule with a duplicate key is refused and the message names the collection, the rule and `appears twice`; a row rule with `_exists` in the new form is read; a field rule with `_exists` is refused with `a field rule cannot use exists`.
- [ ] **Step 2: Run** `CARGO_HOME=$HOME/code/vendor/cargo cargo test -p ferrobase-sync --test protocol -p ferrobase-data --test schema` and see the new tests fail for the stated reason.
- [ ] **Step 3: Switch the code** (the Files list). `Option<Expr>` in `ClientMessage` keeps its type; only `Expr`'s `Deserialize` changes. The compiled schema: change the text of `core/schema.compiled.json` by hand to the new form (it has few rules), and find the test that keeps it equal to the output of the TypeScript core schema: it fails until Task 4; say so in the report, with its name.
- [ ] **Step 4: Change every Rust fixture.** A filter or rule literal in a test becomes its canonical form (Task 1's writing rules). Where a test builds the JSON with a helper, change the helper. Rules for the change:
  - The meaning of each test stays. For each file, the number of `#[test]` functions and of assertions does not go down.
  - A test whose point was the OLD syntax (for example "an unknown operator is refused", "a `user` in a filter is refused") keeps its point in the new syntax.
  - A fixture from the list of Task 1's report (two literals, an ordering with null): rewrite it to a condition with the same result that has a JSON form, or, where the test's point is that case, build the `Expr` in Rust and do not go through JSON. List each one in the report.
  - Do not write a converter that reads the old form into the product or into `test_support`. A throwaway script in your scratch directory is fine; do not commit it.
- [ ] **Step 5: Run the Rust checks**

Run: `CARGO_HOME=$HOME/code/vendor/cargo cargo fmt --all --check`, `CARGO_BUILD_WARNINGS=deny CARGO_HOME=$HOME/code/vendor/cargo cargo clippy --workspace --all-targets`, `CARGO_HOME=$HOME/code/vendor/cargo cargo test --workspace --no-fail-fast > <workspace>/task-3-cargo.txt 2>&1`
Expected: all pass, except the one test that compares the core schema with the TypeScript output, if it runs under Cargo (name it). `grep -rn '"eq"\|"field":\|{"value"' crates --include=*.rs --include=*.json` finds no filter or rule in the old form (say what each remaining hit is). `git diff <BASE> -- crates/ferrobase-data/src/expr.rs` shows no change inside `check`, `eval`, `to_sql` and their helpers.

- [ ] **Step 6: Commit**

```bash
git add crates
git commit -m "feat: the server reads the Hasura spelling; protocol 3, schema format 3"
```

---

### Task 4: Switch the client, the example and the browser tests

**Files:**
- Modify: `client/src/protocol.ts` (`PROTOCOL_VERSION` 3; `where: Condition | null` in the `sub` and `agg` frames; `Expr` stays as the client's tree and its comment says so)
- Modify: `client/src/connection.ts` (the two places that build a `sub` and an `agg` frame, near lines 502 and 531: `where === null ? null : toWire(where)`)
- Modify: `client/src/schema.ts` (the compiled schema holds `ruleToWire(finishRule(..))`; `formatVersion` 3; the types `CompiledField` and the rules use `Condition`; the builders `eq ne lt lte gt gte` refuse two literals: `compare a field or a value of the user`)
- Modify: `client/src/collection.ts` (`translateNode`: `not(isNull(f))`, `not(isUndefined(f))` and `not(eq(f, null))` become `{ ne: [f, { value: null }] }`; a comparison of two literals is refused as a filter that the adapter cannot send)
- Modify: `client/tests/**`, `e2e/**`, `example/**` (each asserted frame and each compiled schema in the old form)
- Test: `client/tests/protocol.test.ts`, `client/tests/schema.test.ts`, `client/tests/collection.test.ts`

**Interfaces:**
- Consumes: Task 2's `toWire`, `ruleToWire`, `Condition`; Task 3's server.
- Produces: the whole branch green.

**Rulings that bind this task:**
- The client keeps its tree (`Expr`) inside: `compileFilter`, `translateWhere`, `holds`, `windowRange`, the subset keys and the cursor code do not change their form. The JSON form exists only in a frame that leaves the client and in the compiled schema.
- The public functions (`eq`, `and`, `exists`, `compileFilter`, `ferrobaseAggregate`, ...) keep their names and types, so no `schema.ts` of an app changes.

- [ ] **Step 1: Write the failing tests:**
  - `protocol.test.ts` (fake socket): a live query with `where(({ note }) => and(eq(note.private, false), isNull(note.author)))` sends a `sub` whose `where` is exactly `{ _and: [{ private: { _eq: false } }, { author: { _is_null: true } }] }`; `not(isNull(..))` and `not(eq(.., null))` send `{ author: { _is_null: false } }`; `inArray` sends `_in`; `not(inArray(..))` sends `_nin`; `hello` sends protocol 3.
  - `schema.test.ts`: the compiled schema of a collection with `read: (row) => or(eq(row.owner, user.id), eq(user.role, 'admin'))` holds `{ _or: [{ owner: { _eq: { _user: 'id' } } }, { _user: { role: { _eq: 'admin' } } }] }`; an `exists` rule holds `_exists` with `_collection` and `_on`; `formatVersion` is 3; `eq(1, 1)` throws `compare a field or a value of the user`.
  - `collection.test.ts` (real server): a collection with fields named `user` and `value`: a live query that filters on both gets the right rows. For `isNull`, `not(isNull)`, `ne` on a null field, `inArray` with null and `not(inArray)`: the rows that the server sends equal the rows that TanStack DB keeps for the same `where` on a fully loaded copy (use the existing differential helper if the suite has one; say which).
- [ ] **Step 2: Run** `cd client && pnpm exec vitest run tests/protocol.test.ts tests/schema.test.ts` and see the new tests fail for the stated reason.
- [ ] **Step 3: Switch the code** (the Files list).
- [ ] **Step 4: Change every TypeScript fixture and asserted frame**, by the rules of Task 3 Step 4 (the meaning stays; the number of tests and assertions in each file does not go down; no converter in the product or the helpers). Rebuild what is generated from the schema: the example's compiled schema, and `crates/ferrobase/core/schema.compiled.json` from its TypeScript source by the project's own command (find it; the test named in Task 3's report must pass now).
- [ ] **Step 5: Run every check**

Run, each with its full output in a file under the plan's workspace:
- `CARGO_HOME=$HOME/code/vendor/cargo cargo fmt --all --check`; clippy with `CARGO_BUILD_WARNINGS=deny`; `CARGO_HOME=$HOME/code/vendor/cargo cargo test --workspace --no-fail-fast`
- `cd client && pnpm exec vitest run && pnpm exec tsc --noEmit`; `cd ../example && pnpm exec tsc --noEmit`
- `CARGO_HOME=$HOME/code/vendor/cargo cargo build --release -p ferrobase`; `cd e2e && pnpm exec tsc --noEmit && FERROBASE_E2E_PORT=4300 pnpm exec playwright test`; the prebuilt configuration that CI runs (`.github/workflows/ci.yml`)

Expected: all pass. `grep -rnE "\{ ?(eq|ne|lt|lte|gt|gte|in|and|or|not): " client/tests e2e example --include=*.ts --include=*.tsx` finds only trees that stay inside the client (say what each remaining hit is).

- [ ] **Step 6: Commit**

```bash
git add client e2e example crates/ferrobase/core
git commit -m "feat(client): the client sends the Hasura spelling; protocol 3"
```

---

### Task 5: The documents

**Files:**
- Modify: `README.md` (each filter and rule shown as JSON; the protocol version; a part "Filters and rules as JSON" with the grammar of spec 5.1 and 5.2 in short, the six examples of 5.3, the `_exists` example of 5.4, and the table of 5.5 "where it differs from Hasura")
- Modify: `docs/specs/2026-11-30-ferrobase-design.md` section 5 if this worktree has the file, and the examples of the 2b spec (`docs/specs/` file of 2026-12-03) that a reader would copy; older plans are history and do not change
- Modify: `docs/specs/2026-12-04-sync-2b-keys-and-filter-spelling-design.md` section 19: the open line becomes a decision ("Operand objects, not the `_ceq` family: 2026-12-04")
- Modify: `crates/ferrobase/tests/readme.rs` if the README's examples are tested there

- [ ] **Step 1:** If `readme.rs` (or another test) reads JSON examples from the README, add the failing test first: each JSON block of the new part is read by `ferrobase_data::condition_from_str` (rule examples with `_exists` by the schema reader), so the README cannot show a form that the server refuses. Run it; it fails because the part does not exist.
- [ ] **Step 2:** Write the README part and change the other documents. Use Simplified Technical English, as the README does.
- [ ] **Step 3:** Run `CARGO_HOME=$HOME/code/vendor/cargo cargo test -p ferrobase --test readme` (PASS) and `grep -rn '"eq"\|{"field"' README.md docs/specs/2026-12-04-*.md` (no old form outside a sentence that names it as the old form).
- [ ] **Step 4: Commit**

```bash
git add README.md docs crates/ferrobase/tests
git commit -m "docs: the Hasura spelling of filters and rules"
```

---

## After the last task

A whole-branch review (the most capable model), one fix pass, a scoped re-review, then push, CI, and a pull request against `main`. Part B's plan starts from this branch (spec section 3).
