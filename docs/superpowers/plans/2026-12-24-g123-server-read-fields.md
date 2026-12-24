# g123: Field Lists, Byte Limits and Text Limits of Server Reads Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Server code can read only the fields it names (`fields` on `db.get` and `db.find`, also for each expand path), can bound a `db.find` by stored bytes (`maxBytes`, catchable `result_too_large`), can aggregate a field with a read rule when it has full authority, and the schema can bound the bytes of a `text` field (`maxBytes`).

**Architecture:** The data core gets one new read input, `ReadShape` (the field list of the root, the field list of each expand path, and `maxBytes`), and one new internal type, `ReadColumns` (the columns that one statement selects). `Condition` carries its `ReadColumns`; `select_statement`, `children_statement`, `each_row` and `select_rows_within` read the columns from it, so every read path that already uses a `Condition` (get, find, expand nodes, the byte-bounded find) selects only those columns. The JS side changes in one place (`makeView` in `server_module.js`), so `db`, `tx`, `ctx.db`, `ctx.admin.db`, `db.as(user)` and the guard `db` get the options together. The text limit (part B) is one check in `value_problem` (the one rule of a row value) plus one `CHECK` in the DDL of the column, which also binds raw SQL.

**Tech Stack:** Rust (rusqlite, SQLite 3.50), QuickJS through rquickjs (the server JS runtime on this tree; the owner's text says Hermes, see "Facts corrected"), TypeScript declarations (`client/src/server.d.ts`), vitest and tsc for the client.

**Spec:** The owner request of lane g123 (2026-12-24), copied with corrections in "Facts corrected" below. There is no separate spec file.

## Global Constraints

- TDD: each test is written first and is seen red on an assertion (not only a compile error) before the code that makes it green. When a test cannot compile before the new API exists, add the API as a stub that returns the old behavior (`fields` ignored, `max_bytes` ignored), see the assertion fail, then implement.
- Some tests are guards: they pass against the stub (which gives every field and ignores `maxBytes`), so they cannot go red first. They are `a_hidden_field_in_the_list_is_absent_as_in_a_read_with_no_list` (Task 2), `a_node_with_no_list_comes_in_full` and `a_hidden_field_of_a_node_is_absent_for_a_user` (Task 3), `an_inherited_fields_option_is_not_an_option` and `a_user_with_fields_does_not_see_a_hidden_field` (Task 4), and `find_with_max_bytes_gives_the_rows_that_fit` (Task 7). For each, after the green implementation, make the one mutation that it guards (strip before `project_row`; skip `project_row` for a listed read; read `options.fields` as a plain property; compare the byte sum with `<` in place of `<=`, since the test's bound is the exact sum), see it red, and undo the mutation. Record the mutation in the ledger.
- No sleeps, no fixed ports, no bound on elapsed time in a test.
- Never build SQL text from a variable. A column name goes into SQL text only when it is a field of the validated schema (`Collection::fields` key) and only through the existing quote form `format!("{ROW_ALIAS}.\"{f}\"")`. A name from a request is first matched against `Collection::fields`; the text that goes into SQL is the schema's key, never the request's string. Every value is bound. The one exception is DDL (Task 10): the `maxBytes` number of the `CHECK` is a validated integer of the schema, as the enum literals of `ddl.rs` are.
- No `unwrap`/`expect` on a production path. No `unsafe`. No new process-wide state (no `static` with interior mutability, no global cache).
- Builds and tests run on brokkr: `/Users/nas/code/vendor/bin/buri-run /Users/nas/code/ferrobase-g123 -- env CARGO_BUILD_JOBS=16 <cmd>`. Locally run only the task's own test, `cargo fmt --all --check`, and one `cargo clippy -p <changed crates> --all-targets -- -D warnings` (the workspace clippy `cargo clippy --workspace --all-targets -- -D warnings` when a shared type changes: `TxRequest`, `QueryError`, `Field`).
- Client checks: `pnpm --dir client exec vitest run <file>` and `pnpm --dir client run typecheck`.
- Each commit stages named paths only (`git add <paths>`), never `git add -A`; each commit compiles. No `git stash`.
- Lane g118 changes the write paths and the json storage of `ferrobase-data` (`Value::StoredJson`, a `records` flag on batch writes). Before Task 9 starts: `git fetch origin && git merge origin/main`, then build. Keep the write-path edit of part B to one check inside `value_problem` (`scalar.rs`); do not touch `apply`, `check_types` or `insert_row`.
- Part B (Tasks 9-11) runs only after the owner confirms its design (decision O1). Part C's default byte limit (Task 8) runs only when the owner picks it (decision O3).

## Facts corrected (checked on this tree, origin/main 02320e188)

| Goal text | This tree |
|---|---|
| `client/src/server.d.ts` ~137-149 | `ReadDb` is at lines 154-166 |
| `select_statement`, `database.rs` ~5638 | `database.rs:5719` |
| `get_on`, `server_read.rs` ~186 | `server_read.rs:186-196` (correct) |
| `Related::record`, `server_read.rs` ~123 | `server_read.rs:123-131` (correct) |
| `find_records_within`, `server_read.rs` ~313 | `server_read.rs:313-331` |
| `aggregate.rs` ~227-231 | the refusal is `Collection::aggregate_field`, `aggregate.rs:228-234`, called by `check_aggregate` for each group field and each measure field. A filter on such a field passes with full authority through `check_filter_for` (`schema.rs`) |
| "embedded Hermes JS runtime" | server code runs on QuickJS (`rquickjs`, `crates/ferrobase-js/Cargo.toml:18`; `tests/quickjs_facts.rs`; README "The memory limit of server code is not exact"). QuickJS keeps a string as 8-bit or UTF-16, so the memory of a text value is still at most 2x its UTF-8 bytes |
| "README ~3358" (client schema checks) | README:3358 (correct); the code is `schemaProblem` in `client/src/collection.ts:660` |
| "check raw_sql.rs: can server code write raw SQL to app tables" | Yes: the raw layer allows `INSERT`/`UPDATE`/`DELETE` on each table whose name does not start with `_` or `sqlite_` (`raw_sql.rs:1-14`). `octet_length` is already on `ALLOWED_SQL_FUNCTIONS` (`raw_sql.rs:197`) |
| "import/seed/restore paths" | No import command exists. A seed writes through `apply` (record writes). A restore copies database files, so the rows already passed the `CHECK`. The one insert path of a record is `insert_row` (`database.rs:1868`, called once from `apply`) |
| call memory config | `PoolSettings::shared_call_memory_bytes` (16 MiB, `pool.rs:66,149`), `--shared-call-memory-mb`; a route can have up to `call_memory_max_bytes` (256 MiB); a write runtime (hooks) has `RuntimeSettings::memory_bytes` (128 MiB). The primitives already know the limit of their call: `Outside::memory_bytes` (`primitives.rs:157`), used as the cap of `read.all` (`primitives.rs:1690`, ruling 17 of user-sql-read). Tests: `support::CALL_MEMORY` (16 MiB, `tests/support/mod.rs:841`), `CallError::OutOfMemory` (`tests/side_requests.rs:209`) |
| `FORMAT_VERSION` | 6 (`schema.rs:31`). No release tag exists and the deployment is not live, so a new optional key does not change the number; add one sentence to its comment (Task 9) |

## Rulings of this plan (record them in the SDD ledger when the owner confirms)

- **R1 `fields` entries.** Each entry is a field name of the collection, as the schema has it (`Collection::fields`, which holds `id`). `id` is allowed and changes nothing (it is always returned). `_version` is allowed and changes nothing, the same as `id` (owner O5). A name given twice is refused (`invalid_request`), as `groupBy` refuses a field twice. A `json` field is allowed. There is no separate count limit: unknown names and duplicates are refused, so a list has at most as many names as the collection has fields.
- **R2 Empty list** gives `id` and `_version`.
- **R3 Errors.** New `QueryError::InvalidReadOption(ReadOptionError)`, code `invalid_request`. The message names the collection and the option, never a value of a row.
- **R4 Field read rules.** With a user, the statement also selects each field that the read rule of a listed field reads (`Expr::row_fields`), so `Collection::project` judges the same row as in a read with no list. A hidden field is absent from the row, as in a read with no list. The extra columns are not returned.
- **R5 Expand paths.** `expand` takes a text (the full related row) or a plain object with exactly the keys `path` (text) and `fields` (list). A path that has a field list and is given more than once (as text or as object) is refused (`invalid_request`). The list applies to the last node of the path; a node that is only a prefix of other paths comes in full unless it has its own list.
- **R6 Link columns.** A row (root or node) also selects `id` and the forward link field of each child node (`ExpandPlan::link_fields`); a back child needs only the parent's `id`. A back node also selects its OWN link field (`Link::Back { field }`): `Indexed::Back` groups the node's rows by it (`server_read.rs:66`), and the outer query of `children_statement` orders by `"field"`, which fails with "no such column" when the inner select list does not name it. A link column that is not in the list is not returned.
- **R7 `maxBytes` measure.** `find` with `maxBytes` measures each column that the statement selects (the listed fields, `id`, the link and rule columns of R4/R6, `_version`) with `stored_bytes`, because those are the bytes that Rust copies.
- **R8 `maxBytes` with `expand`.** Refused: `TypeError` in JS ("maxBytes cannot be given with expand"), and `invalid_request` in Rust as the second layer. Why: the expand path bounds its nodes by JSON bytes (`AnswerBytes`, `MAX_EXPANDED_BYTES`) and leaves a node out silently; counting the nodes into `maxBytes` would need a new error path in `Expander::read_node` and mixes two units. Revisit when a caller needs it (decision O4).
- **R9 `too_large`.** New `QueryError::ResultResultTooLarge { max_bytes, next_bytes }`, code `result_too_large`, message `the rows pass maxBytes {max_bytes}: the next row has {next_bytes} stored bytes; read fewer fields or rows`. The next row's id is not in the message.
- **R10 `maxBytes` range.** An integer from 1 to 2^53 - 1. JS throws `TypeError` when it is not a finite number; Rust refuses another value with `invalid_request` (ruling 30: the data core checks the ranges). `limit` keeps its meaning; with no `limit` the bound is `MAX_FIND_ROWS + 1` rows and more than `MAX_FIND_ROWS` rows is `too_many_rows`, as today.
- **R11 Aggregate.** With full authority, a group field or a measure field may have a field read rule. With a user, nothing changes (`HiddenField`).
- **R12 (part B) Storage of the limit.** `Field` gets `max_bytes: Option<u64>` (only a `text` field may have `Some`). Not a new `FieldType::Text { .. }` shape: `FieldType::Text` has 93 uses and is compared with `==`; the `Field` literals (about 34, in 13 files) take one mechanical `max_bytes: None`. The compiled key is `maxBytes`, absent or `null` = no limit, else an integer 1..2^53 - 1 (the rule of `file_max_bytes`). The TS builder writes the key only when it is given, so the compiled JSON of every current schema stays the same.
- **R13 (part B) Message.** `field "<name>" is <n> bytes of text; the most is <max>`, with `field = Some(name)`, code `invalid_row`. This keeps the form of the other refusals of `check_types` (`field "x" must be ...`); the owner's text was `field "<name>": the text is <n> bytes; the most is <max>` (decision O1).
- **R14 (part B) Raw SQL and the auth crate.** The DDL of a text column with `maxBytes` gets `CONSTRAINT "ck_<table>_<field>" CHECK (octet_length("<field>") <= <max>)`. This binds raw SQL of server code and the SQL of the auth crate, and it keeps every stored row inside the limit, so an update of another field of an old row never fails on this field (decision O2).
- **R15 (part B) Migration.** A new, changed or removed `maxBytes` of a package collection is a `CHECK` change, so the generator plans a rebuild (existing rule, `generate.rs:11-19`). When a stored text is above the new limit, the rebuild's copy fails the `CHECK`, the migration rolls back, and the error names the constraint. There is no truncation. An extra field of `users` with a changed `maxBytes` is `GenerateError::AppUsersChange` (existing rule: drop the field and add a new one).

## Review Focus

1. A user reads with `fields: ['secret']` where the read rule of `secret` reads `owner`, and `owner` is not in the list: the owner sees `secret`, another user does not, and no row has `owner` (Task 2, `a_field_rule_sees_its_columns_when_they_are_not_listed`).
2. The root lists `fields: ['title']` and expands `author`: the root row has no `author` key, the expand still finds the author (Task 3, `a_link_field_that_is_not_listed_drives_the_expand_and_is_not_returned`).
3. A prototype property or an accessor named `fields` or `maxBytes` (`Object.prototype.fields = ['x']`) is not an option; an accessor throws `TypeError` (Task 4, through `ownOption`; test `an_inherited_fields_option_is_not_an_option`).
4. A text of multi-byte characters at the limit: 4-byte characters (emoji), a lone surrogate from JS, and exactly `maxBytes` bytes pass; one byte more fails, the same on the client and the server (Tasks 9 and 11, `the_limit_counts_utf8_bytes`).
5. `maxBytes` smaller than the first row: `result_too_large` names that row's bytes, and with `limit: 1` a row that fits is no error (Task 7, `the_first_row_alone_above_max_bytes_is_result_too_large`).

---

## File Structure

| File | Change |
|---|---|
| `crates/ferrobase-data/src/database/read_columns.rs` (new) | `ReadOptionError`, `FieldList` (a validated list), `ReadColumns` (the columns of one statement), `ReadShape` (the request form), and the column sets of R4/R6 |
| `crates/ferrobase-data/src/database.rs` | `mod read_columns;`, `Condition.columns`, `select_statement`, `children_statement`, `each_row`, `each_row_measured`, `select_rows_within`, `rows_by_ids`, `read_children`, `Expander` (per-node columns), `QueryError::{InvalidReadOption, ResultTooLarge}` |
| `crates/ferrobase-data/src/server_read.rs` | `get_on`/`find_on`/`find_on_within`/`expanded_on` take the shape; `FindQuery`; `Database::get_record_shaped`, `Database::find_records_shaped`; strip of internal columns in `Related::record` and for the root |
| `crates/ferrobase-data/src/session.rs` | `TxRequest::Get.fields`, `TxRequest::Find.shape` |
| `crates/ferrobase-data/src/tx.rs` | dispatch of the new fields |
| `crates/ferrobase-data/src/lib.rs` | export `ReadShape`, `ReadOptionError`, `FindQuery` |
| `crates/ferrobase-data/src/aggregate.rs` | `check_aggregate_for(query, authority)` (Task 6) |
| `crates/ferrobase-js/src/primitives.rs` | parse `fields`, object expand items, `maxBytes`; three dispatch sites |
| `crates/ferrobase-js/src/pool.rs` | the guard `Reader` dispatch |
| `crates/ferrobase-js/src/server_module.js` | `findOptions`, `getOptions`, `makeView.get/find` |
| `client/src/server.d.ts` | `ReadField`, `Picked`, `ExpandPath`, overloads of `get`/`find`, `maxBytes`, aggregate comment |
| `client/tests/fixtures/server/packages/notes/server/{good.ts,bad-fields.ts}`, `client/tests/server-types.test.ts` | type tests |
| `crates/ferrobase-data/tests/read_fields.rs` (new), `tests/main.rs` | data tests of A and C |
| `crates/ferrobase-js/tests/read_fields.rs` (new), `tests/main.rs`; `tests/reads_of_a_user.rs`; `tests/primitives.rs` | JS tests |
| Part B: `crates/ferrobase-data/src/{schema.rs,scalar.rs}`, all `Field { .. }` literals, `crates/ferrobase-migrate/src/ddl.rs`, `client/src/{schema.ts,collection.ts}`, README | text limit |

---

## Task 1: `ReadColumns` in the statements of a read

**Files:**
- Create: `crates/ferrobase-data/src/database/read_columns.rs`
- Modify: `crates/ferrobase-data/src/database.rs` (`mod` line; `Condition` at :98; `condition_in` at :6876; the second `Condition` literal, in `read_row` :1714, which also gets `ReadColumns::all`; `select_statement` :5719; `select_rows_within` :5751; `each_row` :5822; `each_row_measured` :5836; `children_statement` :5880; `QueryError` :695 and `code()` :777)
- `Condition` derives `Clone` (`ids_statement` and `search_read.rs:196,287` clone it with `..condition.clone()`), so `ReadColumns` must be `Clone`. `search_select` (`search_read.rs:297`) keeps its own full column list; search reads do not take `fields`.
- Test: unit tests in the `#[cfg(test)]` module of `database.rs` (beside `an_and_of_two_eq_uses_the_two_column_index`, :10948)

**Interfaces:**
- Produces:
  - `pub enum ReadOptionError` (`#[non_exhaustive]`, `thiserror`, `Clone, PartialEq`): `UnknownField { collection: CollectionName, field: String }`, `DuplicateField { field: String }`, `VersionField`, `PathTwice { path: String }`, `MaxBytesRange { max: u64 }`, `MaxBytesWithExpand`.
  - `QueryError::InvalidReadOption(ReadOptionError)` with `code() == "invalid_request"`.
  - `pub(crate) struct FieldList` (the validated names, as `BTreeSet<String>` of schema keys) and `pub(crate) fn field_list(collection: &CollectionName, definition: &Collection, names: &[String]) -> Result<FieldList, QueryError>` (R1).
  - `pub(crate) struct ReadColumns<'a>`: the selected fields in `Collection::fields` order (always with `id`), plus the set that is returned. `ReadColumns::all(&'a Collection)`; `ReadColumns::of(definition: &'a Collection, list: &FieldList, authority: &Authority, links: &[&str])` (R4 + R6); `fn names(&self) -> &[&'a str]`; `fn keeps(&self, key: &str) -> bool` (true for a listed field, `id`, `_version` and `expand`; always true for `all`); `fn strip(&self, row: &mut Row)` (`row.retain` with `keeps`).
  - `Condition::with_columns(self, columns: ReadColumns<'a>) -> Condition<'a>`; `condition_in` sets `ReadColumns::all`.
  - `each_row(conn, name, condition: &Condition<'_>, text, params, each)` and `each_row_measured(..)` read the columns from `condition.columns` (in its order, then `_version`). The callers in `database.rs` are `select_rows` :5741, `rows_by_ids` :5919, `read_children` :5947 and `each_row` itself :5830; the one caller outside (`database/search_read.rs:536`) is in a `#[cfg(test)]` test and passes its `condition`.

- [ ] **Step 1: Write the failing test**

```rust
/// g123: the statement names only the listed columns, `id` and `_version`; a filter and an order on other fields stay
/// in WHERE and ORDER BY and are not selected.
#[test]
fn select_statement_names_only_the_listed_and_needed_columns() {
    // A collection `demo/objs` with fields body, owner, parent, uid; filter on `uid`, order on `parent`.
    let condition = /* condition_in(.., Authority::Full, .., Some(&filter on uid), order on parent) */;
    let list = field_list(&name, definition, &["owner".into()]).unwrap();
    let condition = condition.with_columns(ReadColumns::of(definition, &list, &Authority::Full, &[]));
    let (text, _) = select_statement(&condition, Some(10)).unwrap();
    let select = text.split(" FROM ").next().unwrap();
    assert_eq!(select, r#"SELECT r."id", r."owner", r."_version""#);
    assert!(text.contains(r#"r."uid""#) && text.contains(r#"ORDER BY r."parent""#), "{text}");
}

#[test]
fn a_field_list_refuses_an_unknown_name_a_duplicate_and_version() {
    // field_list(.., &["nope"]) == Err(InvalidReadOption(UnknownField { collection, field: "nope" }))
    // field_list(.., &["owner", "owner"]) == Err(InvalidReadOption(DuplicateField { field: "owner" }))
    // field_list(.., &["_version"]) == Err(InvalidReadOption(VersionField))
    // field_list(.., &["id"]) and field_list(.., &[]) are Ok; each error's code() == "invalid_request"
}

#[test]
fn select_rows_within_measures_only_the_selected_columns() {
    // Two rows with body of 1000 bytes and owner of 10 bytes; with the list ["owner"] and max_bytes = 2 * (26 + 10 + 8),
    // select_rows_within gives both rows and stop == None; with no list it stops at the first row.
}
```

- [ ] **Step 2: Run to see it red**

Run: `buri-run … -- env CARGO_BUILD_JOBS=16 cargo test -p ferrobase-data --lib -- select_statement_names_only a_field_list_refuses select_rows_within_measures` (cargo takes one test name before `--`; more names go after it)
Expected: FAIL on the `assert_eq!` of the SELECT list (with stubs that ignore the list) and on the errors.

- [ ] **Step 3: Implement**

`select_statement` and `children_statement` build the column list from `condition.columns.names()` (same quote form). `select_rows_within` uses `condition.columns.names().len() + 1` for `stored_bytes` and finds the id position in `names()`. `each_row_measured` reads `Value::from_stored(&field.field_type, ..)` for each column, by index. `ReadColumns` holds `(&'a str, &'a Field)` pairs taken from `Collection::fields` when it is made, so no read indexes the map (`fields[name]` panics on a missing key: not on a production path). Add `QueryError::InvalidReadOption` with `#[error("invalid read option: {0}")]` and the `code()` arm. No caller changes its result yet: every `Condition` has `ReadColumns::all`.

- [ ] **Step 4: Run green** — the same command, then `cargo test -p ferrobase-data --lib` and `--test integration server_read` (no other read changed).
- [ ] **Step 5: Commit** — `git add crates/ferrobase-data/src/database.rs crates/ferrobase-data/src/database/read_columns.rs crates/ferrobase-data/src/database/search_read.rs` — `feat(data): the columns of a read statement come from its condition`

## Task 2: `fields` on get and find (no expand)

**Files:**
- Modify: `crates/ferrobase-data/src/server_read.rs`, `crates/ferrobase-data/src/lib.rs`
- Create: `crates/ferrobase-data/tests/read_fields.rs`; Modify: `crates/ferrobase-data/tests/main.rs` (`mod read_fields;`)
- Modify: `crates/ferrobase-data/tests/authority.rs` (`ENTRIES` :344): add `("server_read::Database::get_record_shaped", Bound::Authority)` and `("server_read::Database::find_records_shaped", Bound::Authority)`; else `each_public_row_access_takes_an_authority` fails on each new public `Database` method.

**Interfaces:**
- Consumes: Task 1.
- Produces:
  - `pub struct ReadShape { pub fields: Option<Vec<String>>, pub expand_fields: Vec<(String, Vec<String>)>, pub max_bytes: Option<u64> }` (`Debug, Clone, Default, PartialEq`), in `read_columns.rs`, exported.
  - `pub struct FindQuery<'a> { pub filter: Option<&'a Expr>, pub order: &'a [OrderTerm], pub limit: Option<usize>, pub expand: Option<&'a ExpandPlan>, pub shape: &'a ReadShape }`, exported.
  - `pub(crate) fn get_on(conn, schema, authority, collection, id, fields: Option<&[String]>) -> Result<Option<Row>, QueryError>`.
  - `pub(crate) fn find_shaped_on(conn, schema, authority, collection, query: &FindQuery<'_>) -> Result<Vec<Row>, QueryError>`: this task handles `shape.fields`; `expand` keeps today's path; `max_bytes` is Task 7.
  - `Database::get_record_shaped(&self, authority, collection, id, fields: Option<&[String]>)` and `Database::find_records_shaped(&self, authority, collection, query: &FindQuery<'_>)`. `get_record`, `find_records`, `find_records_within` keep their signatures and pass `None` / an empty shape. `stored_rows` and `dry_run.rs:82` pass `None`.

- [ ] **Step 1: Write the failing tests** in `tests/read_fields.rs`, with the schema and the `sample` data of `tests/server_read.rs` copied (notes: owner, title, private, secret [rule: owner = user], vault [admin only], label, other, rank, meta [json]):

```rust
#[test]
fn find_with_fields_gives_the_listed_fields_id_and_version() {
    // full authority, fields ["title", "meta"]: each row's keys == {"id", "title", "meta", "_version"}
}
#[test]
fn an_empty_list_gives_id_and_version() { /* keys == {"id", "_version"}; also get_record_shaped */ }
#[test]
fn where_and_order_by_can_use_a_field_that_is_not_listed() {
    // filter rank > 1, order rank desc, fields ["title"]: ids == [a1, b2] in that order, no row has "rank"
}
#[test]
fn an_unknown_duplicate_or_version_name_is_invalid_request() { /* code() == "invalid_request" for get and find */ }
#[test]
fn a_hidden_field_in_the_list_is_absent_as_in_a_read_with_no_list() {
    // as bob, fields ["title", "vault"]: no row has "vault" (bob is a member); as an admin user: b1 has "vault"
}
#[test]
fn a_field_rule_sees_its_columns_when_they_are_not_listed() {
    // fields ["secret"] (rule reads owner): as bob, b1 has secret "sb"; as alice, b1 has no "secret"; no row has "owner"
}
#[test]
fn get_with_fields_gives_the_listed_fields() { /* get_record_shaped(.., Some(&["title".into()])): keys {"id","title","_version"} */ }
```

- [ ] **Step 2: Run red** — `cargo test -p ferrobase-data --test integration read_fields` → FAIL: the rows hold every field (stubs).
- [ ] **Step 3: Implement.** `get_on` and `find_on` take `fields`; with `Some`, `field_list` then `condition.with_columns(ReadColumns::of(definition, &list, authority, &[]))`; after `projected`/`project_row`, call `columns.strip(&mut row)` on each row. Keep the order: project first (the rule columns are needed), then strip.
- [ ] **Step 4: Run green**, then `--test integration server_read` again.
- [ ] **Step 5: Commit** — `git add crates/ferrobase-data/src/server_read.rs crates/ferrobase-data/src/database/read_columns.rs crates/ferrobase-data/src/lib.rs crates/ferrobase-data/src/database/dry_run.rs crates/ferrobase-data/tests/read_fields.rs crates/ferrobase-data/tests/main.rs crates/ferrobase-data/tests/authority.rs` — `feat(data): fields of a server read`

## Task 3: field lists of expand nodes

**Files:**
- Modify: `crates/ferrobase-data/src/server_read.rs` (`expanded_on`, `Related::record`), `crates/ferrobase-data/src/database.rs` (`expand_on`, `expander_in`, `Expander.conditions`)
- Test: `crates/ferrobase-data/tests/read_fields.rs` (add a schema like `crates/ferrobase-js/tests/reads_of_a_user.rs`: authors, notes.author forward, comments.note back with index)

**Interfaces:**
- Consumes: Tasks 1-2.
- Produces: `expand_on(conn, schema, authority, root, rows, plan, limits, node_fields: &[Option<FieldList>])` (one entry per plan node; `&[]` means every node in full) and `expander_in(.., node_fields)`. The subscription paths call `expander_in` directly, not `expand_on` (`database.rs:9024, 9085, 9149, 9233, 9275`): each passes `&[]`. `Database::expand_records` (`server_read.rs:380`) passes `&[]`. `expanded_on(conn, schema, authority, collection, rows, plan, shape: &ReadShape)`; it resolves `shape.expand_fields` to node indexes by `node.path == path` (a path not in the plan cannot occur, since the plan comes from the same paths; return `QueryError::Internal` if it does), validates each list with `field_list` against `node.collection`, and builds each node's `ReadColumns::of(.., links = plan.link_fields(Some(index)))`, plus the node's own field when its link is `Link::Back { field }` (R6).
- The root of `find_shaped_on` with `expand` and `fields` selects `plan.link_fields(None)` too (R6) and strips after `expanded_on`.

- [ ] **Step 1: Write the failing tests**

```rust
#[test]
fn an_expand_node_with_fields_gives_only_its_fields() {
    // expand_fields [("author", ["name"])]: each note's expand.author keys == {"id", "name", "_version"}
    // expand_fields [("comments_via_note", ["body"])]: each comment keys == {"id", "body", "_version"} (no "note")
}
#[test]
fn a_link_field_that_is_not_listed_drives_the_expand_and_is_not_returned() {
    // root fields ["title"], expand ["author"]: no root row has "author"; n1.expand.author.name == "A1"
}
#[test]
fn a_listed_node_still_reads_the_link_of_its_child() {
    // find on comments, expand ["note.author"], expand_fields [("note", ["title"])] (note.author is not listed):
    // comment.expand.note keys == {"id","title","_version","expand"},
    // comment.expand.note.expand.author.name == "A1"
}
#[test]
fn a_node_with_no_list_comes_in_full() { /* expand ["author"] with expand_fields empty: author has "secret" for full authority */ }
#[test]
fn an_unknown_field_of_a_node_is_invalid_request() { /* expand_fields [("author", ["nope"])] -> invalid_request naming demo/authors */ }
#[test]
fn a_hidden_field_of_a_node_is_absent_for_a_user() { /* as bob, author fields ["secret"]: alice's author has no "secret" */ }
```

- [ ] **Step 2: Run red** (stubs that ignore `expand_fields`).
- [ ] **Step 3: Implement.** In `expander_in`, `conditions[i] = condition.with_columns(..)` when node `i` has a list. In `Related::record`, strip a copy of the node row with the node's `ReadColumns` before `serde_json::to_value` (keep `expand`); `self.of(Some(index), row)` must still get the unstripped row, because it reads the link fields of the children. `Related` holds the per-node `Option<ReadColumns>`.
- [ ] **Step 4: Run green**, then `cargo test -p ferrobase-data --test integration expand` (the subscription expand tests must not change).
- [ ] **Step 5: Commit** — `feat(data): fields of the related rows of an expand path`

## Task 4: the request, the dispatch and the JS option on every surface

**Files:**
- Modify: `crates/ferrobase-data/src/session.rs` (`TxRequest::Get { .., fields: Option<Vec<String>> }`, `TxRequest::Find { .., shape: ReadShape }`), `crates/ferrobase-data/src/tx.rs` (:124-137, test :839)
- Modify: `crates/ferrobase-js/src/primitives.rs` (`parse` :630-646, `expand_of` :436, the guard remap :1444-1448, `outside_request` :1913-1925), `crates/ferrobase-js/src/pool.rs` (`Reader::serve` :2495-2509)
- Modify: `crates/ferrobase-js/src/server_module.js` (`findOptions` :1843, new `getOptions`, `makeView.get/find` :2288-2299)
- Create: `crates/ferrobase-js/tests/read_fields.rs`; Modify: `crates/ferrobase-js/tests/main.rs`, `crates/ferrobase-js/tests/primitives.rs`, `crates/ferrobase-js/tests/reads_of_a_user.rs`
- Modify (each `TxRequest::Get { .. }` / `TxRequest::Find { .. }` literal gets `fields: None` / `shape: ReadShape::default()`; a pattern with `..` needs no change): `crates/ferrobase-data/tests/transaction.rs` :181, :300, :769, :1001, :1072; `tests/seat.rs` :707; `tests/before_commit.rs` :811, :995; `tests/offboard.rs` :392; `tests/hook_session.rs` :202, :974, :1037, :1061, :1072, :1181; `src/tx.rs` :839 (test). `crates/ferrobase-js/tests/support/mod.rs:595-596` (`MemoryTx`) uses `..` and needs no change.
- Modify: `crates/ferrobase-data/tests/authority.rs:540`: remove `find_records_expanded` from `ENTRIES` when the method is deleted.

**Interfaces:**
- Consumes: `ReadShape`, `FindQuery`, `Database::get_record_shaped`, `Database::find_records_shaped`, `get_on`, `find_shaped_on` (Tasks 2-3).
- Produces (wire of the primitive): `get` carries `fields: string[] | null`; `find` carries `fields`, `expand` (items: a text or `{ path, fields }`), `maxBytes: number | null` (parsed into `ReadShape.max_bytes` now; Task 7 acts on it).
  - `primitives.rs`: `fn fields_of(value: Option<&Value>, name: &str) -> Result<Option<Vec<String>>, DbError>`; `expand_of` returns `(Option<ExpandPlan>, Vec<(String, Vec<String>)>)` and refuses a path with a list given twice (`DbError::from(&QueryError::InvalidReadOption(ReadOptionError::PathTwice { path }))`); `fn max_bytes_of(value, name) -> Result<Option<u64>, DbError>`: a value that is not a JSON number is the existing `invalid(..)` (JS checked the type); a number that `as_u64` does not take (a fraction, a negative number) is `DbError::from(&QueryError::InvalidReadOption(ReadOptionError::MaxBytesRange { .. }))`. Not `invalid(..)`: its code is `server_error` (`primitives.rs:340`), and JS passes every finite number, so R10's `invalid_request` would not hold for `1.5` or `-1`.
  - JS: `findOptions` returns `{ where, orderBy, limit, expand, fields, maxBytes }`; `fields` via `listOption(name, options, 'fields', true)` plus a check that each item is a string (`TypeError`: "fields must be an array of field names"); each `expand` item is a string or a plain object whose own keys are exactly `path` (string) and `fields` (array of strings), else `TypeError`; `maxBytes` via `ownOption`, `TypeError` unless a finite number; `maxBytes` with a non-null `expand` is `TypeError` "maxBytes cannot be given with expand" (R8). `getOptions(name, options)` returns `{ fields }` with the same checks; `undefined`/`null` options give `{ fields: null }`.
  - Delete `Database::find_records_expanded` when no caller remains (today: `pool.rs:2501`, `primitives.rs:1920`, and `server_read.rs`); keep it if a test still uses it.

- [ ] **Step 1: Write the failing tests**

`crates/ferrobase-js/tests/read_fields.rs` (own schema: `notes` with `title` text and `body` text, read rule `{}`; its own `Server`, `server()` and `ran()`, copied from `reads_of_a_user.rs:162-211`, because the helpers of `primitives.rs` are private to that module; the settings there already have `shared_call_memory_bytes: support::CALL_MEMORY`, 16 MiB, `tests/support/mod.rs:841`). The proof holds on this tree: an answer above the call memory ends the call `CallError::OutOfMemory` (`side_requests.rs:207-218`, `primitives.rs:478-491`); no row or write byte limit stops the seed of 100 rows of 1 MiB.

```rust
/// g123 proof: 100 rows with a body of 1 MiB. A find with fields ['title'] in a call of 16 MiB gives 100 titles and no
/// body; the same find with no fields ends the call out of memory (the reason for this lane).
#[test]
fn a_find_with_fields_reads_100_titles_where_a_full_find_runs_out_of_memory() {
    // seed 100 rows: title "t<i>", body "x".repeat(1 << 20), via db.write_as(Authority::Full, ..)
    // job 'titles': const rows = await db.find('notes/notes', { fields: ['title'] });
    //   return [rows.length, rows.filter((r) => 'body' in r).length, rows[0].title.startsWith('t')]
    assert_eq!(server.ran("titles"), Ok(json!([100, 0, true])));
    // job 'full': await db.find('notes/notes'); return 'alive'
    assert_eq!(server.ran("full"), Err(CallError::OutOfMemory));
}
```

`crates/ferrobase-js/tests/primitives.rs` (its schema and helpers):

```rust
/// g123: `fields` works on each surface: db, tx, db.as(user), ctx.db of a before hook, ctx.db of a guard, ctx.admin.db
/// of a route. Each answer has only id, _version and title.
#[test]
fn fields_works_on_every_surface_of_db() {
    // job 'global': Object.keys((await db.get('notes/notes', id, { fields: ['title'] }))).sort()
    // job 'tx': same inside db.transaction((tx) => tx.find(..., { fields: ['title'] }))
    // job 'as': db.as(payload.user).find(..., { fields: ['title'] })
    // before hook on notes create: record.title = Object.keys((await db.find('notes/authors', { fields: [] }))[0]).sort().join(',')
    // guard on notes create: throw reject('seen', Object.keys((await db.get('notes/notes', id, { fields: ['title'] }))).sort().join(','))
    // route GET /admin-fields ({ public: true }, read with `route_body(&server, "/admin-fields")`, primitives.rs:288):
    //   new Response(Object.keys((await ctx.admin.db.find('notes/notes', { fields: ['title'] }))[0]).sort().join(','))
    // each answer == "_version,id,title" (the hook's "_version,id")
}
#[test]
fn bad_fields_options_throw() {
    // fields: 'title' -> TypeError; fields: [1] -> TypeError; fields: ['nope'] -> e.code === 'invalid_request';
    // fields: ['title', 'title'] -> 'invalid_request'; expand: [{ path: 'x', fields: ['a'], extra: 1 }] -> TypeError;
    // maxBytes: '1' -> TypeError; maxBytes with expand -> TypeError
}
#[test]
fn an_inherited_fields_option_is_not_an_option() {
    // Object.prototype.fields = ['title'] then db.find('notes/notes'): rows hold 'owner'; delete it after
}
```

`crates/ferrobase-js/tests/reads_of_a_user.rs` (its schema: authors.secret has a field rule):

```rust
#[test]
fn expand_objects_give_the_fields_of_each_path() {
    // db.find('notes/notes', { fields: ['title'], expand: [{ path: 'author', fields: ['name'] }, 'comments_via_note'] })
    // n1: no 'author' key on the row; Object.keys(expand.author).sort() == ['_version','id','name']; comments in full
}
#[test]
fn a_user_with_fields_does_not_see_a_hidden_field() {
    // db.as(bob).find('notes/authors', { fields: ['secret'] }): no row of alice has 'secret'; bob's own row has it
}
```

- [ ] **Step 2: Run red** — `buri-run … cargo test -p ferrobase-js --test integration -- read_fields fields_works_on_every_surface bad_fields_options an_inherited_fields expand_objects a_user_with_fields` → FAIL (rows hold every field; the proof test fails on its first assert).
- [ ] **Step 3: Implement** in the order: `session.rs` → `tx.rs` (call `get_on(.., fields.as_deref())`, `find_shaped_on`; the guard refusal arms keep `{ .. }`) → `primitives.rs` (parse; the guard remap carries `fields`/`shape`; `outside_request` calls the shaped methods) → `pool.rs` `Reader` → `server_module.js`.
- [ ] **Step 4: Run green**; also `cargo test -p ferrobase-js --test integration -- reads_of_a_user primitives` and `cargo test -p ferrobase-data --test integration -- transaction hook_session before_commit seat offboard authority`.
- [ ] **Step 5: Commit** (workspace clippy: `TxRequest` changed) — `feat(js): fields on db.get and db.find of server code`

## Task 5: TypeScript types and README of `fields`

**Files:**
- Modify: `client/src/server.d.ts` (`ReadDb` :154-166)
- Modify: `client/tests/fixtures/server/packages/notes/server/good.ts`; Create: `client/tests/fixtures/server/packages/notes/server/bad-fields.ts` and `bad-picked.ts`; Modify: `client/tests/server-types.test.ts` (the `checked` list :25 and the `refusals` list :107). Each refusal file has ONE error code on all its marked lines (`server-types.test.ts:157-167`), so the two kinds of error go in two files.
- Modify: `README.md` (section "Server code", after the `db.as(user)` paragraph near :5714)

**Interfaces:**
- Produces:
```ts
type ReadField<A extends Address> = keyof InferRow<Handle<A>> & string
/** A record of a read with `fields`: `id`, `_version` and the named fields. */
export type Picked<A extends Address, F extends string> = Pick<InferRow<Handle<A>>, Extract<F | 'id', keyof InferRow<Handle<A>>>> & {
    readonly _version: number
    readonly expand?: Record<string, unknown>
}
/** An expand path: the full related records, or `{ path, fields }` for only those fields. */
export type ExpandPath = string | { readonly path: string; readonly fields: readonly string[] }
```
`get` and `find` each get two overloads; the overload with `fields` comes first (`const F extends readonly ReadField<NoInfer<A>>[]`, answer `Picked<A, F[number]>`), the plain one second (answer `Rec<A>`). `expand?: readonly ExpandPath[]`. The key `maxBytes` is added in Task 7, not here.

- [ ] **Step 1: Write the failing tests.** `good.ts`: `const titles = await db.find('notes/notes', { fields: ['title'] }); const t: string = titles[0]!.title; const v: number = titles[0]!._version` and `const one = await db.get('notes/notes', id, { fields: [] }); const i: string | undefined = one?.id`. `bad-fields.ts` (refusal `['bad-fields.ts', 'TS2769', 'No overload matches this call']`): `await db.find('notes/notes', { fields: ['nope'] }) // error here`, `await db.get('notes/notes', id, { fields: ['_version'] }) // error here`. `bad-picked.ts` (refusal `['bad-picked.ts', 'TS2339', "Property 'count' does not exist on type"]`; `count` is a field of `notes/notes` in the fixture schema, so the error proves the narrowing): `const titles = await db.find('notes/notes', { fields: ['title'] }); titles[0]!.count // error here`. Check the exact message text of each with one tsc run before you write the refusal entry.
- [ ] **Step 2: Run red** — `pnpm --dir client exec vitest run tests/server-types.test.ts` → FAIL on `good.ts` (unknown option `fields`).
- [ ] **Step 3: Implement** the types; README: one paragraph and one example (`fields` list, empty list, `where`/`orderBy` on other fields, expand objects, `invalid_request` rules R1/R5, hidden fields as in R4).
- [ ] **Step 4: Run green** — the vitest file and `pnpm --dir client run typecheck`.
- [ ] **Step 5: Commit** — `git add client/src/server.d.ts client/tests/server-types.test.ts client/tests/fixtures/server/packages/notes/server/good.ts client/tests/fixtures/server/packages/notes/server/bad-fields.ts client/tests/fixtures/server/packages/notes/server/bad-picked.ts README.md` — `feat(client): types of fields of server reads`

## Task 6: aggregate of a field with a read rule, full authority (D)

**Files:**
- Modify: `crates/ferrobase-data/src/aggregate.rs` (:226-300; the unit tests that call `checked_aggregate(&query)` at :536, :548, :563, :590, :592 get the authority argument), `crates/ferrobase-data/src/database.rs` (`aggregate_on` :6204, its `checked_aggregate` call :6213), `client/src/server.d.ts` (:181-185 comment), README (the `db.aggregate` paragraph)
- Test: `crates/ferrobase-data/tests/aggregate.rs`, `crates/ferrobase-js/tests/reads_of_a_user.rs`

**Interfaces:**
- Produces: `pub(crate) fn check_aggregate_for(&self, query: &AggregateQuery, authority: &Authority) -> Result<(), AggregateError>`; `checked_aggregate(query, authority)`. `check_aggregate(query)` (public, used by the sync server `server.rs:4172` for `agg` frames) stays the user form and keeps its doc. With `Authority::Full` the source of `condition_in` is the plain table, so the column holds the real value; update the doc of `CheckedAggregate` to say so.

- [ ] **Step 1: Failing tests.** `tests/aggregate.rs`: `full_authority_groups_and_measures_a_field_with_a_read_rule` (`db.aggregate_records(&Authority::Full, &things(), None, &query(&["h"], vec![measure(AggregateFn::Sum, Some("open"), "s")]))` gives the groups of all rows; the file's helper `aggregate(db, who: &User, ..)` (:171) calls `query_aggregate` with a user and cannot take `Full`); keep `a_field_with_a_read_rule_is_refused_for_every_user` unchanged (it is the user case). `reads_of_a_user.rs`: `db.aggregate('notes/authors', { groupBy: ['secret'], measures: [{ fn: 'count', as: 'n' }] })` gives one group per secret; `db.as(bob).aggregate(...)` throws `invalid_aggregate`.
- [ ] **Step 2: Red** — `cargo test -p ferrobase-data --test integration aggregate` and `-p ferrobase-js --test integration reads_of_a_user`.
- [ ] **Step 3: Implement**; `server.d.ts`: "no field with a field read rule, except with full authority (`db`, `tx`, `ctx.admin.db`)".
- [ ] **Step 4: Green.** **Step 5: Commit** — `feat(data): a full-authority aggregate can group by a field with a read rule`

## Task 7: `maxBytes` of `db.find` (C)

**Files:**
- Modify: `crates/ferrobase-data/src/database.rs` (`QueryError::ResultTooLarge`), `crates/ferrobase-data/src/server_read.rs` (`find_shaped_on`), `client/src/server.d.ts`, README
- Test: `crates/ferrobase-data/tests/read_fields.rs`, `crates/ferrobase-js/tests/read_fields.rs`, `client/tests/fixtures/server/packages/notes/server/good.ts`

**Interfaces:**
- Consumes: `ReadShape.max_bytes` (Task 4 parses it), `find_on_within` / `select_rows_within` (existing; Task 1 made it measure the selected columns).
- Produces: `QueryError::ResultResultTooLarge { max_bytes: u64, next_bytes: u64 }`, `code() == "result_too_large"`, message of R9. In `find_shaped_on`: `max_bytes` outside 1..=2^53-1 → `InvalidReadOption(MaxBytesRange { max: 9_007_199_254_740_991 })`; with `expand` → `InvalidReadOption(MaxBytesWithExpand)`; else `find_condition(.., limit)` with the caller's `limit`, then `select_rows_within(.., limit.unwrap_or(MAX_FIND_ROWS + 1), max_bytes)` directly. Do not go through `find_on_within`: it calls `find_condition(.., Some(limit))`, which refuses a limit above `MAX_FIND_ROWS` (`server_read.rs:217`), so `MAX_FIND_ROWS + 1` would be `invalid_order`. `select_rows_within` takes `NonZeroU64`; the range check comes first. `stop: Some` → `ResultTooLarge`; no `limit` and more than `MAX_FIND_ROWS` rows → `TooManyRows`. Reuse the private `MAX_FILE_BYTES` of `schema.rs` by moving it to one `pub(crate) const MAX_SAFE_INTEGER_BYTES` (name it once; `file_max_bytes` uses it).

- [ ] **Step 1: Failing tests.** Data:
```rust
#[test]
fn find_with_max_bytes_gives_the_rows_that_fit() { /* 3 rows of known stored bytes; max = sum of all: 3 rows */ }
#[test]
fn rows_past_max_bytes_are_result_too_large() {
    // max = bytes of row 1 + 1: Err(ResultTooLarge { max_bytes, next_bytes: bytes of row 2 }), code "result_too_large",
    // message contains no id of a row
}
#[test]
fn the_first_row_alone_above_max_bytes_is_result_too_large() { /* and with limit 1 and a row that fits: Ok(1 row) */ }
#[test]
fn max_bytes_with_fields_measures_only_the_selected_columns() { /* body 1000 bytes: fields ["title"] fits where a full read does not */ }
#[test]
fn max_bytes_out_of_range_or_with_expand_is_invalid_request() { /* 0, 2^53 */ }
```
JS (`read_fields.rs`): `try { await db.find('notes/notes', { maxBytes: 4 << 20 }) } catch (e) { return [e.code, e.message.includes('maxBytes')] }` over the 100 rows of 1 MiB → `["result_too_large", true]`, and the call does not end out of memory; `fields: ['title'], maxBytes: 4 << 20` → 100 rows.
- [ ] **Step 2: Red.** **Step 3: Implement**; `server.d.ts`: `readonly maxBytes?: number` with a comment (R7-R10); README: the option, the error, the reason (a text has no size limit unless the schema sets one, Task 9). **Step 4: Green.**
- [ ] **Step 5: Commit** — `feat(data): maxBytes of a server find`

## Task 8 (only with decision O3): a default byte bound for each server find and get

**Files:** `crates/ferrobase-js/src/primitives.rs` (where `parse` gives a `TxRequest`; the remap at :1395-1448 for leases; `outside_request` for calls), `crates/ferrobase-data/src/server_read.rs` (get with a bound), README, `server.d.ts`.

**Interfaces:** A find with no `maxBytes` and no `expand` gets `max_bytes = memory_bytes / 4` (`Outside::memory_bytes` for a call; `RuntimeSettings::memory_bytes` for a hook or a guard lease). A get gets the same bound through a one-row `select_rows_within`. A find with `expand` keeps no default (R8). Why a quarter: the answer is held as JSON text and as JS strings at one time, and a JS string can take 2 bytes per UTF-8 byte (one probe: 5 rows of 1 MiB pass a 16 MiB call, 6 fail).

- [ ] **Step 1: Failing test** (`read_fields.rs`): job `full` of Task 4 now returns `e.code === 'result_too_large'` (it catches) and the next job on the thread runs. Change the proof test's second assert to the catch form only when this task runs.
- [ ] **Steps 2-5** as above. Commit: `feat(js): a default byte bound for server reads`.

## Task 9 (B, after O1 and `git merge origin/main`): `maxBytes` of a text field in the schema and the write check

**Files:**
- Modify: `crates/ferrobase-data/src/schema.rs` (`Field` :281, `compile_field` :1060-1148, `id_field` :1166, `FORMAT_VERSION` comment :23-31, `field_problem` :1171), `crates/ferrobase-data/src/scalar.rs` (`value_problem` :87)
- Modify: every `Field { .. }` struct literal (about 34, in 13 files: `ferrobase-data` src `expr.rs`, `schema.rs`, `rule.rs`, `order.rs`, `scalar.rs`, `audit.rs`; `ferrobase-data/tests` `expr_differential.rs`, `database.rs`; `ferrobase-migrate/tests` `ddl.rs`, `property/schemas.rs`, `support/mod.rs`; `ferrobase-pkg-dav` `mapping.rs`, `caldav/entry.rs`): add `max_bytes: None`. The grep `"Field {$\|Field { field_type"` gives 65 lines, but about half are other types (`KeyField`, `CompiledField`, `UnknownField { ..`): let the compiler list the sites.
- Test: `crates/ferrobase-data/tests/schema.rs`, `crates/ferrobase-data/tests/database.rs` (or a new `tests/text_limit.rs`), `crates/ferrobase-data/tests/raw_sql.rs` (after Task 10), `crates/ferrobase-js/tests/read_fields.rs`. The HTTP test moves to Task 11 (see there).

**Interfaces:**
- Produces: `Field::max_bytes: Option<u64>` (doc: "The most UTF-8 bytes of a text value; `None`: no limit. Only a text field has one."). `compile_field`: `maxBytes` allowed for `text` (absent or `null` → `None`, else `file_max_bytes` rules) and for `file`; another type keeps `only("maxBytes", "text or file")`. `value_problem`: for `FieldType::Text` with `Some(max)` and a text of `n > max` bytes → `Some(format!("is {n} bytes of text; the most is {max}"))` (R13). A default above the limit is refused by `field_problem` (it calls `value_problem`).

- [ ] **Step 1: Failing tests.**
```rust
#[test] fn a_text_field_takes_max_bytes_and_another_type_does_not() { /* text maxBytes 10 ok; null ok; 0 refused; int with maxBytes refused */ }
#[test] fn a_default_longer_than_max_bytes_is_refused() {}
#[test] fn a_write_of_a_text_above_max_bytes_is_invalid_row_with_the_field() {
    // insert and update, Authority::Full and a user: code "invalid_row", field Some("body"),
    // message ends with "field \"body\" is 11 bytes of text; the most is 10"
}
#[test] fn the_limit_counts_utf8_bytes() { /* "é" x5 = 10 bytes passes maxBytes 10; "😀😀😀" = 12 bytes fails */ }
```
JS (`read_fields.rs`, schema with `body` `maxBytes: 10`): `db.create`, `tx.update`, `db.batch`, `db.as(user).update`, and a `before` hook that sets `record.body` to 11 bytes each fail with `invalid_row` and `e.field === 'body'`. `check_types` (`database.rs:1605`) already writes `field "<name>" <problem>`, so `value_problem` gives only `is <n> bytes of text; the most is <max>`.
- [ ] **Step 2: Red.** **Step 3: Implement.** **Step 4: Green** (`cargo test -p ferrobase-data --test integration -- schema text_limit`; the JS tests).
- [ ] **Step 5: Commit** (workspace clippy: `Field` changed) — `feat(data): maxBytes of a text field`

## Task 10 (B): the `CHECK` of the column and the migration

**Files:** `crates/ferrobase-migrate/src/ddl.rs` (`column_definition` :155-195; the `check` match :166-181 takes one more arm), generator kind detection in `crates/ferrobase-migrate/src/generate.rs` (`Kind::of` :954-969: a `TEXT` column whose check is not `json_valid`, `length(..) = 26` or an `IN` list is `Kind::Text`, so `octet_length("c") <= n` reads as text with no change; `lex.rs:241` has `<=`); tests `crates/ferrobase-migrate/tests/ddl.rs`, `tests/generate.rs`, `tests/run.rs`; `crates/ferrobase-data/tests/raw_sql.rs`.

**Interfaces:** `column_definition`: `FieldType::Text` with `Some(max)` → `Some(format!("octet_length({column}) <= {max}"))` (`max` is the validated `u64`; R14). The shape reader must still read such a column as kind `text` for the cast matrix.

- [ ] **Step 1: Failing tests.** `ddl.rs`: the definition of `body` with `maxBytes 10` ends with `CONSTRAINT "ck_demo_notes_body" CHECK (octet_length("body") <= 10)`. `generate.rs`: adding `maxBytes` to an existing text field plans one rebuild and no other step; the column copies as `"body"`. `run.rs`: `a_lower_max_bytes_with_a_longer_stored_text_fails_the_migration_and_keeps_the_rows` (the error names `ck_demo_notes_body`; the old table and rows remain). `raw_sql.rs`: a raw `UPDATE` that sets an 11-byte body fails and the row keeps its value; a 10-byte one passes. Also one write through the auth scope to an extra `users` field with `maxBytes` (as the auth crate writes): it must pass at 10 bytes and fail at 11. This test proves that the authorizer layers of raw SQL and of the auth scope do not refuse the `octet_length` of the `CHECK`; this plan did not prove that (`octet_length` is on the raw list, `raw_sql.rs:197`; the existing `length` and `json_valid` checks are the precedent).
A change of the limit rebuilds the table: the `CHECK` text takes part in the shape comparison (`shape.rs:10`), a changed `CHECK` is not an in-place step (`generate.rs:11-19`), and a same-kind column copies as `"c"`. A new nullable text field with `maxBytes` is still an in-place `ADD COLUMN` with its `CHECK` (`addable_in_place`, `ddl.rs:204`).
- [ ] **Steps 2-5.** Commit — `feat(migrate): a CHECK for the maxBytes of a text field`

## Task 11 (B): the client builder, the client check and the README

**Files:** `client/src/schema.ts` (`CompiledField` text member :63, `text()` :417, `FieldOptions` or a `TextOptions`), `client/src/collection.ts` (`schemaProblem` :660), `client/tests/schema.test.ts`, `client/tests/collection.test.ts`, README (beside "Options of `file()`" :4532, and :3358).
HTTP data API test (moved here from Task 9): `crates/ferrobase/tests/remote_records.rs`, which asserts HTTP status with `remote_support::request_raw` / `write_request_with_id`; a record create with an 11-byte body gets 422 `invalid_row` (`data_http/errors.rs:145`). `remote_write_answer_rules.rs` drives the `remote` CLI and asserts no status. The test app's package `rmt` is a TS fixture (`crates/ferrobase/tests/fixtures/remote/packages/rmt/schema.ts` and `migrations/0001_init.sql`), so the new field needs this task's `text({ maxBytes })` and the `CHECK` of Task 10 in the fixture's migration. Run the other `remote_` tests after the fixture change.

**Interfaces:** `text({ maxBytes })`: the compiled field gets `maxBytes` only when it is given; `defineSchema` refuses a value that is not an integer from 1 to 2^53 - 1 (as `file()` does). `function utf8Bytes(text: string): number` in `collection.ts` (counts code points; a lone surrogate counts 3, the bytes of U+FFFD); no allocation. `schemaProblem`: `invalid(name, \`is ${n} bytes of text; the most is ${max}\`)`.

- [ ] **Step 1: Failing tests.** `schema.test.ts`: `text({ maxBytes: 10 })` compiles to `{ type: 'text', required: false, maxBytes: 10 }`; `text()` has no `maxBytes` key; `maxBytes: 0` and `1.5` throw. `collection.test.ts`: an insert with 11 bytes rejects with `invalid_row` before the write leaves the client (no frame sent); `'😀😀'` (8 bytes) with `maxBytes: 8` passes; `'\uD800'` counts 3.
- [ ] **Steps 2-5.** Commit — `feat(client): maxBytes of a text field`

## Task 12: final branch check

- [ ] Run on brokkr: `cargo test -p ferrobase-data -p ferrobase-js -p ferrobase-migrate`, `cargo test -p ferrobase --test integration remote_`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo fmt --all --check`; locally `pnpm --dir client exec vitest run` and `pnpm --dir client run typecheck`.
- [ ] Review the branch against the Security checklist and the Review Focus. Fill the SDD ledger.

---

## Owner answers (2026-12-24, binding)

- O1 yes: text `maxBytes`, UTF-8 bytes, `invalid_row` with `field`, client checks before send. README says plainly it counts bytes, not characters (a UI character limit is the app's job). Message as R13.
- O2 yes: the `CHECK`. Use `octet_length(col)` if the bundled SQLite has it, else `length(CAST(col AS BLOB))`; a test proves a raw SQL write above the limit fails.
- O3 yes: default byte bound = call memory / 4 for every server find and get. An explicit `maxBytes` may be higher than the default but not higher than the call memory (above it: `invalid_request` / TypeError). README states the default.
- O4 yes: `maxBytes` with `expand` is a TypeError now.
- O5: `_version` in `fields` is accepted with no effect, as `id` (R1 changed).
- O6: the code is `result_too_large` (NOT `too_large`, which means an input refused with 413). Catchable; message names maxBytes and the row's bytes; no row id. Variant `QueryError::ResultTooLarge`.
- O7 yes, plus a README line.

## Decisions only the owner can make

- **O1** Part B as designed: key `maxBytes` on `text`, unit UTF-8 bytes, absent/`null` = no limit, the message of R13 (vs the requested `field "<name>": the text is <n> bytes; the most is <max>`).
- **O2** The DDL `CHECK` (R14/R15): it binds raw SQL and the auth crate, but each add, change or removal of `maxBytes` rebuilds the table, and stored rows above a new limit fail the migration (no truncation). The other choice: an app-level check only, with raw SQL not bound and an update of an old over-long row refused.
- **O3** A default byte bound for every server find and get (Task 8), `memory / 4` of the call, so a plain read fails with a catchable `result_too_large` and not with `out_of_memory`. It changes the behavior of existing code that reads large rows today in a large route call.
- **O4** `maxBytes` with `expand`: `TypeError` now (R8), vs counting the related rows (new error path in the expand reader).
- **O5** `_version` in `fields`: refused (R1) vs accepted as a no-op.
- **O6** `too_large` as a new code of a read (R9) vs reusing `too_many_rows`.
- **O7** (new, fact-check) The `down` of a migration that raises or removes `maxBytes` is a rebuild back to the old, lower `CHECK`. When rows were written above the old limit, the down fails and rolls back; the generator does not list it in `loses_on_down`. Accept, or ask for a generator warning.

## SDD ledger

| Task | Status | Commits | Rulings |
|---|---|---|---|
| 1 ReadColumns in statements | not started | | R1, R3 |
| 2 fields on get/find | not started | | R2, R4 |
| 3 fields of expand nodes | not started | | R5, R6 |
| 4 request, dispatch, JS surfaces | not started | | R5, R8 (JS layer) |
| 5 TS types, README | not started | | |
| 6 aggregate, full authority (D) | not started | | R11 |
| 7 maxBytes of find (C) | not started | | R7-R10 |
| 8 default byte bound | not started (O3 yes) | | O3 |
| 9 text maxBytes, write check (B) | not started (O1/O2 yes; merge origin/main before 9) | | R12, R13 |
| 10 CHECK and migration (B) | not started (O1/O2 yes; merge origin/main before 9) | | R14, R15 |
| 11 client builder and check (B) | not started (O1/O2 yes; merge origin/main before 9) | | R12, R13 |
| 12 final check | not started | | |

## Security checklist (every implementer brief carries it; every review checks it)

- **Threads and races.** No new shared state. A shaped read runs in the one reader transaction of `with_reader` (outside a transaction) or on the writer's open transaction (`tx.rs`), as today, so the root rows and the expand nodes come from one snapshot. `ReadColumns` lives for one read. The guard path reads on the guard's `Reader` or the lease, with the user of the write: the `fields` option cannot change the authority (the remap at `primitives.rs:1444` sets it again).
- **Scope and authority.** `fields` only narrows the columns; the read rule stays in the SQL `WHERE` and `project_row` still runs on each row (R4), so a list can never show a field that a read with no list hides. A rule column read for R4 and a link column read for R6 are stripped before the row leaves Rust; a test asserts that no such key reaches JS. A name from a request reaches SQL text only as the matching key of `Collection::fields`. Part D widens only `Authority::Full`; the `agg` frame check (`check_aggregate`) and `db.as(user)` stay refused. Part B binds every writer: record writes through `value_problem`, raw SQL and the auth crate through the `CHECK`.
- **Limits on size, time and count.** A field list has at most the collection's field count (duplicates and unknown names refused). `maxBytes` bounds the copied rows before they are copied (`select_rows_within` measures the raw columns); without `maxBytes` the bound stays `MAX_FIND_ROWS + 1` rows. The expand bounds (`ExpandLimits`) do not change. A text field with `maxBytes` bounds the stored and the transferred size of each value; the JS memory of a value is at most 2x it. The hook and call time limits still stop a long read (`hook_timeout`).
- **Durability across restarts.** Parts A, C and D store nothing. Part B stores the limit in the compiled schema (`_packages` rows hold it, read again at each start) and in the table DDL (`CHECK`), so a restart keeps both; a migration that would leave a row above the limit rolls back as one transaction. A rollback to an older binary reads a schema with `maxBytes` on a text as an error (`only("maxBytes", "file")`), which is fail-closed; say it in the PR text.
- **Descriptors and temp files.** No new file, descriptor or temp directory in production code. Tests use `ferrobase_testlog::private_tempdir()`; the 100 MiB rows of the proof test live in that directory and go with it.
- **Fail-closed defaults.** An unknown or duplicate field, `_version`, a path given twice with a list, a bad `maxBytes`, and `maxBytes` with `expand` are refused, never ignored. An accessor or a prototype property named `fields` or `maxBytes` is not an option (`ownOption`). A path of `expand_fields` that the plan does not hold is `Internal`, not a silent full read. A text with no `maxBytes` keeps today's behavior; a schema value that is not an integer 1..2^53-1 refuses the schema at load. When a field read rule cannot be judged (a rule column missing), the field is hidden (`Expr::eval` reads null), so R4 reads the rule columns to keep the answer equal, never wider.

## Fact-check 2026-12-24

Checked against origin/main 02320e188. No build was run. Counts: about 60 facts OK (not counted one by one), 9 MOVED (line numbers), 12 WRONG or missing. All are fixed in place above.

- MOVED: `find_records_within` 313-331; `aggregate_field` 228-234; `aggregate_on` fn :6204; `Field` :281; `id_field` :1166; `compile_field` ends :1148; `column_definition` :155-195; `server-types.test.ts` lists :25/:107.
- WRONG, fixed:
  1. R6/Task 3: a back node must select its own link field (`Indexed::Back` groups by it; the outer `ORDER BY "field"` of `children_statement` fails without it).
  2. Task 3: `Related::record` must strip a copy; `of()` needs the link fields of the unstripped row.
  3. Task 3: the subscription callers call `expander_in` (5 sites), not `expand_on`.
  4. Task 1: a second `Condition` literal (`read_row` :1714) needs `ReadColumns::all`; `search_read.rs:536` is test code.
  5. Task 1: `fields[name]` indexes a map and panics on a miss; `ReadColumns` holds `(&str, &Field)` pairs.
  6. Task 2/4: `tests/authority.rs` `ENTRIES` must list each new public `Database` method and drop `find_records_expanded`.
  7. Task 4: 16 `TxRequest::Get/Find` literals in data tests (not only `tx.rs:839`) need the new fields.
  8. Task 4: `max_bytes_of` with `invalid(..)` gives `server_error`, not R10's `invalid_request`, for `1.5` or `-1`.
  9. Task 4: the JS proof test needs its own `Server`/`ran` (the helpers of `primitives.rs` are private); route test uses `route_body` and `{ public: true }`.
  10. Task 5: one refusal file has one error code; `bad-fields.ts` (TS2769) and `bad-picked.ts` (TS2339) are two files.
  11. Task 6: the `aggregate()` test helper takes a `&User`; use `aggregate_records(&Authority::Full, ..)`. Five unit tests of `checked_aggregate` get the new argument.
  12. Task 7: `find_on_within` cannot take `MAX_FIND_ROWS + 1` (`find_condition` refuses it); call `find_condition` and `select_rows_within` directly.
  Also: `Field` literals are about 34, not 65 (the grep over-matches); the HTTP test is in `remote_records.rs` and moves to Task 11 (the `rmt` fixture needs the TS builder and the `CHECK`); multiple cargo test names go after `--`; six guard tests cannot go red on the stub (see Global Constraints).
- Confirmed: every surface (`db`, `tx`, `db.as(user)`, guard `db`, hook `ctx.db`, `ctx.admin.db`, route and listener `ctx.db`) is made by `makeView` (`server_module.js:2271`, `web/route.js:83`, `web/listener.js:89`). Part B fits: a `CHECK` change is a rebuild by the existing shape rule, a same-kind text copies as `"c"`, `Kind::of` reads the column as text, and a failed copy rolls back. Part C: `select_rows_within` measures the first `fields.len() + 1` selected columns with `stored_bytes`; with `ReadColumns` it measures what R7 says. The OOM proof holds: an answer above the 16 MiB call memory ends the call `OutOfMemory`. No step builds SQL text from a request string; no new `unsafe` or process-wide state.
- Not proved here: that the auth-scope authorizer passes `octet_length` inside a `CHECK` (Task 10 now has a test for it).
- New owner decision: O7.
